mod direct;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nx_vault::sha256::digest_hex;
use nx_vault::{atomic, base64, json::Json};

use crate::mobile_http::{
    control_list, dispatch_with_slot, equal, hmac, ChannelAuth, Desktop, Dispatch, Mobile, Mode,
    Response,
};
use crate::ports::HttpPort;
use crate::vault_store::cng;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejected;

pub(crate) fn entropy<const N: usize>() -> Result<[u8; N], Rejected> {
    let mut value = [0; N];
    #[cfg(windows)]
    cng::random_bytes(&mut value).map_err(|_| Rejected)?;
    #[cfg(unix)]
    std::io::Read::read_exact(
        &mut std::fs::File::open("/dev/urandom").map_err(|_| Rejected)?,
        &mut value,
    )
    .map_err(|_| Rejected)?;
    #[cfg(not(any(windows, unix)))]
    return Err(Rejected);
    Ok(value)
}

pub fn encode(raw: &[u8]) -> String {
    base64::encode(raw)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

pub(crate) fn decode(text: &str) -> Result<Vec<u8>, Rejected> {
    let bytes = base64::decode_url(text).map_err(|_| Rejected)?;
    if encode(&bytes) != text {
        return Err(Rejected);
    }
    Ok(bytes)
}

fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], body: &[u8]) -> Result<Vec<u8>, Rejected> {
    let mut output = Vec::new();
    cng::aes_gcm_seal(key, nonce, aad, body, &mut output).map_err(|_| Rejected)?;
    Ok(output)
}

fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], body: &[u8]) -> Result<Vec<u8>, Rejected> {
    cng::aes_gcm_open(key, nonce, aad, body).map_err(|_| Rejected)
}

const MAX_SEQ: u64 = 1 << 53;
pub fn authority(origin: &str) -> Option<(&str, u16)> {
    let authority = origin.strip_prefix("https://")?;
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (authority, 443),
    };
    if port == 0
        || host.len() > 253
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return None;
    }
    Some((host, port))
}

/// Canonicalize an explicit relay origin (`https://host[:port]`), rejecting
/// paths, queries, userinfo and default-port spellings.
pub fn canonical_origin(origin: &str) -> Option<String> {
    let text = origin.trim();
    if text.is_empty() || text.len() > 267 {
        return None;
    }
    let trimmed = text.trim_end_matches('/');
    let (host, port) = authority(trimmed)?;
    let host = host.to_ascii_lowercase();
    let canonical = if port == 443 {
        format!("https://{host}")
    } else {
        format!("https://{host}:{port}")
    };
    (canonical.len() <= 267 && authority(&canonical).is_some()).then_some(canonical)
}

/// Per-origin computer registration identity. The secret never appears in
/// snapshots; only the public registration JSON string is exposed to the UI.
#[derive(Clone)]
pub struct RelayIdentity {
    pub origin: String,
    pub host: String,
    pub secret: [u8; 32],
}

impl RelayIdentity {
    pub fn generate(origin: &str) -> Result<Self, Rejected> {
        Ok(Self {
            origin: origin.to_owned(),
            host: encode(&entropy::<16>()?),
            secret: entropy::<32>()?,
        })
    }

    pub fn registration(&self) -> String {
        let digest = encode(&nx_vault::sha256::sha256(&self.secret));
        Json::object([(self.host.as_str(), Json::from(digest))])
            .to_compact()
            .unwrap_or_default()
    }

    fn encode(&self) -> Vec<u8> {
        Json::object([
            ("origin", Json::from(self.origin.as_str())),
            ("host", Json::from(self.host.as_str())),
            ("secret", Json::from(encode(&self.secret))),
        ])
        .to_bytes()
        .unwrap_or_default()
    }

    fn decode(origin: &str, raw: &[u8]) -> Option<Self> {
        let document = Json::parse_bytes(raw).ok()?;
        if document.str_at("origin") != Some(origin) {
            return None;
        }
        let host = document.str_at("host")?;
        if decode(host).ok()?.len() != 16 {
            return None;
        }
        let secret: [u8; 32] = decode(document.str_at("secret")?).ok()?.try_into().ok()?;
        Some(Self {
            origin: origin.to_owned(),
            host: host.to_owned(),
            secret,
        })
    }
}

pub fn identity_path(data_dir: &Path, origin: &str) -> PathBuf {
    data_dir.join(format!("relay-{}.dat", digest_hex(origin.as_bytes())))
}

pub(crate) fn pairing_qr(url: &str) -> Option<String> {
    use qrcodegen::{QrCode, QrCodeEcc};
    use std::fmt::Write;
    let code = QrCode::encode_text(url, QrCodeEcc::Medium).ok()?;
    let n = code.size();
    let side = n + 8;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {side} {side}" shape-rendering="crispEdges"><rect width="100%" height="100%" fill="white"/><path d=""#
    );
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if !code.get_module(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < n && code.get_module(x, y) {
                x += 1;
            }
            let width = x - start;
            write!(svg, "M{} {}h{width}v1h-{width}z", start + 4, y + 4).ok()?;
        }
    }
    svg.push_str(r#""/></svg>"#);
    Some(format!(
        "data:image/svg+xml;base64,{}",
        base64::encode(svg.as_bytes())
    ))
}

