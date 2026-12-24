use crate::remote_media_channel::{window_id, ChannelLease, MediaChannels};
use nx_vault::{base64, json::Json, sha256::sha256};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
mod paired;
pub(crate) mod upload;
const LIMIT: usize = 8192;
const MAX_AGE: u64 = 400 * 86400;
const IDLE: u64 = 30 * 86400;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Wifi,
    Private,
    Proxy,
    Relay,
}
impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Wifi => "wifi",
            Self::Private | Self::Proxy => "tailscale",
            Self::Relay => "relay",
        }
    }
    fn cookie(self) -> &'static str {
        match self {
            Self::Wifi => "nx_lan",
            Self::Private => "nx_private",
            Self::Proxy => "__Secure-nx_tail",
            Self::Relay => "",
        }
    }
}

pub(crate) fn hmac(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut inner = vec![0x36; 64];
    let mut outer = vec![0x5c; 64];
    for (i, byte) in key.iter().enumerate() {
        inner[i] ^= byte;
        outer[i] ^= byte;
    }
    inner.extend_from_slice(message);
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer)
}
fn token<const N: usize>() -> Option<String> {
    Some(crate::relay_client::encode(
        &crate::relay_client::entropy::<N>().ok()?,
    ))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub(crate) fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}
fn object() -> Json {
    Json::object(std::iter::empty::<(&str, Json)>())
}

pub struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    data: Json,
}
impl Request {
    pub fn read(input: &mut impl Read) -> Result<Self, u16> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= 16384 || std::time::Instant::now() >= deadline {
                return Err(400);
            }
            let mut byte = [0];
            input.read_exact(&mut byte).map_err(|_| 400u16)?;
            head.push(byte[0]);
        }
        let text = std::str::from_utf8(&head[..head.len() - 4]).map_err(|_| 400u16)?;
        let mut lines = text.split("\r\n");
        let mut start = lines.next().ok_or(400u16)?.split(' ');
        let (Some(method), Some(target), Some("HTTP/1.1"), None) =
            (start.next(), start.next(), start.next(), start.next())
        else {
            return Err(400);
        };
        if !target.starts_with('/')
            || target.starts_with("//")
            || target.contains('#')
            || !target.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return Err(400);
        }
        let mut headers = BTreeMap::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(400u16)?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~".contains(&b) || b == 96)
                || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
                || headers
                    .insert(
                        name.to_ascii_lowercase(),
                        value.trim_matches([' ', '\t']).to_owned(),
                    )
                    .is_some()
            {
                return Err(400);
            }
        }
        if headers.contains_key("transfer-encoding") {
            return Err(400);
        }
        let length = headers.get("content-length").map(String::as_str);
        let data = match method {
            "GET" if length.is_none_or(|s| !s.is_empty() && s.bytes().all(|b| b == b'0')) => {
                object()
            }
            "GET" => return Err(400),
            "POST" => {
                let length = length
                    .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or(400u16)?;
                let length = length.parse::<usize>().unwrap_or(usize::MAX);
                let limit = if target == upload::PATH {
                    upload::BODY_LIMIT
                } else {
                    LIMIT
                };
                if length > limit {
                    return Err(413);
                }
                if !headers.get("content-type").is_some_and(|v| {
                    v.split(';')
                        .next()
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
                }) {
                    return Err(415);
                }
                let mut bytes = vec![0; length];
                for byte in &mut bytes {
                    if std::time::Instant::now() >= deadline {
                        return Err(400);
                    }
                    input
                        .read_exact(std::slice::from_mut(byte))
                        .map_err(|_| 400u16)?;
                }
                let data = Json::parse_bytes(&bytes).map_err(|_| 400u16)?;
                if data.as_object().is_none() {
                    return Err(400);
                }
                data
            }
            _ => return Err(405),
        };
        Ok(Self {
            method: method.into(),
            target: target.into(),
            headers,
            data,
        })
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}
pub struct Response {
    pub code: u16,
    pub body: Vec<u8>,
    pub(crate) secret: Option<String>,
    pub(crate) clear_cookie: bool,
    mime: &'static str,
    immutable: bool,
    pub(crate) upgrade: Option<Channel>,
}
impl Response {
    pub(crate) fn json(code: u16, data: Json) -> Self {
        Self {
            code,
            body: data.to_bytes().unwrap_or_else(|_| b"{}".to_vec()),
            secret: None,
            clear_cookie: false,
            upgrade: None,
            mime: "application/json",
            immutable: false,
        }
    }
    pub fn error(code: u16) -> Self {
        Self::json(code, object())
    }
    pub fn serve(mut self, mut stream: std::net::TcpStream, mode: Mode) -> io::Result<()> {
        if let Some(channel) = self.upgrade.take() {
            return channel.run(&mut stream);
        }
        self.write(&mut stream, mode)
    }

