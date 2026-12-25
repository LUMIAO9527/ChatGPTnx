use super::{
    detect, endpoint, env_value, open_winhttp, proxy_default_port, system_endpoint, Mode, Route,
    System,
};
use curl::easy::Easy;
use nx_vault::json::Json;
use std::ffi::c_void;
use std::io::Read;
use std::net::IpAddr;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PROBE_HOST: &str = "chatgpt.com";
const TIMEOUT: Duration = Duration::from_millis(4500);

// Only fixed labels and a numeric port cross the report boundary.
fn endpoint_fields(value: &str) -> Option<(&'static str, &'static str, u16, bool)> {
    let (scheme, authority) = value.split_once("://")?;
    let scheme = match scheme {
        "http" => "http",
        "https" => "https",
        "socks4" => "socks4",
        "socks4a" => "socks4a",
        "socks5" => "socks5",
        "socks5h" => "socks5h",
        _ => return None,
    };
    let (has_auth, authority) = authority
        .rsplit_once('@')
        .map_or((false, authority), |(_, host)| (true, host));
    let (host, port) = if let Some(literal) = authority.strip_prefix('[') {
        let (host, rest) = literal.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        (
            host,
            if rest.is_empty() {
                None
            } else {
                Some(rest.strip_prefix(':')?)
            },
        )
    } else {
        authority
            .split_once(':')
            .map_or((authority, None), |(host, port)| (host, Some(port)))
    };
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(port) => port.parse::<u16>().ok().filter(|port| *port != 0)?,
        None => proxy_default_port(scheme),
    };
    Some((scheme, host_kind(host), port, has_auth))
}

fn host_kind(host: &str) -> &'static str {
    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(ip) if ip.is_loopback() => "loopback",
        Ok(IpAddr::V4(ip)) if ip.is_private() || ip.is_link_local() => "private_lan",
        Ok(IpAddr::V6(ip)) if ip.is_unique_local() || ip.is_unicast_link_local() => "private_lan",
        Err(_)
            if host
                .rsplit('.')
                .next()
                .is_some_and(|label| label.eq_ignore_ascii_case("localhost")) =>
        {
            "loopback"
        }
        _ => "remote_host",
    }
}

fn endpoint_summary(source: &'static str, value: Option<&str>, pac: bool) -> Json {
    let (scheme, kind, port, has_auth) = value.and_then(endpoint_fields).map_or(
        (Json::Null, "none", Json::Null, false),
        |(scheme, kind, port, has_auth)| (scheme.into(), kind, i64::from(port).into(), has_auth),
    );
    Json::object([
        ("source", source.into()),
        ("scheme", scheme),
        ("host_kind", kind.into()),
        ("port", port),
        ("has_auth", has_auth.into()),
        ("pac_configured", pac.into()),
    ])
}

fn system_summary(source: &'static str, settings: &System, pac: bool) -> Json {
    let proxy = |scheme| {
        let value = system_endpoint(&settings.proxy, scheme);
        endpoint_summary(source, value.as_deref(), pac)
    };
    Json::object([
        (
            "static_configured",
            (!settings.proxy.trim().is_empty()).into(),
        ),
        ("http", proxy("http")),
        ("https", proxy("https")),
        (
            "bypass_configured",
            (!settings.bypass.trim().is_empty()).into(),
        ),
        ("pac_configured", pac.into()),
        ("automatic", settings.automatic.into()),
    ])
}

fn probe_timeout(timeout: Duration) -> Json {
    Json::object([
        ("status", "timeout".into()),
        ("duration_ms", millis(timeout).into()),
    ])
}

fn read_advanced_proxy() -> Option<Json> {
    let dir = super::windows::system_dir()?;
    let mut child = Command::new(dir.join("netsh.exe"))
        .args(["winhttp", "show", "advproxy"])
        .current_dir(dir)
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(16 * 1024).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    });
    let deadline = Instant::now() + Duration::from_millis(600);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().ok()??;
    if !status?.success() {
        return None;
    }
    // netsh prepends localized text. The parsed settings stay internal.
    let start = bytes.iter().position(|&byte| byte == b'{')?;
    let end = bytes.iter().rposition(|&byte| byte == b'}')?;
    Json::parse_bytes(bytes.get(start..=end)?).ok()
}

