use super::*;
use crate::login::CancelFlag;
use crate::ports::TransportError;
use std::sync::{mpsc, Arc, Mutex};

const ASYNC: u32 = 0x1000_0000;
const CONTEXT: u32 = 45;
const CONNECTED_TO_SERVER: u32 = 0x8;
const SENDING_REQUEST: u32 = 0x10;
const RESPONSE_RECEIVED: u32 = 0x80;
const HANDLE_CLOSING: u32 = 0x800;
const SECURE_FAILURE: u32 = 0x1_0000;
const HEADERS_AVAILABLE: u32 = 0x2_0000;
const READ_COMPLETE: u32 = 0x8_0000;
const REQUEST_ERROR: u32 = 0x20_0000;
const SEND_COMPLETE: u32 = 0x40_0000;
const CHUNK: usize = 16 * 1024;
const EARLY_ANCHOR_BUDGET_MS: u64 = 10_000;
const EARLY_ANCHOR_BODY_LIMIT: usize = 16 * 1024;
const DISABLE_COOKIES: u32 = 1;
const DISABLE_AUTHENTICATION: u32 = 4;
const DISABLE_KEEP_ALIVE: u32 = 8;

type Callback = extern "system" fn(*mut c_void, usize, u32, *mut c_void, u32);
#[link(name = "winhttp")]
extern "system" {
    fn WinHttpSetStatusCallback(
        handle: *mut c_void,
        callback: Callback,
        flags: u32,
        reserved: usize,
    ) -> usize;
}

#[repr(C)]
struct AsyncResult {
    operation: usize,
    error: u32,
}

enum Event {
    Sent,
    Headers,
    Read(Vec<u8>),
    Error(u32),
}

struct RequestContext {
    tx: mpsc::Sender<Event>,
    connected: AtomicBool,
    proxy_connect_until: Option<Instant>,
    secure: std::sync::atomic::AtomicU32,
    received: std::sync::atomic::AtomicU32,
    read: Mutex<Box<[u8; CHUNK]>>,
    headers: Vec<u16>,
    body: Vec<u8>,
}

extern "system" fn callback(
    _: *mut c_void,
    context: usize,
    status: u32,
    info: *mut c_void,
    len: u32,
) {
    if context == 0 {
        return;
    }
    let owned = context as *const RequestContext;
    // SAFETY: the request owns an Arc until the final HANDLE_CLOSING callback.
    // WinHTTP supplies a readable status-specific buffer for each callback.
    unsafe {
        if status == HANDLE_CLOSING {
            drop(Arc::from_raw(owned));
            return;
        }
        let request = &*owned;
        let event = match status {
            CONNECTED_TO_SERVER | SENDING_REQUEST => {
                request.connected.store(true, Ordering::Release);
                return;
            }
            SEND_COMPLETE => {
                request.connected.store(true, Ordering::Release);
                Event::Sent
            }
            HEADERS_AVAILABLE => Event::Headers,
            RESPONSE_RECEIVED if len as usize >= std::mem::size_of::<u32>() && !info.is_null() => {
                request
                    .received
                    .fetch_max(info.cast::<u32>().read_unaligned(), Ordering::Release);
                return;
            }
            SECURE_FAILURE if len as usize >= std::mem::size_of::<u32>() && !info.is_null() => {
                request
                    .secure
                    .fetch_or(info.cast::<u32>().read_unaligned(), Ordering::Release);
                return;
            }
            REQUEST_ERROR
                if len as usize >= std::mem::size_of::<AsyncResult>() && !info.is_null() =>
            {
                Event::Error((*info.cast::<AsyncResult>()).error)
            }
            READ_COMPLETE if len == 0 => Event::Read(Vec::new()),
            READ_COMPLETE if len as usize <= CHUNK && !info.is_null() => {
                Event::Read(std::slice::from_raw_parts(info.cast::<u8>(), len as usize).to_vec())
            }
            _ => return,
        };
        let _ = request.tx.send(event);
    }
}