#[test]
fn pairing_image_has_no_literal_ticket() {
    let url = format!(
        "https://relay.example.invalid/h/{0}/{0}/#pair={1}&k={1}",
        "a".repeat(22),
        "b".repeat(43)
    );
    let image = pairing_qr(&url).unwrap();
    assert!(image.starts_with("data:image/svg+xml;base64,"));
    assert!(!image.contains(&url));
    if let Some(path) = std::env::var_os("NX_SYNTHETIC_QR") {
        std::fs::write(path, format!("{url}\n{image}")).unwrap();
    }
}

pub(crate) fn bounded_read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(atomic::assert_safe_path(path).ok()?)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

pub(crate) fn legacy_relay(data_dir: &Path) -> Option<(String, String)> {
    let raw = bounded_read(&data_dir.join("remote/v2/devices.json"), 1024 * 1024)?;
    let config = Json::parse_bytes(&raw).ok()?;
    if config.bool_at("enabled") != Some(true) {
        return None;
    }
    let origin = canonical_origin(config.str_at("relay_url")?)?;
    load_identity(data_dir, &origin)?;
    Some((
        origin,
        config
            .str_at("preferred_mode")
            .unwrap_or_default()
            .to_owned(),
    ))
}

pub fn load_identity(data_dir: &Path, origin: &str) -> Option<RelayIdentity> {
    let legacy = data_dir.join("remote/v2");
    for path in [
        identity_path(data_dir, origin),
        identity_path(&legacy, origin),
        legacy.join("relay.dat"),
    ] {
        if !path.try_exists().ok()? {
            continue;
        }
        let raw = bounded_read(&path, 65536)?;
        if Json::parse_bytes(&raw)
            .ok()?
            .int_at(nx_vault::credential::FORMAT_KEY)
            != Some(1)
        {
            return None;
        }
        let decoded = nx_vault::credential::decode_credential_bytes(&raw).ok()?;
        return RelayIdentity::decode(origin, &decoded);
    }
    None
}

pub fn save_identity(data_dir: &Path, identity: &RelayIdentity) -> Result<(), Rejected> {
    std::fs::create_dir_all(data_dir).map_err(|_| Rejected)?;
    let path = identity_path(data_dir, &identity.origin);
    if path.try_exists().map_err(|_| Rejected)? {
        return Err(Rejected);
    }
    nx_vault::credential::write_credential_bytes(&path, &identity.encode(), None)
        .map_err(|_| Rejected)
}

pub fn probe_relay(
    origin: &str,
    identity: Option<&RelayIdentity>,
    active: Option<bool>,
    http: &dyn HttpPort,
) -> Json {
    let result = match active {
        Some(true) => Ok(()),
        Some(false) => Err("正在连接中继，请稍后重试"),
        None => http.probe_relay(origin, identity),
    };
    match result {
        Ok(()) => Json::object([(
            "steps",
            Json::Array(vec![
                Json::from("公网连接正常"),
                Json::from("证书有效"),
                Json::from("WSS 正常"),
                Json::from(if identity.is_some() || active == Some(true) {
                    "已登记"
                } else {
                    "电脑待登记"
                }),
            ]),
        )]),
        Err(error) => Json::object([("steps", Json::Array(vec![])), ("error", Json::from(error))]),
    }
}

/// The carrier sees authenticated control records and encrypted mobile payloads.
pub trait Wire {
    fn send(&mut self, record: &Json) -> std::io::Result<()>;
    fn recv(&mut self) -> std::io::Result<Option<Json>>;
}

impl<C: Counters> Client<C> {
    pub fn authenticate(&mut self, wire: &mut impl Wire, secret: &str) -> Result<(), Rejected> {
        wire.send(&self.auth(secret)).map_err(|_| Rejected)?;
        self.ready(&wire.recv().map_err(|_| Rejected)?.ok_or(Rejected)?)
    }

    pub fn service_one(
        &mut self,
        wire: &mut impl Wire,
        mobile: &mut Mobile,
        desktop: &mut impl Desktop,
        now: u64,
    ) -> std::io::Result<bool> {
        let result = self.receive_one(wire, mobile, desktop, now);
        if !matches!(result, Ok(true)) {
            self.disconnect(mobile);
        }
        result
    }

    fn receive_one(
        &mut self,
        wire: &mut impl Wire,
        mobile: &mut Mobile,
        desktop: &mut impl Desktop,
        now: u64,
    ) -> std::io::Result<bool> {
        let Some(record) = wire.recv()? else {
            return Ok(false);
        };
        for close in self.stale_channels() {
            wire.send(&close)?;
        }
        for reply in self.record(&record, mobile, desktop, now)? {
            wire.send(&reply)?;
        }
        self.poll_media(|record, permit| match permit {
            Some(permit) => permit.write(|| wire.send(&record)),
            None => wire.send(&record),
        })?;
        Ok(true)
    }