fn advanced_summary(data: &Json) -> Json {
    let pac = data.bool_at("AutoConfigIsEnabled").unwrap_or_else(|| {
        data.str_at("AutoconfigUrl")
            .is_some_and(|url| !url.is_empty())
    });
    let settings = System {
        proxy: data
            .str_at("Proxy")
            .filter(|_| data.bool_at("ProxyIsEnabled") != Some(false))
            .unwrap_or_default()
            .to_owned(),
        bypass: data.str_at("ProxyBypass").unwrap_or_default().to_owned(),
        automatic: pac || data.bool_at("AutoDetect") == Some(true),
    };
    let scope = match data.bool_at("PerUserProxySettings") {
        Some(true) => "user",
        Some(false) => "machine",
        None => "unknown",
    };
    let mut result = system_summary("winhttp_advanced", &settings, pac);
    result.set("scope", scope.into());
    result
}

fn millis(value: Duration) -> i64 {
    value.as_millis().min(i64::MAX as u128) as i64
}

fn optional_status(code: u32) -> Json {
    if (100..=599).contains(&code) {
        i64::from(code).into()
    } else {
        Json::Null
    }
}

fn probe_pair(timeout: Duration, probe: impl Fn(bool) -> Json + Send + Sync + 'static) -> Json {
    let probe = std::sync::Arc::new(probe);
    let deadline = Instant::now() + timeout;
    let [effective, direct] = [false, true]
        .map(|direct| {
            let (tx, rx) = mpsc::channel();
            let probe = probe.clone();
            let _ = std::thread::Builder::new()
                .name("nx-diagnostic-probe".into())
                .spawn(move || {
                    let _ = tx.send(probe(direct));
                });
            rx
        })
        .map(
            |rx| match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => probe_timeout(timeout),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Json::object([("status", "unavailable".into())])
                }
            },
        );
    Json::object([
        ("host", PROBE_HOST.into()),
        ("effective", effective),
        ("direct", direct),
    ])
}

fn network_configuration(
    vars: &[(String, String)],
    user: &System,
    user_pac: bool,
    machine: Option<&System>,
    advanced: Option<&Json>,
    route_for: impl Fn(&str) -> Route,
) -> Json {
    let environment = Json::object(["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"].map(
        |name| {
            let value = env_value(vars, name);
            let address = if name == "NO_PROXY" {
                None
            } else {
                value.as_deref().and_then(|value| endpoint(value, "http"))
            };
            (
                name,
                Json::object([
                    ("configured", value.is_some().into()),
                    (
                        "endpoint",
                        endpoint_summary("environment", address.as_deref(), false),
                    ),
                ]),
            )
        },
    ));
    let advanced = advanced.map(advanced_summary).unwrap_or(Json::Null);
    let effective = Json::object(["chatgpt.com", "auth.openai.com"].map(|host| {
        let route = route_for(host);
        let pac = route.mode == Mode::Auto
            && (user_pac || advanced.bool_at("pac_configured") == Some(true));
        (
            host,
            Json::object([
                ("mode", route.mode.label().into()),
                (
                    "endpoint",
                    endpoint_summary(route.mode.label(), route.endpoint.as_deref(), pac),
                ),
            ]),
        )
    }));
    Json::object([
        ("environment", environment),
        ("user", system_summary("windows_user", user, user_pac)),
        (
            "machine",
            machine
                .map(|cfg| system_summary("winhttp_machine", cfg, false))
                .unwrap_or(Json::Null),
        ),
        ("winhttp_advanced", advanced),
        ("effective_routes", effective),
    ])
}

pub fn network_report() -> Json {
    let vars: Vec<_> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let (user, user_pac) = super::windows::user_proxy();
    let machine = super::windows::machine_proxy();
    let advanced = read_advanced_proxy();
    let mut report = network_configuration(
        &vars,
        &user,
        user_pac,
        machine.as_ref(),
        advanced.as_ref(),
        |host| detect("https", host, 443),
    );
    report.set(
        "probe",
        probe_pair(TIMEOUT, |direct| {
            let route = if direct {
                Route::bypass()
            } else {
                detect("https", PROBE_HOST, 443)
            };
            if route.mode == Mode::Auto {
                native_head(&route)
            } else {
                curl_head(&route)
            }
        }),
    );
    report
}

#[cfg(feature = "test-loopback")]
#[doc(hidden)]
pub fn network_report_fixture(vars: &[(String, String)]) -> Json {
    let mut report = network_configuration(vars, &System::default(), false, None, None, |host| {
        super::select(
            "https",
            host,
            443,
            |name| env_value(vars, name),
            System::default,
        )
    });
    report.set(
        "probe",
        probe_pair(TIMEOUT, |_| {
            Json::object([("status", "unavailable".into())])
        }),
    );
    report
}