fn transport_error(code: u32, secure: u32) -> PortError {
    use TransportError::*;
    match code {
        12002 => PortError::Timeout,
        12017 => PortError::Cancelled,
        12007 => PortError::Transport(Dns),
        12029 | 12166 | 12167 | 12178 | 12180 => PortError::Transport(Refused),
        12030 => PortError::Transport(Reset),
        12032 => PortError::Transport(Closed),
        12152 => PortError::Transport(Protocol),
        12037 | 12038 | 12044 | 12045 | 12057 | 12169 | 12170 | 12179 => {
            PortError::Transport(Certificate)
        }
        12175 if secure & 0x7f != 0 || secure == 0 => PortError::Transport(Certificate),
        12175 | 12157 => PortError::Transport(Tls),
        _ => PortError::Io("winhttp quota request failed".into()),
    }
}

fn last_code() -> u32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}

fn request_error(code: u32, context: &RequestContext) -> PortError {
    if code == 12152 && context.received.load(Ordering::Acquire) == 0 {
        return PortError::Transport(TransportError::Incomplete);
    }
    transport_error(code, context.secure.load(Ordering::Acquire))
}

fn wait(
    rx: &mpsc::Receiver<Event>,
    context: &RequestContext,
    deadline: Instant,
    cancel: Option<&CancelFlag>,
) -> Result<Event, PortError> {
    loop {
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            return Err(PortError::Cancelled);
        }
        let connect_deadline = context
            .proxy_connect_until
            .filter(|_| !context.connected.load(Ordering::Acquire));
        let remaining = connect_deadline
            .unwrap_or(deadline)
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PortError::Timeout);
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(15))) {
            Ok(Event::Error(code)) => return Err(request_error(code, context)),
            Ok(event) => return Ok(event),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(PortError::Transport(TransportError::Closed))
            }
        }
    }
}

fn initiated(result: i32, context: &RequestContext) -> Result<(), PortError> {
    initiate(result, context, None)
}

fn initiate(
    result: i32,
    context: &RequestContext,
    on_dispatch: Option<&mut dyn FnMut()>,
) -> Result<(), PortError> {
    let error = if result == 0 { last_code() } else { 0 };
    // WinHttpSendRequest can also work synchronously. Only a definite local
    // parameter, URL or handle rejection proves that no POST could be sent.
    if let Some(on_dispatch) = on_dispatch {
        if !matches!(error, 6 | 87 | 12005 | 12006 | 12018 | 12019) {
            on_dispatch();
        }
    }
    if result != 0 || error == 997 {
        return Ok(());
    } // ERROR_IO_PENDING
    Err(request_error(error, context))
}

fn quota_path(request: &HttpRequest) -> Result<&str, PortError> {
    let Some(path) = request.url.strip_prefix("https://chatgpt.com") else {
        return Err(invalid_request());
    };
    if request.method != "GET"
        || !request.body.is_empty()
        || !matches!(
            path.strip_prefix("/backend-api"),
            Some(crate::quota_net::PRIMARY_ENDPOINT | crate::quota_net::RESET_DETAIL_ENDPOINT)
        )
    {
        return Err(invalid_request());
    }
    Ok(path)
}

pub(in crate::quota_net) fn send_quota(
    request: &HttpRequest,
    budget: u64,
    cancel: Option<&CancelFlag>,
    on_send: &mut dyn FnMut(),
) -> Result<HttpResponse, PortError> {
    send_to(
        request,
        "chatgpt.com",
        443,
        quota_path(request)?,
        true,
        budget,
        cancel,
        on_send,
    )
}

fn early_anchor_path(request: &HttpRequest) -> Result<&str, PortError> {
    const ALLOWED_HEADERS: &[&str] = &[
        "authorization",
        "chatgpt-account-id",
        "user-agent",
        "originator",
        "content-type",
        "accept",
    ];
    if request.method != "POST"
        || request.url != crate::quota_net::EARLY_ANCHOR_URL
        || !(1..=EARLY_ANCHOR_BODY_LIMIT).contains(&request.body.len())
        || request.headers.iter().any(|(name, value)| {
            !ALLOWED_HEADERS
                .iter()
                .any(|allowed| name.eq_ignore_ascii_case(allowed))
                || value.chars().any(char::is_control)
        })
    {
        return Err(invalid_request());
    }
    request
        .url
        .strip_prefix("https://chatgpt.com")
        .ok_or_else(invalid_request)
}