    pub(crate) fn set_routes(&mut self, routes: direct::Routes) {
        if routes != self.routes {
            self.direct = None;
            self.routes = routes;
        }
    }
    pub(crate) fn poll_media(
        &mut self,
        mut send: impl FnMut(
            Json,
            Option<crate::remote_media_channel::DeliveryPermit>,
        ) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut closed = Vec::new();
        if let Some((owner, peer)) = &mut self.direct {
            if !self
                .channels
                .get(owner)
                .is_some_and(|c| c.auth.live() && c.deadline > Instant::now())
                || !peer.poll()
            {
                self.direct = None;
            }
        }
        let direct_slot = self
            .direct
            .as_ref()
            .and_then(|(owner, _)| self.channels.get(owner))
            .filter(|c| {
                self.channels
                    .values()
                    .filter(|other| other.control && other.slot == c.slot)
                    .count()
                    == 1
            })
            .map(|c| c.slot.clone());
        for (&id, channel) in &mut self.channels {
            if channel.control || channel.rx == 0 {
                continue;
            }
            let Some(connection) = &channel.connection else {
                continue;
            };
            let slot = self
                .slots
                .get(&channel.slot)
                .ok_or(io::ErrorKind::InvalidData)?;
            let mut queued = None;
            if !channel.auth.live()
                || channel.deadline <= Instant::now()
                || channel.tx >= MAX_SEQ
                || connection
                    .deliver(|payload, permit| {
                        let ciphertext = channel
                            .encrypt(slot, payload)
                            .map_err(|_| io::ErrorKind::InvalidData)?;
                        queued = Some((
                            Json::Array(vec![
                                Json::from("frame-data"),
                                Json::Int(id),
                                Json::from(ciphertext),
                            ]),
                            permit,
                        ));
                        Ok(())
                    })
                    .is_err()
            {
                closed.push(id);
            } else if let Some((mut record, permit)) = queued {
                // Keep ordering and revocation on the existing carrier. Only
                // the already encrypted frame goes over the negotiated path.
                if direct_slot.as_ref() == Some(&channel.slot) {
                    if let Some((_, peer)) = &mut self.direct {
                        if let Some(parts) = record.as_array_mut() {
                            if let Some(payload) = parts[2].as_str() {
                                // Withhold the ciphertext prefix and authentication tag
                                // until the normal final-write permit succeeds.
                                if payload.len() > 160
                                    && peer.send(
                                        &channel.context,
                                        channel.tx,
                                        &payload[24..payload.len() - 24],
                                    )
                                {
                                    parts[2] = Json::from(encode(
                                        format!(
                                            "NXV1{}{}",
                                            &payload[..24],
                                            &payload[payload.len() - 24..]
                                        )
                                        .as_bytes(),
                                    ));
                                }
                            }
                        }
                    }
                }
                if send(record, Some(permit)).is_ok() {
                    channel.tx += 1;
                } else {
                    closed.push(id);
                }
            }
        }
        for id in closed {
            self.channels.remove(&id);
            send(close(id), None)?;
        }
        Ok(())
    }

    pub(crate) fn stale_channels(&mut self) -> Vec<Json> {
        let mut removed = Vec::new();
        self.channels.retain(|id, channel| {
            let live = channel.auth.live() && channel.deadline > Instant::now();
            if !live {
                removed.push(close(*id));
            }
            live
        });
        removed
    }

    pub(crate) fn record(
        &mut self,
        record: &Json,
        mobile: &mut Mobile,
        desktop: &mut impl Desktop,
        now: u64,
    ) -> std::io::Result<Vec<Json>> {
        let values = record.as_array().ok_or(std::io::ErrorKind::InvalidData)?;
        if values.first().and_then(Json::as_str) == Some("bound") {
            return Ok(Vec::new());
        }
        let id = values
            .get(1)
            .and_then(Json::as_i64)
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let reply = match values.first().and_then(Json::as_str) {
            Some("close") => {
                self.channels.remove(&id);
                return Ok(Vec::new());
            }
            Some("http") => self.http(record, mobile, desktop, now).map(Some),
            Some("open") => self.open_channel(values, mobile, now).map(Some),
            Some("data") => self.channel_data(values, mobile, desktop, now),
            _ => return Err(std::io::ErrorKind::InvalidData.into()),
        };
        Ok(reply
            .unwrap_or_else(|_| {
                self.channels.remove(&id);
                Some(close(id))
            })
            .into_iter()
            .collect())
    }

