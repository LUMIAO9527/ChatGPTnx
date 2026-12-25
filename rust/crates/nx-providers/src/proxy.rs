//! Shared route selection for native outbound HTTP and WebSocket traffic.

use std::net::IpAddr;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Direct,
    Env,
    System,
    Auto,
    Fallback,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Env => "env_proxy",
            Self::System => "system_proxy",
            Self::Auto => "auto_proxy",
            Self::Fallback => "direct_fallback",
        }
    }
}

pub struct Route {
    pub mode: Mode,
    // This can contain proxy credentials. Never serialize or log it.
    endpoint: Option<String>,
}

impl Route {
    fn direct(mode: Mode) -> Self {
        Self {
            mode,
            endpoint: None,
        }
    }

    pub fn bypass() -> Self {
        Self::direct(Mode::Direct)
    }

    #[cfg(any(test, feature = "test-loopback"))]
    pub fn test_proxy(value: &str) -> Self {
        Self {
            mode: Mode::Env,
            endpoint: Some(endpoint(value, "http").unwrap()),
        }
    }

    pub fn proxied(&self) -> bool {
        matches!(self.mode, Mode::Env | Mode::System | Mode::Auto)
    }

    pub fn curl_proxy(&self) -> Option<&str> {
        self.endpoint
            .as_deref()
            .filter(|url| !url.starts_with("http://") || url.contains('@'))
    }
}

#[derive(Default)]
struct System {
    proxy: String,
    bypass: String,
    automatic: bool,
}