/// Signal dispatch once WinHTTP accepts the send, or when an immediate I/O
/// failure leaves delivery unknown.
pub(crate) fn send_early_anchor(
    request: &HttpRequest,
    cancel: &CancelFlag,
    on_dispatch: &mut dyn FnMut(),
) -> Result<HttpResponse, PortError> {
    send_to(
        request,
        "chatgpt.com",
        443,
        early_anchor_path(request)?,
        true,
        EARLY_ANCHOR_BUDGET_MS,
        Some(cancel),
        on_dispatch,
    )
}

#[cfg(test)]
pub(crate) fn send_quota_loopback(
    request: &HttpRequest,
    port: u16,
    budget: u64,
    cancel: Option<&CancelFlag>,
    on_send: &mut dyn FnMut(),
) -> Result<HttpResponse, PortError> {
    send_to(
        request,
        "127.0.0.1",
        port,
        quota_path(request)?,
        false,
        budget,
        cancel,
        on_send,
    )
}

#[cfg(test)]
pub(crate) fn send_early_anchor_loopback(
    request: &HttpRequest,
    port: u16,
    cancel: &CancelFlag,
    on_dispatch: &mut dyn FnMut(),
) -> Result<HttpResponse, PortError> {
    send_to(
        request,
        "127.0.0.1",
        port,
        early_anchor_path(request)?,
        false,
        EARLY_ANCHOR_BUDGET_MS,
        Some(cancel),
        on_dispatch,
    )
}

#[allow(clippy::too_many_arguments)]
fn send_to(
    request: &HttpRequest,
    host: &str,
    port: u16,
    path: &str,
    secure: bool,
    budget: u64,
    cancel: Option<&CancelFlag>,
    on_send: &mut dyn FnMut(),
) -> Result<HttpResponse, PortError> {
    let route = if secure {
        proxy::detect("https", host, port)
    } else {
        Route::bypass()
    };
    let mut notified = false;
    let mut notify = || {
        if !std::mem::replace(&mut notified, true) {
            on_send();
        }
    };
    proxy::send(route, Duration::from_millis(budget), |route, budget| {
        if route.curl_proxy().is_some() {
            return curl_request(
                route,
                request,
                MAX_RESPONSE_BYTES,
                budget,
                || cancel.is_some_and(CancelFlag::is_cancelled),
                &mut notify,
            );
        }
        let started = Instant::now();
        let tunnel = proxy::ConnectTunnel::prepare_cancellable(route, host, port, budget, || {
            cancel.is_some_and(CancelFlag::is_cancelled)
        })
        .map_err(tunnel_error)?;
        let effective = tunnel.as_ref().map_or(route, proxy::ConnectTunnel::route);
        let mut connect_failed = false;
        let result = send_native(
            request,
            host,
            port,
            path,
            secure,
            started + budget,
            cancel,
            &mut notify,
            effective,
            &mut connect_failed,
        );
        result.map_err(|error| (error, route.mode == proxy::Mode::Auto && connect_failed))
    })
}