    fn open_channel(
        &mut self,
        record: &[Json],
        mobile: &mut Mobile,
        now: u64,
    ) -> Result<Json, Rejected> {
        let [_, id, name, path, cookie, attachment] = record else {
            return Err(Rejected);
        };
        let id = id
            .as_i64()
            .filter(|id| *id > self.last_id)
            .ok_or(Rejected)?;
        if !self.ready {
            return Err(Rejected);
        }
        self.last_id = id;
        if !self.unlocked {
            return Err(Rejected);
        }
        let (kind, attach) = match (path.as_str(), attachment.as_str()) {
            (Some("v2/control"), None) if attachment.is_null() => ("control", None),
            (Some("v2/frames"), Some(token)) if decode(token)?.len() == 32 => {
                ("frames", Some(token))
            }
            _ => return Err(Rejected),
        };
        let name = name.as_str().ok_or(Rejected)?;
        let slot = self.slots.get(name).ok_or(Rejected)?;
        let secret = slot.unseal(cookie.as_str().ok_or(Rejected)?)?;
        let nonce = encode(&entropy::<16>()?);
        let auth = mobile
            .reserve_channel(Mode::Relay, name, &secret, kind, now)
            .ok_or(Rejected)?;
        self.channels.insert(
            id,
            RelayChannel {
                auth,
                connection: None,
                slot: name.into(),
                context: format!("/v2/{kind}|{nonce}"),
                control: kind == "control",
                rx: 0,
                tx: 0,
                deadline: Instant::now() + Duration::from_secs(4),
            },
        );
        Ok(if let Some(attach) = attach {
            Json::Array(vec![
                Json::from("attach-frame"),
                Json::Int(id),
                Json::from(attach),
                Json::from(nonce),
            ])
        } else {
            data_record(id, nonce)
        })
    }

    fn channel_data(
        &mut self,
        record: &[Json],
        mobile: &mut Mobile,
        desktop: &mut impl Desktop,
        now: u64,
    ) -> Result<Option<Json>, Rejected> {
        let [_, id, boxed] = record else {
            return Err(Rejected);
        };
        let id = id.as_i64().ok_or(Rejected)?;
        let channel = self
            .channels
            .get_mut(&id)
            .filter(|channel| {
                self.unlocked
                    && channel.auth.live()
                    && Instant::now() < channel.deadline
                    && channel.rx < MAX_SEQ
                    && channel.tx < MAX_SEQ
            })
            .ok_or(Rejected)?;
        let boxed = decode(
            boxed
                .as_str()
                .filter(|text| text.len() <= 10944)
                .ok_or(Rejected)?,
        )?;
        if boxed.len() > 8208 {
            return Err(Rejected);
        }
        let slot = self.slots.get(&channel.slot).ok_or(Rejected)?;
        let (key, aad) = slot.derive(&format!("up|{}", channel.context), channel.rx, None);
        let message =
            Json::parse_bytes(&open(&key, &Slot::request_nonce(channel.rx), &aad, &boxed)?)
                .map_err(|_| Rejected)?;
        let reply = if channel.rx == 0 {
            if !channel.auth.verify(&message) {
                return Err(Rejected);
            }
            let media = mobile.media();
            channel.connection = channel
                .auth
                .connect(media.as_ref(), channel.control)
                .map_err(|_| Rejected)?;
            if channel.control {
                let mut list = control_list(mobile, desktop, now);
                if channel.connection.is_some() {
                    crate::mobile_http::add_windows(&mut list, media.as_ref());
                }
                Some(list)
            } else {
                if let Some(connection) = &channel.connection {
                    connection
                        .attach(
                            message.str_at("windowId").ok_or(Rejected)?,
                            true,
                            crate::remote_media_channel::annex_offered(&message),
                        )
                        .map_err(|_| Rejected)?;
                    if message.str_at("paintOrder") == Some("control-v1") {
                        connection.ordered_frames().map_err(|_| Rejected)?;
                    }
                }
                None
            }
        } else if channel.control && message.str_at("type") == Some("windows") {
            let mut list = control_list(mobile, desktop, now);
            let media = mobile.media();
            if channel.connection.is_some() {
                crate::mobile_http::add_windows(&mut list, media.as_ref());
            }
            Some(list)
        } else if channel.control && message.str_at("type") == Some("direct-offer") {
            let lane = match message.str_at("lane") {
                Some("wifi") => 0,
                Some("private") => 1,
                _ => return Err(Rejected),
            };
            let answer = self.routes[lane]
                .filter(|_| channel.connection.is_some())
                .and_then(|route| direct::Peer::answer(route, message.str_at("sdp")?));
            let mut sdp = String::new();
            if self.direct.as_ref().is_none_or(|(owner, _)| *owner == id) {
                self.direct = answer.map(|(peer, reply)| {
                    sdp = reply;
                    (id, peer)
                });
            }
            Some(Json::object([
                ("type", Json::from("direct-answer")),
                ("sdp", Json::from(sdp)),
                (
                    "lane",
                    Json::from(if lane == 0 { "wifi" } else { "private" }),
                ),
            ]))
        } else if channel.control && message.str_at("type") == Some("direct-stop") {
            if self.direct.as_ref().is_some_and(|(owner, _)| *owner == id) {
                self.direct = None;
            }
            None
        } else if let Some(connection) = &channel.connection {
            match connection.reply(&message) {
                Ok(reply) => reply,
                Err(_) if !channel.control => return Err(Rejected),
                Err(_) => Some(Json::object([("type", Json::from("rejected"))])),
            }
        } else if channel.control {
            Some(Json::object([(
                "type",
                Json::from(if message.str_at("type") == Some("ping") {
                    "pong"
                } else {
                    "rejected"
                }),
            )]))
        } else {
            return Err(Rejected);
        };
        channel.rx += 1;
        channel.deadline = Instant::now() + Duration::from_secs(6);
        let Some(mut reply) = reply else {
            return Ok(None);
        };
        if channel.control && matches!(reply.str_at("type"), Some("pong" | "list")) {
            reply.set(
                "directVideo",
                Json::Bool(channel.connection.is_some() && self.routes.iter().any(Option::is_some)),
            );
        }
        let reply = channel.encrypt(slot, &reply.to_bytes().map_err(|_| Rejected)?)?;
        channel.tx += 1;
        Ok(Some(data_record(id, reply)))
    }
}

