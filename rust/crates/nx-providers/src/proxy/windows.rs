use super::{ConnectTunnel, Mode, Route, System};
use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

#[repr(C)]
struct InternetProxyConfig {
    auto_detect: i32,
    pac: *mut u16,
    proxy: *mut u16,
    bypass: *mut u16,
}

#[repr(C)]
struct WinHttpProxyInfo {
    access: u32,
    proxy: *mut u16,
    bypass: *mut u16,
}

const NAMED: u32 = 3;

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpGetIEProxyConfigForCurrentUser(config: *mut InternetProxyConfig) -> i32;
    fn WinHttpGetDefaultProxyConfiguration(config: *mut WinHttpProxyInfo) -> i32;
    fn WinHttpOpen(
        agent: *const u16,
        access: u32,
        proxy: *const u16,
        bypass: *const u16,
        flags: u32,
    ) -> *mut c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalFree(memory: *mut c_void) -> *mut c_void;
    fn GetSystemDirectoryW(path: *mut u16, capacity: u32) -> u32;
}

unsafe fn take_string(value: *mut u16) -> String {
    if value.is_null() {
        return String::new();
    }
    let mut len = 0;
    while unsafe { *value.add(len) } != 0 {
        len += 1;
    }
    let string = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(value, len) });
    unsafe { GlobalFree(value.cast()) };
    string
}

pub(super) fn system_config() -> System {
    let (user, has_pac) = user_proxy();
    effective_system_config(user, has_pac, machine_proxy)
}

pub(super) fn user_proxy() -> (System, bool) {
    let mut config = InternetProxyConfig {
        auto_detect: 0,
        pac: null_mut(),
        proxy: null_mut(),
        bypass: null_mut(),
    };
    // WinHTTP returns GlobalAlloc strings owned by the caller.
    unsafe {
        let ok = WinHttpGetIEProxyConfigForCurrentUser(&mut config) != 0;
        let pac = take_string(config.pac);
        let proxy = take_string(config.proxy);
        let bypass = take_string(config.bypass);
        if ok {
            let has_pac = !pac.trim().is_empty();
            (
                System {
                    automatic: has_pac || (config.auto_detect != 0 && proxy.trim().is_empty()),
                    proxy,
                    bypass,
                },
                has_pac,
            )
        } else {
            (System::default(), false)
        }
    }
}

fn effective_system_config(
    user: System,
    has_pac: bool,
    machine: impl FnOnce() -> Option<System>,
) -> System {
    // Explicit Internet Options win over the machine proxy and WPAD discovery.
    if has_pac || !user.proxy.trim().is_empty() {
        user
    } else {
        machine().unwrap_or(user)
    }
}

pub(super) fn machine_proxy() -> Option<System> {
    let mut config = WinHttpProxyInfo {
        access: 0,
        proxy: null_mut(),
        bypass: null_mut(),
    };
    // The legacy WinHTTP machine proxy is configured separately from Internet Options.
    unsafe {
        let ok = WinHttpGetDefaultProxyConfiguration(&mut config) != 0;
        let proxy = take_string(config.proxy);
        let bypass = take_string(config.bypass);
        (ok && config.access == NAMED && !proxy.trim().is_empty()).then_some(System {
            proxy,
            bypass,
            automatic: false,
        })
    }
}

/// # Safety
/// `agent` must point to a live, NUL-terminated UTF-16 string. The returned
/// session is owned by the caller and must be closed with WinHttpCloseHandle.
pub unsafe fn open_winhttp(agent: *const u16, route: &Route, flags: u32) -> *mut c_void {
    const DIRECT: u32 = 1;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    if route.mode == Mode::Auto {
        return unsafe {
            WinHttpOpen(
                agent,
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                flags,
            )
        };
    }
    if let Some(proxy) = route
        .endpoint
        .as_deref()
        .and_then(|url| url.strip_prefix("http://"))
    {
        let address: Vec<_> = proxy.encode_utf16().chain([0]).collect();
        return unsafe { WinHttpOpen(agent, NAMED, address.as_ptr(), null(), flags) };
    }
    unsafe { WinHttpOpen(agent, DIRECT, null(), null(), flags) }
}

pub struct CurlResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub enum CurlError {
    Connect,
    ConnectTimeout,
    ProxyResponse(u16),
    Certificate,
    Timeout,
    Cancelled,
    TooLarge,
    Protocol,
    Other,
}

impl CurlError {
    pub fn can_fallback(self) -> bool {
        matches!(self, Self::Connect | Self::ConnectTimeout)
    }
}

pub(super) fn system_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut path = [0u16; 32768];
    let size = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    (size != 0 && size < path.len())
        .then(|| PathBuf::from(std::ffi::OsString::from_wide(&path[..size])))
}

fn option(config: &mut String, key: &str, value: &str) -> Result<(), CurlError> {
    if value.contains('\0') {
        return Err(CurlError::Protocol);
    }
    config.push_str(key);
    config.push_str(" = \"");
    for ch in value.chars() {
        match ch {
            '"' => config.push_str("\\\""),
            '\\' => config.push_str("\\\\"),
            '\r' => config.push_str("\\r"),
            '\n' => config.push_str("\\n"),
            '\t' => config.push_str("\\t"),
            ch => config.push(ch),
        }
    }
    config.push_str("\"\n");
    Ok(())
}

