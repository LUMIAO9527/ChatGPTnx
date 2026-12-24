//! Single-process encrypted relay with HTTP/WebSocket protocol parity.
use crate::assets::Assets;
use crate::crypto;
use crate::http::{self, BodyError, Conn, HttpError, Reply, Request};
use crate::json::Json;
use crate::pages;
use crate::ws::{self, Event, FragState, ReadError, WsConn};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_HEADER_DUP_CHECK: [&str; 6] = [
    "host",
    "origin",
    "cookie",
    "x-nx-client-ip",
    "sec-fetch-site",
    "x-nx-box",
];
const ALLOWED_RESULT_STATUS: [u16; 8] = [200, 202, 400, 403, 404, 409, 413, 503];

#[derive(Debug, Clone)]
pub struct Config {
    pub origin: String,
    pub origin_host: String,
    pub origin_hostname: String,
    pub origin_wss: String,
    pub hosts_path: PathBuf,
    pub public_path: PathBuf,
    pub bind: String,
    pub port: u16,
    pub turn_secret: Option<String>,
    pub turn_tls: bool,
    pub headers_timeout: Duration,
    pub request_timeout: Duration,
    pub write_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let origin = std::env::var("NX_ORIGIN").map_err(|_| "Invalid origin".to_owned())?;
        let hosts = std::env::var("NX_HOSTS").unwrap_or_else(|_| "hosts.json".to_owned());
        let public = std::env::var("NX_PUBLIC").unwrap_or_else(|_| "public".to_owned());
        let port_text = std::env::var("NX_PORT").unwrap_or_else(|_| "18767".to_owned());
        let port: u16 = port_text.parse().map_err(|_| "Invalid port".to_owned())?;
        let bind = std::env::var("NX_BIND").unwrap_or_else(|_| "127.0.0.1".to_owned());
        let mut config = Self::new(&origin, hosts, public, &bind, port)?;
        config.turn_secret = std::env::var("NX_TURN_SECRET").ok();
        config.turn_tls = std::env::var("NX_TURN_TLS").ok().as_deref() == Some("1");
        Ok(config)
    }

    pub fn new(
        origin: &str,
        hosts_path: impl Into<PathBuf>,
        public_path: impl Into<PathBuf>,
        bind: &str,
        port: u16,
    ) -> Result<Self, String> {
        let (origin, origin_host, origin_hostname) = parse_origin(origin)?;
        let origin_wss = format!("wss:{}", &origin[6..]);
        Ok(Self {
            origin,
            origin_host,
            origin_hostname,
            origin_wss,
            hosts_path: hosts_path.into(),
            public_path: public_path.into(),
            bind: bind.to_owned(),
            port,
            turn_secret: None,
            turn_tls: false,
            headers_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(16),
            idle_timeout: Duration::from_secs(16),
        })
    }
}

pub fn parse_origin(origin: &str) -> Result<(String, String, String), String> {
    if !origin.starts_with("https://") {
        return Err("Invalid origin".to_owned());
    }
    let rest = &origin[8..];
    if rest.is_empty()
        || rest
            .bytes()
            .any(|byte| byte <= 0x20 || byte >= 0x7f || matches!(byte, b'/' | b'?' | b'#' | b'@'))
    {
        return Err("Invalid origin".to_owned());
    }
    let (host_display, hostname, port_text) = if rest.starts_with('[') {
        let Some(end) = rest.find(']') else {
            return Err("Invalid origin".to_owned());
        };
        let inside = &rest[1..end];
        let address: Ipv6Addr = inside.parse().map_err(|_| "Invalid origin".to_owned())?;
        let canonical = address.to_string();
        let after = &rest[end + 1..];
        let port_text = if after.is_empty() {
            None
        } else if let Some(value) = after.strip_prefix(':') {
            Some(value)
        } else {
            return Err("Invalid origin".to_owned());
        };
        let display = format!("[{canonical}]");
        (display.clone(), display, port_text)
    } else {
        let (host_part, port_text) = match rest.find(':') {
            Some(index) => {
                if rest[index + 1..].contains(':') {
                    return Err("Invalid origin".to_owned());
                }
                (&rest[..index], Some(&rest[index + 1..]))
            }
            None => (rest, None),
        };
        if host_part.is_empty()
            || !host_part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err("Invalid origin".to_owned());
        }
        let canonical = host_part.to_ascii_lowercase();
        if canonical != host_part {
            return Err("Invalid origin".to_owned());
        }
        (canonical.clone(), canonical, port_text)
    };
    let port = match port_text {
        Some(text) => {
            if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("Invalid origin".to_owned());
            }
            let value: u16 = text.parse().map_err(|_| "Invalid origin".to_owned())?;
            Some(value)
        }
        None => None,
    };
    let origin_host = match port {
        Some(443) | None => host_display.clone(),
        Some(value) => format!("{host_display}:{value}"),
    };
    let canonical_origin = format!("https://{origin_host}");
    if canonical_origin != origin {
        return Err("Invalid origin".to_owned());
    }
    Ok((canonical_origin, origin_host, hostname))
}

fn current_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckError {
    Invalid,
    RateLimit,
}

#[derive(Default)]
struct Verified {
    internal: bool,
    key: String,
    host_id: Option<String>,
    p: String,
    path: String,
    cookie: String,
    name: String,
    asset: Option<String>,
    authorization: Option<&'static str>,
    landing: bool,
}

struct Bucket {
    time: i64,
    left: f64,
}

struct HttpSlot {
    reply: Mutex<Option<Reply>>,
    ready: Condvar,
}

impl HttpSlot {
    fn new() -> Self {
        Self {
            reply: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn set(&self, reply: Reply) {
        let mut guard = self.reply.lock().unwrap_or_else(|error| error.into_inner());
        if guard.is_none() {
            *guard = Some(reply);
            self.ready.notify_all();
        }
    }

    fn wait_timeout(&self, timeout: Duration) -> Option<Reply> {
        let guard = self.reply.lock().unwrap_or_else(|error| error.into_inner());
        let (guard, _) = self
            .ready
            .wait_timeout_while(guard, timeout, |value| value.is_none())
            .unwrap_or_else(|error| error.into_inner());
        guard.clone()
    }
}

enum StreamKind {
    Http(Arc<HttpSlot>),
    Control {
        phone: Arc<WsConn>,
    },
    Frames {
        phone: Arc<WsConn>,
        token: String,
        frame: Option<Arc<WsConn>>,
    },
}

struct Stream {
    p: String,
    path: String,
    name: String,
    kind: StreamKind,
    deadline: Option<Instant>,
    ready: bool,
}

impl Stream {
    fn has_phone(&self) -> bool {
        matches!(
            self.kind,
            StreamKind::Control { .. } | StreamKind::Frames { .. }
        )
    }

    fn has_token(&self) -> bool {
        matches!(self.kind, StreamKind::Frames { .. })
    }
}

struct Host {
    ws: Arc<WsConn>,
    nonces: HashMap<String, i64>,
    slots: HashMap<String, i64>,
    streams: BTreeMap<u64, Stream>,
    http: usize,
    video: bool,
}

struct State {
    allowed: HashMap<String, Vec<u8>>,
    hosts: HashMap<String, Host>,
    attachments: HashMap<String, (String, u64)>,
    rates: HashMap<String, Bucket>,
    peers: HashMap<u64, Arc<WsConn>>,
    revoked: Vec<(String, i64)>,
    pending: usize,
    requests: usize,
    videos: usize,
    controls: usize,
    next_ws_id: u64,
    next_stream_id: u64,
}

impl State {
    fn rate(&mut self, now_ms: i64, key: &str, limit: f64, burst: f64) -> Result<(), CheckError> {
        let Some(bucket) = self.rates.get_mut(key) else {
            if self.rates.len() >= 4096 {
                return Err(CheckError::RateLimit);
            }
            self.rates.insert(
                key.to_owned(),
                Bucket {
                    time: now_ms,
                    left: burst,
                },
            );
            let bucket = self.rates.get_mut(key).expect("rate bucket inserted above");
            bucket.left = burst.min(bucket.left);
            bucket.time = now_ms;
            if bucket.left < 1.0 {
                return Err(CheckError::RateLimit);
            }
            bucket.left -= 1.0;
            return Ok(());
        };
        let elapsed = now_ms.saturating_sub(bucket.time) as f64;
        bucket.left = burst.min(bucket.left + elapsed * limit / 1000.0);
        bucket.time = now_ms;
        if bucket.left < 1.0 {
            return Err(CheckError::RateLimit);
        }
        bucket.left -= 1.0;
        Ok(())
    }

    fn revoked_lookup(&self, key: &str) -> i64 {
        self.revoked
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, expiry)| *expiry)
            .unwrap_or(0)
    }
}

