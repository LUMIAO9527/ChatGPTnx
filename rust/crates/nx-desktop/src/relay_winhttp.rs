use std::collections::BTreeMap;
use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use nx_providers::proxy::{self, ConnectTunnel, Route};
use nx_vault::json::Json;

use crate::relay_client::{authority, Wire};

use crate::remote_media_channel::{ChannelLease, DeliveryPermit};

pub(crate) fn probe(
    origin: &str,
    identity: Option<&crate::relay_client::RelayIdentity>,
) -> Result<(), &'static str> {
    use crate::relay_client::{encode, Client, FileCounters};
    let mut wire = Wss::connect(origin).map_err(|error| match error.kind() {
        io::ErrorKind::InvalidData => "检查 WSS 转发与子协议",
        _ => "检查公网地址、证书与端口",
    })?;
    if let Some(id) = identity {
        if id.origin != origin {
            return Err("电脑登记地址不匹配");
        }
        let mut client = Client::new(
            origin.into(),
            id.host.clone(),
            FileCounters(Default::default()),
        );
        client
            .authenticate(&mut wire, &encode(&id.secret))
            .map_err(|_| "中继未确认电脑登记")?;
    }
    Ok(())
}

#[test]
#[ignore = "requires explicit local deployment and matching protected credential"]
fn registered_relay_live() {
    use crate::relay_client::{legacy_relay, load_identity};
    let root = std::path::PathBuf::from(std::env::var_os("NX_RELAY_FIXTURE_DATA").unwrap());
    let (origin, _) = legacy_relay(&root).expect("registered legacy origin");
    assert!(origin == std::env::var("NX_RELAY_FIXTURE_ORIGIN").unwrap());
    let id = load_identity(&root, &origin).unwrap();
    probe(&origin, Some(&id)).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let mut task = RelayTask::start(origin, id.host, id.secret, Default::default()).unwrap();
    let next = |task: &RelayTask| {
        let until = std::time::Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(row) = task.receive() {
                return row;
            }
            assert!(
                task.alive() && std::time::Instant::now() < until,
                "relay response unavailable"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    task.client.ready(&next(&task)).unwrap();
    let mut mobile = crate::mobile_http::Mobile::new(crate::relay_client::entropy().unwrap());
    mobile.enabled = true;
    task.pair(&mut mobile, 100).unwrap();
    let (name, card) = task.pair_ack.take().unwrap();
    let ack = next(&task);
    let fields = ack.as_array().unwrap();
    assert!(fields[0].as_str() == Some("bound") && fields[1].as_str() == Some(&name));
    assert!(card
        .str_at("qr")
        .unwrap()
        .starts_with("data:image/svg+xml;base64,"));
    let unbind = task.client.unbind(&name);
    assert!(task.send(unbind));
    std::thread::sleep(Duration::from_millis(200));
}

struct Outbound {
    record: Json,
    permit: Option<DeliveryPermit>,
}

pub(crate) struct QueuedFrame {
    pub(crate) raw: Vec<u8>,
    pub(crate) permit: DeliveryPermit,
}

struct FrameRoute {
    output: mpsc::SyncSender<QueuedFrame>,
    live: Arc<ChannelLease>,
}

impl Drop for FrameRoute {
    fn drop(&mut self) {
        self.live.revoke();
    }
}

const QUEUE_CAPACITY: usize = 16;
const WRITER_STOP_POLL: Duration = Duration::from_millis(50);
const BACKPRESSURE_SLEEP_MS: u64 = 10;

pub(crate) struct RelayTask {
    pub client: crate::relay_client::Client<crate::relay_client::FileCounters>,
    pub origin: String,
    host: String,
    inbox: std::sync::mpsc::Receiver<Json>,
    outbox: std::sync::mpsc::SyncSender<Outbound>,
    alive: Arc<ChannelLease>,
    pub pair_ack: Option<(String, Json)>,
    renewals: std::collections::BTreeMap<String, u64>,
}

impl RelayTask {
    #[cfg(test)]
    pub(crate) fn test_link(
        origin: &str,
        host: &str,
    ) -> (
        Self,
        mpsc::SyncSender<Json>,
        impl Fn(Duration) -> (Json, Option<DeliveryPermit>),
    ) {
        use crate::relay_client::{Client, FileCounters};

        let (inbound, inbox) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (outbox, outbound) = mpsc::sync_channel::<Outbound>(QUEUE_CAPACITY);
        let link = Self {
            client: Client::new(origin.into(), host.into(), FileCounters(Default::default())),
            origin: origin.into(),
            host: host.into(),
            inbox,
            outbox,
            alive: Arc::new(ChannelLease::new()),
            pair_ack: None,
            renewals: BTreeMap::new(),
        };
        (link, inbound, move |timeout| {
            let message = outbound
                .recv_timeout(timeout)
                .expect("timed out waiting for background relay output");
            (message.record, message.permit)
        })
    }

    pub fn start(
        origin: String,
        host: String,
        credential: [u8; 32],
        counters: std::path::PathBuf,
    ) -> io::Result<Self> {
        use crate::relay_client::{encode, Client, FileCounters};
        use std::sync::mpsc;
        let client = Client::new(origin.clone(), host.clone(), FileCounters(counters));
        let auth = client.auth(&encode(&credential));
        let (to_worker, outbound) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (inbound, to_service) = mpsc::sync_channel(QUEUE_CAPACITY);
        let alive = Arc::new(ChannelLease::new());
        let worker_alive = alive.clone();
        let endpoint = origin.clone();
        std::thread::Builder::new()
            .name("nx-relay-wss".into())
            .spawn(move || {
                let _guard = WorkerAlive(worker_alive.clone());
                let _ = run_worker(&endpoint, &auth, &worker_alive, inbound, outbound);
            })?;
        Ok(Self {
            client,
            origin,
            host,
            inbox: to_service,
            outbox: to_worker,
            alive,
            pair_ack: None,
            renewals: std::collections::BTreeMap::new(),
        })
    }

    pub fn alive(&self) -> bool {
        self.alive.live()
    }
    pub fn receive(&self) -> Option<Json> {
        self.inbox.try_recv().ok()
    }
    pub fn send(&self, record: Json) -> bool {
        self.outbox
            .try_send(Outbound {
                record,
                permit: None,
            })
            .is_ok()
    }

    pub fn poll_media(&mut self) -> bool {
        let outbox = &self.outbox;
        self.client
            .poll_media(|record, permit| {
                outbox
                    .try_send(Outbound { record, permit })
                    .map_err(|_| io::ErrorKind::WouldBlock.into())
            })
            .is_ok()
    }

    pub fn pair(
        &mut self,
        mobile: &mut crate::mobile_http::Mobile,
        now: u64,
    ) -> Result<(), crate::relay_client::Rejected> {
        use crate::relay_client::{encode, entropy, Rejected, Slot};
        if self.renewals.len() >= 10 {
            return Err(Rejected);
        }
        let name = encode(&entropy::<16>()?);
        let key = entropy::<32>()?;
        let slot = Slot::new(&self.origin, &self.host, &name, key, entropy::<32>()?)?;
        let base = slot.base().to_owned();
        let record = self.client.bind(slot, 120)?;
        if !self.send(record) {
            return Err(Rejected);
        }
        self.renewals.insert(name.clone(), now.saturating_add(120));
        let ticket = mobile
            .issue(
                crate::mobile_http::Mode::Relay,
                &self.origin,
                Some(name.clone()),
                now,
            )
            .ok_or(Rejected)?;
        let url = format!("{base}#pair={ticket}&k={}", encode(&key));
        let qr = crate::relay_client::pairing_qr(&url).ok_or(Rejected)?;
        self.pair_ack = Some((
            name,
            Json::object([
                ("mode", Json::from("relay")),
                ("url", Json::from(url)),
                ("qr", Json::from(qr)),
                ("expiresAt", Json::Int(now.saturating_add(120) as i64)),
            ]),
        ));
        Ok(())
    }

    pub fn restore_devices(&mut self, mobile: &crate::mobile_http::Mobile, now: u64) -> bool {
        let Ok(records) = self.client.restored_bindings(mobile, now) else {
            return false;
        };
        for (name, end, record) in records {
            if !self.send(record) {
                return false;
            }
            self.renewals.insert(name, end);
        }
        true
    }

    pub fn sync_slots(&mut self, mobile: &crate::mobile_http::Mobile, now: u64) -> bool {
        let mut outbound = Vec::new();
        self.renewals.retain(|slot, bound| {
            let Some(end) = mobile.relay_deadline(slot).filter(|end| *end > now) else {
                outbound.push(self.client.unbind(slot));
                return false;
            };
            let ttl = end.saturating_sub(now).min(28800);
            if bound.saturating_sub(now) <= (ttl / 2).min(600) && now.saturating_add(ttl) > *bound {
                *bound = now.saturating_add(ttl);
                outbound.push(Json::Array(vec![
                    Json::from("bind"),
                    Json::from(slot.as_str()),
                    Json::Int(ttl as i64),
                ]));
            }
            true
        });
        outbound.into_iter().all(|record| self.send(record))
    }
}

struct WorkerAlive(Arc<ChannelLease>);
impl Drop for WorkerAlive {
    fn drop(&mut self) {
        self.0.revoke();
    }
}
impl Drop for RelayTask {
    fn drop(&mut self) {
        self.alive.revoke();
    }
}

fn run_worker(
    origin: &str,
    auth: &Json,
    alive: &Arc<ChannelLease>,
    inbound: std::sync::mpsc::SyncSender<Json>,
    outbound: std::sync::mpsc::Receiver<Outbound>,
) -> io::Result<()> {
    let mut wire = Wss::connect(origin)?;
    wire.send(auth)?;
    let socket = &wire.socket;
    let pending = &mut wire.pending;
    run_control(
        origin,
        alive,
        &inbound,
        outbound,
        |record| socket.send_binary(&record.to_bytes().map_err(io::Error::other)?),
        || receive_record(socket, pending),
        || socket.shutdown(),
    )
}

fn run_control(
    origin: &str,
    alive: &Arc<ChannelLease>,
    inbound: &mpsc::SyncSender<Json>,
    outbound: mpsc::Receiver<Outbound>,
    send: impl FnMut(&Json) -> io::Result<()> + Send,
    mut recv: impl FnMut() -> io::Result<Option<Json>>,
    shutdown: impl FnOnce() + Send,
) -> io::Result<()> {
    let frame_channels = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        let frames = &frame_channels;
        let writer = std::thread::Builder::new()
            .name("nx-relay-writer".into())
            .spawn_scoped(scope, move || {
                let result = write_outbound(origin, alive, &outbound, inbound, frames, send);
                alive.revoke();
                shutdown();
                result
            })?;
        let result = read_inbound(alive, inbound, frames, &mut recv);
        alive.revoke();
        let write_result = writer
            .join()
            .map_err(|_| io::Error::other("relay writer panicked"))?;
        result.and(write_result)
    })
}