/// WinHTTP named proxies only cover plain HTTP proxy endpoints. Use Windows'
/// system HTTP client for SOCKS, TLS-to-proxy and explicit proxy credentials.
/// Request material is passed via a private stdin pipe and stderr is discarded.
#[allow(clippy::too_many_arguments)]
pub fn curl(
    route: &Route,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    limit: usize,
    budget: Duration,
    cancelled: impl Fn() -> bool,
    on_send: &mut dyn FnMut(),
) -> Result<CurlResponse, CurlError> {
    let proxy = route.curl_proxy().ok_or(CurlError::Protocol)?;
    if !matches!(method, "GET" | "POST") {
        return Err(CurlError::Protocol);
    }
    let authority = url
        .strip_prefix("https://")
        .ok_or(CurlError::Protocol)?
        .split('/')
        .next()
        .ok_or(CurlError::Protocol)?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !authority.ends_with(']') => {
            (host, port.parse().map_err(|_| CurlError::Protocol)?)
        }
        _ => (authority, 443),
    };
    if host.is_empty() || host.contains('@') {
        return Err(CurlError::Protocol);
    }
    let mut config = String::new();
    option(&mut config, "url", url)?;
    option(&mut config, "request", method)?;
    for (name, value) in headers {
        if name.is_empty() || name.contains([':', '\r', '\n']) || value.contains(['\r', '\n']) {
            return Err(CurlError::Protocol);
        }
        option(&mut config, "header", &format!("{name}: {value}"))?;
    }
    if !body.is_empty() {
        option(
            &mut config,
            "data-raw",
            std::str::from_utf8(body).map_err(|_| CurlError::Protocol)?,
        )?;
    }
    if cancelled() {
        return Err(CurlError::Cancelled);
    }
    let started = Instant::now();
    // The external CONNECT must finish before curl starts the origin request.
    // A timeout after this point cannot trigger a direct retry.
    let tunnel = ConnectTunnel::open(
        route,
        proxy,
        host,
        port,
        budget,
        Duration::from_secs(5),
        &cancelled,
    )?;
    let budget = budget.saturating_sub(started.elapsed());
    if budget.is_zero() {
        return Err(CurlError::Timeout);
    }
    option(
        &mut config,
        "proxy",
        tunnel
            .route()
            .endpoint
            .as_deref()
            .ok_or(CurlError::Protocol)?,
    )?;
    let dir = system_dir().ok_or(CurlError::Other)?;
    let start = Instant::now();
    let mut child = Command::new(dir.join("curl.exe"))
        .current_dir(dir)
        .creation_flags(0x08000000)
        .env_remove("SSLKEYLOGFILE")
        .args([
            "--disable",
            "--silent",
            "--include",
            "--suppress-connect-headers",
            "--proto",
            "=https",
            "--noproxy",
            "",
            "--max-time",
        ])
        .arg(format!("{:.3}", budget.as_secs_f64().max(0.001)))
        .arg("--connect-timeout")
        .arg(format!(
            "{:.3}",
            budget.min(Duration::from_secs(5)).as_secs_f64().max(0.001)
        ))
        .arg("--max-filesize")
        .arg(limit.to_string())
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| CurlError::Other)?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(config.as_bytes()));
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(limit.saturating_add(64 * 1024) as u64)
            .read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    });
    on_send();
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Ok(status);
        }
        if cancelled() || start.elapsed() >= budget {
            let _ = child.kill();
            let _ = child.wait();
            break Err(if cancelled() {
                CurlError::Cancelled
            } else {
                CurlError::Timeout
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let _ = writer.join();
    let bytes = reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or(CurlError::Other)?;
    match status?.code() {
        Some(0) => parse_response(&bytes, limit),
        Some(28) => Err(CurlError::Timeout),
        Some(51 | 60) => Err(CurlError::Certificate),
        Some(63) => Err(CurlError::TooLarge),
        _ => Err(CurlError::Other),
    }
}

fn parse_response(mut bytes: &[u8], limit: usize) -> Result<CurlResponse, CurlError> {
    loop {
        let end = bytes
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .ok_or(CurlError::Protocol)?;
        let head = String::from_utf8_lossy(&bytes[..end]);
        let mut lines = head.split("\r\n");
        let status: u16 = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .ok_or(CurlError::Protocol)?;
        bytes = &bytes[end + 4..];
        if (100..200).contains(&status) {
            continue;
        }
        if bytes.len() > limit {
            return Err(CurlError::TooLarge);
        }
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        return Ok(CurlResponse {
            status,
            headers,
            body: bytes.to_vec(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_static_proxy_precedes_wpad_and_respects_its_bypass_list() {
        let system = || {
            effective_system_config(
                System {
                    automatic: true,
                    ..System::default()
                },
                false,
                || {
                    Some(System {
                        proxy: "https=machine.invalid:8080".into(),
                        bypass: "*.internal.test".into(),
                        automatic: false,
                    })
                },
            )
        };
        let route = super::super::select("wss", "relay.invalid", 443, |_| None, system);
        assert_eq!(route.mode, Mode::System);
        assert_eq!(
            route.endpoint.as_deref(),
            Some("http://machine.invalid:8080")
        );
        let route = super::super::select("https", "api.internal.test", 443, |_| None, system);
        assert_eq!(route.mode, Mode::Direct);
    }

    #[test]
    fn explicit_user_proxy_settings_precede_machine_settings() {
        for (proxy, has_pac) in [("user.invalid:8080", false), ("", true)] {
            let config = effective_system_config(
                System {
                    proxy: proxy.into(),
                    bypass: String::new(),
                    automatic: has_pac,
                },
                has_pac,
                || panic!("machine config should not be queried"),
            );
            assert_eq!(config.proxy, proxy);
            assert_eq!(config.automatic, has_pac);
        }
    }
}
