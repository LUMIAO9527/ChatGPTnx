#[cfg(not(windows))]
use crate::Status;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) struct Route {
    pub(crate) host: &'static str,
    pub(crate) path: String,
    pub(crate) github: bool,
}

pub(crate) struct Response {
    pub(crate) status: u32,
    retry_after: Option<String>,
    github_rate_limited: bool,
    github_reset: Option<u64>,
    pub(crate) body: Vec<u8>,
}

#[cfg(windows)]
pub(crate) use windows::get;

#[cfg(not(windows))]
pub(crate) fn get(_: &Route, _: &str) -> Result<Response, Status> {
    Err(Status::UnsupportedPlatform)
}

impl Response {
    pub(crate) fn rate_limit_retry_at(&self, now: SystemTime) -> Option<SystemTime> {
        if self.status != 429 && self.retry_after.is_none() && !self.github_rate_limited {
            return None;
        }
        let retry_after = self
            .retry_after
            .as_deref()
            .and_then(|value| parse_retry_after(value, now));
        let reset = self
            .github_reset
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
            .filter(|date| *date > now);
        retry_after
            .max(reset)
            .or_else(|| now.checked_add(Duration::from_secs(60)))
    }
}

pub fn parse_retry_after(value: &str, now: SystemTime) -> Option<SystemTime> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        // Saturate unrepresentable delays instead of polling ahead of the server.
        return now
            .checked_add(Duration::from_secs(seconds))
            .or_else(|| now.checked_add(Duration::from_secs(3_155_760_000)));
    }
    #[cfg(windows)]
    return windows::http_date(value).map(|date| date.max(now));
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
mod windows {
    use super::{Response, Route};
    use crate::proxy;
    use crate::Status;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const SECURE: u32 = 0x0080_0000;
    const DISABLE_FEATURE: u32 = 63;
    const DISABLE_COOKIES_REDIRECTS_AUTH: u32 = 1 | 2 | 4;
    const STATUS_NUMBER: u32 = 19 | 0x2000_0000;
    const CUSTOM_HEADER: u32 = 65535;
    const MAX_BODY: usize = 4 * 1024 * 1024;
    const MAX_GITHUB_ERROR_BODY: usize = 8 * 1024;
    const IO_TIMEOUT_MS: i32 = 10_000;