fn endpoint(value: &str, default_scheme: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (scheme, authority) = value.split_once("://").unwrap_or((default_scheme, value));
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(
        scheme.as_str(),
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
    ) {
        return None;
    }
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let host = authority.rsplit('@').next()?;
    if host.is_empty() || authority.contains(['/', '\\', '?', '#', ';', '"']) {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

#[cfg(windows)]
fn proxy_default_port(scheme: &str) -> u16 {
    match scheme {
        "http" => 80,
        "https" => 443,
        _ => 1080,
    }
}

fn system_endpoint(raw: &str, scheme: &str) -> Option<String> {
    let mut named = None;
    let mut generic = None;
    let mut socks = None;
    for item in raw.split(';').map(str::trim) {
        // A URL with an equals sign in its userinfo is still a bare URL.
        if let Some((name, value)) = item
            .split_once('=')
            .filter(|(name, _)| !name.contains("://"))
        {
            if name.trim().eq_ignore_ascii_case(scheme) {
                named = endpoint(value, "http");
            } else if name.trim().eq_ignore_ascii_case("socks") {
                socks = endpoint(value, "socks5h");
            }
        } else if generic.is_none() {
            generic = endpoint(item, "http");
        }
    }
    named.or(generic).or(socks)
}

fn in_subnet(host: &str, pattern: &str) -> bool {
    let Some((base, bits)) = pattern.split_once('/') else {
        return false;
    };
    let Ok(bits) = bits.parse::<u32>() else {
        return false;
    };
    match (host.parse::<IpAddr>(), base.parse::<IpAddr>()) {
        (Ok(IpAddr::V4(ip)), Ok(IpAddr::V4(base))) if bits <= 32 => {
            bits == 0 || u32::from(ip) >> (32 - bits) == u32::from(base) >> (32 - bits)
        }
        (Ok(IpAddr::V6(ip)), Ok(IpAddr::V6(base))) if bits <= 128 => {
            bits == 0 || u128::from(ip) >> (128 - bits) == u128::from(base) >> (128 - bits)
        }
        _ => false,
    }
}

fn bypasses(raw: &str, host: &str, port: u16, system: bool) -> bool {
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    raw.split(|c: char| c == ',' || (system && (c == ';' || c.is_ascii_whitespace())))
        .map(|entry| entry.trim().to_ascii_lowercase())
        .any(|entry| {
            if entry == "*" || (system && entry == "<local>" && !host.contains(['.', ':'])) {
                return true;
            }
            if entry.contains('/') {
                return in_subnet(&host, &entry);
            }
            let (name, required_port) = if let Some((name, tail)) = entry
                .strip_prefix('[')
                .and_then(|entry| entry.split_once(']'))
            {
                (name, tail.strip_prefix(':'))
            } else if entry.matches(':').count() == 1 {
                let (name, port) = entry.split_once(':').unwrap();
                (name, Some(port))
            } else {
                (entry.as_str(), None)
            };
            if required_port.is_some_and(|value| value.parse::<u16>() != Ok(port)) {
                return false;
            }
            let suffix = name
                .trim_start_matches("*.")
                .trim_start_matches('.')
                .trim_end_matches('.');
            !suffix.is_empty()
                && ((!name.starts_with("*.") && host == suffix)
                    || host
                        .strip_suffix(suffix)
                        .is_some_and(|prefix| prefix.ends_with('.')))
        })
}

fn select(
    scheme: &str,
    host: &str,
    port: u16,
    env: impl Fn(&str) -> Option<String>,
    system: impl FnOnce() -> System,
) -> Route {
    let host_name = host.trim_matches(['[', ']']).trim_end_matches('.');
    if host_name.eq_ignore_ascii_case("localhost")
        || host_name
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    {
        return Route::bypass();
    }
    if env("NO_PROXY").is_some_and(|raw| bypasses(&raw, host, port, false)) {
        return Route::direct(Mode::Direct);
    }
    let scheme = match scheme {
        "wss" => "https",
        "ws" => "http",
        scheme => scheme,
    };
    let specific = if scheme == "https" {
        "HTTPS_PROXY"
    } else {
        "HTTP_PROXY"
    };
    if let Some(endpoint) = [specific, "ALL_PROXY"]
        .into_iter()
        .find_map(|name| env(name).and_then(|value| endpoint(&value, "http")))
    {
        return Route {
            mode: Mode::Env,
            endpoint: Some(endpoint),
        };
    }
    let system = system();
    if bypasses(&system.bypass, host, port, true) {
        return Route::direct(Mode::Direct);
    }
    if system.automatic {
        return Route::direct(Mode::Auto);
    }
    if let Some(endpoint) = system_endpoint(&system.proxy, scheme) {
        return Route {
            mode: Mode::System,
            endpoint: Some(endpoint),
        };
    }
    Route::direct(Mode::Direct)
}

fn env_value(vars: &[(String, String)], name: &str) -> Option<String> {
    let lowercase = name.to_ascii_lowercase();
    vars.iter()
        .filter(|(key, value)| key.eq_ignore_ascii_case(name) && !value.trim().is_empty())
        .min_by_key(|(key, _)| (key != &lowercase, key != name, key.as_str()))
        .map(|(_, value)| value.clone())
}

pub fn detect(scheme: &str, host: &str, port: u16) -> Route {
    let vars: Vec<_> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    select(
        scheme,
        host,
        port,
        |name| env_value(&vars, name),
        system_config,
    )
}

#[cfg(not(windows))]
fn system_config() -> System {
    System::default()
}

thread_local! {
    static LAST_MODE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

pub fn take_mode() -> Option<Mode> {
    LAST_MODE.take()
}

/// The caller marks only failures that prove that connection setup failed.
/// A response, TLS error, cancellation or ambiguous send never warrants replay.
pub fn send<T, E>(
    route: Route,
    budget: Duration,
    mut attempt: impl FnMut(&Route, Duration) -> Result<T, (E, bool)>,
) -> Result<T, E> {
    let start = Instant::now();
    LAST_MODE.set(Some(route.mode));
    match attempt(&route, budget) {
        Ok(value) => Ok(value),
        Err((error, retry)) => {
            let remaining = budget.saturating_sub(start.elapsed());
            if !retry || remaining.is_zero() || !route.proxied() {
                return Err(error);
            }
            LAST_MODE.set(Some(Mode::Fallback));
            attempt(&Route::direct(Mode::Fallback), remaining).map_err(|(error, _)| error)
        }
    }
}

/// WinHTTP errors that indicate missing routes during connection setup.
pub fn connect_failed(code: u32) -> bool {
    matches!(code, 12007 | 12029 | 12166 | 12167 | 12178 | 12180)
}

#[cfg(windows)]
mod tunnel;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use tunnel::ConnectTunnel;
#[cfg(windows)]
use windows::system_config;
#[cfg(windows)]
pub use windows::{curl, open_winhttp, CurlError, CurlResponse};
#[cfg(windows)]
mod diagnostics;
#[cfg(windows)]
pub use diagnostics::network_report;
#[cfg(all(windows, feature = "test-loopback"))]
pub use diagnostics::network_report_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_uses_http_scheme_rules_and_keeps_loopback_direct() {
        let env = |key: &str| match key {
            "HTTPS_PROXY" => Some("secure:8080".into()),
            "HTTP_PROXY" => Some("plain:8080".into()),
            "NO_PROXY" => Some("relay-bypass.test:443".into()),
            _ => None,
        };
        let select =
            |scheme, host, port| select(scheme, host, port, env, || panic!("system consulted"));
        assert_eq!(
            select("wss", "relay.test", 443).endpoint.as_deref(),
            Some("http://secure:8080")
        );
        assert_eq!(
            select("ws", "relay.test", 80).endpoint.as_deref(),
            Some("http://plain:8080")
        );
        assert_eq!(select("wss", "relay-bypass.test", 443).mode, Mode::Direct);
        for host in [
            "localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "127.42.12.5",
            "[::1]",
        ] {
            assert_eq!(select("wss", host, 443).mode, Mode::Direct, "{host}");
        }
        let system = |automatic| System {
            proxy: "http=plain:80;https=secure:443".into(),
            automatic,
            ..System::default()
        };
        let choose =
            |automatic| super::select("wss", "relay.test", 443, |_| None, || system(automatic));
        assert_eq!(choose(false).mode, Mode::System);
        assert_eq!(choose(false).endpoint.as_deref(), Some("http://secure:443"));
        assert_eq!(choose(true).mode, Mode::Auto);
    }

    #[test]
    fn windows_proxy_syntax_uses_the_destination_scheme() {
        assert_eq!(
            system_endpoint("127.0.0.1:7890", "https").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            system_endpoint("HTTP=one:80; HTTPS=two:81; socks=three:1080", "https").as_deref(),
            Some("http://two:81")
        );
        assert_eq!(
            system_endpoint("socks=three:1080", "https").as_deref(),
            Some("socks5h://three:1080")
        );
        assert_eq!(system_endpoint("http=only:80", "https"), None);
    }

    #[test]
    fn precedence_and_no_proxy_are_independent_of_variable_case() {
        let vars = [
            ("HtTpS_pRoXy".into(), "one:80".into()),
            ("http_proxy".into(), "two:80".into()),
            ("ALL_PROXY".into(), "socks5h://three:1080".into()),
            (
                "nO_pRoXy".into(),
                ".example.com:443, 10.0.0.0/8, [::1]:443".into(),
            ),
        ];
        let choose = |scheme, host, port| {
            select(
                scheme,
                host,
                port,
                |key| env_value(&vars, key),
                || panic!("system consulted"),
            )
        };
        assert_eq!(choose("https", "api.example.com", 443).mode, Mode::Direct);
        assert_eq!(choose("https", "10.4.5.6", 443).mode, Mode::Direct);
        assert_eq!(choose("https", "::1", 443).mode, Mode::Direct);
        assert_eq!(
            choose("https", "badexample.com", 443).endpoint.as_deref(),
            Some("http://one:80")
        );
        assert_eq!(
            choose("http", "api.example.com", 80).endpoint.as_deref(),
            Some("http://two:80")
        );
        assert_eq!(choose("https", "api.example.com", 444).mode, Mode::Env);
        assert_eq!(
            select(
                "https",
                "test",
                443,
                |key| (key == "ALL_PROXY").then(|| "socks5h://three:1080".into()),
                System::default
            )
            .mode,
            Mode::Env
        );
        assert_eq!(
            select(
                "https",
                "test",
                443,
                |_| None,
                || System {
                    automatic: true,
                    ..System::default()
                }
            )
            .mode,
            Mode::Auto
        );
    }

    #[test]
    fn falls_back_once_only_for_connection_setup_failures() {
        let proxy = || Route {
            mode: Mode::System,
            endpoint: Some("http://localhost:1".into()),
        };
        let mut modes = vec![];
        let value = send(proxy(), Duration::from_secs(1), |route, _| {
            modes.push(route.mode);
            if route.mode == Mode::Fallback {
                Ok(204)
            } else {
                Err(("refused", connect_failed(12029)))
            }
        });
        assert_eq!(value, Ok(204));
        assert_eq!(modes, [Mode::System, Mode::Fallback]);
        assert_eq!(take_mode(), Some(Mode::Fallback));
        let error = send(proxy(), Duration::from_secs(1), |route, _| {
            assert_eq!(route.mode, Mode::System);
            Err::<(), _>(("certificate", connect_failed(12175)))
        });
        assert_eq!(error, Err("certificate"));
    }
}