    pub fn write(&self, output: &mut impl Write, mode: Mode) -> std::io::Result<()> {
        let reason = match self.code {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            413 => "Payload Too Large",
            415 => "Unsupported Media Type",
            _ => "Service Unavailable",
        };
        let scripts = if self.mime == "text/html" {
            std::str::from_utf8(&self.body)
                .ok()
                .and_then(|html| html.split_once("<script id=\"nx-bootstrap\">"))
                .and_then(|(_, tail)| tail.split_once("</script>"))
                .map(|(script, _)| {
                    format!(
                        "script-src 'self' 'sha256-{}'; ",
                        base64::encode(&sha256(script.replace("\r\n", "\n").as_bytes()))
                    )
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        let cache = if self.immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        };
        write!(output, "HTTP/1.1 {} {}\r\nContent-Type: {}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: {cache}\r\nReferrer-Policy: no-referrer\r\nX-NX: 2\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; {scripts}style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'\r\n", self.code, reason, self.mime, self.body.len())?;
        if self.secret.is_some() || self.clear_cookie {
            let secret = self.secret.as_deref().unwrap_or("");
            let max_age = if self.clear_cookie { 0 } else { MAX_AGE };
            let secure = if mode == Mode::Proxy { "; Secure" } else { "" };
            write!(output, "Set-Cookie: {}={secret}; Path=/v2; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}\r\n", mode.cookie())?;
        }
        output.write_all(b"\r\n")?;
        output.write_all(&self.body)
    }
}
struct Ticket {
    mode: Mode,
    origin: String,
    slot: Option<String>,
    end: u64,
    digest: [u8; 32],
}
struct Pending {
    peer: String,
    scope: String,
    name: String,
    proof: [u8; 32],
    approved: Option<bool>,
}
struct PairReceipt {
    id: String,
    ticket: String,
    proof: String,
    secret: String,
    until: u64,
}
struct Session {
    relay: Option<Json>,
    saved_seen: u64,
    id: String,
    name: String,
    mode: Mode,
    scope: String,
    csrf: String,
    write: bool,
    end: u64,
    seen: u64,
    results: VecDeque<(String, Json)>,
    channels: BTreeMap<&'static str, Weak<ChannelLease>>,
    receipt: Option<PairReceipt>,
}
impl Session {
    fn revoke_channels(&mut self) {
        for lease in std::mem::take(&mut self.channels)
            .into_values()
            .filter_map(|lease| lease.upgrade())
        {
            lease.revoke();
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.revoke_channels();
    }
}

pub(crate) struct Channel {
    auth: ChannelAuth,
    accept: String,
    screen_gate: bool,
    initial: Option<Json>,
    media: Option<MediaChannels>,
}

pub(crate) struct ChannelAuth {
    lease: Arc<ChannelLease>,
    csrf: String,
    owner: String,
    write: bool,
}

impl ChannelAuth {
    pub fn live(&self) -> bool {
        self.lease.live()
    }

    pub(crate) fn connect(
        &self,
        media: Option<&MediaChannels>,
        control: bool,
    ) -> io::Result<Option<crate::remote_media_channel::Connection>> {
        media
            .filter(|_| self.write)
            .map(|media| media.connect(&self.owner, self.lease.clone(), control))
            .transpose()
    }

    pub fn verify(&self, hello: &Json) -> bool {
        self.live()
            && hello
                .str_at("csrf")
                .is_some_and(|csrf| equal(csrf.as_bytes(), self.csrf.as_bytes()))
    }
}

pub(crate) fn control_list(mobile: &mut Mobile, desktop: &mut impl Desktop, now: u64) -> Json {
    let status = snapshot(mobile, &desktop.snapshot(), now);
    Json::object([
        ("type", Json::from("list")),
        ("windows", Json::Array(Vec::new())),
        ("supported", Json::Bool(false)),
        ("controlled", Json::Bool(false)),
        ("autoEnter", Json::Bool(false)),
        ("stopped", Json::Bool(false)),
        ("note", Json::from("unavailable")),
        ("status", status),
    ])
}

pub(crate) fn add_windows(list: &mut Json, media: Option<&MediaChannels>) {
    list.set("mediaSessions", Json::Bool(media.is_some()));
    if let Some(windows) = media.and_then(|media| media.windows().ok()) {
        let windows = windows
            .into_iter()
            .take(12)
            .map(|entry| {
                let title: String = entry.title.chars().take(96).collect();
                Json::object([
                    ("id", Json::from(window_id(entry.id))),
                    ("label", Json::from(title.as_str())),
                    ("kind", Json::from("window")),
                    ("title", Json::from(title)),
                ])
            })
            .collect();
        list.set("windows", Json::Array(windows));
        list.set("supported", Json::Bool(true));
        list.set("note", Json::from(""));
    }
}

fn upgrade(
    mobile: &mut Mobile,
    desktop: &mut impl Desktop,
    request: &Request,
    route: Direct<'_>,
    secret: Option<&str>,
    now: u64,
) -> Response {
    let valid_upgrade = request
        .header("upgrade")
        .is_some_and(|text| text.eq_ignore_ascii_case("websocket"))
        && request.header("connection").is_some_and(|list| {
            list.split(',')
                .any(|text| text.trim().eq_ignore_ascii_case("upgrade"))
        })
        && request.header("sec-websocket-version") == Some("13");
    let Some(ws_key) = request.header("sec-websocket-key").filter(|key| {
        base64::decode(key).is_ok_and(|raw| raw.len() == 16 && base64::encode(&raw) == *key)
    }) else {
        return Response::error(400);
    };
    if !valid_upgrade {
        return Response::error(400);
    }
    let Some(secret) = secret else {
        return Response::error(403);
    };
    let name = if request.target == "/v2/control" {
        "control"
    } else {
        "frames"
    };
    let scope = if route.mode == Mode::Proxy {
        route.peer
    } else {
        route.origin
    };
    let Some(auth) = mobile.reserve_channel(route.mode, scope, secret, name, now) else {
        return Response::error(403);
    };
    let initial = (name == "control").then(|| control_list(mobile, desktop, now));
    let mut response = Response::error(101);
    response.upgrade = Some(Channel {
        auth,
        accept: crate::mobile_ws::accept_key(ws_key),
        screen_gate: mobile.screen_gate,
        initial,
        media: mobile.media.clone(),
    });
    response
}

impl Channel {
    fn run(self, stream: &mut std::net::TcpStream) -> io::Result<()> {
        use crate::mobile_ws::{send, Frames};
        if !self.auth.live() {
            return Ok(());
        }
        write!(stream, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\nCache-Control: no-store\r\n\r\n", self.accept)?;
        let mut frames = Frames::new(true, LIMIT);
        let deadline = Instant::now() + Duration::from_secs(4);
        let hello = loop {
            let packet = frames.recv(stream, deadline)?;
            match packet.opcode {
                9 => send(stream, 10, &packet.body, false)?,
                10 => (),
                1 => break Json::parse_bytes(&packet.body).ok(),
                _ => break None,
            }
        };
        if !hello.as_ref().is_some_and(|body| self.auth.verify(body)) {
            return send(stream, 8, &1008u16.to_be_bytes(), false);
        }
        let control = self.initial.is_some();
        let connection = self.auth.connect(self.media.as_ref(), control)?;
        if let Some(channel) = connection.as_ref().filter(|_| !control) {
            let hello = hello.as_ref().ok_or(io::ErrorKind::InvalidData)?;
            if hello.str_at("video") == Some("nx-proto") {
                channel.attach(
                    hello.str_at("windowId").ok_or(io::ErrorKind::InvalidData)?,
                    false,
                    None,
                )?;
            } else {
                channel.attach_phone(
                    hello,
                    crate::remote_media_channel::annex_offered(hello),
                    hello.get("media_epoch").is_some()
                        && hello.str_at("paintOrder") == Some("control-v1"),
                )?;
            }
            stream.set_write_timeout(Some(Duration::from_millis(50)))?;
        }
        let mut initial = self.initial;
        if let Some(initial) = initial.as_mut() {
            add_windows(initial, self.media.as_ref().filter(|_| self.auth.write));
            send(
                stream,
                1,
                &initial.to_bytes().map_err(io::Error::other)?,
                false,
            )?;
        }
        let mut ping_at = Instant::now() + Duration::from_secs(2);
        let mut expired = None;
        let mut counter = 0u64;
        while self.auth.live() && (!self.screen_gate || crate::mobile_ws::interactive_desktop()) {
            let now = Instant::now();
            if expired.is_some_and(|end| end <= now) {
                break;
            }
            if expired.is_none() && now >= ping_at {
                counter = counter.wrapping_add(1);
                send(stream, 9, &counter.to_be_bytes(), false)?;
                expired = Some(now + Duration::from_secs(10));
            }
            if let Some(channel) = &connection {
                if !control && !self.auth.live() {
                    break;
                }
                if let Err(error) = channel.send_frame(stream) {
                    // Release the input lease before notifying the peer, even if
                    // the failed write discovered a desktop lock or pause.
                    drop(connection);
                    let code = if error.kind() == io::ErrorKind::PermissionDenied {
                        1008u16
                    } else {
                        1011
                    };
                    let _ = send(stream, 8, &code.to_be_bytes(), false);
                    return Err(error);
                }
            }
            let deadline = now + Duration::from_millis(if control { 100 } else { 16 });
            match frames.recv(stream, deadline) {
                Ok(packet) => match packet.opcode {
                    8 => {
                        drop(connection);
                        return send(stream, 8, &packet.body, false);
                    }
                    9 => send(stream, 10, &packet.body, false)?,
                    10 if packet.body == counter.to_be_bytes() => {
                        expired = None;
                        ping_at = now + Duration::from_secs(2);
                    }
                    1 => {
                        let message = Json::parse_bytes(&packet.body).ok();
                        let reply = match (message.as_ref(), connection.as_ref()) {
                            (Some(message), _) if message.str_at("type") == Some("windows") => {
                                if let Some(list) = initial.as_mut() {
                                    add_windows(
                                        list,
                                        self.media.as_ref().filter(|_| self.auth.write),
                                    );
                                }
                                initial.clone()
                            }
                            (Some(message), Some(channel)) => match channel.reply(message) {
                                Ok(reply) => reply,
                                Err(error) if !control => return Err(error),
                                Err(_) => Some(Json::object([("type", Json::from("rejected"))])),
                            },
                            (Some(message), _) if message.str_at("type") == Some("ping") => {
                                Some(Json::object([("type", Json::from("pong"))]))
                            }
                            _ => Some(Json::object([("type", Json::from("rejected"))])),
                        };
                        if let Some(reply) = reply {
                            send(
                                stream,
                                1,
                                &reply.to_bytes().map_err(io::Error::other)?,
                                false,
                            )?;
                        }
                    }
                    _ => (),
                },
                Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
                Err(error) => return Err(error),
            }
        }
        drop(connection);
        send(stream, 8, &1008u16.to_be_bytes(), false)
    }
}

pub trait Desktop {
    fn snapshot(&mut self) -> Json;
    fn file_inbox(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn refresh_provider(&mut self, _id: &str) -> Json {
        Json::object([("ok", false.into())])
    }
    fn switch(&mut self, email: &str) -> Json;
    fn set_resume(&mut self, enabled: bool) -> Option<bool>;
}
pub struct Mobile {
    paired: Option<paired::Store>,
    pending_removals: BTreeMap<String, Json>,
    key: [u8; 32],
    ticket: Option<Ticket>,
    pending: BTreeMap<String, Pending>,
    attempts: BTreeMap<String, VecDeque<u64>>,
    sessions: BTreeMap<[u8; 32], Session>,
    uploads: upload::Uploads,
    pub enabled: bool,
    epoch: u64,
    current: Option<String>,
    status_digest: Option<[u8; 32]>,
    status_revision: i64,
    media: Option<MediaChannels>,
    screen_gate: bool,
    #[cfg(test)]
    test_locked: bool,
}
impl Drop for Mobile {
    fn drop(&mut self) {
        self.revoke_control();
    }
}
impl Mobile {
    pub(crate) fn media(&self) -> Option<MediaChannels> {
        self.media.clone()
    }
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            key,
            paired: None,
            pending_removals: BTreeMap::new(),
            ticket: None,
            pending: BTreeMap::new(),
            attempts: BTreeMap::new(),
            sessions: BTreeMap::new(),
            uploads: upload::Uploads::default(),
            enabled: false,
            epoch: 0,
            current: None,
            status_digest: None,
            status_revision: 0,
            media: None,
            screen_gate: false,
            #[cfg(test)]
            test_locked: false,
        }
    }
    pub fn set_media(&mut self, media: MediaChannels) {
        if let Some(current) = self.media.replace(media) {
            current.revoke();
        }
    }

    #[cfg(windows)]
    pub(crate) fn awaiting_relay(&self, slot: &str, now: u64) -> bool {
        self.ticket.as_ref().is_some_and(|t| {
            t.mode == Mode::Relay && t.slot.as_deref() == Some(slot) && t.end > now
        })
    }

    pub fn pairing(&self) -> bool {
        self.ticket.is_some()
    }

    pub(crate) fn cancel_mode(&mut self, mode: Mode) {
        if self
            .ticket
            .as_ref()
            .is_some_and(|ticket| ticket.mode == mode)
        {
            self.cancel();
        }
    }

    #[cfg(windows)]
    pub(crate) fn relay_deadline(&self, slot: &str) -> Option<u64> {
        let pending = self
            .ticket
            .as_ref()
            .filter(|ticket| ticket.slot.as_deref() == Some(slot))
            .map(|ticket| ticket.end);
        let paired = self
            .sessions
            .values()
            .find(|session| session.mode == Mode::Relay && session.scope == slot)
            .map(|session| session.end.min(session.seen.saturating_add(IDLE)));
        pending.or(paired)
    }

    pub(crate) fn reserve_channel(
        &mut self,
        mode: Mode,
        scope: &str,
        secret: &str,
        name: &'static str,
        now: u64,
    ) -> Option<ChannelAuth> {
        if !self.available() {
            return None;
        }
        self.expire(now);
        let session = self.sessions.get_mut(&sha256(secret.as_bytes()))?;
        if session.mode != mode
            || session.scope != scope
            || session
                .channels
                .get(name)
                .and_then(Weak::upgrade)
                .is_some_and(|lease| lease.live())
        {
            return None;
        }
        let lease = Arc::new(ChannelLease::new());
        session.channels.insert(name, Arc::downgrade(&lease));
        session.seen = now;
        Some(ChannelAuth {
            lease,
            csrf: session.csrf.clone(),
            owner: session.id.clone(),
            write: session.write,
        })
    }
    // The encrypted relay handshake authenticated the SDP fingerprint. Only
    // its still-live control lease may acquire a sibling frame lease.
    pub(crate) fn direct_frames(
        &mut self,
        control: &ChannelAuth,
        slot: &str,
        now: u64,
    ) -> Option<ChannelAuth> {
        if !self.available() || !control.live() || !control.write {
            return None;
        }
        self.expire(now);
        let session = self.sessions.values_mut().find(|s| {
            s.mode == Mode::Relay
                && s.scope == slot
                && s.write
                && s.id == control.owner
                && s.channels
                    .get("control")
                    .and_then(Weak::upgrade)
                    .is_some_and(|c| Arc::ptr_eq(&c, &control.lease) && c.live())
        })?;
        if session
            .channels
            .get("frames")
            .and_then(Weak::upgrade)
            .is_some_and(|f| f.live())
        {
            return None;
        }
        let lease = Arc::new(ChannelLease::new());
        session.channels.insert("frames", Arc::downgrade(&lease));
        session.seen = now;
        Some(ChannelAuth {
            lease,
            owner: session.id.clone(),
            csrf: session.csrf.clone(),
            write: true,
        })
    }
    pub fn cancel(&mut self) {
        self.ticket = None;
        self.pending.clear();
    }
    pub(crate) fn shutdown_input(&self, deadline: Instant) -> io::Result<()> {
        self.media
            .as_ref()
            .map_or(Ok(()), |media| media.shutdown_input(deadline))
    }

    pub(crate) fn revoke_route(&mut self, mode: Mode) {
        self.uploads.revoke_route(mode);
        for session in self.sessions.values_mut().filter(|s| s.mode == mode) {
            session.revoke_channels();
        }
        if let Some(media) = &self.media {
            media.revoke_expired()
        }
    }
    pub fn revoke_control(&mut self) {
        self.uploads.clear();
        if let Some(media) = &self.media {
            media.revoke();
        }
        self.epoch = self.epoch.wrapping_add(1);
        for session in self.sessions.values_mut() {
            session.revoke_channels();
        }
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn enforce_screen_gate(&mut self) {
        self.screen_gate = true;
    }

    pub(crate) fn available(&self) -> bool {
        #[cfg(test)]
        if self.test_locked {
            return false;
        }
        self.enabled && (!self.screen_gate || crate::mobile_ws::interactive_desktop())
    }

    pub fn observe(&mut self, identity: &str, now: u64) {
        self.expire(now);
        let identity = self.id(identity);
        if self
            .current
            .as_ref()
            .is_some_and(|previous| previous != &identity)
        {
            self.revoke_control();
        }
        self.current = Some(identity);
    }
    pub fn issue(
        &mut self,
        mode: Mode,
        origin: &str,
        slot: Option<String>,
        now: u64,
    ) -> Option<String> {
        if !self.enabled || (mode == Mode::Relay) != slot.is_some() {
            return None;
        }
        self.cancel();
        let secret = token::<32>()?;
        self.ticket = Some(Ticket {
            mode,
            origin: origin.into(),
            slot,
            end: now.saturating_add(120),
            digest: sha256(secret.as_bytes()),
        });
        Some(secret)
    }
    pub fn decide(&mut self, id: &str, allow: bool, write: bool, now: u64) -> bool {
        self.expire(now);
        if !self.pending.contains_key(id) {
            return false;
        }
        if allow {
            self.pending.retain(|key, _| key == id);
            self.pending.get_mut(id).unwrap().approved = Some(write);
        } else {
            self.pending.remove(id);
        }
        true
    }
    pub fn pending(&mut self, now: u64) -> Json {
        self.expire(now);
        let Some(ticket) = &self.ticket else {
            return Json::Array(Vec::new());
        };
        Json::Array(
            self.pending
                .iter()
                .map(|(id, row)| {
                    Json::object([
                        ("id", Json::from(id.as_str())),
                        ("ip", Json::from(row.peer.as_str())),
                        ("ua", Json::from(row.name.as_str())),
                        ("mode", Json::from(ticket.mode.name())),
                    ])
                })
                .collect(),
        )
    }
    pub fn devices(&mut self, now: u64) -> Json {
        self.expire(now);
        Json::Array(
            self.sessions
                .values()
                .map(|row| {
                    Json::object([
                        ("id", Json::from(row.id.as_str())),
                        ("name", Json::from(row.name.as_str())),
                        ("mode", Json::from(row.mode.name())),
                        (
                            "live",
                            Json::Bool(
                                row.channels
                                    .values()
                                    .any(|c| c.upgrade().is_some_and(|lease| lease.live())),
                            ),
                        ),
                        ("retry", Json::Bool(false)),
                    ])
                })
                .chain(self.pending_removals.values().cloned())
                .collect(),
        )
    }
    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        let Some(row) = self.sessions.values_mut().find(|row| row.id == id) else {
            return false;
        };
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return false;
        }
        let old = std::mem::replace(&mut row.name, name.into());
        if self.save_devices() {
            return true;
        }
        if let Some(row) = self.sessions.values_mut().find(|row| row.id == id) {
            row.name = old;
        }
        false
    }
    pub(crate) fn removal_pending(&self) -> bool {
        !self.pending_removals.is_empty()
    }
    pub fn revoke(&mut self, id: &str) -> bool {
        if self.pending_removals.contains_key(id) {
            return self.save_devices();
        }
        let Some(key) = self
            .sessions
            .iter()
            .find_map(|(key, row)| (row.id == id).then_some(*key))
        else {
            return false;
        };
        self.revoke_control();
        let row = self.sessions.remove(&key).unwrap();
        if self.save_devices() {
            return true;
        }
        // Never restore a credential after the user has withdrawn consent.
        // Keep only the display row for retrying a failed disk write.
        self.pending_removals.insert(
            id.into(),
            Json::object([
                ("id", Json::from(id)),
                ("name", Json::from(row.name.as_str())),
                ("mode", Json::from(row.mode.name())),
                ("live", Json::Bool(false)),
                ("retry", Json::Bool(true)),
            ]),
        );
        false
    }
    fn expire(&mut self, now: u64) {
        if self.ticket.as_ref().is_some_and(|ticket| ticket.end <= now) {
            self.cancel();
        }
        let before = self.sessions.len();
        self.sessions
            .retain(|_, row| row.end > now && now.saturating_sub(row.seen) < IDLE);
        self.uploads
            .expire(now, |key| self.sessions.contains_key(key));
        let mut cleaned = before != self.sessions.len();
        for row in self.sessions.values_mut() {
            if row
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.until <= now)
            {
                row.receipt = None;
                cleaned = true;
            }
        }
        if cleaned {
            self.save_devices();
        }
        self.checkpoint(now);
        if let Some(media) = &self.media {
            media.revoke_expired();
        }
    }
    fn pair(
        &mut self,
        input: &Dispatch<'_>,
        now: u64,
        slot: Option<&crate::relay_client::Slot>,
    ) -> Response {
        let data = input.data;
        let valid_scope = |row: &Session| row.mode == input.mode && row.scope == input.scope();
        if input.secret.is_some_and(|secret| {
            self.sessions
                .get(&sha256(secret.as_bytes()))
                .is_some_and(valid_scope)
        }) {
            return paired_response(None);
        }
        let polling = data.str_at("id").filter(|_| fields(data, 2));
        let scanning = data
            .str_at("ticket")
            .filter(|_| fields(data, 1) || fields(data, 2));
        let proof_hash = data
            .str_at("proof")
            .map(|proof| hex(&sha256(proof.as_bytes())));
        if let Some(proof) = &proof_hash {
            for receipt in self
                .sessions
                .values()
                .filter(|row| valid_scope(row))
                .filter_map(|row| row.receipt.as_ref())
            {
                if equal(receipt.proof.as_bytes(), proof.as_bytes())
                    && (polling == Some(receipt.id.as_str())
                        || scanning.is_some_and(|secret| {
                            equal(
                                receipt.ticket.as_bytes(),
                                hex(&sha256(secret.as_bytes())).as_bytes(),
                            )
                        }))
                {
                    return paired_response(Some(receipt.secret.clone()));
                }
            }
        }
        let Some(ticket) = &self.ticket else {
            return authorization("ended");
        };
        if ticket.mode != input.mode
            || ticket.origin != input.origin
            || ticket
                .slot
                .as_deref()
                .is_some_and(|slot| slot != input.peer)
        {
            return authorization("ended");
        }
        if let Some(secret) = scanning {
            if !equal(&ticket.digest, &sha256(secret.as_bytes())) {
                return authorization("ended");
            }
            let proof = match data.str_at("proof") {
                Some(proof)
                    if proof.len() == 64 && proof.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                {
                    proof.to_owned()
                }
                None if fields(data, 1) => match token::<32>() {
                    Some(proof) => proof,
                    None => return Response::error(503),
                },
                _ => return authorization("ended"),
            };
            let digest = sha256(proof.as_bytes());
            if let Some((id, _)) = self
                .pending
                .iter()
                .find(|(_, row)| row.scope == input.scope() && equal(&row.proof, &digest))
            {
                return pair_pending(id, proof);
            }
            self.attempts.retain(|_, times| {
                times.retain(|at| now.saturating_sub(*at) < 60);
                !times.is_empty()
            });
            if self.attempts.len() >= 4096 && !self.attempts.contains_key(input.peer) {
                return Response::error(403);
            }
            let attempts = self.attempts.entry(input.peer.into()).or_default();
            if attempts.len() >= 10 {
                return Response::error(403);
            }
            attempts.push_back(now);
            if self.pending.len() >= 6 || self.pending.values().any(|row| row.approved.is_some()) {
                return Response::error(403);
            }
            let Some(id) = token::<8>() else {
                return Response::error(503);
            };
            let agent = input.ua.to_ascii_lowercase();
            let name = [
                ("iphone", "iPhone"),
                ("ipad", "iPad"),
                ("harmony", "鸿蒙手机"),
                ("arkweb", "鸿蒙手机"),
                ("huawei", "华为手机"),
                ("android", "安卓手机"),
            ]
            .into_iter()
            .find_map(|(key, name)| agent.contains(key).then_some(name))
            .unwrap_or("手机");
            self.pending.insert(
                id.clone(),
                Pending {
                    peer: input.peer.into(),
                    scope: input.scope().into(),
                    name: name.into(),
                    proof: digest,
                    approved: None,
                },
            );
            return pair_pending(&id, proof);
        }
        let (Some(transaction), Some(proof)) = (polling, data.str_at("proof")) else {
            return authorization("ended");
        };
        let Some(row) = self.pending.get(transaction).filter(|row| {
            row.scope == input.scope() && equal(&row.proof, &sha256(proof.as_bytes()))
        }) else {
            return authorization("ended");
        };
        let Some(write) = row.approved else {
            return Response::json(202, Json::object([("id", Json::from(transaction))]));
        };
        let (Some(secret), Some(id), Some(csrf)) = (token::<32>(), token::<32>(), token::<32>())
        else {
            return Response::error(503);
        };
        if self.sessions.len() >= 64
            || (input.mode == Mode::Relay && self.sessions.values().any(valid_scope))
            || (self.paired.is_some()
                && input.mode == Mode::Relay
                && !slot.is_some_and(|s| s.name() == input.scope()))
        {
            return Response::error(503);
        }
        let digest = sha256(secret.as_bytes());
        self.sessions.insert(
            digest,
            Session {
                relay: slot.map(|s| s.pairing_data()),
                saved_seen: now,
                id,
                name: row.name.clone(),
                mode: input.mode,
                csrf,
                write,
                scope: input.scope().into(),
                end: now.saturating_add(MAX_AGE),
                seen: now,
                results: VecDeque::new(),
                channels: BTreeMap::new(),
                receipt: Some(PairReceipt {
                    id: transaction.to_owned(),
                    ticket: hex(&ticket.digest),
                    proof: proof_hash.unwrap(),
                    secret: secret.clone(),
                    until: now.saturating_add(180),
                }),
            },
        );
        if !self.save_devices() {
            self.sessions.remove(&digest);
            return Response::error(503);
        }
        self.cancel();
        paired_response(Some(secret))
    }
    fn id(&self, email: &str) -> String {
        if email.is_empty() {
            String::new()
        } else {
            hex(&hmac(&self.key, email.as_bytes())[..8])
        }
    }
}
fn authorization(state: &str) -> Response {
    Response::json(403, Json::object([("authorization", Json::from(state))]))
}
fn paired_response(secret: Option<String>) -> Response {
    let mut response = Response::json(200, Json::object([("ok", Json::Bool(true))]));
    response.secret = secret;
    response
}
fn pair_pending(id: &str, proof: String) -> Response {
    Response::json(
        202,
        Json::object([("id", Json::from(id)), ("proof", Json::from(proof))]),
    )
}
fn fields(data: &Json, count: usize) -> bool {
    data.as_object().is_some_and(|value| value.len() == count)
}
pub struct Dispatch<'a> {
    pub mode: Mode,
    pub origin: &'a str,
    pub path: &'a str,
    pub post: bool,
    pub data: &'a Json,
    pub secret: Option<&'a str>,
    pub csrf: Option<&'a str>,
    pub peer: &'a str,
    pub ua: &'a str,
}
impl Dispatch<'_> {
    fn scope(&self) -> &str {
        match self.mode {
            Mode::Relay | Mode::Proxy => self.peer,
            _ => self.origin,
        }
    }
}
fn endpoint(path: &str) -> Option<bool> {
    match path {
        "/v2/pair"
        | "/v2/accounts/switch"
        | "/v2/resume/toggle"
        | "/v2/providers/refresh"
        | upload::PATH => Some(true),
        "/v2/session" | "/v2/status" | "/v2/control" | "/v2/frames" => Some(false),
        _ => None,
    }
}
fn compact_revision(value: &mut Json) {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|(key, _)| !["readAt", "resetIn"].contains(&key.as_str()));
        for (_, item) in fields {
            compact_revision(item);
        }
    }
    if let Some(items) = value.as_array_mut() {
        for item in items {
            compact_revision(item);
        }
    }
}
fn display_name(alias: &str, email: &str) -> String {
    let alias = alias.trim();
    if !alias.is_empty()
        && alias.chars().count() <= 48
        && !alias.contains(['@', '\\'])
        && !alias.contains("://")
        && !alias.to_ascii_lowercase().contains("bearer ")
        && !alias.to_ascii_lowercase().contains("sk-")
        && !alias.chars().any(char::is_control)
    {
        return alias.into();
    }
    let initial = email
        .split('@')
        .next()
        .unwrap_or_default()
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .unwrap_or('*');
    format!("{initial}***")
}