fn curl_head(route: &Route) -> Json {
    let start = Instant::now();
    let mut curl = Easy::new();
    let proxy = route
        .endpoint
        .as_deref()
        .and_then(|endpoint| {
            let (scheme, server) = endpoint.split_once("://")?;
            Some(format!("{scheme}://{}", server.rsplit('@').next()?))
        })
        .unwrap_or_default();
    let scheme = proxy.split_once("://").map_or("http", |(scheme, _)| scheme);
    let result = curl
        .url(&format!("https://{PROBE_HOST}/"))
        .and_then(|()| curl.proxy(&proxy))
        .and_then(|()| curl.proxy_port(proxy_default_port(scheme)))
        .and_then(|()| curl.noproxy(""))
        .and_then(|()| curl.nobody(true))
        .and_then(|()| curl.connect_timeout(TIMEOUT))
        .and_then(|()| curl.timeout(TIMEOUT))
        .and_then(|()| curl.perform());
    let stage = |value: Result<Duration, curl::Error>| {
        value
            .ok()
            .filter(|time| !time.is_zero())
            .map_or(Json::Null, |time| millis(time).into())
    };
    let code = result.err().map(|error| error.code());
    Json::object([
        (
            "status",
            match code {
                None => "response",
                Some(28) => "timeout",
                _ => "error",
            }
            .into(),
        ),
        ("mode", route.mode.label().into()),
        ("duration_ms", millis(start.elapsed()).into()),
        ("dns_elapsed_ms", stage(curl.namelookup_time())),
        ("tcp_elapsed_ms", stage(curl.connect_time())),
        ("tls_elapsed_ms", stage(curl.appconnect_time())),
        (
            "http_status",
            optional_status(curl.response_code().unwrap_or(0)),
        ),
        (
            "proxy_http_status",
            optional_status(curl.http_connectcode().unwrap_or(0)),
        ),
        ("error_domain", "curl".into()),
        (
            "error_code",
            code.map_or(Json::Null, |code| i64::from(code).into()),
        ),
    ])
}

type Raw = *mut c_void;

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpConnect(session: Raw, name: *const u16, port: u16, reserved: u32) -> Raw;
    fn WinHttpOpenRequest(
        connection: Raw,
        verb: *const u16,
        path: *const u16,
        version: *const u16,
        referer: *const u16,
        accept: *const *const u16,
        flags: u32,
    ) -> Raw;
    fn WinHttpSetTimeouts(session: Raw, resolve: i32, connect: i32, send: i32, receive: i32)
        -> i32;
    fn WinHttpSetOption(request: Raw, option: u32, value: Raw, size: u32) -> i32;
    fn WinHttpSendRequest(
        request: Raw,
        headers: *const u16,
        length: u32,
        data: Raw,
        size: u32,
        total: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: Raw, reserved: Raw) -> i32;
    fn WinHttpQueryHeaders(
        request: Raw,
        level: u32,
        name: *const u16,
        value: Raw,
        size: *mut u32,
        index: *mut u32,
    ) -> i32;
    fn WinHttpCloseHandle(handle: Raw) -> i32;
    fn WinHttpQueryOption(request: Raw, option: u32, value: Raw, size: *mut u32) -> i32;
}

struct Handle(Raw);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

#[repr(C)]
struct RequestTimes {
    count: u32,
    times: [u64; 64],
}

fn native_timings(request: &Handle) -> [Json; 3] {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    }

    let mut times = RequestTimes {
        count: 64,
        times: [0; 64],
    };
    let mut size = std::mem::size_of::<RequestTimes>() as u32;
    let mut frequency = 0i64;
    // SAFETY: the option writes the SDK's WINHTTP_REQUEST_TIMES structure.
    let available = unsafe {
        QueryPerformanceFrequency(&mut frequency) != 0
            && WinHttpQueryOption(
                request.0,
                142,
                (&mut times as *mut RequestTimes).cast(),
                &mut size,
            ) != 0
    };
    // TLS can finish before the third handshake leg. Use the last recorded leg.
    let tls_end = [14, 12, 10]
        .into_iter()
        .find(|&end| times.times[end] != 0)
        .unwrap_or(14);
    // Indices in WINHTTP_REQUEST_TIME_ENTRY. A missing stage stays null.
    [(5, 6), (7, 8), (9, tls_end)].map(|(start, end)| {
        if !available
            || frequency <= 0
            || (times.count as usize) <= end
            || times.times[start] == 0
            || times.times[end] < times.times[start]
        {
            return Json::Null;
        }
        let elapsed =
            (times.times[end] - times.times[start]).saturating_mul(1000) / frequency as u64;
        (elapsed as i64).into()
    })
}