type FrameChannels = Mutex<BTreeMap<i64, FrameRoute>>;

fn read_inbound(
    alive: &Arc<ChannelLease>,
    inbound: &mpsc::SyncSender<Json>,
    frame_channels: &FrameChannels,
    mut recv: impl FnMut() -> io::Result<Option<Json>>,
) -> io::Result<()> {
    while alive.live() {
        match recv() {
            Ok(Some(record)) => {
                close_frame_channel(frame_channels, &record)?;
                if !enqueue_inbound(inbound, record, || alive.live()) {
                    break;
                }
            }
            Ok(None) => break,
            Err(error) if error.raw_os_error() == Some(12002) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn write_outbound(
    origin: &str,
    alive: &Arc<ChannelLease>,
    outbound: &mpsc::Receiver<Outbound>,
    inbound: &mpsc::SyncSender<Json>,
    frame_channels: &FrameChannels,
    mut send: impl FnMut(&Json) -> io::Result<()>,
) -> io::Result<()> {
    while alive.live() {
        let Outbound { record, permit } = match outbound.recv_timeout(WRITER_STOP_POLL) {
            Ok(record) if alive.live() => record,
            Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        };
        if let Some([op, id, token, nonce]) = record.as_array() {
            if op.as_str() == Some("attach-frame") {
                let id = id.as_i64().ok_or(io::ErrorKind::InvalidData)?;
                let token = token.as_str().ok_or(io::ErrorKind::InvalidData)?;
                let nonce = nonce.as_str().ok_or(io::ErrorKind::InvalidData)?;
                frame_channels.lock().unwrap().insert(
                    id,
                    start_frames(origin, alive.clone(), inbound.clone(), id, token, nonce)?,
                );
                continue;
            }
        }
        if let Some([op, id, payload]) = record.as_array() {
            if op.as_str() == Some("frame-data") {
                let id = id.as_i64().ok_or(io::ErrorKind::InvalidData)?;
                let raw = nx_vault::base64::decode_url(
                    payload.as_str().ok_or(io::ErrorKind::InvalidData)?,
                )
                .map_err(|_| io::ErrorKind::InvalidData)?;
                let permit = permit.ok_or(io::ErrorKind::InvalidData)?;
                let mut channels = frame_channels.lock().unwrap();
                if channels.get(&id).is_some_and(|route| {
                    route.output.try_send(QueuedFrame { raw, permit }).is_err()
                }) {
                    channels.remove(&id);
                    drop(channels);
                    let close = Json::Array(vec![Json::from("close"), Json::Int(id)]);
                    send(&close)?;
                    if !enqueue_inbound(inbound, close, || alive.live()) {
                        break;
                    }
                }
                continue;
            }
        }
        close_frame_channel(frame_channels, &record)?;
        send(&record)?;
    }
    Ok(())
}

fn close_frame_channel(frame_channels: &FrameChannels, record: &Json) -> io::Result<()> {
    if let Some([op, id]) = record.as_array() {
        if op.as_str() == Some("close") {
            let id = id.as_i64().ok_or(io::ErrorKind::InvalidData)?;
            frame_channels.lock().unwrap().remove(&id);
        }
    }
    Ok(())
}

fn enqueue_inbound(
    inbound: &std::sync::mpsc::SyncSender<Json>,
    record: Json,
    keep_alive: impl Fn() -> bool,
) -> bool {
    use std::sync::mpsc::TrySendError;
    let mut record = record;
    loop {
        if !keep_alive() {
            return false;
        }
        match inbound.try_send(record) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(returned)) => {
                record = returned;
                std::thread::sleep(std::time::Duration::from_millis(BACKPRESSURE_SLEEP_MS));
            }
        }
    }
}

fn start_frames(
    origin: &str,
    carrier: Arc<ChannelLease>,
    inbound: std::sync::mpsc::SyncSender<Json>,
    id: i64,
    token: &str,
    nonce: &str,
) -> io::Result<FrameRoute> {
    use crate::relay_client::encode;
    let (output, outgoing) = mpsc::sync_channel::<QueuedFrame>(1);
    let live_route = std::sync::Arc::new(ChannelLease::new());
    let worker_route = live_route.clone();
    let attach = Json::Array(vec![Json::from("attach"), Json::from(token)]);
    let nonce = nx_vault::base64::decode_url(nonce).map_err(io::Error::other)?;
    let origin = origin.to_owned();
    std::thread::Builder::new()
        .name("nx-relay-frames".into())
        .spawn(move || {
            let run = || -> io::Result<()> {
                let wire = media_socket::MediaWss::connect(&origin)?;
                let socket = &wire.socket;
                let live = || carrier.live() && worker_route.live();
                if !carrier.live() || !worker_route.live() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                socket.send_binary(&attach.to_bytes().map_err(io::Error::other)?, None, live)?;
                if !carrier.live() || !worker_route.live() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                socket.send_binary(&nonce, None, live)?;
                std::thread::scope(|scope| {
                    let route = &worker_route;
                    let carrier = &carrier;
                    let writer = scope.spawn(move || {
                        write_frames(carrier, route, &outgoing, |commit, raw| {
                            socket.send_binary(raw, Some(commit), || carrier.live() && route.live())
                        });
                        route.revoke();
                        socket.abort();
                    });
                    let mut pending = Vec::new();
                    while carrier.live() && worker_route.live() {
                        match socket.receive_binary(&mut pending, live) {
                            Ok(Some(raw)) => {
                                let record = Json::Array(vec![
                                    Json::from("data"),
                                    Json::Int(id),
                                    Json::from(encode(&raw)),
                                ]);
                                if !enqueue_inbound(&inbound, record, || {
                                    carrier.live() && worker_route.live()
                                }) {
                                    break;
                                }
                            }
                            Err(error) if error.raw_os_error() == Some(12002) => {}
                            _ => break,
                        }
                    }
                    worker_route.revoke();
                    writer
                        .join()
                        .map_err(|_| io::Error::other("frame writer panicked"))
                })
            };
            let _ = run();
            let _ = inbound.try_send(Json::Array(vec![Json::from("close"), Json::Int(id)]));
        })?;
    Ok(FrameRoute {
        output,
        live: live_route,
    })
}

mod media_socket;

pub(crate) fn write_frames(
    carrier: &ChannelLease,
    route: &ChannelLease,
    outgoing: &mpsc::Receiver<QueuedFrame>,
    mut send: impl FnMut(&crate::remote_media_channel::MediaCommit<'_>, &[u8]) -> io::Result<()>,
) {
    while carrier.live() && route.live() {
        match outgoing.recv_timeout(WRITER_STOP_POLL) {
            Ok(frame) => {
                if let Err(error) = frame
                    .permit
                    .write_on(Some((carrier, route)), |commit| send(commit, &frame.raw))
                {
                    if error.kind() != io::ErrorKind::Interrupted {
                        break;
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

type Raw = *mut c_void;
const SECURE: u32 = 0x0080_0000;
const REDIRECT_POLICY: u32 = 88;
const UPGRADE_TO_WEB_SOCKET: u32 = 114;
const QUERY_STATUS_NUMBER: u32 = 19 | 0x2000_0000;
const QUERY_CUSTOM: u32 = 65535;
const BINARY_MESSAGE: u32 = 0;
const BINARY_FRAGMENT: u32 = 1;
const CLOSE_BUFFER: u32 = 4;
const LIMIT: usize = 131072;
const UPGRADE_BUDGET: Duration = Duration::from_secs(6);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpConnect(session: Raw, server: *const u16, port: u16, reserved: u32) -> Raw;
    fn WinHttpOpenRequest(
        connect: Raw,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept: *const u16,
        flags: u32,
    ) -> Raw;
    fn WinHttpSetOption(handle: Raw, option: u32, buffer: Raw, length: u32) -> i32;
    fn WinHttpSetTimeouts(handle: Raw, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpSendRequest(
        request: Raw,
        headers: *const u16,
        header_len: u32,
        body: Raw,
        body_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: Raw, reserved: Raw) -> i32;
    fn WinHttpQueryHeaders(
        request: Raw,
        level: u32,
        name: *const u16,
        buffer: Raw,
        length: *mut u32,
        index: *mut u32,
    ) -> i32;
    fn WinHttpWebSocketCompleteUpgrade(request: Raw, context: usize) -> Raw;
    fn WinHttpWebSocketSend(websocket: Raw, kind: u32, buffer: *const c_void, length: u32) -> u32;
    fn WinHttpWebSocketShutdown(
        websocket: Raw,
        status: u16,
        reason: *const c_void,
        length: u32,
    ) -> u32;
    fn WinHttpWebSocketReceive(
        websocket: Raw,
        buffer: Raw,
        length: u32,
        read: *mut u32,
        kind: *mut u32,
    ) -> u32;
    fn WinHttpCloseHandle(handle: Raw) -> i32;
}

struct Handle(Raw);
impl Handle {
    fn new(raw: Raw) -> io::Result<Self> {
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this is the uniquely owned non-null WinHTTP handle.
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}
fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub struct Wss {
    socket: WebSocket,
    _connection: Handle,
    _session: UpgradeSession,
    pending: Vec<u8>,
}
impl Wss {
    pub fn connect(origin: &str) -> io::Result<Self> {
        Self::connect_path(origin, "/_relay/host")
    }

    fn connect_path(origin: &str, path: &str) -> io::Result<Self> {
        let (host, port) = authority(origin).ok_or(io::ErrorKind::InvalidInput)?;
        let (request, connection, session) = websocket_request_at(host, port, path, 0, SECURE)?;
        // SAFETY: the live request has negotiated a WebSocket upgrade.
        let socket = WebSocket(Handle::new(unsafe {
            WinHttpWebSocketCompleteUpgrade(request.0, 0)
        })?);
        Ok(Self {
            socket,
            _connection: connection,
            _session: session,
            pending: Vec::new(),
        })
    }

    fn send_binary(&mut self, raw: &[u8]) -> io::Result<()> {
        self.socket.send_binary(raw)
    }
}

struct UpgradeSession {
    handle: Handle,
    _tunnel: Option<ConnectTunnel>,
}

struct UpgradeError {
    error: io::Error,
    connect_failed: bool,
}

impl From<io::Error> for UpgradeError {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            connect_failed: false,
        }
    }
}

impl From<io::ErrorKind> for UpgradeError {
    fn from(kind: io::ErrorKind) -> Self {
        io::Error::from(kind).into()
    }
}

fn websocket_request_at(
    host: &str,
    port: u16,
    path: &str,
    flags: u32,
    request_flags: u32,
) -> io::Result<(Handle, Handle, UpgradeSession)> {
    let scheme = if request_flags & SECURE == 0 {
        "ws"
    } else {
        "wss"
    };
    let route = proxy::detect(scheme, host, port);
    websocket_request_on(route, host, port, path, flags, request_flags)
}

fn websocket_request_on(
    route: Route,
    host: &str,
    port: u16,
    path: &str,
    flags: u32,
    request_flags: u32,
) -> io::Result<(Handle, Handle, UpgradeSession)> {
    proxy::send(route, UPGRADE_BUDGET, |route, budget| {
        let started = std::time::Instant::now();
        let tunnel = if request_flags & SECURE != 0 || route.curl_proxy().is_some() {
            ConnectTunnel::prepare(route, host, port, budget)?
        } else {
            None
        };
        let native_proxy = route.mode == proxy::Mode::Auto;
        let outcome = websocket_upgrade(
            host,
            port,
            path,
            flags,
            request_flags,
            route,
            tunnel,
            budget
                .saturating_sub(started.elapsed())
                .min(HANDSHAKE_TIMEOUT),
        );
        outcome.map_err(|error| (error.error, native_proxy && error.connect_failed))
    })
}

#[allow(clippy::too_many_arguments)]
fn websocket_upgrade(
    host: &str,
    port: u16,
    path: &str,
    flags: u32,
    request_flags: u32,
    route: &Route,
    tunnel: Option<ConnectTunnel>,
    budget: Duration,
) -> Result<(Handle, Handle, UpgradeSession), UpgradeError> {
    if budget.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let connect_budget = if route.proxied() && tunnel.is_none() {
        budget.min(Duration::from_secs(2))
    } else {
        budget
    };
    let route = tunnel.as_ref().map_or(route, ConnectTunnel::route);
    let host = wide(host);
    let agent = wide("ChatGPTnx");
    let path = wide(path);
    let verb = wide("GET");
    let protocol = wide("Sec-WebSocket-Protocol: nx.relay.v1\r\n");
    // SAFETY: strings are NUL-terminated and all handle and output buffers
    // live until their synchronous calls return.
    unsafe {
        let session = UpgradeSession {
            handle: Handle::new(proxy::open_winhttp(agent.as_ptr(), route, flags))?,
            _tunnel: tunnel,
        };
        let connect_ms = connect_budget.as_millis().max(1) as i32;
        let timeout_ms = budget.as_millis().max(1) as i32;
        check(WinHttpSetTimeouts(
            session.handle.0,
            connect_ms,
            connect_ms,
            timeout_ms,
            timeout_ms,
        ))?;
        let connection = Handle::new(WinHttpConnect(session.handle.0, host.as_ptr(), port, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            null(),
            request_flags,
        ))?;
        let mut redirect_policy = 0u32;
        check(WinHttpSetOption(
            request.0,
            REDIRECT_POLICY,
            (&mut redirect_policy as *mut u32).cast(),
            4,
        ))?;
        check(WinHttpSetOption(
            request.0,
            UPGRADE_TO_WEB_SOCKET,
            null_mut(),
            0,
        ))?;
        media_socket::perform_upgrade(&request, protocol, flags, budget, connect_budget)?;
        let mut status = 0u32;
        let mut length = 4u32;
        check(WinHttpQueryHeaders(
            request.0,
            QUERY_STATUS_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut length,
            null_mut(),
        ))?;
        if status != 101 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let name = wide("Sec-WebSocket-Protocol");
        let mut value = [0u16; 64];
        let mut length = std::mem::size_of_val(&value) as u32;
        check(WinHttpQueryHeaders(
            request.0,
            QUERY_CUSTOM,
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &mut length,
            null_mut(),
        ))?;
        if value[..length as usize / 2] != "nx.relay.v1".encode_utf16().collect::<Vec<_>>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((request, connection, session))
    }
}

struct WebSocket(Handle);

// SAFETY: WinHTTP allows one send-side and one receive-side call concurrently
// on an upgraded socket. The scoped writer owns all send-side calls during
// the receive loop and joins before the handle and its parents are dropped.
unsafe impl Sync for WebSocket {}

impl WebSocket {
    fn shutdown(&self) {
        // SAFETY: only the writer runs shutdown, after its final send. This
        // sends a close frame while the reader may still be receiving.
        unsafe { WinHttpWebSocketShutdown(self.0 .0, 1000, null(), 0) };
    }

    fn send_binary(&self, raw: &[u8]) -> io::Result<()> {
        self.send_binary_limit(raw, LIMIT)
    }

    fn send_binary_limit(&self, raw: &[u8], limit: usize) -> io::Result<()> {
        if raw.len() > limit {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: the binary slice is valid for the synchronous send.
        let result = unsafe {
            WinHttpWebSocketSend(
                self.0 .0,
                BINARY_MESSAGE,
                raw.as_ptr().cast(),
                raw.len() as u32,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(result as i32))
        }
    }
    fn receive_binary(&self, pending: &mut Vec<u8>) -> io::Result<Option<Vec<u8>>> {
        loop {
            let mut raw = [0u8; 8192];
            let (mut read, mut kind) = (0, 0);
            // SAFETY: output buffers are writable for the provided capacity.
            let result = unsafe {
                WinHttpWebSocketReceive(
                    self.0 .0,
                    raw.as_mut_ptr().cast(),
                    raw.len() as u32,
                    &mut read,
                    &mut kind,
                )
            };
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result as i32));
            }
            if kind == CLOSE_BUFFER {
                return Ok(None);
            }
            if !matches!(kind, BINARY_MESSAGE | BINARY_FRAGMENT)
                || pending.len() + read as usize > LIMIT
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            pending.extend_from_slice(&raw[..read as usize]);
            if kind == BINARY_MESSAGE {
                return Ok(Some(std::mem::take(pending)));
            }
        }
    }
}

fn receive_record(socket: &WebSocket, pending: &mut Vec<u8>) -> io::Result<Option<Json>> {
    socket
        .receive_binary(pending)?
        .map(|raw| Json::parse_bytes(&raw).map_err(io::Error::other))
        .transpose()
}

impl Wire for Wss {
    fn send(&mut self, record: &Json) -> io::Result<()> {
        self.send_binary(&record.to_bytes().map_err(io::Error::other)?)
    }

    fn recv(&mut self) -> io::Result<Option<Json>> {
        receive_record(&self.socket, &mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    fn accept_test(listener: TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
                    return stream;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("expected isolated WebSocket connection: {e}"),
            }
        }
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut head = String::new();
        let mut reader = BufReader::new(stream);
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).unwrap() > 0);
            assert!(head.len() < 8192);
        }
        head
    }

    fn accept_upgrade(peer: &mut TcpStream, head: &str) {
        let key = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("sec-websocket-key"))
            .unwrap()
            .1
            .trim();
        let accept = crate::mobile_ws::accept_key(key);
        write!(peer, "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: nx.relay.v1\r\n\r\n").unwrap();
    }

    #[test]
    fn control_and_media_upgrade_through_a_winhttp_named_proxy() {
        for (path, flags) in [("/_relay/host", 0), ("/_relay/frames", media_socket::ASYNC)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let route = Route::test_proxy(&format!("http://{}", listener.local_addr().unwrap()));
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let mut peer = accept_test(listener);
                    let mut head = read_head(&mut peer);
                    if head.starts_with("CONNECT relay.invalid:80 ") {
                        peer.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .unwrap();
                        head = read_head(&mut peer);
                        assert!(head.starts_with(&format!("GET {path} ")), "{head:?}");
                    } else {
                        assert!(
                            head.starts_with(&format!("GET http://relay.invalid{path} "))
                                || head.starts_with(&format!("GET http://relay.invalid:80{path} ")),
                            "{head:?}"
                        );
                    }
                    accept_upgrade(&mut peer, &head);
                });
                let (request, _connection, _session) =
                    websocket_request_on(route, "relay.invalid", 80, path, flags, 0).unwrap();
                // SAFETY: WinHTTP validated a 101 response and the upgrade subprotocol.
                let _socket =
                    Handle::new(unsafe { WinHttpWebSocketCompleteUpgrade(request.0, 0) }).unwrap();
                drop(request);
                assert_eq!(proxy::take_mode(), Some(proxy::Mode::Env));
            });
        }
    }

    #[test]
    fn unavailable_socks_proxy_falls_back_for_both_transports() {
        for (path, flags) in [("/_relay/host", 0), ("/_relay/frames", media_socket::ASYNC)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
            let route =
                Route::test_proxy(&format!("socks5h://{}", unavailable.local_addr().unwrap()));
            drop(unavailable);
            let port = listener.local_addr().unwrap().port();
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let mut peer = accept_test(listener);
                    let head = read_head(&mut peer);
                    assert!(head.starts_with(&format!("GET {path} ")), "{head:?}");
                    accept_upgrade(&mut peer, &head);
                });
                let _request = websocket_request_on(route, "127.0.0.1", port, path, flags, 0)
                    .unwrap_or_else(|error| panic!("SOCKS proxy for {path}: {error}"));
                assert_eq!(proxy::take_mode(), Some(proxy::Mode::Fallback));
            });
        }
    }

    #[test]
    fn winhttp_marks_an_unreachable_named_proxy_as_retryable() {
        for (path, flags) in [("/_relay/host", 0), ("/_relay/frames", media_socket::ASYNC)] {
            let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
            let route = Route::test_proxy(&format!("http://{}", unavailable.local_addr().unwrap()));
            drop(unavailable);
            // WinHTTP bypasses a named proxy for loopback destinations, so use
            // a reserved hostname and stop before a direct connection is attempted.
            let Err(failure) = websocket_upgrade(
                "relay.invalid",
                443,
                path,
                flags,
                SECURE,
                &route,
                None,
                HANDSHAKE_TIMEOUT,
            ) else {
                panic!("upgrade unexpectedly succeeded on a closed proxy port");
            };
            assert!(failure.connect_failed, "{}", failure.error);
        }
    }

    #[test]
    fn secure_websocket_falls_back_only_when_connect_does_not_answer() {
        for answered in [false, true] {
            for (path, flags) in [("/_relay/host", 0), ("/_relay/frames", media_socket::ASYNC)] {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let route =
                    Route::test_proxy(&format!("http://{}", listener.local_addr().unwrap()));
                let (closed, hold) = mpsc::channel();
                std::thread::scope(|scope| {
                    let peer = scope.spawn(move || {
                        let mut peer = accept_test(listener);
                        let head = read_head(&mut peer);
                        assert!(head.starts_with("CONNECT relay.invalid:443 "), "{head:?}");
                        if answered {
                            peer.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                                .unwrap();
                        }
                        hold.recv_timeout(Duration::from_secs(10)).unwrap();
                    });
                    let result =
                        websocket_request_on(route, "relay.invalid", 443, path, flags, SECURE);
                    closed.send(()).unwrap();
                    peer.join().unwrap();
                    assert!(result.is_err());
                    assert_eq!(
                        proxy::take_mode(),
                        Some(if answered {
                            proxy::Mode::Env
                        } else {
                            proxy::Mode::Fallback
                        })
                    );
                });
            }
        }
    }

    #[test]
    fn secure_named_proxy_denial_does_not_fall_back() {
        for flags in [0, media_socket::ASYNC] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let route = Route::test_proxy(&format!("http://{}", listener.local_addr().unwrap()));
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let mut peer = accept_test(listener);
                    let head = read_head(&mut peer);
                    assert!(head.starts_with("CONNECT relay.invalid:443 "));
                    peer.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                });
                let result = websocket_request_on(
                    route,
                    "relay.invalid",
                    443,
                    "/_relay/host",
                    flags,
                    SECURE,
                );
                assert!(result.is_err());
                assert_eq!(proxy::take_mode(), Some(proxy::Mode::Env));
            });
        }
    }

    #[test]
    fn winhttp_starts_relay_tls_inside_the_socks_tunnel() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let route = Route::test_proxy(&format!("socks5h://{}", listener.local_addr().unwrap()));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut peer = accept_test(listener);
                let mut auth = [0; 2];
                peer.read_exact(&mut auth).unwrap();
                assert_eq!(auth[0], 5);
                let mut methods = vec![0; auth[1].into()];
                peer.read_exact(&mut methods).unwrap();
                peer.write_all(&[5, 0]).unwrap();
                let mut connect = [0; 5];
                peer.read_exact(&mut connect).unwrap();
                assert_eq!(connect[..4], [5, 1, 0, 3]);
                let mut address = vec![0; usize::from(connect[4]) + 2];
                peer.read_exact(&mut address).unwrap();
                assert_eq!(address, b"relay.invalid\x01\xbb");
                peer.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
                let mut tls = [0; 5];
                peer.read_exact(&mut tls).unwrap();
                assert_eq!(tls[..2], [0x16, 0x03]);
                // The fixture stops at ClientHello, before any relay credentials.
            });
            let result = websocket_request_on(
                route,
                "relay.invalid",
                443,
                "/_relay/frames",
                media_socket::ASYNC,
                SECURE,
            );
            assert!(result.is_err());
            assert_eq!(proxy::take_mode(), Some(proxy::Mode::Env));
        });
    }

    #[test]
    fn idle_receive_does_not_delay_outbox_drain() {
        let (outbox, outbound) = mpsc::sync_channel(1);
        let (inbound, _inbox) = mpsc::sync_channel(1);
        let (receiving, receive_started) = mpsc::channel();
        let (release_receive, release) = mpsc::channel();
        let (sent, sent_frames) = mpsc::channel();
        let (shutdown, writer_stopped) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            run_control(
                "https://relay.example.invalid",
                &Arc::new(ChannelLease::new()),
                &inbound,
                outbound,
                |record| {
                    sent.send(record.clone()).unwrap();
                    Ok(())
                },
                || {
                    receiving.send(()).unwrap();
                    let _ = release.recv_timeout(Duration::from_secs(4));
                    Ok(None)
                },
                || shutdown.send(()).unwrap(),
            )
        });
        let immediate = Duration::from_secs(1);
        receive_started.recv_timeout(immediate).unwrap();
        let frame = Json::Array(vec![Json::from("bind"), Json::from("test"), Json::Int(120)]);
        outbox
            .send(Outbound {
                record: frame.clone(),
                permit: None,
            })
            .ok()
            .unwrap();
        let delivered = sent_frames.recv_timeout(immediate);
        release_receive.send(()).unwrap();
        worker.join().unwrap().unwrap();
        writer_stopped.try_recv().unwrap();
        assert_eq!(delivered.expect("outbox stalled during receive"), frame);
    }
}