fn plan_label(plan: &str) -> &'static str {
    match plan {
        "plus" => "Plus",
        "pro" | "prolite" => "Pro",
        "free" => "Free",
        "go" => "Go",
        "team" => "Team",
        "business" => "Business",
        "enterprise" => "Enterprise",
        "edu" => "Edu",
        "" | "unknown" => "待查询",
        _ => "其他",
    }
}

pub(crate) fn snapshot(mobile: &mut Mobile, source: &Json, now: u64) -> Json {
    let current_email = source.str_at("current").unwrap_or("");
    let current_id = mobile.id(current_email);
    let accounts: Vec<_> = source
        .get("accounts")
        .and_then(Json::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(|account| {
            let email = account.str_at("email")?;
            let windows: Vec<_> = account
                .get("windows")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(|window| {
                    let reset = window.number_at("resets_at")?;
                    if !(now as f64..253402300800.0).contains(&reset) {
                        return None;
                    }
                    let reset = reset as i64;
                    let used = window.number_at("used")?;
                    if !used.is_finite() {
                        return None;
                    }
                    let used = (used.clamp(0.0, 100.0) * 10.0).round() / 10.0;
                    let duration = window.int_at("duration_mins").unwrap_or_default();
                    Some(Json::object([
                        ("durationMins", Json::Int(duration)),
                        (
                            "label",
                            Json::from(match duration {
                                300 => "5h",
                                10080 => "周",
                                _ => "额度",
                            }),
                        ),
                        (
                            "remaining",
                            Json::Float((1000.0 - used * 10.0).round() / 10.0),
                        ),
                        ("used", Json::Float(used)),
                        ("resetsAt", Json::Int(reset)),
                        (
                            "resetIn",
                            Json::Int(reset.saturating_sub(now as i64).max(0)),
                        ),
                    ]))
                })
                .collect();
            Some(Json::object([
                ("id", Json::from(mobile.id(email))),
                (
                    "name",
                    Json::from(display_name(
                        account.str_at("alias").unwrap_or_default(),
                        email,
                    )),
                ),
                (
                    "plan",
                    Json::from(plan_label(account.str_at("plan").unwrap_or_default())),
                ),
                ("current", Json::Bool(email == current_email)),
                ("available", Json::Bool(!windows.is_empty())),
                ("windows", Json::Array(windows)),
                (
                    "updatedAt",
                    Json::Int(account.int_at("fetched_at").unwrap_or_default()),
                ),
            ]))
        })
        .collect();
    let current = accounts
        .iter()
        .find(|row| row.bool_at("current") == Some(true))
        .cloned()
        .unwrap_or(Json::Null);
    let quota = accounts
        .iter()
        .filter_map(|row| row.int_at("updatedAt"))
        .max()
        .unwrap_or_default();
    let switching = source.bool_at("switching").unwrap_or_default();
    let setting = |name| {
        source
            .get_path(&["settings", name])
            .and_then(Json::as_bool)
            .unwrap_or_default()
    };
    let mut result = Json::object([
        ("ok", Json::Bool(true)),
        ("readAt", Json::Int(now as i64)),
        ("usage", Json::Null),
        ("lastSwitch", Json::Null),
        ("quotaUpdatedAt", Json::Int(quota)),
        ("nextId", Json::from("")),
        ("autoNextId", Json::from("")),
        ("currentId", Json::from(current_id)),
        ("accounts", Json::Array(accounts)),
        ("current", current),
        (
            "switching",
            Json::object([
                ("active", Json::Bool(switching)),
                ("phase", Json::from(if switching { "正在切号" } else { "" })),
                ("target", Json::Null),
            ]),
        ),
        (
            "wifiListening",
            Json::Bool(source.bool_at("wifiListening").unwrap_or_default()),
        ),
        (
            "resume",
            Json::object([
                ("enabled", Json::Bool(setting("task_continuation"))),
                ("autoRelay", Json::Bool(setting("auto_relay"))),
                ("latest", Json::Null),
                ("active", Json::Null),
                ("unavailable", Json::Bool(true)),
            ]),
        ),
    ]);
    let mut stable = result.clone();
    compact_revision(&mut stable);
    let digest = sha256(&stable.to_bytes().unwrap_or_default());
    if mobile.status_digest != Some(digest) {
        mobile.status_digest = Some(digest);
        mobile.status_revision += 1;
    }
    result.set("revision", Json::Int(mobile.status_revision));
    // Billing updates do not invalidate a pending account-switch confirmation.
    result.set(
        "provider_accounts",
        source
            .get("provider_accounts")
            .cloned()
            .unwrap_or_else(|| Json::Array(vec![])),
    );
    result.set(
        "provider_savings",
        source
            .get("provider_savings")
            .cloned()
            .unwrap_or(Json::Null),
    );
    result
}
// Session metadata only. Do not put the machine name in the public relay URL.
fn host_label(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return "我的电脑".into();
    }
    let upper = name.to_ascii_uppercase();
    if let Some(model) = upper.strip_prefix("MATEBOOK") {
        let model = model.trim_start_matches(['-', ' ']);
        if !model.is_empty()
            && model.len() <= 6
            && model.bytes().any(|c| c.is_ascii_digit())
            && model.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            return format!("MateBook {model}");
        }
    }
    name.chars().take(63).collect()
}
#[test]
fn authenticated_host_label() {
    assert_eq!(host_label("MATEBOOKGT14"), "MateBook GT14");
    assert_eq!(host_label("Studio-04"), "Studio-04");
    assert_eq!(host_label(""), "我的电脑");
}