fn close(id: i64) -> Json {
    Json::Array(vec![Json::from("close"), Json::Int(id)])
}
fn data_record(id: i64, payload: String) -> Json {
    Json::Array(vec![Json::from("data"), Json::Int(id), Json::from(payload)])
}

struct RelayChannel {
    auth: ChannelAuth,
    connection: Option<crate::remote_media_channel::Connection>,
    slot: String,
    context: String,
    control: bool,
    rx: u64,
    tx: u64,
    deadline: Instant,
}

impl RelayChannel {
    fn encrypt(&self, slot: &Slot, payload: &[u8]) -> Result<String, Rejected> {
        let (key, aad) = slot.derive(&format!("down|{}", self.context), self.tx, None);
        Ok(encode(&seal(
            &key,
            &Slot::request_nonce(self.tx),
            &aad,
            payload,
        )?))
    }
}

/// Cleartext carrier restricted to isolated loopback tests. Production uses WSS.
pub struct LoopbackWire {
    stream: std::net::TcpStream,
    frames: crate::mobile_ws::Frames,
}

impl LoopbackWire {
    pub fn connect(addr: std::net::SocketAddr, origin: &str) -> std::io::Result<Self> {
        use std::io::{Read, Write};
        if !addr.ip().is_loopback() || authority(origin).is_none() {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        stream.set_read_timeout(Some(Duration::from_secs(4)))?;
        stream.set_write_timeout(Some(Duration::from_secs(4)))?;
        let key = base64::encode(&entropy::<16>().map_err(|_| std::io::ErrorKind::Other)?);
        let host = origin.strip_prefix("https://").unwrap();
        write!(stream, "GET /_relay/host HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Protocol: nx.relay.v1\r\n\r\n")?;
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            if header.len() >= 8192 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let mut byte = [0];
            stream.read_exact(&mut byte)?;
            header.push(byte[0]);
        }
        let text = std::str::from_utf8(&header).map_err(std::io::Error::other)?;
        let accept = crate::mobile_ws::accept_key(&key);
        if !text.starts_with("HTTP/1.1 101 ")
            || !text.split("\r\n").any(|line| {
                line.split_once(':').is_some_and(|(name, value)| {
                    name.eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == accept
                })
            })
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            stream,
            frames: crate::mobile_ws::Frames::new(false, 65536),
        })
    }
}
impl Wire for LoopbackWire {
    fn send(&mut self, record: &Json) -> std::io::Result<()> {
        let raw = record.to_bytes().map_err(std::io::Error::other)?;
        crate::mobile_ws::send(&mut self.stream, 2, &raw, true)
    }
    fn recv(&mut self) -> std::io::Result<Option<Json>> {
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            let packet = self.frames.recv(&mut self.stream, end)?;
            match packet.opcode {
                8 => return Ok(None),
                9 => crate::mobile_ws::send(&mut self.stream, 10, &packet.body, true)?,
                10 => (),
                2 => {
                    return Json::parse_bytes(&packet.body)
                        .map(Some)
                        .map_err(std::io::Error::other)
                }
                _ => return Err(std::io::ErrorKind::InvalidData.into()),
            }
        }
    }
}

pub trait Counters {
    fn advance(&mut self, slot: &str, seq: u64) -> Result<(), Rejected>;
}

pub struct FileCounters(pub PathBuf);