    #[repr(C)]
    #[derive(Default)]
    struct DateFields {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpConnect(
            session: *mut c_void,
            host: *const u16,
            port: u16,
            reserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            connection: *mut c_void,
            verb: *const u16,
            path: *const u16,
            version: *const u16,
            referer: *const u16,
            accepts: *const *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetOption(handle: *mut c_void, option: u32, value: *mut c_void, size: u32)
            -> i32;
        fn WinHttpSetTimeouts(
            handle: *mut c_void,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32;
        fn WinHttpSendRequest(
            request: *mut c_void,
            headers: *const u16,
            size: u32,
            body: *mut c_void,
            body_size: u32,
            total_size: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut c_void,
            level: u32,
            name: *const u16,
            value: *mut c_void,
            size: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut c_void,
            buffer: *mut c_void,
            size: u32,
            bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
        fn WinHttpTimeToSystemTime(time: *const u16, date: *mut DateFields) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SystemTimeToFileTime(date: *const DateFields, ticks: *mut [u32; 2]) -> i32;
    }

    struct Handle(*mut c_void);

    impl Handle {
        fn checked(raw: *mut c_void) -> Result<Self, Status> {
            if raw.is_null() {
                Err(Status::Network)
            } else {
                Ok(Self(raw))
            }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: each handle represents one successful WinHTTP creation.
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn response_header(handle: &Handle, name: &str) -> Option<String> {
        let name = wide(name);
        let mut value = [0_u16; 128];
        let mut size = std::mem::size_of_val(&value) as u32;
        // SAFETY: the request is live and both UTF-16 buffers have the supplied capacity.
        let found = unsafe {
            WinHttpQueryHeaders(
                handle.0,
                CUSTOM_HEADER,
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                &mut size,
                null_mut(),
            )
        };
        (found != 0).then(|| String::from_utf16_lossy(&value[..size as usize / 2]))
    }

    fn read_body(request: &Handle, deadline: Instant, limit: usize) -> Result<Vec<u8>, Status> {
        let mut body = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let mut read = 0;
            // SAFETY: the request is live and the buffer has the supplied capacity.
            if Instant::now() >= deadline
                || unsafe {
                    WinHttpReadData(
                        request.0,
                        buffer.as_mut_ptr().cast(),
                        buffer.len() as u32,
                        &mut read,
                    )
                } == 0
            {
                return Err(Status::Network);
            }
            if read == 0 {
                return Ok(body);
            }
            if body.len() + read as usize > limit {
                return Err(Status::InvalidResponse);
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
    }

    pub(super) fn http_date(value: &str) -> Option<SystemTime> {
        let mut date = DateFields::default();
        let mut ticks = [0_u32; 2];
        // SAFETY: the input is NUL-terminated and outputs match native layouts.
        if unsafe {
            WinHttpTimeToSystemTime(wide(value).as_ptr(), &mut date) == 0
                || SystemTimeToFileTime(&date, &mut ticks) == 0
        } {
            return None;
        }
        let seconds = ((u64::from(ticks[1]) << 32) | u64::from(ticks[0])) / 10_000_000;
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds.saturating_sub(11_644_473_600)))
    }

    pub(crate) fn get(route: &Route, token: &str) -> Result<Response, Status> {
        get_at(route, token, route.host, 443, SECURE)
    }

    #[cfg(any(test, feature = "test-loopback"))]
    pub(crate) fn get_loopback(route: &Route, token: &str, port: u16) -> Result<Response, Status> {
        get_at(route, token, "127.0.0.1", port, 0)
    }

    fn get_at(
        route: &Route,
        token: &str,
        host: &str,
        port: u16,
        flags: u32,
    ) -> Result<Response, Status> {
        let proxy = if flags == SECURE {
            proxy::detect("https", host, port)
        } else {
            proxy::Route::bypass()
        };
        proxy::send(proxy, Duration::from_secs(30), |proxy, budget| {
            if proxy.curl_proxy().is_some() {
                let mut headers = vec![("Authorization".into(), format!("Bearer {token}"))];
                if route.github {
                    headers.extend([
                        ("Accept".into(), "application/vnd.github+json".into()),
                        ("X-GitHub-Api-Version".into(), "2026-03-10".into()),
                    ]);
                } else {
                    headers.push(("Accept".into(), "application/json".into()));
                }
                let reply = proxy::curl(
                    proxy,
                    "GET",
                    &format!("https://{host}{}", route.path),
                    &headers,
                    &[],
                    MAX_BODY,
                    budget,
                    || false,
                    &mut || {},
                )
                .map_err(|error| (Status::Network, error.can_fallback()))?;
                let header = |key: &str| {
                    reply
                        .headers
                        .iter()
                        .find(|(name, _)| name == key)
                        .map(|(_, v)| v.as_str())
                };
                return Ok(classify(
                    route,
                    reply.status.into(),
                    header("retry-after").map(str::to_owned),
                    header("x-ratelimit-remaining"),
                    header("x-ratelimit-reset"),
                    &reply.body,
                ));
            }
            let started = Instant::now();
            let tunnel = proxy::ConnectTunnel::prepare(proxy, host, port, budget)
                .map_err(|(_, fallback)| (Status::Network, fallback))?;
            let effective = tunnel.as_ref().map_or(proxy, proxy::ConnectTunnel::route);
            let mut connect_failed = false;
            get_native(
                route,
                token,
                host,
                port,
                flags,
                effective,
                started + budget,
                &mut connect_failed,
            )
            .map_err(|error| (error, proxy.mode == proxy::Mode::Auto && connect_failed))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn get_native(
        route: &Route,
        token: &str,
        host: &str,
        port: u16,
        flags: u32,
        proxy: &proxy::Route,
        deadline: Instant,
        connect_failed: &mut bool,
    ) -> Result<Response, Status> {
        let agent = wide("ChatGPTnx");
        let host = wide(host);
        let path = wide(&route.path);
        let verb = wide("GET");
        let public_headers = if route.github {
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2026-03-10"
        } else {
            "Accept: application/json"
        };
        let headers = wide(&format!(
            "{public_headers}\r\nAuthorization: Bearer {token}\r\n"
        ));
        let timeout = (deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as i32)
            .clamp(1, IO_TIMEOUT_MS);

        // SAFETY: string arguments are NUL-terminated buffers alive for each call.
        // Handles stay alive in parent-to-child order. Output lengths match allocated buffers.
        unsafe {
            let session = Handle::checked(proxy::open_winhttp(agent.as_ptr(), proxy, 0))?;
            if WinHttpSetTimeouts(session.0, timeout, timeout, timeout, timeout) == 0 {
                return Err(Status::Network);
            }
            let connection = Handle::checked(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
            let request = Handle::checked(WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                flags,
            ))?;
            let mut disabled = DISABLE_COOKIES_REDIRECTS_AUTH;
            if WinHttpSetOption(
                request.0,
                DISABLE_FEATURE,
                (&mut disabled as *mut u32).cast(),
                4,
            ) == 0
            {
                return Err(Status::Network);
            }
            if WinHttpSendRequest(
                request.0,
                headers.as_ptr(),
                (headers.len() - 1) as u32,
                null_mut(),
                0,
                0,
                0,
            ) == 0
            {
                *connect_failed = proxy::connect_failed(
                    std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32,
                );
                return Err(Status::Network);
            }
            if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
                return Err(Status::Network);
            }
            let mut status = 0_u32;
            let mut size = 4;
            if WinHttpQueryHeaders(
                request.0,
                STATUS_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut size,
                null_mut(),
            ) == 0
            {
                return Err(Status::Network);
            }

            let possible_limit = matches!(status, 403 | 429);
            let retry_after = possible_limit
                .then(|| response_header(&request, "Retry-After"))
                .flatten();
            let remaining = possible_limit
                .then(|| response_header(&request, "x-ratelimit-remaining"))
                .flatten();
            let reset = possible_limit
                .then(|| response_header(&request, "x-ratelimit-reset"))
                .flatten();
            let body = if status == 200 {
                read_body(&request, deadline, MAX_BODY)?
            } else if route.github && status == 403 && retry_after.is_none() {
                read_body(&request, deadline, MAX_GITHUB_ERROR_BODY).unwrap_or_default()
            } else {
                Vec::new()
            };
            Ok(classify(
                route,
                status,
                retry_after,
                remaining.as_deref(),
                reset.as_deref(),
                &body,
            ))
        }
    }

    fn classify(
        route: &Route,
        status: u32,
        retry_after: Option<String>,
        remaining: Option<&str>,
        reset: Option<&str>,
        body: &[u8],
    ) -> Response {
        let primary = route.github
            && matches!(status, 403 | 429)
            && remaining.is_some_and(|value| value.trim().parse::<u64>() == Ok(0));
        let secondary = route.github
            && status == 403
            && retry_after.is_none()
            && !primary
            && nx_vault::json::parse_bytes(body).ok().is_some_and(|doc| {
                doc.str_at("message").is_some_and(|value| {
                    value.to_ascii_lowercase().contains("secondary rate limit")
                })
            });
        Response {
            status,
            retry_after: matches!(status, 403 | 429).then_some(retry_after).flatten(),
            github_rate_limited: primary || secondary,
            github_reset: reset
                .filter(|_| primary)
                .and_then(|value| value.trim().parse().ok()),
            body: if status == 200 {
                body.to_vec()
            } else {
                Vec::new()
            },
        }
    }
}

#[cfg(all(any(test, feature = "test-loopback"), windows))]
pub(crate) use windows::get_loopback;