pub fn dispatch(
    mobile: &mut Mobile,
    desktop: &mut impl Desktop,
    input: Dispatch<'_>,
    now: u64,
) -> Response {
    dispatch_with_slot(mobile, desktop, input, now, None)
}
pub(crate) fn dispatch_with_slot(
    mobile: &mut Mobile,
    desktop: &mut impl Desktop,
    input: Dispatch<'_>,
    now: u64,
    slot: Option<&crate::relay_client::Slot>,
) -> Response {
    let Some(post) = endpoint(input.path) else {
        return Response::error(404);
    };
    if post != input.post {
        return Response::error(405);
    }
    let available = mobile.available();
    if !available && (input.path == "/v2/pair" || (!mobile.enabled && input.path == "/v2/session"))
    {
        return Response::error(503);
    }
    if !available && input.path != "/v2/session" {
        return Response::error(403);
    }
    mobile.expire(now);
    if input.path == "/v2/pair" {
        return mobile.pair(&input, now, slot);
    }
    let Some(key) = input.secret.map(|secret| sha256(secret.as_bytes())) else {
        if input.path == "/v2/session" {
            return if available {
                authorization("missing")
            } else {
                Response::error(503)
            };
        }
        return Response::error(403);
    };
    if available && input.path == "/v2/session" && matches!(input.mode, Mode::Wifi | Mode::Private)
    {
        if let Some(row) = mobile.sessions.get_mut(&key).filter(|row| {
            row.mode == input.mode
                && row.scope != input.scope()
                && row
                    .scope
                    .rsplit_once(':')
                    .zip(input.scope().rsplit_once(':'))
                    .is_some_and(|((old_host, _), (new_host, _))| old_host == new_host)
        }) {
            // Cookies already follow this host across listener ports. Keep the
            // proven device and commit its new binding before accepting input.
            let old = std::mem::replace(&mut row.scope, input.scope().into());
            if !mobile.save_devices() {
                mobile.sessions.get_mut(&key).unwrap().scope = old;
                return Response::error(503);
            }
            mobile.sessions.get_mut(&key).unwrap().revoke_channels();
        }
    }
    dispatch_authenticated(mobile, desktop, input, now, key, available)
}