impl Counters for FileCounters {
    fn advance(&mut self, slot: &str, seq: u64) -> Result<(), Rejected> {
        let _lock =
            atomic::exclusive_file_lock(&self.0.with_extension("lock")).map_err(|_| Rejected)?;
        atomic::assert_safe_path(&self.0).map_err(|_| Rejected)?;
        let mut state = match std::fs::read(&self.0) {
            Ok(bytes) => Json::parse_bytes(&bytes).map_err(|_| Rejected)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Json::object(std::iter::empty::<(&str, Json)>())
            }
            Err(_) => return Err(Rejected),
        };
        if state.as_object().is_none() || seq == 0 || seq >= MAX_SEQ {
            return Err(Rejected);
        }
        if let Some(previous) = state.get(slot) {
            let previous = previous
                .as_i64()
                .and_then(|n| u64::try_from(n).ok())
                .ok_or(Rejected)?;
            if seq <= previous {
                return Err(Rejected);
            }
        }
        state.set(slot, Json::Int(seq as i64));
        atomic::atomic_replace(&self.0, &state.to_bytes().map_err(|_| Rejected)?, true)
            .map_err(|_| Rejected)
    }
}

pub struct Slot {
    name: String,
    base: String,
    salt: [u8; 32],

    challenge: Option<(String, Instant, u64, u64)>,
    seal_key: [u8; 32],
}

fn extract(salt: &[u8; 16], key: &[u8; 32]) -> [u8; 32] {
    // HMAC pads a short salt with zero bytes to the hash block length.
    let mut padded = [0; 32];
    padded[..16].copy_from_slice(salt);
    hmac(&padded, key)
}

impl Slot {
    pub fn new(
        origin: &str,
        host: &str,
        name: &str,
        key: [u8; 32],
        seal_key: [u8; 32],
    ) -> Result<Self, Rejected> {
        let _: [u8; 16] = decode(host)?.try_into().map_err(|_| Rejected)?;
        let salt: [u8; 16] = decode(name)?.try_into().map_err(|_| Rejected)?;
        Ok(Self {
            name: name.into(),
            base: format!("{origin}/h/{host}/{name}/"),
            salt: extract(&salt, &key),
            challenge: None,
            seal_key,
        })
    }
    // Persist only the material required to reopen this route. A challenge
    // belongs to the live authenticated channel, never to a saved device.
    pub(crate) fn pairing_data(&self) -> Json {
        Json::object([
            ("base", Json::from(self.base.as_str())),
            ("salt", Json::from(encode(&self.salt))),
            ("seal", Json::from(encode(&self.seal_key))),
        ])
    }
    pub(crate) fn restore(name: &str, data: &Json) -> Option<Self> {
        let base = data.str_at("base")?;
        let (origin, route) = base.rsplit_once("/h/")?;
        let (host, tail) = route.split_once('/')?;
        if canonical_origin(origin)? != origin
            || decode(host).ok()?.len() != 16
            || decode(name).ok()?.len() != 16
            || tail != format!("{name}/")
        {
            return None;
        }
        Some(Self {
            name: name.into(),
            base: base.into(),
            challenge: None,
            salt: decode(data.str_at("salt")?).ok()?.try_into().ok()?,
            seal_key: decode(data.str_at("seal")?).ok()?.try_into().ok()?,
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn base(&self) -> &str {
        &self.base
    }

    fn derive(
        &self,
        purpose: &str,
        seq: u64,
        nonce_suffix: Option<&[u8; 12]>,
    ) -> ([u8; 32], Vec<u8>) {
        let mut aad = format!("nx1|{}|{purpose}|{seq}", self.base);
        if let Some(nonce) = nonce_suffix {
            aad.push('|');
            aad.push_str(&encode(nonce));
        }
        let mut info = aad.as_bytes().to_vec();
        info.push(1);
        (hmac(&self.salt, &info), aad.into_bytes())
    }

    fn request_nonce(seq: u64) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&seq.to_be_bytes());
        nonce
    }

    pub fn seal_channel_command(
        &self,
        context: &str,
        seq: u64,
        command: &Json,
    ) -> Result<String, Rejected> {
        let (key, aad) = self.derive(&format!("up|{context}"), seq, None);
        Ok(encode(&seal(
            &key,
            &Self::request_nonce(seq),
            &aad,
            &command.to_bytes().map_err(|_| Rejected)?,
        )?))
    }

    pub fn open_channel_payload(
        &self,
        context: &str,
        seq: u64,
        ciphertext: &str,
    ) -> Result<Vec<u8>, Rejected> {
        let (key, aad) = self.derive(&format!("down|{context}"), seq, None);
        open(&key, &Self::request_nonce(seq), &aad, &decode(ciphertext)?)
    }

    pub fn seal_request(
        &self,
        path: &str,
        seq: u64,
        request_nonce: [u8; 16],
        data: &Json,
    ) -> Result<String, Rejected> {
        let purpose = format!("req|{path}|{}", encode(&request_nonce));
        let (key, aad) = self.derive(&purpose, seq, None);
        let raw = data.to_bytes().map_err(|_| Rejected)?;
        let mut box_bytes = seq.to_be_bytes().to_vec();
        box_bytes.extend(request_nonce);
        box_bytes.extend(seal(&key, &Self::request_nonce(seq), &aad, &raw)?);
        Ok(encode(&box_bytes))
    }

    pub fn open_response(
        &self,
        path: &str,
        seq: u64,
        request_nonce: [u8; 16],
        code: u16,
        text: &str,
    ) -> Result<Json, Rejected> {
        let bytes = decode(text)?;
        let nonce = bytes.first_chunk::<12>().ok_or(Rejected)?;
        let purpose = format!("res|{code}|{path}|{}", encode(&request_nonce));
        let (key, aad) = self.derive(&purpose, seq, Some(nonce));
        let plain = open(&key, nonce, &aad, &bytes[12..])?;
        Json::parse_bytes(&plain).map_err(|_| Rejected)
    }

    fn request(&self, path: &str, text: &str) -> Result<(u64, String, Json), Rejected> {
        if text.len() > 11000 {
            return Err(Rejected);
        }
        let bytes = decode(text)?;
        if !(40..=8232).contains(&bytes.len()) {
            return Err(Rejected);
        }
        let seq = u64::from_be_bytes(*bytes.first_chunk::<8>().ok_or(Rejected)?);
        if seq == 0 || seq >= MAX_SEQ {
            return Err(Rejected);
        }
        let purpose = format!("{path}|{}", encode(&bytes[8..24]));
        let (key, aad) = self.derive(&format!("req|{purpose}"), seq, None);
        let plain = open(&key, &Self::request_nonce(seq), &aad, &bytes[24..])?;
        let data = Json::parse_bytes(&plain).map_err(|_| Rejected)?;
        Ok((seq, purpose, data))
    }

    fn answer(&self, code: u16, purpose: &str, seq: u64, data: &[u8]) -> Result<String, Rejected> {
        let nonce = entropy::<12>()?;
        let (key, aad) = self.derive(&format!("res|{code}|{purpose}"), seq, Some(&nonce));
        let mut bytes = nonce.to_vec();
        bytes.extend(seal(&key, &nonce, &aad, data)?);
        Ok(encode(&bytes))
    }

    fn cookie(&self, secret: &str) -> Result<String, Rejected> {
        let nonce = entropy::<12>()?;
        let mut bytes = nonce.to_vec();
        bytes.extend(seal(
            &self.seal_key,
            &nonce,
            self.base.as_bytes(),
            secret.as_bytes(),
        )?);
        Ok(encode(&bytes))
    }

    fn unseal(&self, text: &str) -> Result<String, Rejected> {
        let bytes = decode(text)?;
        let nonce = bytes.first_chunk::<12>().ok_or(Rejected)?;
        String::from_utf8(open(
            &self.seal_key,
            nonce,
            self.base.as_bytes(),
            &bytes[12..],
        )?)
        .map_err(|_| Rejected)
    }
}

pub struct Client<C> {
    origin: String,
    host: String,
    slots: BTreeMap<String, Slot>,
    counters: C,
    generation: u64,
    last_id: i64,
    ready: bool,
    unlocked: bool,
    channels: BTreeMap<i64, RelayChannel>,
    routes: direct::Routes,
    direct: Option<(i64, direct::Peer)>,
}
impl<C: Counters> Client<C> {
    pub fn new(origin: String, host: String, counters: C) -> Self {
        Self {
            origin,
            host,
            slots: BTreeMap::new(),
            counters,
            generation: 0,
            last_id: 0,
            ready: false,
            unlocked: false,
            channels: BTreeMap::new(),
            routes: [None, None],
            direct: None,
        }
    }