#[allow(clippy::too_many_arguments)]
fn send_native(
    request: &HttpRequest,
    host: &str,
    port: u16,
    path: &str,
    secure: bool,
    deadline: Instant,
    cancel: Option<&CancelFlag>,
    on_send: &mut dyn FnMut(),
    route: &Route,
    connect_failed: &mut bool,
) -> Result<HttpResponse, PortError> {
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(PortError::Cancelled);
    }
    let early_anchor = request.method == "POST";
    let agent = wide(&format!("ChatGPTnx/{}", crate::assets::PRODUCT_VERSION));
    let (tx, rx) = mpsc::channel();
    let context = Arc::new(RequestContext {
        tx,
        connected: AtomicBool::new(false),
        proxy_connect_until: (secure && route.proxied())
            .then(|| deadline.min(Instant::now() + Duration::from_secs(3))),
        secure: Default::default(),
        received: Default::default(),
        read: Mutex::new(Box::new([0; CHUNK])),
        headers: request_headers(request)?,
        body: request.body.clone(),
    });
    // SAFETY: handles are owned by guards, each asynchronous operation finishes
    // before the next starts, and WinHTTP owns a context reference through close.
    unsafe {
        let session = Handle(proxy::open_winhttp(agent.as_ptr(), route, ASYNC));
        if session.0.is_null() {
            return Err(transport_error(last_code(), 0));
        }
        // Older Windows versions lack this option. Each attempt still opens
        // a fresh session, so it never reuses a stale connection.
        let mut retries = [0u32; 2];
        WinHttpSetOption(session.0, 162, retries.as_mut_ptr().cast(), 8);
        let connection = Handle(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0));
        if connection.0.is_null() {
            return Err(transport_error(last_code(), 0));
        }
        let handle = Handle(WinHttpOpenRequest(
            connection.0,
            wide(&request.method).as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            if secure { WINHTTP_FLAG_SECURE } else { 0 },
        ));
        if handle.0.is_null() {
            return Err(transport_error(last_code(), 0));
        }
        let mut redirect = 0u32;
        if WinHttpSetOption(
            handle.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&mut redirect as *mut u32).cast(),
            4,
        ) == 0
        {
            return Err(transport_error(last_code(), 0));
        }
        if early_anchor {
            let mut disabled = DISABLE_COOKIES | DISABLE_AUTHENTICATION | DISABLE_KEEP_ALIVE;
            if WinHttpSetOption(
                handle.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&mut disabled as *mut u32).cast(),
                4,
            ) == 0
            {
                return Err(transport_error(last_code(), 0));
            }
        }
        let flags = HANDLE_CLOSING
            | CONNECTED_TO_SERVER
            | SENDING_REQUEST
            | RESPONSE_RECEIVED
            | SECURE_FAILURE
            | HEADERS_AVAILABLE
            | READ_COMPLETE
            | REQUEST_ERROR
            | SEND_COMPLETE;
        if WinHttpSetStatusCallback(handle.0, callback, flags, 0) == usize::MAX {
            return Err(transport_error(last_code(), 0));
        }
        let mut reference = Arc::into_raw(context.clone()) as usize;
        if WinHttpSetOption(
            handle.0,
            CONTEXT,
            (&mut reference as *mut usize).cast(),
            std::mem::size_of::<usize>() as u32,
        ) == 0
        {
            drop(Arc::from_raw(reference as *const RequestContext));
            return Err(transport_error(last_code(), 0));
        }
        let (headers, len) = if context.headers.is_empty() {
            (null(), 0)
        } else {
            (context.headers.as_ptr(), u32::MAX)
        };
        let (body, body_len) = if early_anchor {
            if cancel.is_some_and(CancelFlag::is_cancelled) {
                return Err(PortError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(PortError::Timeout);
            }
            // WinHTTP only reads the body. The context's Arc retains it until HANDLE_CLOSING,
            // including when cancellation closes the handle with a send still in flight.
            (
                context.body.as_ptr().cast_mut().cast(),
                context.body.len() as u32,
            )
        } else {
            on_send();
            (null_mut(), 0)
        };
        let sent = initiate(
            WinHttpSendRequest(handle.0, headers, len, body, body_len, body_len, reference),
            &context,
            early_anchor.then_some(on_send),
        )
        .and_then(|_| wait(&rx, &context, deadline, cancel));
        *connect_failed = !context.connected.load(Ordering::Acquire)
            && (matches!(
                sent,
                Err(PortError::Transport(
                    TransportError::Dns | TransportError::Refused
                ))
            ) || matches!(sent, Err(PortError::Timeout))
                && context.proxy_connect_until.is_some());
        if !matches!(sent?, Event::Sent) {
            return Err(PortError::Transport(TransportError::Protocol));
        }
        initiated(WinHttpReceiveResponse(handle.0, null_mut()), &context)?;
        if !matches!(wait(&rx, &context, deadline, cancel)?, Event::Headers) {
            return Err(PortError::Transport(TransportError::Protocol));
        }
        let (status, headers) = response_headers(&RealWinHttp, handle.0)?;
        let read_body = || -> Result<Vec<u8>, PortError> {
            let mut body = Vec::new();
            loop {
                if cancel.is_some_and(CancelFlag::is_cancelled) {
                    return Err(PortError::Cancelled);
                }
                let buffer = context
                    .read
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut_ptr();
                initiated(
                    WinHttpReadData(handle.0, buffer.cast(), CHUNK as u32, null_mut()),
                    &context,
                )?;
                let Event::Read(chunk) = wait(&rx, &context, deadline, cancel)? else {
                    return Err(PortError::Transport(TransportError::Protocol));
                };
                if chunk.is_empty() {
                    break;
                }
                body.extend_from_slice(&chunk);
                if body.len() > MAX_RESPONSE_BYTES {
                    if early_anchor {
                        return Err(PortError::Io("early anchor response too large".into()));
                    }
                    body.truncate(MAX_RESPONSE_BYTES + 1);
                    break;
                }
            }
            Ok(body)
        };
        let body = match read_body() {
            Err(error) if !matches!(status, 401 | 429) || error == PortError::Cancelled => {
                return Err(error);
            }
            Err(_) => Vec::new(),
            Ok(body) => body,
        };
        Ok(HttpResponse {
            status: u16::try_from(status).unwrap_or(599),
            headers,
            body,
        })
    }
}