// Direct calls cannot introduce a cookie, choose another slot or create a
// pairing. Resolve the live channel lease back to the original session.
pub(crate) fn direct_request(
    mobile: &mut Mobile,
    desktop: &mut impl Desktop,
    auth: &ChannelAuth,
    slot: &str,
    msg: &Json,
    now: u64,
) -> Response {
    mobile.expire(now);
    if !mobile.available() || !auth.live() || !auth.write || !auth.verify(msg) {
        return Response::error(403);
    }
    let Some(key) = mobile.sessions.iter().find_map(|(key, s)| {
        (s.mode == Mode::Relay
            && s.write
            && s.scope == slot
            && s.id == auth.owner
            && s.channels
                .get("control")
                .and_then(Weak::upgrade)
                .is_some_and(|lease| Arc::ptr_eq(&lease, &auth.lease) && lease.live()))
        .then_some(*key)
    }) else {
        return Response::error(403);
    };
    let path = match msg.str_at("path") {
        Some("status") => "/v2/status",
        Some("resume/toggle") => "/v2/resume/toggle",
        Some("providers/refresh") => "/v2/providers/refresh",
        _ => return Response::error(404),
    };
    let input = Dispatch {
        mode: Mode::Relay,
        origin: "",
        peer: slot,
        path,
        post: path != "/v2/status",
        secret: None,
        csrf: msg.str_at("csrf"),
        ua: "",
        data: msg.get("body").unwrap_or(&Json::Null),
    };
    dispatch_authenticated(mobile, desktop, input, now, key, true)
}