struct Context {
    config: Config,
    assets: Assets,
    previous_assets: Option<Assets>,
    state: Mutex<State>,
}

pub struct Running {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    context: Arc<Context>,
    accept: Option<JoinHandle<()>>,
    ticker: Option<JoinHandle<()>>,
}

impl Running {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn wait(&mut self) {
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
    }

    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let wake = if self.addr.ip().is_unspecified() {
            if self.addr.is_ipv4() {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.addr.port())
            } else {
                SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), self.addr.port())
            }
        } else {
            self.addr
        };
        let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(200));
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.ticker.take() {
            let _ = handle.join();
        }
        cleanup_all(&self.context);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct Relay;

impl Relay {
    pub fn bind(config: Config) -> Result<Running, String> {
        let allowed = load_registry(&config.hosts_path)?;
        let assets = Assets::load(&config.public_path);
        let previous_assets = Assets::previous(&config.public_path);
        let listener = TcpListener::bind((config.bind.as_str(), config.port))
            .map_err(|error| format!("bind failed: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("bind failed: {error}"))?;
        let context = Arc::new(Context {
            config,
            assets,
            previous_assets,
            state: Mutex::new(State {
                allowed,
                hosts: HashMap::new(),
                attachments: HashMap::new(),
                rates: HashMap::new(),
                peers: HashMap::new(),
                revoked: Vec::new(),
                pending: 0,
                requests: 0,
                videos: 0,
                controls: 0,
                next_ws_id: 0,
                next_stream_id: 0,
            }),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let ticker = {
            let context = context.clone();
            let shutdown = shutdown.clone();
            thread::Builder::new()
                .name("nx-relay-ticker".to_owned())
                .spawn(move || ticker_loop(context, shutdown))
                .map_err(|error| format!("thread failed: {error}"))?
        };
        let accept = {
            let context = context.clone();
            let shutdown = shutdown.clone();
            thread::Builder::new()
                .name("nx-relay-accept".to_owned())
                .spawn(move || accept_loop(listener, context, shutdown, active))
                .map_err(|error| format!("thread failed: {error}"))?
        };
        Ok(Running {
            addr,
            shutdown,
            context,
            accept: Some(accept),
            ticker: Some(ticker),
        })
    }
}

fn load_registry(path: &Path) -> Result<HashMap<String, Vec<u8>>, String> {
    let raw = fs::read(path).map_err(|_| "invalid hosts registry".to_owned())?;
    let parsed = Json::parse_bytes(&raw).map_err(|_| "invalid hosts registry".to_owned())?;
    let Some(entries) = parsed.as_object() else {
        return Err("invalid hosts registry".to_owned());
    };
    let mut allowed = HashMap::new();
    for (id, sum) in entries {
        let Some(id_bytes) = crypto::base64url_decode(id) else {
            return Err("invalid hosts registry".to_owned());
        };
        if id_bytes.len() != 16 {
            return Err("invalid hosts registry".to_owned());
        }
        let Some(sum_text) = sum.as_str() else {
            return Err("invalid hosts registry".to_owned());
        };
        let Some(sum_bytes) = crypto::base64url_decode(sum_text) else {
            return Err("invalid hosts registry".to_owned());
        };
        if sum_bytes.len() != 32 {
            return Err("invalid hosts registry".to_owned());
        }
        allowed.insert(id.clone(), sum_bytes);
    }
    Ok(allowed)
}

fn accept_loop(
    listener: TcpListener,
    context: Arc<Context>,
    shutdown: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
) {
    struct ActiveGuard(Arc<AtomicUsize>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }
    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if shutdown.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }
                if active.fetch_add(1, Ordering::AcqRel) >= 256 {
                    active.fetch_sub(1, Ordering::AcqRel);
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let _ = stream.set_nodelay(true);
                let guard = ActiveGuard(active.clone());
                let context = context.clone();
                let shutdown = shutdown.clone();
                let _ = thread::Builder::new()
                    .name("nx-relay-connection".to_owned())
                    .spawn(move || {
                        let _guard = guard;
                        handle_connection(context, stream, peer.ip(), shutdown);
                    });
            }
            Err(error) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn cleanup_all(context: &Context) {
    let mut state = context
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let peers: Vec<Arc<WsConn>> = state.peers.values().cloned().collect();
    for peer in peers {
        peer.terminate();
    }
    let host_ids: Vec<String> = state.hosts.keys().cloned().collect();
    for host_id in host_ids {
        if let Some(host) = state.hosts.remove(&host_id) {
            cleanup_host(&mut state, host);
        }
    }
    state.peers.clear();
}

fn handle_connection(
    context: Arc<Context>,
    stream: TcpStream,
    peer_ip: IpAddr,
    shutdown: Arc<AtomicBool>,
) {
    let headers_timeout = context.config.headers_timeout;
    let request_timeout = context.config.request_timeout;
    let write_timeout = context.config.write_timeout;
    let idle_timeout = context.config.idle_timeout;
    let mut conn = Conn::new(stream);
    conn.set_write_timeout(Some(write_timeout));
    let mut first = true;
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let request = match conn.read_request_bounded(
            headers_timeout,
            request_timeout,
            if first { None } else { Some(idle_timeout) },
        ) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(HttpError::TooLarge) => {
                let _ = conn.write_all(&http::bad_request());
                break;
            }
            Err(HttpError::Timeout) => {
                let _ = conn.write_all(&http::request_timeout());
                break;
            }
            Err(_) => break,
        };
        if request.has_invalid_framing() {
            let _ = conn.write_all(&http::bad_request());
            break;
        }
        first = false;
        if request.is_upgrade() {
            handle_upgrade(context, conn, request, peer_ip);
            return;
        }
        let keep_alive_requested = request.wants_keep_alive();
        let body_expected = request.is_chunked()
            || request
                .header("content-length")
                .and_then(|value| value.trim().parse::<usize>().ok())
                .is_some_and(|length| length > 0);
        let mut body_consumed = !body_expected;
        let outcome = handle_http(
            &context,
            &mut conn,
            &request,
            peer_ip,
            &mut body_consumed,
            &shutdown,
        );
        let reply = match outcome {
            HttpOutcome::Reply(reply) => reply,
            HttpOutcome::Abort => break,
        };
        let keep_alive = keep_alive_requested && body_consumed && !shutdown.load(Ordering::Acquire);
        let bytes = http::encode_response(
            &context.config.origin_wss,
            &reply,
            keep_alive,
            request.method == "HEAD",
        );
        if conn.write_all(&bytes).is_err() {
            break;
        }
        if !keep_alive {
            break;
        }
    }
}

enum HttpOutcome {
    Reply(Reply),
    Abort,
}

fn json_bytes(value: Option<&Json>, expected: Option<usize>) -> Result<Vec<u8>, CheckError> {
    let Some(Json::Str(text)) = value else {
        return Err(CheckError::Invalid);
    };
    let bytes = crypto::base64url_decode(text).ok_or(CheckError::Invalid)?;
    if expected.is_some_and(|length| bytes.len() != length) {
        return Err(CheckError::Invalid);
    }
    Ok(bytes)
}

fn decode_wire(text: &str, expected: Option<usize>) -> Result<Vec<u8>, CheckError> {
    let bytes = crypto::base64url_decode(text).ok_or(CheckError::Invalid)?;
    if expected.is_some_and(|length| bytes.len() != length) {
        return Err(CheckError::Invalid);
    }
    Ok(bytes)
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn word_dash(byte: u8) -> bool {
    word(byte) || byte == b'-'
}

fn parse_slot_url(url: &str) -> Option<(&str, &str, &str)> {
    if !url.is_ascii() {
        return None;
    }
    let rest = url.strip_prefix("/h/")?;
    let bytes = rest.as_bytes();
    if bytes.len() < 46 || bytes[22] != b'/' || bytes[45] != b'/' {
        return None;
    }
    if !bytes[..22].iter().all(|byte| word_dash(*byte))
        || !bytes[23..45].iter().all(|byte| word_dash(*byte))
    {
        return None;
    }
    let id = &rest[..22];
    let p = &rest[23..45];
    let path = &rest[46..];
    if path
        .chars()
        .any(|character| matches!(character, '\r' | '\n' | '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    Some((id, p, path))
}

fn has_slot_prefix(url: &str) -> bool {
    parse_slot_url(url).is_some()
}

fn landing_path(url: &str) -> bool {
    if !url.is_ascii() || !url.starts_with('/') {
        return false;
    }
    if url == "/_relay" || url.starts_with("/_relay/") {
        return false;
    }
    let rest = &url[1..];
    !rest.is_empty() && rest.bytes().all(|byte| word_dash(byte) || byte == b'/')
}

fn valid_version_query(asset: &str) -> bool {
    let Some(rest) = asset.strip_prefix("v=") else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 32 && rest.bytes().all(|byte| word_dash(byte) || byte == b'.')
}

fn valid_static_url(url: &str) -> bool {
    let Some((_, _, path)) = parse_slot_url(url) else {
        return false;
    };
    !path.is_empty()
        && path.bytes().all(|byte| word_dash(byte) || byte == b'.')
        && !url.ends_with("/v2")
        && !url.contains("/v2/")
}

fn ip_key(ip: IpAddr, original: &str) -> String {
    match ip {
        IpAddr::V4(_) => original.to_owned(),
        IpAddr::V6(address) => {
            let value = u128::from(address);
            let groups: [u16; 4] = [
                ((value >> 112) & 0xffff) as u16,
                ((value >> 96) & 0xffff) as u16,
                ((value >> 80) & 0xffff) as u16,
                ((value >> 64) & 0xffff) as u16,
            ];
            format!(
                "{:x}:{:x}:{:x}:{:x}",
                groups[0], groups[1], groups[2], groups[3]
            )
        }
    }
}

fn verify(
    state: &mut State,
    config: &Config,
    request: &Request,
    upgrade: bool,
    peer_ip: IpAddr,
    now_ms: i64,
) -> Result<Option<Verified>, CheckError> {
    for name in MAX_HEADER_DUP_CHECK {
        if request.header_count(name) > 1 {
            return Err(CheckError::Invalid);
        }
    }
    if request.header("host") != Some(config.origin_host.as_str()) {
        return Err(CheckError::Invalid);
    }
    let client_ip_text = match request.header("x-nx-client-ip") {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => peer_ip.to_string(),
    };
    let client_ip: IpAddr = client_ip_text.parse().map_err(|_| CheckError::Invalid)?;
    let key = ip_key(client_ip, &client_ip_text);
    state.rate(now_ms, "all", 300.0, 300.0)?;
    state.rate(now_ms, &format!("ip{key}"), 60.0, 60.0)?;
    if upgrade && (request.target == "/_relay/host" || request.target == "/_relay/frames") {
        if request.header_count("origin") != 0
            || request.header_count("cookie") != 0
            || request.header("sec-websocket-protocol") != Some("nx.relay.v1")
            || state.pending >= 16
        {
            return Err(CheckError::Invalid);
        }
        if request.target.ends_with("host") {
            state.rate(now_ms, &format!("login{key}"), 5.0 / 60.0, 5.0)?;
        }
        return Ok(Some(Verified {
            internal: true,
            key,
            ..Default::default()
        }));
    }
    let fetch_site = request.header("sec-fetch-site").unwrap_or("none");
    if !matches!(fetch_site, "none" | "same-origin") {
        return Err(CheckError::Invalid);
    }
    let origin_header = request.header("origin");
    if origin_header != Some(config.origin.as_str())
        && !(!upgrade && request.method == "GET" && origin_header.is_none())
    {
        return Err(CheckError::Invalid);
    }
    let mut target_parts = request.target.split('?');
    let url = target_parts.next().unwrap_or("");
    let asset = target_parts.next().map(str::to_owned);
    let extra = target_parts.next();
    if !upgrade
        && request.method == "GET"
        && (url == "/"
            || (request.header("sec-fetch-dest") == Some("document")
                && landing_path(url)
                && !has_slot_prefix(url)))
    {
        return Ok(Some(Verified {
            landing: true,
            ..Default::default()
        }));
    }
    if let Some(ref asset_value) = asset {
        if extra.is_some() || !valid_version_query(asset_value) || !valid_static_url(url) {
            return Err(CheckError::Invalid);
        }
    }
    let Some((id, p, path)) = parse_slot_url(url) else {
        return Err(CheckError::Invalid);
    };
    decode_wire(id, Some(16))?;
    decode_wire(p, Some(16))?;
    if path.chars().any(|c| matches!(c, '?' | '#' | '%'))
        || path.contains("..")
        || path.contains("//")
    {
        return Err(CheckError::Invalid);
    }
    let revoked = state.revoked_lookup(&format!("{id}{p}")) > now_ms;
    if revoked && upgrade {
        return Err(CheckError::Invalid);
    }
    let host_id = state.hosts.get(id).map(|_| id.to_owned());
    let active_slot = |slot| {
        state
            .hosts
            .get(id)
            .and_then(|host| host.slots.get(slot))
            .is_some_and(|expiry| *expiry > now_ms)
    };
    let authorization = if revoked {
        Some("revoked")
    } else if active_slot(p) {
        None
    } else if !upgrade
        && request.method == "GET"
        && path == "v2/session"
        && request
            .header("x-nx-replacement-slot")
            .is_some_and(active_slot)
    {
        // A newly registered slot proves this host is online. Without it an
        // absent registration can simply mean the host is still reconnecting.
        Some("expired")
    } else {
        return Ok(None);
    };
    let name = format!("__Host-nx_{id}");
    let cookie_header = request.header("cookie").unwrap_or("");
    let cookie_prefix = format!("{name}=");
    let mut matching = Vec::new();
    for candidate in cookie_header.split(';').map(str::trim) {
        if candidate.starts_with(&cookie_prefix) {
            matching.push(candidate);
        }
    }
    if matching.len() > 1 {
        return Err(CheckError::Invalid);
    }
    let value = matching
        .first()
        .map(|value| &value[cookie_prefix.len()..])
        .unwrap_or_default();
    let cookie = match value.split_once('.') {
        Some((slot, sealed)) if slot == p => sealed,
        Some(_) => "",
        None => value,
    };
    if !cookie.is_empty() {
        decode_wire(cookie, Some(71))?;
    }
    if path == "v2/pair" {
        state.rate(now_ms, &format!("pair{key}"), 4.0, 8.0)?;
    }
    if upgrade || path.starts_with("v2/") {
        state.rate(now_ms, &format!("host{id}"), 12.0, 24.0)?;
    }
    Ok(Some(Verified {
        internal: false,
        key,
        host_id,
        p: p.to_owned(),
        path: path.to_owned(),
        cookie: cookie.to_owned(),
        name,
        asset,
        authorization,
        landing: false,
    }))
}

fn session_cookie(name: &str, value: &str, max_age: u32) -> String {
    format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}")
}

fn js_number(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

fn record_values(ws: &Arc<WsConn>, values: Vec<Json>) {
    let text = Json::Array(values).to_compact();
    let _ = ws.send_binary(text.as_bytes());
}

fn record_host_http(
    ws: &Arc<WsConn>,
    id: u64,
    p: &str,
    path: &str,
    cookie: &str,
    box_value: &str,
    user_agent: &str,
) {
    record_values(
        ws,
        vec![
            Json::from("http"),
            Json::Int(id as i64),
            Json::from(p),
            Json::from(path),
            Json::from(cookie),
            Json::from(box_value),
            Json::from(user_agent),
        ],
    );
}

fn record_close(ws: &Arc<WsConn>, id: u64) {
    record_values(ws, vec![Json::from("close"), Json::Int(id as i64)]);
}

fn record_data(ws: &Arc<WsConn>, id: u64, value: &str) {
    record_values(
        ws,
        vec![Json::from("data"), Json::Int(id as i64), Json::from(value)],
    );
}

fn finish_stream(state: &mut State, host_id: &str, stream_id: u64, notify: bool) {
    let State {
        hosts,
        attachments,
        requests,
        videos,
        controls,
        ..
    } = state;
    let Some(host) = hosts.get_mut(host_id) else {
        return;
    };
    let Some(stream) = host.streams.remove(&stream_id) else {
        return;
    };
    let host_ws = host.ws.clone();
    match stream.kind {
        StreamKind::Http(slot) => {
            *requests = requests.saturating_sub(1);
            host.http = host.http.saturating_sub(1);
            slot.set(Reply::offline());
        }
        StreamKind::Control { phone } => {
            *controls = controls.saturating_sub(1);
            phone.close(1013);
            if notify && host_ws.is_open() {
                record_close(&host_ws, stream_id);
            }
        }
        StreamKind::Frames {
            phone,
            token,
            frame,
        } => {
            attachments.remove(&token);
            *videos = videos.saturating_sub(1);
            host.video = false;
            if let Some(frame) = frame {
                frame.terminate();
            }
            phone.close(1013);
            if notify && host_ws.is_open() {
                record_close(&host_ws, stream_id);
            }
        }
    }
}

fn finish_owned_stream(
    state: &mut State,
    host_id: &str,
    stream_id: u64,
    ws_id: u64,
    notify: bool,
) -> bool {
    let owned = state
        .hosts
        .get(host_id)
        .and_then(|host| host.streams.get(&stream_id))
        .is_some_and(|stream| match &stream.kind {
            StreamKind::Http(_) => false,
            StreamKind::Control { phone } => phone.id == ws_id,
            StreamKind::Frames { phone, frame, .. } => {
                phone.id == ws_id || frame.as_ref().is_some_and(|frame| frame.id == ws_id)
            }
        });
    if owned {
        finish_stream(state, host_id, stream_id, notify);
    }
    owned
}

fn alloc_stream_id(next_stream_id: &mut u64) -> Option<u64> {
    let next = next_stream_id.checked_add(1)?;
    if next > 0xffff_ffff {
        return None;
    }
    *next_stream_id = next;
    Some(next)
}

fn cleanup_host(state: &mut State, host: Host) {
    let State {
        attachments,
        requests,
        videos,
        controls,
        ..
    } = state;
    let Host { streams, .. } = host;
    for (_, stream) in streams {
        match stream.kind {
            StreamKind::Http(slot) => {
                *requests = requests.saturating_sub(1);
                slot.set(Reply::offline());
            }
            StreamKind::Control { phone } => {
                *controls = controls.saturating_sub(1);
                phone.close(1013);
            }
            StreamKind::Frames {
                phone,
                token,
                frame,
            } => {
                attachments.remove(&token);
                *videos = videos.saturating_sub(1);
                if let Some(frame) = frame {
                    frame.terminate();
                }
                phone.close(1013);
            }
        }
    }
}

fn unbind(state: &mut State, host_id: &str, p: &str) {
    let stream_ids: Vec<u64> = {
        let Some(host) = state.hosts.get_mut(host_id) else {
            return;
        };
        host.slots.remove(p);
        host.streams
            .iter()
            .filter(|(_, stream)| stream.p == p)
            .map(|(id, _)| *id)
            .collect()
    };
    for stream_id in stream_ids {
        finish_stream(state, host_id, stream_id, true);
    }
}

fn revoked_remove(revoked: &mut Vec<(String, i64)>, key: &str) {
    if let Some(index) = revoked.iter().position(|(candidate, _)| candidate == key) {
        revoked.remove(index);
    }
}

fn revoked_set(revoked: &mut Vec<(String, i64)>, key: String, expiry: i64) {
    if let Some((_, existing)) = revoked.iter_mut().find(|(candidate, _)| *candidate == key) {
        *existing = expiry;
    } else {
        revoked.push((key, expiry));
    }
}

fn handle_http(
    context: &Arc<Context>,
    conn: &mut Conn,
    request: &Request,
    peer_ip: IpAddr,
    body_consumed: &mut bool,
    shutdown: &Arc<AtomicBool>,
) -> HttpOutcome {
    if request.target == "/healthz" && request.method == "GET" {
        return HttpOutcome::Reply(if context.assets.is_complete() {
            Reply::text(200, "ok", "text/plain")
        } else {
            Reply::text(503, "invalid assets", "text/plain")
        });
    }
    if request.method == "GET" {
        if let Some((version, name, query)) = crate::assets::public_path(&request.target) {
            let Some(assets) = mobile_generation(context, version) else {
                return HttpOutcome::Reply(Reply::text(
                    if context.assets.is_complete() {
                        409
                    } else {
                        503
                    },
                    "",
                    "text/plain",
                ));
            };
            if query.is_some_and(|q| q != format!("v={version}")) {
                return HttpOutcome::Reply(Reply::text(409, "", "text/plain"));
            }
            let mime = if name.ends_with(".js") {
                "text/javascript"
            } else {
                "text/css"
            };
            let mut reply = Reply::bytes(200, assets.get(name).unwrap_or_default().to_vec(), mime);
            reply.immutable = true;
            return HttpOutcome::Reply(reply);
        }
    }
    let now_ms = current_ms();
    let verified = {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        verify(&mut state, &context.config, request, false, peer_ip, now_ms)
    };
    let info = match verified {
        Ok(Some(info)) => info,
        Ok(None) => {
            if request.method == "GET"
                && parse_slot_url(&request.target).is_some_and(|(_, _, path)| path.is_empty())
            {
                return HttpOutcome::Reply(mobile_entry(context, 503));
            }
            return HttpOutcome::Reply(Reply::offline());
        }
        Err(CheckError::RateLimit) => {
            return HttpOutcome::Reply(Reply::text(429, pages::OFFLINE, "text/plain"));
        }
        Err(CheckError::Invalid) => {
            return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
        }
    };
    if info.landing {
        return HttpOutcome::Reply(Reply::text(
            200,
            &pages::startup("missing", context.assets.version()),
            "text/html",
        ));
    }
    let file = if info.path.is_empty() {
        "index.html"
    } else {
        info.path.as_str()
    };
    if context.assets.contains(file) && request.method == "GET" {
        if !context.assets.is_complete() {
            return HttpOutcome::Reply(if file == "index.html" {
                mobile_entry(context, 503)
            } else {
                Reply::text(503, "", "text/html")
            });
        }
        let generation = info.asset.as_deref().and_then(|q| q.strip_prefix("v="));
        let assets = if file == "index.html" && generation.is_none() {
            Some(&context.assets)
        } else {
            generation.and_then(|version| mobile_generation(context, version))
        };
        let Some(assets) = assets else {
            return HttpOutcome::Reply(Reply::text(409, "", "text/plain"));
        };
        let content_type = if file.ends_with(".js") {
            "text/javascript"
        } else if file.ends_with(".css") {
            "text/css"
        } else {
            "text/html"
        };
        let body = assets.get(file).unwrap_or(&[]).to_vec();
        return HttpOutcome::Reply(Reply::bytes(200, body, content_type));
    }
    if let Some(authorization) = info.authorization {
        let mut reply = Reply::text(403, "", "text/plain");
        reply.authorization = Some(authorization);
        if info.path == "v2/session"
            && request.method == "GET"
            && !info.cookie.is_empty()
            && request
                .header("x-nx-box")
                .and_then(crypto::base64url_decode)
                .is_some_and(|boxed| boxed.len() >= 40)
        {
            reply.set_cookie = Some(session_cookie(&info.name, "", 0));
        }
        return HttpOutcome::Reply(reply);
    }
    let post = request.method == "POST";
    let route_ok = if post {
        matches!(
            info.path.as_str(),
            "v2/pair"
                | "v2/accounts/switch"
                | "v2/resume/toggle"
                | "v2/providers/refresh"
                | "v2/files/upload"
        )
    } else if request.method == "GET" {
        matches!(info.path.as_str(), "v2/session" | "v2/status")
    } else {
        false
    };
    if !route_ok {
        return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
    }
    let mut box_value = request.header("x-nx-box").map(str::to_owned);
    if post {
        let body_limit = if info.path == "v2/files/upload" {
            34 * 1024
        } else {
            12288
        };
        let declared_length = request
            .header("content-length")
            .map(js_number)
            .unwrap_or(f64::NAN);
        if declared_length > body_limit as f64 {
            return HttpOutcome::Reply(Reply::text(413, "", "text/plain"));
        }
        if request.header("content-type") != Some("application/octet-stream") {
            return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
        }
        let content_length = request
            .header("content-length")
            .and_then(|value| value.trim().parse::<usize>().ok());
        match conn.read_body(body_limit, content_length, request.is_chunked()) {
            Ok(body) => {
                *body_consumed = true;
                box_value = Some(crypto::base64url_encode(&body));
            }
            Err(BodyError::TooLarge) => {
                return HttpOutcome::Reply(Reply::text(413, "", "text/plain"));
            }
            Err(BodyError::HeadersTooLarge) => {
                return HttpOutcome::Reply(Reply::text(431, "", "text/plain"));
            }
            Err(BodyError::Timeout) => {
                return HttpOutcome::Reply(Reply::text(408, "", "text/plain"));
            }
            Err(_) => {
                return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
            }
        }
    }
    let Some(box_string) = box_value else {
        return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
    };
    if crypto::base64url_decode(&box_string).is_none_or(|bytes| bytes.len() < 40) {
        return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
    }
    let Some(host_id) = info.host_id.clone() else {
        return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
    };
    let (stream_id, slot) = {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let State {
            hosts,
            requests,
            next_stream_id,
            ..
        } = &mut *state;
        let Some(host) = hosts.get_mut(&host_id) else {
            return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
        };
        if host.http >= 8 || *requests >= 128 {
            return HttpOutcome::Reply(Reply::offline());
        }
        if !host.ws.is_open() {
            return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
        }
        let Some(next_id) = alloc_stream_id(next_stream_id) else {
            return HttpOutcome::Reply(Reply::text(403, "", "text/plain"));
        };
        let slot = Arc::new(HttpSlot::new());
        host.streams.insert(
            next_id,
            Stream {
                p: info.p.clone(),
                path: info.path.clone(),
                name: info.name.clone(),
                kind: StreamKind::Http(slot.clone()),
                deadline: Some(Instant::now() + Duration::from_secs(12)),
                ready: false,
            },
        );
        host.http += 1;
        *requests += 1;
        let host_ws = host.ws.clone();
        let ua = request.header("user-agent").unwrap_or("");
        let lower = ua.to_ascii_lowercase();
        let user_agent: String = if lower.contains("harmony") || lower.contains("arkweb") {
            "HarmonyOS".into()
        } else if lower.contains("huawei") {
            "Huawei".into()
        } else {
            ua.chars().take(96).collect()
        };
        record_host_http(
            &host_ws,
            next_id,
            &info.p,
            &info.path,
            &info.cookie,
            &box_string,
            &user_agent,
        );
        (next_id, slot)
    };
    let deadline = Instant::now() + Duration::from_secs(16);
    loop {
        if let Some(reply) = slot.wait_timeout(Duration::from_millis(100)) {
            return HttpOutcome::Reply(reply);
        }
        if shutdown.load(Ordering::Acquire) {
            return HttpOutcome::Reply(Reply::offline());
        }
        if Instant::now() >= deadline {
            let mut state = context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            finish_stream(&mut state, &host_id, stream_id, true);
            return HttpOutcome::Reply(Reply::offline());
        }
        if conn.is_peer_closed() {
            let mut state = context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            finish_stream(&mut state, &host_id, stream_id, true);
            return HttpOutcome::Abort;
        }
    }
}

fn mobile_generation<'a>(context: &'a Context, version: &str) -> Option<&'a Assets> {
    std::iter::once(&context.assets)
        .chain(context.previous_assets.iter())
        .find(|assets| assets.is_complete() && assets.version() == version)
}

fn mobile_entry(context: &Context, status: u16) -> Reply {
    if context.assets.is_complete() {
        Reply::bytes(
            status,
            context
                .assets
                .get("index.html")
                .unwrap_or_default()
                .to_vec(),
            "text/html",
        )
    } else {
        Reply::text(
            503,
            &pages::startup("assets", context.assets.version()),
            "text/html",
        )
    }
}

fn handle_upgrade(context: Arc<Context>, mut conn: Conn, request: Request, peer_ip: IpAddr) {
    let now_ms = current_ms();
    let verified = {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        verify(&mut state, &context.config, &request, true, peer_ip, now_ms)
    };
    let Ok(Some(info)) = verified else {
        return;
    };
    if !info.internal && !matches!(info.path.as_str(), "v2/control" | "v2/frames") {
        return;
    }
    let handshake_ok = request.method == "GET"
        && request
            .header("upgrade")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("websocket"))
        && request.header("sec-websocket-version") == Some("13")
        && request
            .header("sec-websocket-key")
            .and_then(crypto::decode_websocket_key)
            .is_some();
    if !handshake_ok {
        let _ = conn.write_all(&http::bad_request());
        return;
    }
    let accept_key = ws::accept_key(request.header("sec-websocket-key").unwrap_or(""));
    let protocols: Vec<&str> = request
        .header("sec-websocket-protocol")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|protocol| !protocol.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let selected_protocol = protocols.first().copied();
    let response = http::switching_protocols(&accept_key, selected_protocol);
    if conn.write_all(&response).is_err() {
        return;
    }
    let (reader_stream, leftover) = conn.into_parts();
    let Ok(writer_stream) = reader_stream.try_clone() else {
        return;
    };
    let ws_id = {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.next_ws_id += 1;
        state.next_ws_id
    };
    let ws = WsConn::spawn(ws_id, writer_stream);
    ws.mark_alive(now_ms as u64);
    {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.peers.insert(ws_id, ws.clone());
    }
    let input = ws::Input::new(reader_stream, leftover);
    if info.internal {
        let target = request.target.clone();
        run_internal(context, ws, input, &target, &info.key, ws_id);
    } else {
        run_mobile(context, ws, input, info, ws_id);
    }
}

fn run_internal(
    context: Arc<Context>,
    ws: Arc<WsConn>,
    mut input: ws::Input,
    target: &str,
    key: &str,
    ws_id: u64,
) {
    let max_payload = if target == "/_relay/host" {
        131_072
    } else {
        262_144
    };
    let mut fragments = FragState::default();
    let mut host_id: Option<String> = None;
    let mut attachment: Option<(String, u64)> = None;
    {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.pending += 1;
    }
    ws.begin_auth(Instant::now() + Duration::from_secs(3));
    let mut first_message: Option<(bool, Vec<u8>)> = None;
    loop {
        match input.read_event(max_payload, &mut fragments) {
            Ok(Some(Event::Ping(payload))) => {
                ws.send_pong(&payload);
            }
            Ok(Some(Event::Pong(_))) => {
                ws.mark_alive(current_ms() as u64);
            }
            Ok(Some(Event::Close(payload))) => {
                ws.echo_close(&payload);
                break;
            }
            Ok(Some(Event::Message { data, binary })) => {
                first_message = Some((binary, data));
                break;
            }
            Ok(None) => break,
            Err(ReadError::Protocol(code)) => {
                ws.close(code);
                break;
            }
            Err(ReadError::TooLarge) => {
                ws.close(1009);
                break;
            }
            Err(ReadError::Io(_)) => break,
        }
    }
    if let Some((binary, data)) = first_message {
        if ws.finish_auth_pending() {
            let mut state = context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.pending = state.pending.saturating_sub(1);
        }
        let mut close_code: Option<u16> = None;
        if !binary || data.len() >= 256 {
            close_code = Some(1008);
        } else {
            match Json::parse_lossy(&data) {
                Ok(Json::Array(items)) => {
                    if target == "/_relay/frames" {
                        let op = items.first().and_then(Json::as_str);
                        let token = items.get(1).and_then(Json::as_str);
                        let mut attached = false;
                        if op == Some("attach") {
                            if let Some(token) = token {
                                let mut state = context
                                    .state
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                if let Some((hid, sid)) = state.attachments.get(token).cloned() {
                                    let live = state
                                        .hosts
                                        .get_mut(&hid)
                                        .and_then(|host| host.streams.get_mut(&sid))
                                        .map(|stream| match &mut stream.kind {
                                            StreamKind::Frames { frame, .. } => {
                                                *frame = Some(ws.clone());
                                                true
                                            }
                                            _ => false,
                                        })
                                        .unwrap_or(false);
                                    if live {
                                        state.attachments.remove(token);
                                        attachment = Some((hid, sid));
                                        attached = true;
                                    }
                                }
                            }
                        }
                        if !attached {
                            close_code = Some(1008);
                        }
                    } else {
                        let parsed = (|| -> Result<(String, Vec<u8>), ()> {
                            if items.first().and_then(Json::as_str) != Some("auth") {
                                return Err(());
                            }
                            let id = items.get(1).and_then(Json::as_str).ok_or(())?;
                            decode_wire(id, Some(16)).map_err(|_| ())?;
                            let secret = json_bytes(items.get(2), Some(32)).map_err(|_| ())?;
                            Ok((id.to_owned(), secret))
                        })();
                        match parsed {
                            Err(()) => close_code = Some(1008),
                            Ok((id, secret)) => {
                                let hash = crypto::sha256(&secret);
                                let mut state = context
                                    .state
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                let (sum, present) = match state.allowed.get(&id) {
                                    Some(sum) => (sum.clone(), true),
                                    None => (vec![0u8; 32], false),
                                };
                                let equal = crypto::constant_time_eq(&hash, &sum);
                                if !(equal && present) {
                                    close_code = Some(1008);
                                } else {
                                    let login_key = format!("login{key}");
                                    if let Some(bucket) = state.rates.get_mut(&login_key) {
                                        bucket.left = 5.0f64.min(bucket.left + 1.0);
                                    }
                                    if state.hosts.contains_key(&id) || state.hosts.len() >= 16 {
                                        close_code = Some(1013);
                                    } else {
                                        state.hosts.insert(
                                            id.clone(),
                                            Host {
                                                ws: ws.clone(),
                                                nonces: HashMap::new(),
                                                slots: HashMap::new(),
                                                streams: BTreeMap::new(),
                                                http: 0,
                                                video: false,
                                            },
                                        );
                                        host_id = Some(id);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => close_code = Some(1008),
            }
        }
        if let Some(code) = close_code {
            ws.close(code);
        } else if let Some(hid) = host_id.clone() {
            record_values(
                &ws,
                vec![
                    Json::from("ready"),
                    Json::from(crypto::random_base64url(16)),
                ],
            );
            loop {
                match input.read_event(131_072, &mut fragments) {
                    Ok(Some(Event::Ping(payload))) => {
                        ws.send_pong(&payload);
                    }
                    Ok(Some(Event::Pong(_))) => {
                        ws.mark_alive(current_ms() as u64);
                    }
                    Ok(Some(Event::Close(payload))) => {
                        ws.echo_close(&payload);
                        break;
                    }
                    Ok(Some(Event::Message { data, binary })) => {
                        if !binary {
                            ws.terminate();
                            break;
                        }
                        let result = {
                            let mut state = context
                                .state
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            host_message(&mut state, &context.config, &hid, &ws, &data)
                        };
                        if result.is_err() {
                            ws.terminate();
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(ReadError::Protocol(code)) => {
                        ws.close(code);
                        break;
                    }
                    Err(ReadError::TooLarge) => {
                        ws.close(1009);
                        break;
                    }
                    Err(ReadError::Io(_)) => break,
                }
            }
        } else if let Some((hid, sid)) = attachment.clone() {
            loop {
                match input.read_event(262_144, &mut fragments) {
                    Ok(Some(Event::Ping(payload))) => {
                        ws.send_pong(&payload);
                    }
                    Ok(Some(Event::Pong(_))) => {
                        ws.mark_alive(current_ms() as u64);
                    }
                    Ok(Some(Event::Close(payload))) => {
                        ws.echo_close(&payload);
                        break;
                    }
                    Ok(Some(Event::Message { data, binary })) => {
                        let result = if binary {
                            let mut state = context
                                .state
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            forward_frames(&mut state, &hid, sid, &data)
                        } else {
                            Err(())
                        };
                        if result.is_err() {
                            let mut state = context
                                .state
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            finish_owned_stream(&mut state, &hid, sid, ws_id, true);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(ReadError::Protocol(code)) => {
                        ws.close(code);
                        break;
                    }
                    Err(ReadError::TooLarge) => {
                        ws.close(1009);
                        break;
                    }
                    Err(ReadError::Io(_)) => break,
                }
            }
        }
    }
    {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.peers.remove(&ws_id);
        if ws.finish_auth_pending() {
            state.pending = state.pending.saturating_sub(1);
        }
        if let Some(hid) = host_id {
            let current = state
                .hosts
                .get(&hid)
                .is_some_and(|host| host.ws.id == ws_id);
            if current {
                if let Some(host) = state.hosts.remove(&hid) {
                    cleanup_host(&mut state, host);
                }
            }
        }
        if let Some((hid, sid)) = attachment {
            finish_owned_stream(&mut state, &hid, sid, ws_id, true);
        }
    }
    if !ws.close_sent() {
        ws.terminate();
    }
}

fn mobile_attach(
    state: &mut State,
    info: &Verified,
    ws: &Arc<WsConn>,
) -> Result<(String, u64, bool), ()> {
    let State {
        hosts,
        attachments,
        videos,
        controls,
        next_stream_id,
        ..
    } = state;
    let frames = info.path == "v2/frames";
    let host_id = info.host_id.clone().ok_or(())?;
    if info.cookie.is_empty() {
        return Err(());
    }
    let host = hosts.get_mut(&host_id).ok_or(())?;
    if !host.ws.is_open() {
        return Err(());
    }
    let same: Vec<(String, bool, bool)> = host
        .streams
        .values()
        .filter(|stream| stream.p == info.p && stream.has_phone())
        .map(|stream| (stream.path.clone(), stream.has_token(), stream.ready))
        .collect();
    if same.iter().any(|(path, _, _)| *path == info.path) {
        return Err(());
    }
    if frames {
        let control_ready = same
            .iter()
            .any(|(_, has_token, ready)| !has_token && *ready);
        if host.video || *videos >= 4 || !control_ready {
            return Err(());
        }
    } else {
        let host_controls = host
            .streams
            .values()
            .filter(|stream| stream.has_phone() && !stream.has_token())
            .count();
        if *controls >= 32 || host_controls >= 4 {
            return Err(());
        }
    }
    let Some(id) = alloc_stream_id(next_stream_id) else {
        return Err(());
    };
    let token = if frames {
        Some(crypto::random_base64url(32))
    } else {
        None
    };
    let deadline = Instant::now()
        + if frames {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(5)
        };
    let kind = match &token {
        Some(token) => StreamKind::Frames {
            phone: ws.clone(),
            token: token.clone(),
            frame: None,
        },
        None => StreamKind::Control { phone: ws.clone() },
    };
    host.streams.insert(
        id,
        Stream {
            p: info.p.clone(),
            path: info.path.clone(),
            name: info.name.clone(),
            kind,
            deadline: Some(deadline),
            ready: false,
        },
    );
    let host_ws = host.ws.clone();
    if let Some(token) = token {
        *videos += 1;
        host.video = true;
        attachments.insert(token.clone(), (host_id.clone(), id));
        record_values(
            &host_ws,
            vec![
                Json::from("open"),
                Json::Int(id as i64),
                Json::from(info.p.as_str()),
                Json::from(info.path.as_str()),
                Json::from(info.cookie.as_str()),
                Json::from(token),
            ],
        );
    } else {
        *controls += 1;
        record_values(
            &host_ws,
            vec![
                Json::from("open"),
                Json::Int(id as i64),
                Json::from(info.p.as_str()),
                Json::from(info.path.as_str()),
                Json::from(info.cookie.as_str()),
                Json::Null,
            ],
        );
    }
    Ok((host_id, id, frames))
}

fn mobile_message(
    state: &mut State,
    host_id: &str,
    stream_id: u64,
    frames: bool,
    binary: bool,
    data: &[u8],
) -> bool {
    if !binary {
        return false;
    }
    let p = match state
        .hosts
        .get(host_id)
        .and_then(|host| host.streams.get(&stream_id))
    {
        Some(stream) if stream.ready => {
            let kind_ok = if frames {
                matches!(stream.kind, StreamKind::Frames { .. })
            } else {
                matches!(stream.kind, StreamKind::Control { .. })
            };
            if kind_ok {
                stream.p.clone()
            } else {
                return false;
            }
        }
        _ => return false,
    };
    if state
        .rate(
            current_ms(),
            &format!("control{stream_id}:{p}"),
            60.0,
            120.0,
        )
        .is_err()
    {
        return false;
    }
    if frames {
        let frame = state
            .hosts
            .get(host_id)
            .and_then(|host| host.streams.get(&stream_id))
            .and_then(|stream| match &stream.kind {
                StreamKind::Frames { frame, .. } => frame.clone(),
                _ => None,
            });
        let Some(frame) = frame else {
            return false;
        };
        frame.send_binary(data);
    } else {
        let Some(host_ws) = state.hosts.get(host_id).map(|host| host.ws.clone()) else {
            return false;
        };
        record_data(&host_ws, stream_id, &crypto::base64url_encode(data));
    }
    true
}

fn run_mobile(
    context: Arc<Context>,
    ws: Arc<WsConn>,
    mut input: ws::Input,
    info: Verified,
    ws_id: u64,
) {
    let attached = {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        mobile_attach(&mut state, &info, &ws)
    };
    let Ok((host_id, stream_id, frames)) = attached else {
        {
            let mut state = context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.peers.remove(&ws_id);
        }
        ws.terminate();
        return;
    };
    let mut fragments = FragState::default();
    loop {
        match input.read_event(12_288, &mut fragments) {
            Ok(Some(Event::Ping(payload))) => {
                ws.send_pong(&payload);
            }
            Ok(Some(Event::Pong(_))) => {
                ws.mark_alive(current_ms() as u64);
            }
            Ok(Some(Event::Close(payload))) => {
                ws.echo_close(&payload);
                break;
            }
            Ok(Some(Event::Message { data, binary })) => {
                let ok = {
                    let mut state = context
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    mobile_message(&mut state, &host_id, stream_id, frames, binary, &data)
                };
                if !ok {
                    let mut state = context
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    finish_owned_stream(&mut state, &host_id, stream_id, ws_id, true);
                    break;
                }
            }
            Ok(None) => break,
            Err(ReadError::Protocol(code)) => {
                ws.close(code);
                break;
            }
            Err(ReadError::TooLarge) => {
                ws.close(1009);
                break;
            }
            Err(ReadError::Io(_)) => break,
        }
    }
    {
        let mut state = context
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.peers.remove(&ws_id);
        finish_owned_stream(&mut state, &host_id, stream_id, ws_id, true);
    }
    if !ws.close_sent() {
        ws.terminate();
    }
}

fn forward_frames(state: &mut State, host_id: &str, stream_id: u64, data: &[u8]) -> Result<(), ()> {
    let State { hosts, .. } = state;
    let host = hosts.get_mut(host_id).ok_or(())?;
    let stream = host.streams.get_mut(&stream_id).ok_or(())?;
    if !matches!(stream.kind, StreamKind::Frames { .. }) {
        return Err(());
    }
    if !stream.ready {
        if data.len() != 16 {
            return Err(());
        }
        stream.deadline = None;
        stream.ready = true;
    } else if data.len() > 262_144 {
        return Err(());
    }
    let phone = match &stream.kind {
        StreamKind::Frames { phone, .. } => phone.clone(),
        _ => return Err(()),
    };
    let _ = phone.send_media(data);
    Ok(())
}

fn host_message(
    state: &mut State,
    config: &Config,
    host_id: &str,
    ws: &Arc<WsConn>,
    payload: &[u8],
) -> Result<(), ()> {
    let parsed = Json::parse_lossy(payload).map_err(|_| ())?;
    let arr = match &parsed {
        Json::Array(items) => items,
        _ => return Err(()),
    };
    let op = arr.first().and_then(Json::as_str);
    match op {
        Some("turn") => {
            let id_json = arr.get(1).cloned().unwrap_or(Json::Null);
            let pair = (|| -> Result<Vec<Json>, CheckError> {
                let id_str = match arr.get(1) {
                    Some(Json::Str(text)) if decode_wire(text, Some(16)).is_ok() => text.clone(),
                    _ => return Err(CheckError::Invalid),
                };
                state.rate(current_ms(), &format!("turn:{host_id}"), 12.0 / 60.0, 6.0)?;
                let now_ms = current_ms();
                let host = state.hosts.get_mut(host_id).ok_or(CheckError::Invalid)?;
                let slot_value = arr
                    .get(2)
                    .and_then(Json::as_str)
                    .ok_or(CheckError::Invalid)?;
                let end = host
                    .slots
                    .get(slot_value)
                    .copied()
                    .ok_or(CheckError::Invalid)?;
                if end <= now_ms {
                    return Err(CheckError::Invalid);
                }
                let timestamp = arr
                    .get(3)
                    .and_then(Json::as_integer)
                    .ok_or(CheckError::Invalid)?;
                let now_seconds = now_ms as f64 / 1000.0;
                if ((timestamp as f64) - now_seconds).abs() >= 30.0 {
                    return Err(CheckError::Invalid);
                }
                if host.nonces.contains_key(&id_str) {
                    return Err(CheckError::Invalid);
                }
                host.nonces.retain(|_, until| *until >= now_ms);
                host.nonces.insert(id_str, now_ms + 61000);
                Ok(vec![
                    Json::Array(issue_turn(config)),
                    Json::Array(issue_turn(config)),
                ])
            })();
            let pair =
                pair.unwrap_or_else(|_| vec![Json::Array(Vec::new()), Json::Array(Vec::new())]);
            record_values(ws, vec![Json::from("turn"), id_json, Json::Array(pair)]);
            Ok(())
        }
        Some("bind") => {
            let id_str = match arr.get(1) {
                Some(Json::Str(text)) if decode_wire(text, Some(16)).is_ok() => text.clone(),
                _ => return Err(()),
            };
            let value = arr.get(2).and_then(Json::as_integer).ok_or(())?;
            if !(1..=28800).contains(&value) {
                return Err(());
            }
            let can_bind = {
                let host = state.hosts.get(host_id).ok_or(())?;
                host.slots.contains_key(&id_str) || host.slots.len() < 10
            };
            if !can_bind {
                return Err(());
            }
            revoked_remove(&mut state.revoked, &format!("{host_id}{id_str}"));
            let expiry = current_ms() + value * 1000;
            let host = state.hosts.get_mut(host_id).ok_or(())?;
            host.slots.insert(id_str.clone(), expiry);
            let host_ws = host.ws.clone();
            record_values(&host_ws, vec![Json::from("bound"), Json::from(id_str)]);
            Ok(())
        }
        Some("unbind") => {
            if let Some(id) = arr.get(1).and_then(Json::as_str) {
                let existed = state
                    .hosts
                    .get(host_id)
                    .is_some_and(|host| host.slots.contains_key(id));
                if existed {
                    if state.revoked.len() >= 1024 {
                        state.revoked.remove(0);
                    }
                    revoked_set(
                        &mut state.revoked,
                        format!("{host_id}{id}"),
                        current_ms() + 86_400_000,
                    );
                }
                unbind(state, host_id, id);
            }
            Ok(())
        }
        _ => {
            let Some(stream_id) = arr
                .get(1)
                .and_then(Json::as_integer)
                .filter(|value| *value > 0)
                .and_then(|value| u64::try_from(value).ok())
            else {
                return Ok(());
            };
            let metadata = state
                .hosts
                .get(host_id)
                .and_then(|host| host.streams.get(&stream_id))
                .map(|stream| {
                    let slot = match &stream.kind {
                        StreamKind::Http(slot) => Some(slot.clone()),
                        _ => None,
                    };
                    (
                        slot.is_some(),
                        stream.has_token(),
                        stream.path.clone(),
                        stream.name.clone(),
                        stream.p.clone(),
                        slot,
                    )
                });
            let Some((is_http, has_token, path, name, slot_name, http_slot)) = metadata else {
                return Ok(());
            };
            if op == Some("close") {
                finish_stream(state, host_id, stream_id, false);
                return Ok(());
            }
            if is_http {
                let slot = http_slot.ok_or(())?;
                if op != Some("result") {
                    return Err(());
                }
                let status_value = arr.get(2).and_then(Json::as_f64).ok_or(())?;
                let status = ALLOWED_RESULT_STATUS
                    .iter()
                    .copied()
                    .find(|value| f64::from(*value) == status_value)
                    .ok_or(())?;
                let data = json_bytes(arr.get(3), None).map_err(|_| ())?;
                if data.len() > 32768 {
                    return Err(());
                }
                let mut set_cookie = None;
                let cookie_value = arr.get(4);
                match cookie_value {
                    Some(Json::Str(value))
                        if value.is_empty() && path == "v2/session" && status == 403 =>
                    {
                        set_cookie = Some(session_cookie(&name, "", 0));
                    }
                    Some(Json::Str(value)) if path == "v2/pair" && status == 200 => {
                        decode_wire(value, Some(71)).map_err(|_| ())?;
                        set_cookie = Some(session_cookie(
                            &name,
                            &format!("{slot_name}.{value}"),
                            34_560_000,
                        ));
                    }
                    Some(value) if value.truthy() || value.as_str().is_some() => {
                        return Err(());
                    }
                    _ => {}
                }
                slot.set(Reply {
                    status,
                    body: data,
                    content_type: "application/octet-stream",
                    set_cookie,
                    immutable: false,
                    authorization: None,
                });
                finish_stream(state, host_id, stream_id, false);
                return Ok(());
            }
            if has_token || op != Some("data") {
                return Err(());
            }
            let value = json_bytes(arr.get(2), None).map_err(|_| ())?;
            let State { hosts, .. } = state;
            let host = hosts.get_mut(host_id).ok_or(())?;
            let stream = host.streams.get_mut(&stream_id).ok_or(())?;
            let is_frames = matches!(stream.kind, StreamKind::Frames { .. });
            if !is_frames && !matches!(stream.kind, StreamKind::Control { .. }) {
                return Err(());
            }
            if !stream.ready {
                if value.len() != 16 {
                    return Err(());
                }
                stream.deadline = None;
                stream.ready = true;
            } else {
                let limit = if is_frames { 262_144 } else { 32_768 };
                if value.len() > limit {
                    return Err(());
                }
            }
            let phone = match &stream.kind {
                StreamKind::Control { phone } => phone.clone(),
                StreamKind::Frames { phone, .. } => phone.clone(),
                StreamKind::Http(_) => return Err(()),
            };
            let _ = phone.send_binary(&value);
            Ok(())
        }
    }
}

fn issue_turn(config: &Config) -> Vec<Json> {
    let mut secret = config.turn_secret.clone().filter(|value| !value.is_empty());
    if secret.is_none() {
        if let Ok(text) = fs::read_to_string("/etc/turnserver/secret") {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                secret = Some(trimmed.to_owned());
            }
        }
    }
    let Some(secret) = secret else {
        return Vec::new();
    };
    let now_seconds = current_ms() / 1000;
    let username = format!("{}:{}", now_seconds + 600, crypto::random_base64url(16));
    let credential =
        crypto::base64_encode(&crypto::hmac_sha1(secret.as_bytes(), username.as_bytes()));
    let mut urls = vec![
        Json::Str(format!(
            "turn:{}:3478?transport=udp",
            config.origin_hostname
        )),
        Json::Str(format!(
            "turn:{}:3478?transport=tcp",
            config.origin_hostname
        )),
    ];
    if config.turn_tls {
        urls.push(Json::Str(format!(
            "turns:{}:5349?transport=tcp",
            config.origin_hostname
        )));
    }
    let mut entry = Json::Object(Vec::new());
    entry.set("urls", Json::Array(urls));
    entry.set("username", Json::Str(username));
    entry.set("credential", Json::Str(credential));
    vec![entry]
}

fn ticker_loop(context: Arc<Context>, shutdown: Arc<AtomicBool>) {
    let mut next_housekeeping = Instant::now() + Duration::from_secs(2);
    while !shutdown.load(Ordering::Acquire) {
        let now = Instant::now();
        {
            let mut state = context
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let expired_streams: Vec<(String, u64)> = state
                .hosts
                .iter()
                .flat_map(|(host_id, host)| {
                    host.streams
                        .iter()
                        .filter(|(_, stream)| {
                            stream.deadline.is_some_and(|deadline| now >= deadline)
                        })
                        .map(|(stream_id, _)| (host_id.clone(), *stream_id))
                })
                .collect();
            for (host_id, stream_id) in expired_streams {
                finish_stream(&mut state, &host_id, stream_id, true);
            }
            let expired_auth: Vec<Arc<WsConn>> = state
                .peers
                .values()
                .filter(|ws| ws.auth_expired(now))
                .cloned()
                .collect();
            for ws in expired_auth {
                if ws.finish_auth_pending() {
                    state.pending = state.pending.saturating_sub(1);
                }
                ws.terminate();
            }
            let expired_close: Vec<Arc<WsConn>> = state
                .peers
                .values()
                .filter(|ws| ws.close_expired(now))
                .cloned()
                .collect();
            for ws in expired_close {
                ws.terminate();
            }
            if now >= next_housekeeping {
                while next_housekeeping <= now {
                    next_housekeeping += Duration::from_secs(2);
                }
                let now_ms = current_ms();
                state
                    .rates
                    .retain(|_, bucket| now_ms.saturating_sub(bucket.time) <= 60_000);
                let expired_slots: Vec<(String, String)> = state
                    .hosts
                    .iter()
                    .flat_map(|(host_id, host)| {
                        host.slots
                            .iter()
                            .filter(|(_, expiry)| now_ms >= **expiry)
                            .map(|(slot, _)| (host_id.clone(), slot.clone()))
                    })
                    .collect();
                for (host_id, slot) in expired_slots {
                    unbind(&mut state, &host_id, &slot);
                }
                let peers: Vec<(Arc<WsConn>, bool)> = state
                    .peers
                    .values()
                    .map(|ws| (ws.clone(), ws.alive_expired(now_ms as u64, 5500)))
                    .collect();
                for (ws, expired) in peers {
                    if expired {
                        ws.terminate();
                    } else if ws.is_open() {
                        ws.send_ping();
                    }
                }
            }
        }
        #[cfg(unix)]
        if unix_signal::RELOAD.swap(false, Ordering::AcqRel) {
            reload_registry(&context);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn reload_registry(context: &Context) {
    let Ok(next) = load_registry(&context.config.hosts_path) else {
        return;
    };
    let mut state = context
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let changed: Vec<Arc<WsConn>> = state
        .hosts
        .iter()
        .filter(|(id, _)| next.get(*id) != state.allowed.get(*id))
        .map(|(_, host)| host.ws.clone())
        .collect();
    state.allowed = next;
    drop(state);
    for ws in changed {
        ws.terminate();
    }
}

#[cfg(unix)]
mod unix_signal {
    use std::sync::atomic::{AtomicBool, Ordering};

    pub static RELOAD: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_hup(_: i32) {
        RELOAD.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }

    pub fn install() -> Result<(), String> {
        // SAFETY: the handler only stores to an atomic and the signal number is
        // the platform's SIGHUP constant on the supported Unix targets.
        let previous = unsafe { signal(1, handle_hup) };
        if previous == usize::MAX {
            Err(format!(
                "failed to install SIGHUP handler: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(unix)]
pub fn install_sighup() -> Result<(), String> {
    unix_signal::install()
}

#[cfg(not(unix))]
pub fn install_sighup() -> Result<(), String> {
    Ok(())
}