#[test]
fn quota_winhttp_distinguishes_certificate_from_tls_and_reset() {
    assert_eq!(
        transport_error(12175, 0x10),
        PortError::Transport(TransportError::Certificate)
    );
    assert_eq!(
        transport_error(12175, 0x8000_0000),
        PortError::Transport(TransportError::Tls)
    );
    assert_eq!(
        transport_error(12007, 0),
        PortError::Transport(TransportError::Dns)
    );
    assert_eq!(
        transport_error(12030, 0),
        PortError::Transport(TransportError::Reset)
    );
}

#[test]
fn winhttp_quota_keeps_the_early_anchor_post_on_its_own_allowlist() {
    let post = HttpRequest {
        method: "POST".into(),
        url: crate::quota_net::EARLY_ANCHOR_URL.into(),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: b"{}".to_vec(),
    };
    assert_eq!(
        early_anchor_path(&post).unwrap(),
        "/backend-api/codex/responses"
    );
    assert!(quota_path(&post).is_err());
    for target in [
        "http://chatgpt.com/backend-api/codex/responses",
        "https://chatgpt.com.example.invalid/backend-api/codex/responses",
        "https://chatgpt.com/backend-api/codex/responses?next=other",
        "https://chatgpt.com/backend-api/wham/usage",
    ] {
        let wrong_target = HttpRequest {
            url: target.into(),
            ..post.clone()
        };
        assert!(early_anchor_path(&wrong_target).is_err());
    }
    for request in [
        HttpRequest {
            method: "GET".into(),
            ..post.clone()
        },
        HttpRequest {
            body: Vec::new(),
            ..post.clone()
        },
        HttpRequest {
            body: vec![0; EARLY_ANCHOR_BODY_LIMIT + 1],
            ..post.clone()
        },
        HttpRequest {
            headers: vec![("Transfer-Encoding".into(), "chunked".into())],
            ..post.clone()
        },
    ] {
        assert!(early_anchor_path(&request).is_err());
    }
    let get = HttpRequest {
        method: "GET".into(),
        url: format!(
            "{}{}",
            crate::quota_net::BASE_URL,
            crate::quota_net::PRIMARY_ENDPOINT
        ),
        headers: vec![],
        body: vec![],
    };
    assert!(quota_path(&get).is_ok());
    let cancelled = CancelFlag::new();
    cancelled.cancel();
    assert_eq!(
        send_early_anchor(&post, &cancelled, &mut || panic!(
            "cancelled request was dispatched"
        )),
        Err(PortError::Cancelled)
    );
}