fn dispatch_authenticated(
    mobile: &mut Mobile,
    desktop: &mut impl Desktop,
    input: Dispatch<'_>,
    now: u64,
    key: [u8; 32],
    available: bool,
) -> Response {
    let post = input.post;
    let Some(session) = mobile
        .sessions
        .get_mut(&key)
        .filter(|row| row.mode == input.mode && row.scope == input.scope())
    else {
        if input.path == "/v2/session" {
            let mut response = authorization("ended");
            response.clear_cookie = true;
            return response;
        }
        return Response::error(403);
    };
    if !available {
        return Response::error(503);
    }
    if post
        && (!session.write
            || !input
                .csrf
                .is_some_and(|csrf| equal(csrf.as_bytes(), session.csrf.as_bytes())))
    {
        return Response::error(403);
    }
    session.seen = now;
    match input.path {
        upload::PATH => mobile.uploads.dispatch(desktop, input, key, now),
        "/v2/session" => Response::json(
            200,
            Json::object([
                ("csrf", Json::from(session.csrf.as_str())),
                ("write", Json::Bool(session.write)),
                ("autoEnter", Json::Bool(false)),
                ("route", Json::from(input.mode.name())),
                (
                    "hostName",
                    Json::from(host_label(
                        &std::env::var("COMPUTERNAME").unwrap_or_default(),
                    )),
                ),
                (
                    "capabilities",
                    Json::object(
                        [
                            "sustainedMouse",
                            "extendedKeys",
                            "customKeys",
                            "middleButton",
                            "xButtons",
                            "horizontalWheel",
                            "multiClick",
                        ]
                        .into_iter()
                        .map(|name| (name, Json::Bool(session.write && mobile.media.is_some())))
                        .chain([(
                            "fileUpload",
                            Json::Bool(session.write && desktop.file_inbox().is_some()),
                        )]),
                    ),
                ),
            ]),
        ),
        "/v2/status" => Response::json(200, snapshot(mobile, &desktop.snapshot(), now)),
        "/v2/providers/refresh" => {
            let Some(id) = input.data.str_at("providerId").filter(|id| {
                fields(input.data, 1)
                    && id.len() == 32
                    && id.bytes().all(|byte| byte.is_ascii_hexdigit())
            }) else {
                return Response::error(400);
            };
            Response::json(200, desktop.refresh_provider(id))
        }
        "/v2/resume/toggle" => {
            let Some(enabled) = input
                .data
                .bool_at("enabled")
                .filter(|_| fields(input.data, 1))
            else {
                return Response::error(400);
            };
            if desktop.set_resume(enabled) != Some(enabled) {
                return Response::json(
                    409,
                    Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::from("resume_readback_mismatch")),
                    ]),
                );
            }
            Response::json(
                200,
                Json::object([("ok", Json::Bool(true)), ("enabled", Json::Bool(enabled))]),
            )
        }
        "/v2/accounts/switch" => {
            let (Some(id), Some(revision), Some(request_id)) = (
                input.data.str_at("id"),
                input.data.int_at("revision"),
                input.data.str_at("requestId"),
            ) else {
                return Response::error(400);
            };
            if !fields(input.data, 3) || !(8..=96).contains(&request_id.chars().count()) {
                return Response::error(400);
            }
            if let Some((_, result)) = session
                .results
                .iter()
                .find(|(saved, _)| saved == request_id)
            {
                return Response::json(200, result.clone());
            }
            let source = desktop.snapshot();
            if snapshot(mobile, &source, now).int_at("revision") != Some(revision) {
                return Response::error(409);
            }
            let Some(email) = source
                .get("accounts")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(|row| row.str_at("email"))
                .find(|email| mobile.id(email) == id)
            else {
                return Response::error(403);
            };
            mobile.revoke_control();
            let outcome = desktop.switch(email);
            let accepted = outcome.bool_at("accepted") == Some(true);
            let body = if outcome.bool_at("ok") == Some(true) {
                Json::object([
                    ("ok", Json::Bool(true)),
                    ("accepted", Json::Bool(accepted)),
                    (
                        "alreadyCurrent",
                        Json::Bool(outcome.bool_at("already_current") == Some(true)),
                    ),
                    ("target", Json::from(display_name("", email))),
                    (
                        "switching",
                        Json::object([
                            ("active", Json::Bool(accepted)),
                            ("phase", Json::from(if accepted { "正在切号" } else { "" })),
                            (
                                "target",
                                if accepted {
                                    Json::from(display_name("", email))
                                } else {
                                    Json::Null
                                },
                            ),
                        ]),
                    ),
                ])
            } else {
                Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::from("switch_rejected")),
                ])
            };
            let results = &mut mobile.sessions.get_mut(&key).unwrap().results;
            if results.len() == 128 {
                results.pop_front();
            }
            results.push_back((request_id.into(), body.clone()));
            Response::json(200, body)
        }
        _ => Response::error(503),
    }
}
pub fn asset_version() -> String {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            let mut assets = crate::assets::mobile_assets().iter().collect::<Vec<_>>();
            assets.sort_unstable_by_key(|asset| asset.name);
            let raw: Vec<_> = assets
                .into_iter()
                .flat_map(|asset| asset.bytes.iter().copied())
                .collect();
            hex(&sha256(&raw)[..6])
        })
        .clone()
}
fn asset(name: &str, query: Option<&str>) -> Option<Response> {
    let file = crate::assets::mobile_asset(name)?;
    let version = asset_version();
    if (query.is_some() || name != "index.html") && query != Some(&format!("v={version}")) {
        return Some(Response::error(409));
    }
    let Ok(text) = std::str::from_utf8(file.bytes) else {
        return Some(Response::error(503));
    };
    let mut data = text.replace("__NXV__", &version);
    if name == "index.html" {
        for name in ["app.js", "tokens.css", "mobile.css"] {
            let Some(asset) = crate::assets::mobile_asset(name) else {
                return Some(Response::error(503));
            };
            let Ok(text) = std::str::from_utf8(asset.bytes) else {
                return Some(Response::error(503));
            };
            let digest = base64::encode(&sha256(text.replace("__NXV__", &version).as_bytes()));
            data = data.replace(&format!("__SRI_{name}__"), &digest);
            data = data.replace(
                &format!("\"./{name}?"),
                &format!("\"/assets/{version}/{name}?"),
            );
        }
    }
    let mime = if name.ends_with(".html") {
        "text/html"
    } else if name.ends_with(".css") {
        "text/css"
    } else {
        "text/javascript"
    };
    Some(Response {
        code: 200,
        body: data.into_bytes(),
        secret: None,
        clear_cookie: false,
        upgrade: None,
        mime,
        immutable: false,
    })
}
pub struct Direct<'a> {
    pub mode: Mode,
    pub origin: &'a str,
    pub peer: &'a str,
}
pub fn handle(
    mobile: &mut Mobile,
    desktop: &mut impl Desktop,
    request: &Request,
    route: Direct<'_>,
    now: u64,
) -> Response {
    let Direct { mode, origin, peer } = route;
    let (path, query) = request
        .target
        .split_once('?')
        .map_or((request.target.as_str(), None), |(p, q)| (p, Some(q)));
    let post = request.method == "POST";
    let channel = matches!(path, "/v2/control" | "/v2/frames");
    if mode == Mode::Relay
        || !mobile.enabled
        || request.header("host") != origin.split_once("://").map(|(_, authority)| authority)
        || request
            .header("origin")
            .map_or(post || channel, |value| value != origin)
        || !matches!(
            request.header("sec-fetch-site"),
            None | Some("none" | "same-origin")
        )
        || channel != request.header("upgrade").is_some()
        || (mode == Mode::Proxy
            && request
                .header("tailscale-user-login")
                .is_none_or(str::is_empty))
        || (mode != Mode::Proxy
            && request.headers.keys().any(|name| {
                name != "x-nx-csrf"
                    && [
                        "forwarded",
                        "x-forwarded",
                        "tailscale-",
                        "x-real-ip",
                        "x-nx-",
                    ]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            }))
    {
        return Response::error(403);
    }
    if query.is_some() && (post || path.starts_with("/v2/")) {
        return Response::error(400);
    }
    if !post {
        if let Some((version, name)) = path
            .strip_prefix("/assets/")
            .and_then(|p| p.split_once('/'))
        {
            if name != "index.html" && crate::assets::mobile_asset(name).is_some() {
                if version != asset_version() || query.is_some_and(|q| q != format!("v={version}"))
                {
                    return Response::error(409);
                }
                let mut response = asset(name, Some(&format!("v={version}"))).unwrap();
                response.immutable = response.code == 200;
                return response;
            }
        }
    }
    let name = if path == "/" {
        "index.html"
    } else {
        &path[1..]
    };
    if let Some(response) = asset(name, query) {
        return if post { Response::error(405) } else { response };
    }
    let cookie = request.header("cookie").unwrap_or("");
    let mut values = cookie
        .split(';')
        .filter_map(|value| value.trim().split_once('='))
        .filter_map(|(name, secret)| (name == mode.cookie()).then_some(secret));
    let secret = values.next();
    if values.next().is_some() {
        return Response::error(403);
    }
    let proxy_identity;
    let peer = if mode == Mode::Proxy {
        let login = request.header("tailscale-user-login").unwrap_or_default();
        let ip = request.header("x-forwarded-for").unwrap_or(peer);
        proxy_identity = format!("{login}|{ip}");
        proxy_identity.as_str()
    } else {
        peer
    };
    if channel && !post {
        return upgrade(
            mobile,
            desktop,
            request,
            Direct { mode, origin, peer },
            secret,
            now,
        );
    }
    dispatch(
        mobile,
        desktop,
        Dispatch {
            mode,
            origin,
            path,
            post,
            data: &request.data,
            secret,
            csrf: request.header("x-nx-csrf"),
            peer,
            ua: request.header("user-agent").unwrap_or(""),
        },
        now,
    )
}