fn native_head(route: &Route) -> Json {
    let start = Instant::now();
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut timings = [Json::Null, Json::Null, Json::Null];
    let result = || -> std::io::Result<(u32, bool)> {
        let handle = |value: Raw| {
            if value.is_null() {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(Handle(value))
            }
        };
        let check = |value| {
            if value == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        };
        // SAFETY: WinHTTP calls are synchronous, with owned handles and live buffers.
        unsafe {
            let session = handle(open_winhttp(
                wide("ChatGPTnx Diagnostics").as_ptr(),
                route,
                0,
            ))?;
            check(WinHttpSetTimeouts(session.0, 1200, 1200, 1200, 1200))?;
            let connection = handle(WinHttpConnect(session.0, wide(PROBE_HOST).as_ptr(), 443, 0))?;
            let request = handle(WinHttpOpenRequest(
                connection.0,
                wide("HEAD").as_ptr(),
                wide("/").as_ptr(),
                null(),
                null(),
                null(),
                0x0080_0000,
            ))?;
            let mut disabled = 1u32 | 2 | 4; // Cookies, redirects and authentication.
            check(WinHttpSetOption(
                request.0,
                63,
                (&mut disabled as *mut u32).cast(),
                4,
            ))?;
            let mut enabled = 1u32;
            WinHttpSetOption(request.0, 103, (&mut enabled as *mut u32).cast(), 4);
            let result = check(WinHttpSendRequest(
                request.0,
                null(),
                0,
                null_mut(),
                0,
                0,
                0,
            ))
            .and_then(|()| check(WinHttpReceiveResponse(request.0, null_mut())));
            timings = native_timings(&request);
            result?;
            let mut code = 0u32;
            let mut size = 4;
            check(WinHttpQueryHeaders(
                request.0,
                19 | 0x2000_0000,
                null(),
                (&mut code as *mut u32).cast(),
                &mut size,
                null_mut(),
            ))?;
            let mut proxy_response = 0u32;
            let is_proxy = WinHttpQueryOption(
                request.0,
                104,
                (&mut proxy_response as *mut u32).cast(),
                &mut size,
            ) != 0
                && proxy_response != 0;
            Ok((code, is_proxy))
        }
    }();
    let code = result.as_ref().err().and_then(std::io::Error::raw_os_error);
    let phase = match code {
        Some(12007) => "dns",
        Some(12029) => "tcp",
        Some(12157 | 12175) => "tls",
        Some(12166 | 12167 | 12178 | 12180) => "proxy",
        Some(12002) => "timeout",
        _ => "unknown",
    };
    let (http, proxy) = match result {
        Ok((status, true)) => (Json::Null, optional_status(status)),
        Ok((status, false)) => (optional_status(status), Json::Null),
        Err(_) => (Json::Null, Json::Null),
    };
    let [dns, tcp, tls] = timings;
    Json::object([
        (
            "status",
            match code {
                None => "response",
                Some(12002) => "timeout",
                _ => "error",
            }
            .into(),
        ),
        ("mode", route.mode.label().into()),
        ("duration_ms", millis(start.elapsed()).into()),
        ("dns_elapsed_ms", dns),
        ("tcp_elapsed_ms", tcp),
        ("tls_elapsed_ms", tls),
        ("http_status", http),
        ("proxy_http_status", proxy),
        ("error_domain", "winhttp".into()),
        (
            "error_phase",
            if code.is_some() {
                phase.into()
            } else {
                Json::Null
            },
        ),
        (
            "error_code",
            code.map_or(Json::Null, |code| i64::from(code).into()),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_classifies_addresses_without_retaining_the_input() {
        for (value, expected) in [
            ("http://127.42.1.2:8888", ("http", "loopback", 8888, false)),
            (
                "socks5h://[::ffff:127.0.0.1]",
                ("socks5h", "loopback", 1080, false),
            ),
            ("http://service.LOCALHOST.", ("http", "loopback", 80, false)),
            ("http://192.168.17.20", ("http", "private_lan", 80, false)),
            (
                "https://[fd00::12]:8443",
                ("https", "private_lan", 8443, false),
            ),
            (
                "https://[2001:db8::1]",
                ("https", "remote_host", 443, false),
            ),
            (
                "https://user:pass@alice-pc.proxy.invalid:443",
                ("https", "remote_host", 443, true),
            ),
        ] {
            assert_eq!(endpoint_fields(value), Some(expected));
        }
        assert_eq!(endpoint_fields("http://[::1]invalid"), None);
        assert_eq!(endpoint_fields("http://proxy.invalid:not-a-port"), None);
        assert_eq!(endpoint_fields("secret-scheme://host"), None);
        let auto = endpoint_summary("auto_proxy", None, true);
        assert_eq!(auto.str_at("host_kind"), Some("none"));
        assert_eq!(auto.bool_at("pac_configured"), Some(true));
        assert!(auto.get("port").is_some_and(Json::is_null));
    }

    #[test]
    fn windows_and_effective_route_summaries_have_no_raw_proxy_strings() {
        let user = System {
            proxy: "https=alice-pc.proxy.invalid:8080".into(),
            bypass: "alice-secret-bypass".into(),
            automatic: true,
        };
        let machine = System {
            proxy: "http://fixture-login:credential-payload@10.2.3.4:8118".into(),
            ..System::default()
        };
        let advanced = Json::object([
            (
                "Proxy",
                "https=opaque-dns-shaped-secret.invalid:9443".into(),
            ),
            (
                "AutoconfigUrl",
                "https://alice-pc.proxy.invalid/config.pac".into(),
            ),
            ("PerUserProxySettings", false.into()),
        ]);
        let report =
            network_configuration(&[], &user, true, Some(&machine), Some(&advanced), |host| {
                if host == "auth.openai.com" {
                    Route::direct(Mode::Auto)
                } else {
                    Route {
                        mode: Mode::System,
                        endpoint: system_endpoint(&machine.proxy, "https"),
                    }
                }
            });
        let user = report.get_path(&["user", "https"]).unwrap();
        assert_eq!(user.str_at("source"), Some("windows_user"));
        assert_eq!(user.str_at("host_kind"), Some("remote_host"));
        assert_eq!(user.int_at("port"), Some(8080));
        let private = report.get_path(&["machine", "https"]).unwrap();
        assert_eq!(private.str_at("source"), Some("winhttp_machine"));
        assert_eq!(private.str_at("host_kind"), Some("private_lan"));
        assert_eq!(private.int_at("port"), Some(8118));
        assert_eq!(private.bool_at("has_auth"), Some(true));
        assert_eq!(private.as_object().unwrap().len(), 6);
        let advanced = report.get_path(&["winhttp_advanced", "https"]).unwrap();
        assert_eq!(advanced.str_at("host_kind"), Some("remote_host"));
        assert_eq!(advanced.bool_at("pac_configured"), Some(true));
        let auto = report
            .get_path(&["effective_routes", "auth.openai.com", "endpoint"])
            .unwrap();
        assert_eq!(auto.str_at("source"), Some("auto_proxy"));
        assert_eq!(auto.bool_at("pac_configured"), Some(true));
        let text = report.to_compact().unwrap();
        for forbidden in [
            "alice",
            "fixture-login",
            "credential-payload",
            "10.2.3.4",
            "opaque-dns-shaped-secret",
            "://",
        ] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn stalled_probe_cannot_hold_up_the_report_or_discard_the_direct_failure() {
        let (release, hold) = mpsc::channel();
        let hold = std::sync::Mutex::new(hold);
        let report = probe_pair(Duration::from_millis(120), move |direct| {
            if !direct {
                let _ = hold.lock().unwrap().recv();
            }
            Json::object([("status", "error".into()), ("error_code", 7.into())])
        });
        assert_eq!(
            report
                .get_path(&["effective", "status"])
                .and_then(Json::as_str),
            Some("timeout")
        );
        assert_eq!(
            report
                .get_path(&["direct", "error_code"])
                .and_then(Json::as_i64),
            Some(7)
        );
        release.send(()).unwrap();
    }

    #[test]
    fn effective_probe_sends_no_proxy_or_account_credentials() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let route = Route::test_proxy(&format!(
            "http://private-user:sk-proxy-secret@{}",
            listener.local_addr().unwrap()
        ));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let deadline = Instant::now() + TIMEOUT;
                let mut client = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                        Err(error) => panic!("expected CONNECT to loopback proxy: {error}"),
                    }
                };
                client.set_nonblocking(false).unwrap();
                client.set_read_timeout(Some(TIMEOUT)).unwrap();
                let mut reader = BufReader::new(&mut client);
                let mut lines = String::new();
                while !lines.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut lines).unwrap() > 0);
                }
                assert!(lines.starts_with("CONNECT chatgpt.com:443 "));
                let lines = lines.to_ascii_lowercase();
                assert!(!lines.contains("authorization:"));
                assert!(!lines.contains("cookie:"));
                client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            let result = curl_head(&route);
            assert_eq!(result.int_at("proxy_http_status"), Some(407));
            let text = result.to_compact().unwrap();
            assert!(!text.contains("private-user"));
            assert!(!text.contains("sk-proxy-secret"));
        });
    }
}