    pub fn auth(&self, secret: &str) -> Json {
        Json::Array(vec![
            Json::from("auth"),
            Json::from(self.host.as_str()),
            Json::from(secret),
        ])
    }

    pub fn ready(&mut self, record: &Json) -> Result<(), Rejected> {
        let [op, epoch] = record.as_array().ok_or(Rejected)? else {
            return Err(Rejected);
        };
        if self.ready
            || op.as_str() != Some("ready")
            || decode(epoch.as_str().ok_or(Rejected)?)?.len() != 16
        {
            return Err(Rejected);
        }
        self.last_id = 0;
        self.ready = true;
        Ok(())
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn bind(&mut self, slot: Slot, ttl: u32) -> Result<Json, Rejected> {
        if !self.ready
            || !(1..=28800).contains(&ttl)
            || slot.base != format!("{}/h/{}/{}/", self.origin, self.host, slot.name)
        {
            return Err(Rejected);
        }
        let record = Json::Array(vec![
            Json::from("bind"),
            Json::from(slot.name.as_str()),
            Json::Int(ttl.into()),
        ]);
        self.slots.insert(slot.name.clone(), slot);
        Ok(record)
    }

    #[cfg(windows)]
    pub fn restored_bindings(
        &mut self,
        mobile: &Mobile,
        now: u64,
    ) -> Result<Vec<(String, u64, Json)>, Rejected> {
        if !self.ready || !self.slots.is_empty() {
            return Err(Rejected);
        }
        mobile
            .saved_slots(&self.origin, &self.host, now)
            .into_iter()
            .map(|(slot, ttl)| {
                let name = slot.name.clone();
                let bind = self.bind(slot, ttl)?;
                Ok((name, now.saturating_add(u64::from(ttl)), bind))
            })
            .collect()
    }

    #[cfg(windows)]
    pub(crate) fn unbind(&mut self, name: &str) -> Json {
        self.slots.remove(name);
        self.channels.retain(|_, channel| channel.slot != name);
        Json::Array(vec![Json::from("unbind"), Json::from(name)])
    }

    pub fn disconnect(&mut self, mobile: &mut Mobile) {
        self.ready = false;
        self.revoke(mobile);
        self.slots.clear();
        self.channels.clear();
    }

    pub fn unlocked(&mut self, unlocked: bool, mobile: &mut Mobile) {
        self.unlocked = unlocked;
        if !unlocked {
            self.revoke(mobile);
        }
    }

    pub fn identity_changed(&mut self, mobile: &mut Mobile) {
        self.revoke(mobile);
    }

    fn revoke(&mut self, mobile: &mut Mobile) {
        self.direct = None;
        self.generation = self.generation.wrapping_add(1);
        for slot in self.slots.values_mut() {
            slot.challenge = None;
        }
        mobile.revoke_control();
    }

    pub fn http(
        &mut self,
        record: &Json,
        mobile: &mut Mobile,
        desktop: &mut impl Desktop,
        now: u64,
    ) -> Result<Json, Rejected> {
        let [op, id, name, path, cookie, boxed, ua] = record.as_array().ok_or(Rejected)? else {
            return Err(Rejected);
        };
        let id = id
            .as_i64()
            .filter(|id| *id > self.last_id)
            .ok_or(Rejected)?;
        if !self.ready || op.as_str() != Some("http") {
            return Err(Rejected);
        }
        self.last_id = id;
        let slot = self
            .slots
            .get_mut(name.as_str().ok_or(Rejected)?)
            .ok_or(Rejected)?;
        let path = format!("/{}", path.as_str().ok_or(Rejected)?);
        let post = matches!(
            path.as_str(),
            "/v2/pair" | "/v2/accounts/switch" | "/v2/resume/toggle"
        );
        if !post && !matches!(path.as_str(), "/v2/status" | "/v2/session") {
            return Err(Rejected);
        }
        let (seq, purpose, request) = slot.request(&path, boxed.as_str().ok_or(Rejected)?)?;
        let [data, csrf, challenge] = request.as_array().ok_or(Rejected)? else {
            return Err(Rejected);
        };
        if data.as_object().is_none() {
            return Err(Rejected);
        }
        self.counters.advance(&slot.name, seq)?;
        let write = post && path != "/v2/pair";
        let challenged = !write
            || slot
                .challenge
                .take()
                .is_some_and(|(expected, end, generation, epoch)| {
                    generation == self.generation
                        && epoch == mobile.epoch()
                        && Instant::now() < end
                        && challenge
                            .as_str()
                            .is_some_and(|actual| equal(actual.as_bytes(), expected.as_bytes()))
                });
        let secret = if path == "/v2/pair" {
            None
        } else {
            cookie.as_str().and_then(|text| slot.unseal(text).ok())
        };
        let mut result = if self.unlocked && challenged {
            dispatch_with_slot(
                mobile,
                desktop,
                Dispatch {
                    mode: Mode::Relay,
                    origin: &self.origin,
                    path: &path,
                    post,
                    data,
                    secret: secret.as_deref(),
                    csrf: csrf.as_str(),
                    peer: &slot.name,
                    ua: ua.as_str().ok_or(Rejected)?,
                },
                now,
                Some(slot),
            )
        } else {
            Response::error(if path == "/v2/session" && !self.unlocked {
                503
            } else {
                403
            })
        };
        if path == "/v2/session" && result.code == 200 {
            let challenge = encode(&entropy::<16>()?);
            let mut body = Json::parse_bytes(&result.body).map_err(|_| Rejected)?;
            body.set("challenge", Json::from(challenge.as_str()));
            result.body = body.to_bytes().map_err(|_| Rejected)?;
            slot.challenge = Some((
                challenge,
                Instant::now() + Duration::from_secs(10),
                self.generation,
                mobile.epoch(),
            ));
        }
        if result.body.len() > 32720 {
            result = Response::error(413);
        }
        let boxed = slot.answer(result.code, &purpose, seq, &result.body)?;
        let cookie = match result.secret {
            Some(secret) => Json::from(slot.cookie(&secret)?),
            None => Json::Null,
        };
        Ok(Json::Array(vec![
            Json::from("result"),
            Json::Int(id),
            Json::Int(result.code.into()),
            Json::from(boxed),
            cookie,
        ]))
    }
}