#[test]
fn direct_calls_require_the_original_live_write_lease() {
    struct Stub;
    impl Desktop for Stub {
        fn snapshot(&mut self) -> Json {
            Json::Null
        }
        fn switch(&mut self, _: &str) -> Json {
            panic!("unexpected switch")
        }
        fn set_resume(&mut self, _: bool) -> Option<bool> {
            panic!("unexpected mutation")
        }
    }
    let mut mobile = Mobile::new([1; 32]);
    mobile.enabled = true;
    mobile.sessions.insert(
        sha256(b"test"),
        Session {
            relay: None,
            saved_seen: 100,
            id: "phone".into(),
            name: "fixture".into(),
            mode: Mode::Relay,
            csrf: "fixture".into(),
            write: true,
            scope: "slot".into(),
            end: 200,
            seen: 100,
            results: VecDeque::new(),
            channels: BTreeMap::new(),
            receipt: None,
        },
    );
    let control = mobile
        .reserve_channel(Mode::Relay, "slot", "test", "control", 100)
        .unwrap();
    let request = |m: &mut Mobile, slot: &str, csrf: &str, path: &str| {
        direct_request(
            m,
            &mut Stub,
            &control,
            slot,
            &Json::object([("csrf", Json::from(csrf)), ("path", Json::from(path))]),
            100,
        )
        .code
    };
    assert_eq!(request(&mut mobile, "slot", "fixture", "status"), 200);
    assert_eq!(request(&mut mobile, "other", "fixture", "status"), 403);
    assert_eq!(request(&mut mobile, "slot", "bad", "resume/toggle"), 403);
    assert_eq!(request(&mut mobile, "slot", "fixture", "pair"), 404);
    assert!(mobile.direct_frames(&control, "other", 100).is_none());
    let frame = mobile.direct_frames(&control, "slot", 100).unwrap();
    assert!(mobile.direct_frames(&control, "slot", 100).is_none());
    mobile.revoke_route(Mode::Wifi);
    assert!(control.live() && frame.live());
    mobile.revoke_control();
    assert!(!frame.live());
    assert_eq!(request(&mut mobile, "slot", "fixture", "status"), 403);
    assert!(mobile.direct_frames(&control, "slot", 100).is_none());
    mobile.sessions.get_mut(&sha256(b"test")).unwrap().write = false;
    let read = mobile
        .reserve_channel(Mode::Relay, "slot", "test", "control", 100)
        .unwrap();
    assert!(mobile.direct_frames(&read, "slot", 100).is_none());
}
