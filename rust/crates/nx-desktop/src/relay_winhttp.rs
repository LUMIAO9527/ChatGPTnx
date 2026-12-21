use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};

use nx_vault::json::Json;

use crate::relay_client::{authority, Wire};

const QUEUE_CAPACITY: usize = 16;
const RECEIVE_POLL_MS: i32 = 50;
const BACKPRESSURE_SLEEP_MS: u64 = 10;

pub(crate) struct RelayTask {
    pub client: crate::relay_client::Client<crate::relay_client::FileCounters>,
    pub origin: String,
    host: String,
    inbox: std::sync::mpsc::Receiver<Json>,
    outbox: std::sync::mpsc::SyncSender<Json>,
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub pair_ack: Option<(String, Json)>,
    renewals: std::collections::BTreeMap<String, u64>,
}

impl RelayTask {
    pub fn start(
        origin: String,
        host: String,
        credential: [u8; 32],
        counters: std::path::PathBuf,
    ) -> io::Result<Self> {
        use crate::relay_client::{encode, Client, FileCounters};
        use std::sync::{atomic::AtomicBool, mpsc, Arc};
        let client = Client::new(origin.clone(), host.clone(), FileCounters(counters));
        let auth = client.auth(&encode(&credential));
        let (to_worker, outbound) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (inbound, to_service) = mpsc::sync_channel(QUEUE_CAPACITY);
        let alive = Arc::new(AtomicBool::new(true));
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
        self.alive.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn receive(&self) -> Option<Json> {
        self.inbox.try_recv().ok()
    }
    pub fn send(&self, record: Json) -> bool {
        self.outbox.try_send(record).is_ok()
    }

    pub fn pair(
        &mut self,
        mobile: &mut crate::mobile_http::Mobile,
        now: u64,
    ) -> Result<(), crate::relay_client::Rejected> {
        use crate::relay_client::{encode, entropy, Rejected, Slot};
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
        self.pair_ack = Some((
            name,
            Json::object([
                ("mode", Json::from("relay")),
                (
                    "url",
                    Json::from(format!("{base}#pair={ticket}&k={}", encode(&key))),
                ),
                ("qr", Json::from("")),
                ("expiresAt", Json::Int(now.saturating_add(120) as i64)),
            ]),
        ));
        Ok(())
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

struct WorkerAlive(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for WorkerAlive {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}
impl Drop for RelayTask {
    fn drop(&mut self) {
        self.alive
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

fn run_worker(
    origin: &str,
    auth: &Json,
    alive: &std::sync::atomic::AtomicBool,
    inbound: std::sync::mpsc::SyncSender<Json>,
    outbound: std::sync::mpsc::Receiver<Json>,
) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    let mut wire = Wss::connect(origin)?;
    wire.send(auth)?;
    let mut frame_channels = std::collections::BTreeMap::new();
    while alive.load(Ordering::Acquire) {
        drain_outbound(origin, &mut wire, &outbound, &inbound, &mut frame_channels)?;
        match wire.recv() {
            Ok(Some(record)) => {
                if let Some([op, id]) = record.as_array() {
                    if op.as_str() == Some("close") {
                        frame_channels.remove(&id.as_i64().ok_or(io::ErrorKind::InvalidData)?);
                    }
                }
                deliver_inbound(
                    &inbound,
                    record,
                    alive,
                    origin,
                    &mut wire,
                    &outbound,
                    &mut frame_channels,
                )?;
            }
            Ok(None) => break,
            Err(error) if error.raw_os_error() == Some(12002) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn drain_outbound(
    origin: &str,
    wire: &mut Wss,
    outbound: &std::sync::mpsc::Receiver<Json>,
    inbound: &std::sync::mpsc::SyncSender<Json>,
    frame_channels: &mut std::collections::BTreeMap<i64, std::sync::mpsc::Sender<()>>,
) -> io::Result<()> {
    while let Ok(record) = outbound.try_recv() {
        if let Some([op, id, token, nonce]) = record.as_array() {
            if op.as_str() == Some("attach-frame") {
                let id = id.as_i64().ok_or(io::ErrorKind::InvalidData)?;
                let token = token.as_str().ok_or(io::ErrorKind::InvalidData)?;
                let nonce = nonce.as_str().ok_or(io::ErrorKind::InvalidData)?;
                frame_channels.insert(id, start_frames(origin, inbound.clone(), id, token, nonce)?);
                continue;
            }
        }
        if let Some([op, id]) = record.as_array() {
            if op.as_str() == Some("close") {
                frame_channels.remove(&id.as_i64().ok_or(io::ErrorKind::InvalidData)?);
            }
        }
        wire.send(&record)?;
    }
    Ok(())
}

/// Apply bounded backpressure instead of tearing down a healthy link when the
/// service-side inbound queue is momentarily full. Control replies keep
/// flowing through the outbound queue while the inbound queue drains.
fn deliver_inbound(
    inbound: &std::sync::mpsc::SyncSender<Json>,
    mut record: Json,
    alive: &std::sync::atomic::AtomicBool,
    origin: &str,
    wire: &mut Wss,
    outbound: &std::sync::mpsc::Receiver<Json>,
    frame_channels: &mut std::collections::BTreeMap<i64, std::sync::mpsc::Sender<()>>,
) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::TrySendError;
    loop {
        if !alive.load(Ordering::Acquire) {
            return Ok(());
        }
        match inbound.try_send(record) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "mobile inbound queue is closed",
                ))
            }
            Err(TrySendError::Full(returned)) => {
                record = returned;
                drain_outbound(origin, wire, outbound, inbound, frame_channels)?;
                std::thread::sleep(std::time::Duration::from_millis(BACKPRESSURE_SLEEP_MS));
            }
        }
    }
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
    inbound: std::sync::mpsc::SyncSender<Json>,
    id: i64,
    token: &str,
    nonce: &str,
) -> io::Result<std::sync::mpsc::Sender<()>> {
    use crate::relay_client::encode;
    use std::sync::mpsc::{channel, TryRecvError};
    let (stop, cancellation) = channel();
    let attach = Json::Array(vec![Json::from("attach"), Json::from(token)]);
    let nonce = nx_vault::base64::decode_url(nonce).map_err(io::Error::other)?;
    let origin = origin.to_owned();
    std::thread::Builder::new()
        .name("nx-relay-frames".into())
        .spawn(move || {
            let run = || -> io::Result<()> {
                let mut wire = Wss::connect_path(&origin, "/_relay/frames")?;
                wire.send(&attach)?;
                wire.send_binary(&nonce)?;
                while cancellation.try_recv() == Err(TryRecvError::Empty) {
                    match wire.receive_binary() {
                        Ok(Some(raw)) => {
                            let record = Json::Array(vec![
                                Json::from("data"),
                                Json::Int(id),
                                Json::from(encode(&raw)),
                            ]);
                            if !enqueue_inbound(&inbound, record, || {
                                cancellation.try_recv() == Err(TryRecvError::Empty)
                            }) {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) if error.raw_os_error() == Some(12002) => (),
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            };
            let _ = run();
            let _ = enqueue_inbound(
                &inbound,
                Json::Array(vec![Json::from("close"), Json::Int(id)]),
                || cancellation.try_recv() == Err(TryRecvError::Empty),
            );
        })?;
    Ok(stop)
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

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpOpen(
        agent: *const u16,
        access: u32,
        proxy: *const u16,
        bypass: *const u16,
        flags: u32,
    ) -> Raw;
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
    socket: Handle,
    _connection: Handle,
    _session: Handle,
    pending: Vec<u8>,
}
impl Wss {
    pub fn connect(origin: &str) -> io::Result<Self> {
        Self::connect_path(origin, "/_relay/host")
    }

    fn connect_path(origin: &str, path: &str) -> io::Result<Self> {
        let (host, port) = authority(origin).ok_or(io::ErrorKind::InvalidInput)?;
        let host = wide(host);
        let agent = wide("ChatGPTnx");
        let path = wide(path);
        let verb = wide("GET");
        let protocol = wide("Sec-WebSocket-Protocol: nx.relay.v1\r\n");
        // SAFETY: strings are NUL-terminated and all handle and output buffers
        // live until their synchronous calls return.
        unsafe {
            let session = Handle::new(WinHttpOpen(agent.as_ptr(), 1, null(), null(), 0))?;
            check(WinHttpSetTimeouts(session.0, 4000, 4000, 4000, 4000))?;
            let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                SECURE,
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
            check(WinHttpSendRequest(
                request.0,
                protocol.as_ptr(),
                (protocol.len() - 1) as u32,
                null_mut(),
                0,
                0,
                0,
            ))?;
            check(WinHttpReceiveResponse(request.0, null_mut()))?;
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
            let socket = Handle::new(WinHttpWebSocketCompleteUpgrade(request.0, 0))?;
            // Keep the receive call short so the worker can drain queued
            // outbound control traffic promptly between polls.
            check(WinHttpSetTimeouts(
                session.0,
                4000,
                4000,
                4000,
                RECEIVE_POLL_MS,
            ))?;
            Ok(Self {
                socket,
                _connection: connection,
                _session: session,
                pending: Vec::new(),
            })
        }
    }
    fn send_binary(&mut self, raw: &[u8]) -> io::Result<()> {
        if raw.len() > LIMIT {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: the binary slice is valid for the synchronous send.
        let result = unsafe {
            WinHttpWebSocketSend(
                self.socket.0,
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
    fn receive_binary(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let mut raw = [0u8; 8192];
            let (mut read, mut kind) = (0, 0);
            // SAFETY: output buffers are writable for the provided capacity.
            let result = unsafe {
                WinHttpWebSocketReceive(
                    self.socket.0,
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
                || self.pending.len() + read as usize > LIMIT
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.pending.extend_from_slice(&raw[..read as usize]);
            if kind == BINARY_MESSAGE {
                return Ok(Some(std::mem::take(&mut self.pending)));
            }
        }
    }
}

impl Wire for Wss {
    fn send(&mut self, record: &Json) -> io::Result<()> {
        self.send_binary(&record.to_bytes().map_err(io::Error::other)?)
    }

    fn recv(&mut self) -> io::Result<Option<Json>> {
        self.receive_binary()?
            .map(|raw| Json::parse_bytes(&raw).map_err(io::Error::other))
            .transpose()
    }
}
