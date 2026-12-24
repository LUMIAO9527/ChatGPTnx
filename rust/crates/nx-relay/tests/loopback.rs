use nx_relay::crypto;
use nx_relay::json::Json;
use nx_relay::{Config, Relay, Running};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

static COUNTER: AtomicU64 = AtomicU64::new(0);
const ORIGIN: &str = "https://relay.example.com";
const ORIGIN_HOST: &str = "relay.example.com";
const ASSET_FILES: [&str; 16] = [
    "index.html",
    "app.js",
    "relay.js",
    "tokens.css",
    "control.js",
    "keyboard.js",
    "icons.js",
    "shortcuts.js",
    "files.js",
    "notifications.js",
    "media.js",
    "window.js",
    "rtc.js",
    "viewport.js",
    "surface.js",
    "mobile.css",
];

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("nx-relay-{name}-{}-{counter}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_ui() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../src/ui")
}

fn copy_assets(public: &Path) {
    let ui = repo_ui();
    fs::create_dir_all(public).expect("create public dir");
    for name in ASSET_FILES {
        let source = if name == "tokens.css" {
            ui.join(name)
        } else {
            ui.join("remote-mobile").join(name)
        };
        fs::copy(&source, public.join(name))
            .unwrap_or_else(|error| panic!("copy {}: {error}", source.display()));
    }
}

struct Fixture {
    running: Running,
    addr: SocketAddr,
    host_id: String,
    host_secret: String,
    public: PathBuf,
    _temp: TempDir,
}

impl Fixture {
    fn new(name: &str, damage: Option<(&str, &str)>) -> Self {
        Self::build(name, damage, |_| {})
    }

    fn with_config(name: &str, adjust: impl FnOnce(&mut Config)) -> Self {
        Self::build(name, None, adjust)
    }

    fn build(name: &str, damage: Option<(&str, &str)>, adjust: impl FnOnce(&mut Config)) -> Self {
        let temp = TempDir::new(name);
        let public = temp.0.join("public");
        copy_assets(&public);
        if let Some((kind, file)) = damage {
            let target = public.join(file);
            match kind {
                "tamper" => {
                    let mut bytes = fs::read(&target).expect("read asset");
                    bytes.extend_from_slice(b"\n/* tampered */");
                    fs::write(&target, bytes).expect("write tampered asset");
                }
                "missing" => {
                    fs::remove_file(&target).expect("remove asset");
                }
                _ => panic!("unknown damage"),
            }
        }
        let host_id = crypto::random_base64url(16);
        let host_secret = crypto::random_base64url(32);
        let secret = crypto::base64url_decode(&host_secret).expect("secret bytes");
        let sum = crypto::base64url_encode(&crypto::sha256(&secret));
        let hosts = temp.0.join("hosts.json");
        fs::write(&hosts, format!("{{\"{host_id}\":\"{sum}\"}}")).expect("write hosts");
        let mut config = Config::new(ORIGIN, &hosts, &public, "127.0.0.1", 0).expect("config");
        adjust(&mut config);
        let running = Relay::bind(config).expect("bind relay");
        let addr = running.local_addr();
        Self {
            running,
            addr,
            host_id,
            host_secret,
            public,
            _temp: temp,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.running.shutdown();
    }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = format!("{method} {path} HTTP/1.1\r\n").into_bytes();
    for (name, value) in headers {
        raw.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    if let Some(body) = body {
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            raw.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
    }
    raw.extend_from_slice(b"Connection: close\r\n\r\n");
    if let Some(body) = body {
        raw.extend_from_slice(body);
    }
    let _ = stream.write_all(&raw);
    let mut response = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(_) => break,
        }
    }
    parse_http(&response)
}

fn parse_http(raw: &[u8]) -> HttpResponse {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("http header terminator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status = status_line
        .split(' ')
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .expect("status code");
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.to_owned(), value.trim().to_owned()))
        })
        .collect();
    let mut body = raw[split + 4..].to_vec();
    let chunked = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding") && value.eq_ignore_ascii_case("chunked")
    });
    if chunked {
        let mut decoded = Vec::new();
        let mut position = 0usize;
        while position < body.len() {
            let Some(line_end) = body[position..]
                .windows(2)
                .position(|window| window == b"\r\n")
                .map(|offset| position + offset)
            else {
                break;
            };
            let size_text = String::from_utf8_lossy(&body[position..line_end]);
            let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
                .unwrap_or(0);
            position = line_end + 2;
            if size == 0 || position + size > body.len() {
                break;
            }
            decoded.extend_from_slice(&body[position..position + size]);
            position += size + 2;
        }
        body = decoded;
    }
    HttpResponse {
        status,
        headers,
        body,
    }
}

fn raw_exchange(addr: SocketAddr, raw: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect(addr).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    stream.write_all(raw).map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(response)
}

fn raw_http(addr: SocketAddr, raw: &[u8], timeout: Duration) -> HttpResponse {
    parse_http(&raw_exchange(addr, raw, timeout).expect("raw exchange"))
}

fn simple_get(addr: SocketAddr, path: &str, host: Option<&str>) -> HttpResponse {
    let mut headers = Vec::new();
    if let Some(host) = host {
        headers.push(("Host", host));
    }
    http_request(addr, "GET", path, &headers, None)
}

#[derive(Debug)]
enum WsEvent {
    Binary(Vec<u8>),
    Text(Vec<u8>),
    Close(Option<u16>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
}

struct WsClient {
    stream: TcpStream,
    buffer: Vec<u8>,
    position: usize,
}

impl WsClient {
    fn connect(
        addr: SocketAddr,
        path: &str,
        host: Option<&str>,
        origin: Option<&str>,
        cookie: Option<&str>,
        protocol: Option<&str>,
    ) -> Result<Self, String> {
        let mut stream = TcpStream::connect(addr).map_err(|error| error.to_string())?;
        let _ = stream.set_nodelay(true);
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let mut raw = format!(
            "GET {path} HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
        );
        if let Some(host) = host {
            raw.push_str(&format!("Host: {host}\r\n"));
        }
        if let Some(origin) = origin {
            raw.push_str(&format!("Origin: {origin}\r\n"));
        }
        if let Some(cookie) = cookie {
            raw.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        if let Some(protocol) = protocol {
            raw.push_str(&format!("Sec-WebSocket-Protocol: {protocol}\r\n"));
        }
        raw.push_str("\r\n");
        stream
            .write_all(raw.as_bytes())
            .map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut buffer = Vec::new();
        let header_end = loop {
            if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break index;
            }
            let mut temporary = [0u8; 1024];
            let count = stream
                .read(&mut temporary)
                .map_err(|error| error.to_string())?;
            if count == 0 {
                return Err("closed during handshake".to_owned());
            }
            buffer.extend_from_slice(&temporary[..count]);
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        if !head.starts_with("HTTP/1.1 101 ") {
            return Err(format!("handshake failed: {head}"));
        }
        let headers: Vec<(String, String)> = head
            .split("\r\n")
            .skip(1)
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect();
        let header_value = |name: &str| {
            headers
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.as_str())
        };
        if header_value("sec-websocket-accept") != Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=") {
            return Err("bad accept".to_owned());
        }
        if let Some(protocol) = protocol {
            if header_value("sec-websocket-protocol") != Some(protocol) {
                return Err("bad subprotocol".to_owned());
            }
        }
        let leftover = buffer[header_end + 4..].to_vec();
        Ok(Self {
            stream,
            buffer: leftover,
            position: 0,
        })
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) {
        let mask = crypto::random_bytes(4);
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0f));
        if payload.len() <= 125 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= 65_535 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (index, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[index % 4]);
        }
        self.stream.write_all(&frame).expect("ws write");
    }

    fn send_binary(&mut self, payload: &[u8]) {
        self.send_frame(2, payload);
    }

    fn send_json(&mut self, value: &Json) {
        self.send_binary(value.to_compact().as_bytes());
    }

    fn fill(&mut self, timeout: Duration) -> Result<(), String> {
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| error.to_string())?;
        let mut temporary = [0u8; 8192];
        let count = self
            .stream
            .read(&mut temporary)
            .map_err(|error| error.to_string())?;
        if count == 0 {
            return Err("eof".to_owned());
        }
        self.buffer.extend_from_slice(&temporary[..count]);
        Ok(())
    }

    fn available(&self) -> &[u8] {
        &self.buffer[self.position..]
    }

    fn ensure(&mut self, needed: usize, timeout: Duration) -> Result<(), String> {
        while self.available().len() < needed {
            self.fill(timeout)?;
        }
        Ok(())
    }

    fn take(&mut self, count: usize) -> Vec<u8> {
        if self.position > 0 && self.position == self.buffer.len() {
            self.buffer.clear();
            self.position = 0;
        }
        let data = self.available()[..count].to_vec();
        self.position += count;
        data
    }

    fn recv_event(&mut self, timeout: Duration) -> Result<WsEvent, String> {
        self.ensure(2, timeout)?;
        let header = self.take(2);
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let mut length = u64::from(header[1] & 0x7f);
        if length == 126 {
            self.ensure(2, timeout)?;
            let bytes = self.take(2);
            length = u64::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        } else if length == 127 {
            self.ensure(8, timeout)?;
            let bytes = self.take(8);
            length = u64::from_be_bytes(bytes.try_into().unwrap());
        }
        let mask = if masked {
            self.ensure(4, timeout)?;
            Some(self.take(4))
        } else {
            None
        };
        let length = length as usize;
        self.ensure(length, timeout)?;
        let mut payload = self.take(length);
        if let Some(mask) = mask {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        match opcode {
            1 => Ok(WsEvent::Text(payload)),
            2 => Ok(WsEvent::Binary(payload)),
            8 => Ok(WsEvent::Close(if payload.len() >= 2 {
                Some(u16::from_be_bytes([payload[0], payload[1]]))
            } else {
                None
            })),
            9 => Ok(WsEvent::Ping(payload)),
            10 => Ok(WsEvent::Pong(payload)),
            _ => Err(format!("unexpected opcode {opcode}")),
        }
    }

    fn recv_event_auto_pong(&mut self, timeout: Duration) -> Result<WsEvent, String> {
        loop {
            match self.recv_event(timeout)? {
                WsEvent::Ping(payload) => {
                    self.send_frame(10, &payload);
                }
                other => return Ok(other),
            }
        }
    }

    fn recv_binary(&mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        loop {
            match self.recv_event_auto_pong(timeout)? {
                WsEvent::Binary(payload) => return Ok(payload),
                WsEvent::Close(code) => return Err(format!("closed {code:?}")),
                WsEvent::Pong(_) | WsEvent::Ping(_) => {}
                WsEvent::Text(payload) => return Ok(payload),
            }
        }
    }

    fn recv_json(&mut self, timeout: Duration) -> Result<Json, String> {
        let payload = self.recv_binary(timeout)?;
        Json::parse_lossy(&payload).map_err(|error| error.to_string())
    }

    fn close_clean(&mut self) {
        self.send_frame(8, &1000u16.to_be_bytes());
        let _ = self.recv_event(Duration::from_millis(500));
    }
}

fn try_connect_host(fixture: &Fixture) -> Result<WsClient, String> {
    let mut client = WsClient::connect(
        fixture.addr,
        "/_relay/host",
        Some(ORIGIN_HOST),
        None,
        None,
        Some("nx.relay.v1"),
    )?;
    client.send_json(&Json::Array(vec![
        Json::from("auth"),
        Json::from(fixture.host_id.as_str()),
        Json::from(fixture.host_secret.as_str()),
    ]));
    let ready = client.recv_json(Duration::from_secs(2))?;
    let array = ready.as_array().ok_or("ready record was not an array")?;
    if array[0].as_str() != Some("ready") {
        return Err("host was not accepted".to_owned());
    }
    if array[1].as_str().map(str::len) != Some(22) {
        return Err("invalid ready epoch".to_owned());
    }
    Ok(client)
}

fn connect_host(fixture: &Fixture) -> WsClient {
    try_connect_host(fixture).expect("host handshake")
}

fn slot_id(index: u8) -> String {
    crypto::base64url_encode(&[index.wrapping_add(1); 16])
}

fn bind_slot(client: &mut WsClient, slot: &str) -> Json {
    client.send_json(&Json::Array(vec![
        Json::from("bind"),
        Json::from(slot),
        Json::Int(60),
    ]));
    client
        .recv_json(Duration::from_secs(2))
        .expect("bound record")
}

fn cookie_value() -> String {
    crypto::base64url_encode(&[0x5au8; 71])
}

fn expected_version(public: &Path) -> String {
    let mut names = ASSET_FILES.to_vec();
    names.sort_unstable();
    let mut bytes = Vec::new();
    for name in names {
        bytes.extend_from_slice(&fs::read(public.join(name)).unwrap_or_default());
    }
    crypto::hex(&crypto::sha256(&bytes))[..12].to_owned()
}

#[test]
fn healthz_and_asset_digest_verification_fail_closed() {
    let fixture = Fixture::new("assets", None);
    let health = simple_get(fixture.addr, "/healthz", None);
    assert_eq!(health.status, 200);
    assert_eq!(health.body, b"ok");
    assert_eq!(
        health.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        health.header("cache-control"),
        Some("no-store, no-cache, must-revalidate")
    );
    assert_eq!(health.header("pragma"), Some("no-cache"));
    assert_eq!(health.header("expires"), Some("0"));
    assert_eq!(health.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(health.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(health.header("x-nx"), Some("2"));
    assert!(
        health
            .header("content-security-policy")
            .unwrap()
            .contains("connect-src 'self' wss://relay.example.com")
    );
    assert_eq!(health.header("transfer-encoding"), Some("chunked"));

    let mut host = connect_host(&fixture);
    let slot = slot_id(1);
    assert_eq!(
        bind_slot(&mut host, &slot).as_array().unwrap()[0].as_str(),
        Some("bound")
    );
    let version = expected_version(&fixture.public);
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let index = simple_get(fixture.addr, &base, Some(ORIGIN_HOST));
    assert_eq!(index.status, 200);
    assert!(index.header("set-cookie").is_none());
    assert_eq!(
        index.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        index.header("cache-control"),
        Some("no-store, no-cache, must-revalidate")
    );
    let text = String::from_utf8_lossy(&index.body).into_owned();
    assert!(!text.contains("__NXV__"));
    assert!(!text.contains("__SRI_"));
    assert!(text.contains(&format!("app.js?v={version}")));
    for name in ["app.js", "tokens.css", "mobile.css"] {
        let asset = simple_get(
            fixture.addr,
            &format!("{base}{name}?v={version}"),
            Some(ORIGIN_HOST),
        );
        assert_eq!(asset.status, 200, "{name}");
        let expected = String::from_utf8_lossy(&fs::read(fixture.public.join(name)).unwrap())
            .replace("__NXV__", &version)
            .into_bytes();
        assert_eq!(asset.body, expected, "{name}");
        let hash = crypto::base64_encode(&crypto::sha256(&asset.body));
        assert!(text.contains(&hash), "{name} SRI hash missing from index");
        let content_type = if name.ends_with(".css") {
            "text/css; charset=utf-8"
        } else {
            "text/javascript; charset=utf-8"
        };
        assert_eq!(asset.header("content-type"), Some(content_type), "{name}");
        let public = simple_get(
            fixture.addr,
            &format!("/assets/{version}/{name}"),
            Some(ORIGIN_HOST),
        );
        assert_eq!(public.body, asset.body, "{name}");
        assert_eq!(
            public.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
    }
    for name in [
        "relay.js",
        "control.js",
        "keyboard.js",
        "window.js",
        "rtc.js",
        "viewport.js",
        "surface.js",
    ] {
        let asset = simple_get(
            fixture.addr,
            &format!("{base}{name}?v={version}"),
            Some(ORIGIN_HOST),
        );
        assert_eq!(asset.status, 200, "{name}");
    }
    assert_eq!(
        simple_get(fixture.addr, &format!("{base}app.js"), Some(ORIGIN_HOST)).status,
        409
    );
    assert_eq!(
        simple_get(
            fixture.addr,
            &format!("{base}app.js?v=stale"),
            Some(ORIGIN_HOST)
        )
        .status,
        409
    );
    assert_eq!(
        simple_get(
            fixture.addr,
            &format!("{base}v2/session?v={version}"),
            Some(ORIGIN_HOST)
        )
        .status,
        403
    );
    host.close_clean();

    for damage in [("tamper", "viewport.js"), ("missing", "index.html")] {
        let broken = Fixture::new("broken", Some(damage));
        let health = simple_get(broken.addr, "/healthz", None);
        assert_eq!(health.status, 503);
        assert_eq!(health.body, b"invalid assets");
        let mut host = connect_host(&broken);
        let slot = slot_id(2);
        bind_slot(&mut host, &slot);
        let base = format!("/h/{}/{slot}/", broken.host_id);
        let index = simple_get(broken.addr, &base, Some(ORIGIN_HOST));
        assert_eq!(index.status, 503);
        assert_eq!(
            index.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        let text = String::from_utf8_lossy(&index.body);
        assert!(text.contains("data-state=\"assets\""));
        assert!(text.contains(">重试</button>"));
        assert!(!text.contains("type=\"module\""));
        let asset = simple_get(
            broken.addr,
            &format!("{base}app.js?v={}", expected_version(&broken.public)),
            Some(ORIGIN_HOST),
        );
        assert_eq!(asset.status, 503);
        assert!(asset.body.is_empty());
        host.close_clean();
    }
}

#[test]
fn public_assets_keep_the_reviewed_previous_generation_without_a_slot() {
    let fixture = Fixture::with_config("previous-assets", |config| {
        let folder = config.public_path.parent().unwrap();
        let previous = folder.join("previous-public");
        copy_assets(&previous);
        let added = ["media.js", "icons.js", "shortcuts.js", "files.js"];
        for name in added {
            fs::remove_file(previous.join(name)).unwrap();
        }
        let file = previous.join("app.js");
        let mut app = fs::read(&file).unwrap();
        app.extend_from_slice(b"\n// Prior generation fixture.\n");
        fs::write(&file, app).unwrap();
        let raw: Vec<_> = ASSET_FILES
            .iter()
            .filter(|name| !added.contains(name))
            .map(|name| (*name, fs::read(previous.join(name)).unwrap()))
            .collect();
        let entries: Vec<_> = raw
            .iter()
            .map(|(name, bytes)| (*name, bytes.as_slice()))
            .collect();
        fs::write(
            folder.join("previous-source.sha256"),
            nx_relay::assets::source_digest(&entries),
        )
        .unwrap();
    });
    let previous = fixture.public.parent().unwrap().join("previous-public");
    let version = expected_version(&previous);
    let response = simple_get(
        fixture.addr,
        &format!("/assets/{version}/app.js?v={version}"),
        Some(ORIGIN_HOST),
    );
    assert_eq!(response.status, 200);
    assert!(response.body.ends_with(b"\n// Prior generation fixture.\n"));
    assert_eq!(
        response.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(
        simple_get(
            fixture.addr,
            &format!("/assets/{version}/app.js?v=stale"),
            Some(ORIGIN_HOST)
        )
        .status,
        409
    );
}

#[test]
fn slot_cap_allows_ten_and_rejects_eleventh_cleanly() {
    let fixture = Fixture::new("slots", None);
    let mut host = connect_host(&fixture);
    let mut slots = Vec::new();
    for index in 0..10 {
        let slot = slot_id(index);
        let bound = bind_slot(&mut host, &slot);
        assert_eq!(bound.as_array().unwrap()[0].as_str(), Some("bound"));
        assert_eq!(bound.as_array().unwrap()[1].as_str(), Some(slot.as_str()));
        slots.push(slot);
    }
    // Re-binding an existing slot does not count as an eleventh device.
    assert_eq!(
        bind_slot(&mut host, &slots[0]).as_array().unwrap()[0].as_str(),
        Some("bound")
    );
    host.send_json(&Json::Array(vec![
        Json::from("bind"),
        Json::from(slot_id(10)),
        Json::Int(60),
    ]));
    let mut rejected = true;
    match host.recv_event(Duration::from_secs(1)) {
        Ok(WsEvent::Binary(payload)) => {
            let value = Json::parse_lossy(&payload).unwrap();
            rejected = value.as_array().unwrap()[0].as_str() != Some("bound");
        }
        Ok(WsEvent::Close(_)) | Err(_) => {}
        Ok(_) => {}
    }
    assert!(rejected, "eleventh bind must not succeed");
    // The process stays healthy and a fresh host connection can bind again.
    assert_eq!(simple_get(fixture.addr, "/healthz", None).status, 200);
    let mut fresh = connect_host(&fixture);
    let bound = bind_slot(&mut fresh, &slot_id(0));
    assert_eq!(bound.as_array().unwrap()[0].as_str(), Some("bound"));
    fresh.close_clean();
}

#[test]
fn rate_limit_returns_429_caps_and_path_traversal_rejected() {
    let fixture = Fixture::new("limits", None);
    let mut stream = TcpStream::connect(fixture.addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut pipelined = Vec::new();
    for index in 0..400 {
        let tail = if index == 399 {
            "Connection: close\r\n"
        } else {
            ""
        };
        pipelined.extend_from_slice(
            format!("GET / HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\n{tail}\r\n").as_bytes(),
        );
    }
    stream.write_all(&pipelined).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let mut statuses = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = raw[cursor..]
        .windows(9)
        .position(|window| window == b"HTTP/1.1 ")
    {
        let start = cursor + offset + 9;
        if start + 3 > raw.len() {
            break;
        }
        let status = String::from_utf8_lossy(&raw[start..start + 3])
            .parse::<u16>()
            .unwrap_or(0);
        statuses.push(status);
        cursor = start + 3;
    }
    assert!(statuses.len() > 61, "responses: {}", statuses.len());
    assert_eq!(statuses[0], 200);
    assert!(statuses.contains(&429));
    assert!(statuses.iter().filter(|status| **status == 200).count() >= 60);

    let fixture = Fixture::new("routes", None);
    let mut host = connect_host(&fixture);
    let slot = slot_id(3);
    bind_slot(&mut host, &slot);
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    for path in [
        format!("{base}../secret"),
        format!("{base}%2e%2e/secret"),
        format!("{base}//etc/passwd"),
        format!("{base}.."),
        format!("{base}sub/../secret"),
        "/../secret".to_owned(),
        "/h/../../etc/passwd".to_owned(),
    ] {
        let response = simple_get(fixture.addr, &path, Some(ORIGIN_HOST));
        assert_eq!(response.status, 403, "{path}");
        assert!(response.body.is_empty());
    }
    let with_origin = http_request(
        fixture.addr,
        "GET",
        &base,
        &[("Host", ORIGIN_HOST), ("Origin", ORIGIN)],
        None,
    );
    assert_eq!(with_origin.status, 200);
    let wrong_origin = http_request(
        fixture.addr,
        "GET",
        &base,
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", "https://other.example.com"),
        ],
        None,
    );
    assert_eq!(wrong_origin.status, 403);
    let duplicate_host = http_request(
        fixture.addr,
        "GET",
        &base,
        &[("Host", ORIGIN_HOST), ("Host", ORIGIN_HOST)],
        None,
    );
    assert_eq!(duplicate_host.status, 403);
    let oversized = vec![0u8; 12289];
    let too_large = http_request(
        fixture.addr,
        "POST",
        &format!("{base}v2/pair"),
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", ORIGIN),
            ("Content-Type", "application/octet-stream"),
        ],
        Some(&oversized),
    );
    assert_eq!(too_large.status, 413);
    let wrong_type = http_request(
        fixture.addr,
        "POST",
        &format!("{base}v2/pair"),
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", ORIGIN),
            ("Content-Type", "text/plain"),
        ],
        Some(&[1u8; 64]),
    );
    assert_eq!(wrong_type.status, 403);
    let no_box = http_request(
        fixture.addr,
        "GET",
        &format!("{base}v2/status"),
        &[("Host", ORIGIN_HOST), ("Origin", ORIGIN)],
        None,
    );
    assert_eq!(no_box.status, 403);
    host.close_clean();
}

fn host_result_record(id: i64, status: i64, body: &[u8], cookie: Option<&str>) -> Json {
    Json::Array(vec![
        Json::from("result"),
        Json::Int(id),
        Json::Int(status),
        Json::from(crypto::base64url_encode(body)),
        cookie.map(Json::from).unwrap_or(Json::Null),
    ])
}

#[test]
fn encrypted_v2_forwarding_roundtrip_without_decrypting() {
    let fixture = Fixture::new("forward", None);
    let mut host = connect_host(&fixture);
    let slot = slot_id(4);
    bind_slot(&mut host, &slot);
    let cookie = cookie_value();
    let cookie_header = format!("__Host-nx_{}={cookie}", fixture.host_id);
    let base = format!("/h/{}/{slot}/", fixture.host_id);

    let box_bytes = [0xabu8; 64];
    let box_value = crypto::base64url_encode(&box_bytes);
    let request_thread = {
        let addr = fixture.addr;
        let path = format!("{base}v2/status");
        let box_value = box_value.clone();
        let cookie_header = cookie_header.clone();
        thread::spawn(move || {
            let headers = [
                ("Host", ORIGIN_HOST),
                ("Origin", ORIGIN),
                ("Sec-Fetch-Site", "same-origin"),
                ("X-NX-Box", box_value.as_str()),
                ("Cookie", cookie_header.as_str()),
                ("User-Agent", "fixture-agent"),
            ];
            http_request(addr, "GET", &path, &headers, None)
        })
    };
    let record = host.recv_json(Duration::from_secs(2)).expect("http record");
    let fields = record.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("http"));
    let id = fields[1].as_integer().unwrap();
    assert_eq!(fields[2].as_str(), Some(slot.as_str()));
    assert_eq!(fields[3].as_str(), Some("v2/status"));
    assert_eq!(fields[4].as_str(), Some(cookie.as_str()));
    assert_eq!(fields[5].as_str(), Some(box_value.as_str()));
    assert_eq!(fields[6].as_str(), Some("fixture-agent"));
    let response_cipher = [0xcdu8; 100];
    host.send_json(&host_result_record(id, 200, &response_cipher, None));
    let response = request_thread.join().expect("thread");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, response_cipher);
    assert_eq!(
        response.header("content-type"),
        Some("application/octet-stream; charset=utf-8")
    );
    assert_eq!(
        response.header("cache-control"),
        Some("no-store, no-cache, must-revalidate")
    );
    assert!(response.header("set-cookie").is_none());

    let post_body = [0x99u8; 80];
    let post_thread = {
        let addr = fixture.addr;
        let path = format!("{base}v2/pair");
        let body = post_body.to_vec();
        thread::spawn(move || {
            let headers = [
                ("Host", ORIGIN_HOST),
                ("Origin", ORIGIN),
                ("Content-Type", "application/octet-stream"),
            ];
            http_request(addr, "POST", &path, &headers, Some(&body))
        })
    };
    let record = host.recv_json(Duration::from_secs(2)).expect("post record");
    let fields = record.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("http"));
    let post_id = fields[1].as_integer().unwrap();
    assert_eq!(fields[3].as_str(), Some("v2/pair"));
    assert_eq!(fields[4].as_str(), Some(""));
    assert_eq!(
        fields[5].as_str(),
        Some(crypto::base64url_encode(&post_body).as_str())
    );
    let reply_cookie = cookie_value();
    let reply_body = [0x77u8; 48];
    host.send_json(&host_result_record(
        post_id,
        200,
        &reply_body,
        Some(&reply_cookie),
    ));
    let response = post_thread.join().expect("thread");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, reply_body);
    assert_eq!(
        response.header("set-cookie"),
        Some(
            format!(
                "__Host-nx_{}={slot}.{reply_cookie}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000",
                fixture.host_id
            )
            .as_str()
        )
    );

    // Offline non-revoked slot returns the plain 503 offline message.
    let offline = http_request(
        fixture.addr,
        "GET",
        &format!("/h/{}/{}/v2/status", fixture.host_id, slot_id(5)),
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", ORIGIN),
            ("X-NX-Box", box_value.as_str()),
        ],
        None,
    );
    assert_eq!(offline.status, 503);
    assert_eq!(
        offline.body,
        "电脑暂时离线，请在电脑上开启远程连接。电脑恢复后本页会自动重连。".as_bytes()
    );
    // Revoked slot is rejected with 403.
    let revoke_slot = slot_id(6);
    bind_slot(&mut host, &revoke_slot);
    host.send_json(&Json::Array(vec![
        Json::from("unbind"),
        Json::from(revoke_slot.as_str()),
    ]));
    let revoked = http_request(
        fixture.addr,
        "GET",
        &format!("/h/{}/{revoke_slot}/v2/status", fixture.host_id),
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", ORIGIN),
            ("X-NX-Box", box_value.as_str()),
        ],
        None,
    );
    assert_eq!(revoked.status, 403);
    assert!(revoked.body.is_empty());

    let current_cookie = format!("__Host-nx_{}={slot}.{reply_cookie}", fixture.host_id);
    let stale_probe = http_request(
        fixture.addr,
        "GET",
        &format!("/h/{}/{revoke_slot}/v2/session", fixture.host_id),
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", ORIGIN),
            ("X-NX-Box", box_value.as_str()),
            ("Cookie", current_cookie.as_str()),
        ],
        None,
    );
    assert_eq!(stale_probe.header("x-nx-authorization"), Some("revoked"));
    assert!(stale_probe.header("set-cookie").is_none());

    // Mobile control channel: encrypted context and payloads pass unchanged.
    let mut control = WsClient::connect(
        fixture.addr,
        &format!("{base}v2/control"),
        Some(ORIGIN_HOST),
        Some(ORIGIN),
        Some(&cookie_header),
        None,
    )
    .expect("control handshake");
    let open = host.recv_json(Duration::from_secs(2)).expect("open record");
    let open_fields = open.as_array().unwrap();
    assert_eq!(open_fields[0].as_str(), Some("open"));
    let control_id = open_fields[1].as_integer().unwrap();
    assert_eq!(open_fields[2].as_str(), Some(slot.as_str()));
    assert_eq!(open_fields[3].as_str(), Some("v2/control"));
    assert_eq!(open_fields[4].as_str(), Some(cookie.as_str()));
    assert!(matches!(open_fields[5], Json::Null));
    let context16 = [
        0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x01,
    ];
    host.send_json(&Json::Array(vec![
        Json::from("data"),
        Json::Int(control_id),
        Json::from(crypto::base64url_encode(&context16)),
    ]));
    assert_eq!(
        control.recv_binary(Duration::from_secs(2)).unwrap(),
        context16
    );
    let down_payload = [0x5eu8; 200];
    host.send_json(&Json::Array(vec![
        Json::from("data"),
        Json::Int(control_id),
        Json::from(crypto::base64url_encode(&down_payload)),
    ]));
    assert_eq!(
        control.recv_binary(Duration::from_secs(2)).unwrap(),
        down_payload
    );
    let up_payload = [0x7au8; 110];
    control.send_binary(&up_payload);
    let record = host.recv_json(Duration::from_secs(2)).expect("data record");
    let fields = record.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("data"));
    assert_eq!(fields[1].as_integer(), Some(control_id));
    assert_eq!(
        fields[2].as_str(),
        Some(crypto::base64url_encode(&up_payload).as_str())
    );

    // Mobile frames channel and host attachment forward opaque frames.
    let mut phone_frames = WsClient::connect(
        fixture.addr,
        &format!("{base}v2/frames"),
        Some(ORIGIN_HOST),
        Some(ORIGIN),
        Some(&cookie_header),
        None,
    )
    .expect("frames handshake");
    let open = host.recv_json(Duration::from_secs(2)).expect("frames open");
    let open_fields = open.as_array().unwrap();
    assert_eq!(open_fields[0].as_str(), Some("open"));
    let frames_id = open_fields[1].as_integer().unwrap();
    assert_eq!(open_fields[3].as_str(), Some("v2/frames"));
    let token = open_fields[5].as_str().expect("frame token").to_owned();
    assert_eq!(token.len(), 43);
    let mut host_frames = WsClient::connect(
        fixture.addr,
        "/_relay/frames",
        Some(ORIGIN_HOST),
        None,
        None,
        Some("nx.relay.v1"),
    )
    .expect("host frames handshake");
    host_frames.send_json(&Json::Array(vec![
        Json::from("attach"),
        Json::from(token.as_str()),
    ]));
    thread::sleep(Duration::from_millis(50));
    host_frames.send_binary(&context16);
    assert_eq!(
        phone_frames.recv_binary(Duration::from_secs(2)).unwrap(),
        context16
    );
    let phone_frame = [0x3cu8; 90];
    phone_frames.send_binary(&phone_frame);
    assert_eq!(
        host_frames.recv_binary(Duration::from_secs(2)).unwrap(),
        phone_frame
    );
    let host_frame = [0x9du8; 500];
    host_frames.send_binary(&host_frame);
    assert_eq!(
        phone_frames.recv_binary(Duration::from_secs(2)).unwrap(),
        host_frame
    );
    assert_eq!(frames_id, control_id + 1);

    // A maximal fragmented frame may queue while the phone handles control.
    let mut high_resolution = Vec::new();
    for (index, size) in (0..1536 * 1024).step_by(48 * 1024).enumerate() {
        let len = (1536 * 1024 - size).min(48 * 1024) + 50;
        let chunk = vec![index as u8; len];
        host_frames.send_binary(&chunk);
        high_resolution.push(chunk);
    }
    control.send_frame(9, b"ping-check");
    loop {
        match control.recv_event(Duration::from_secs(2)).unwrap() {
            WsEvent::Pong(payload) => {
                assert_eq!(payload, b"ping-check");
                break;
            }
            WsEvent::Ping(payload) => control.send_frame(10, &payload),
            other => panic!("unexpected event {other:?}"),
        }
    }
    for chunk in high_resolution {
        assert_eq!(
            phone_frames.recv_binary(Duration::from_secs(2)).unwrap(),
            chunk
        );
    }
    // Closing the host frame attachment notifies the host and closes phones.
    host_frames.close_clean();
    let close_record = host
        .recv_json(Duration::from_secs(2))
        .expect("frames close");
    let close_fields = close_record.as_array().unwrap();
    assert_eq!(close_fields[0].as_str(), Some("close"));
    assert_eq!(close_fields[1].as_integer(), Some(frames_id));
    let frames_close = phone_frames.recv_event(Duration::from_secs(2));
    assert!(matches!(
        frames_close,
        Ok(WsEvent::Close(Some(1013))) | Err(_)
    ));
    host.close_clean();
    let teardown = control.recv_event(Duration::from_secs(2));
    assert!(matches!(teardown, Ok(WsEvent::Close(Some(1013))) | Err(_)));
}

#[test]
fn websocket_auth_close_and_host_teardown() {
    let fixture = Fixture::new("ws", None);
    // Invalid secret closes with 1008.
    let mut bad = WsClient::connect(
        fixture.addr,
        "/_relay/host",
        Some(ORIGIN_HOST),
        None,
        None,
        Some("nx.relay.v1"),
    )
    .expect("handshake");
    bad.send_json(&Json::Array(vec![
        Json::from("auth"),
        Json::from(fixture.host_id.as_str()),
        Json::from(crypto::random_base64url(32).as_str()),
    ]));
    let event = bad.recv_event(Duration::from_secs(2)).expect("close frame");
    assert!(matches!(event, WsEvent::Close(Some(1008))), "{event:?}");

    // A duplicate host connection is rejected with 1013.
    let mut host = connect_host(&fixture);
    let mut second = WsClient::connect(
        fixture.addr,
        "/_relay/host",
        Some(ORIGIN_HOST),
        None,
        None,
        Some("nx.relay.v1"),
    )
    .expect("handshake");
    second.send_json(&Json::Array(vec![
        Json::from("auth"),
        Json::from(fixture.host_id.as_str()),
        Json::from(fixture.host_secret.as_str()),
    ]));
    let event = second
        .recv_event(Duration::from_secs(2))
        .expect("close frame");
    assert!(matches!(event, WsEvent::Close(Some(1013))), "{event:?}");

    let slot = slot_id(7);
    bind_slot(&mut host, &slot);
    let cookie = cookie_value();
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let cookie_header = format!("__Host-nx_{}={cookie}", fixture.host_id);
    let mut control = WsClient::connect(
        fixture.addr,
        &format!("{base}v2/control"),
        Some(ORIGIN_HOST),
        Some(ORIGIN),
        Some(&cookie_header),
        None,
    )
    .expect("control handshake");
    let open = host.recv_json(Duration::from_secs(2)).expect("open");
    let control_id = open.as_array().unwrap()[1].as_integer().unwrap();
    control.send_frame(9, b"hello");
    loop {
        match control.recv_event(Duration::from_secs(2)).unwrap() {
            WsEvent::Pong(payload) => {
                assert_eq!(payload, b"hello");
                break;
            }
            WsEvent::Ping(payload) => control.send_frame(10, &payload),
            other => panic!("unexpected control event {other:?}"),
        }
    }
    // Phone disconnect notifies the host with a close record.
    control.close_clean();
    let record = host
        .recv_json(Duration::from_secs(2))
        .expect("close record");
    let fields = record.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("close"));
    assert_eq!(fields[1].as_integer(), Some(control_id));

    // Host disconnect closes paired phone sockets with 1013 and the slot
    // becomes offline for new HTTP requests.
    let mut control = WsClient::connect(
        fixture.addr,
        &format!("{base}v2/control"),
        Some(ORIGIN_HOST),
        Some(ORIGIN),
        Some(&cookie_header),
        None,
    )
    .expect("control handshake");
    host.recv_json(Duration::from_secs(2)).expect("open");
    host.close_clean();
    let event = control.recv_event(Duration::from_secs(2));
    assert!(matches!(event, Ok(WsEvent::Close(Some(1013))) | Err(_)));
    let box_value = crypto::base64url_encode(&[1u8; 64]);
    let offline = http_request(
        fixture.addr,
        "GET",
        &format!("{base}v2/status"),
        &[
            ("Host", ORIGIN_HOST),
            ("Origin", ORIGIN),
            ("X-NX-Box", box_value.as_str()),
        ],
        None,
    );
    assert_eq!(offline.status, 503);
    assert_eq!(
        offline.body,
        "电脑暂时离线，请在电脑上开启远程连接。电脑恢复后本页会自动重连。".as_bytes()
    );
}

#[test]
fn chunked_post_decodes_multiple_chunks() {
    let fixture = Fixture::new("chunked-post", None);
    let mut host = connect_host(&fixture);
    let slot = slot_id(20);
    bind_slot(&mut host, &slot);
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let body: Vec<u8> = (0..150u32).map(|index| (index * 7 % 251) as u8).collect();
    let chunks = [&body[..97], &body[97..108], &body[108..]];
    let mut raw = format!(
        "POST {base}v2/pair HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\nOrigin: {ORIGIN}\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    for (index, chunk) in chunks.iter().enumerate() {
        raw.extend_from_slice(format!("{:x}", chunk.len()).as_bytes());
        if index == 0 {
            raw.extend_from_slice(b";ext=1");
        }
        raw.extend_from_slice(b"\r\n");
        raw.extend_from_slice(chunk);
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(b"0\r\n\r\n");
    let addr = fixture.addr;
    let request_thread = thread::spawn(move || raw_http(addr, &raw, Duration::from_secs(5)));
    let record = host.recv_json(Duration::from_secs(2)).expect("http record");
    let fields = record.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("http"));
    let id = fields[1].as_integer().unwrap();
    assert_eq!(
        fields[5].as_str(),
        Some(crypto::base64url_encode(&body).as_str())
    );
    let reply_body = [0x42u8; 33];
    host.send_json(&host_result_record(id, 200, &reply_body, None));
    let response = request_thread.join().expect("thread");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, reply_body);
    host.close_clean();
}

#[test]
fn duplicate_content_length_and_conflicting_transfer_encoding_rejected() {
    let fixture = Fixture::new("framing", None);
    let duplicate = format!(
        "GET /healthz HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\nContent-Length: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let response = raw_http(fixture.addr, duplicate.as_bytes(), Duration::from_secs(2));
    assert_eq!(response.status, 400);
    let conflict = format!(
        "POST /healthz HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    let response = raw_http(fixture.addr, conflict.as_bytes(), Duration::from_secs(2));
    assert_eq!(response.status, 400);
    assert_eq!(simple_get(fixture.addr, "/healthz", None).status, 200);
}

#[test]
fn oversized_chunked_trailer_rejected() {
    let fixture = Fixture::new("trailers", None);
    let mut host = connect_host(&fixture);
    let slot = slot_id(21);
    bind_slot(&mut host, &slot);
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let prefix = format!(
        "POST {base}v2/pair HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\nOrigin: {ORIGIN}\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    let mut raw = prefix.clone().into_bytes();
    raw.extend_from_slice(b"4\r\nabcd\r\n0\r\nX-Fill: ");
    raw.extend_from_slice(&[b'a'; 9000]);
    raw.extend_from_slice(b"\r\n\r\n");
    let response = raw_http(fixture.addr, &raw, Duration::from_secs(2));
    assert!(
        matches!(response.status, 400 | 431),
        "status {}",
        response.status
    );

    let mut raw = prefix.into_bytes();
    raw.extend_from_slice(b"4\r\nabcd\r\n0\r\n");
    for _ in 0..1500 {
        raw.extend_from_slice(b"X-A: b\r\n");
    }
    raw.extend_from_slice(b"\r\n");
    let response = raw_http(fixture.addr, &raw, Duration::from_secs(2));
    assert!(
        matches!(response.status, 400 | 431),
        "status {}",
        response.status
    );
    host.close_clean();
}

#[test]
fn slow_request_headers_and_body_time_out() {
    let fixture = Fixture::with_config("slow-read", |config| {
        config.headers_timeout = Duration::from_millis(400);
        config.request_timeout = Duration::from_millis(400);
        config.write_timeout = Duration::from_secs(2);
    });
    let mut stream = TcpStream::connect(fixture.addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(format!("GET /healthz HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\n").as_bytes())
        .unwrap();
    let mut writer_stream = stream.try_clone().unwrap();
    let writer = thread::spawn(move || {
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(80));
            if writer_stream.write_all(b"X-A: b\r\n").is_err() {
                break;
            }
        }
    });
    let started = std::time::Instant::now();
    let mut response = Vec::new();
    let mut buffer = [0u8; 4096];
    // The 408 has no body. A Windows peer may reset the connection on close
    // while the test client still has request bytes in flight.
    while !response.ends_with(b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(error) => panic!("unexpected read error: {error}"),
        }
    }
    let elapsed = started.elapsed();
    let _ = writer.join();
    assert!(elapsed < Duration::from_secs(2), "elapsed {elapsed:?}");
    assert_eq!(parse_http(&response).status, 408);

    let mut host = connect_host(&fixture);
    let slot = slot_id(22);
    bind_slot(&mut host, &slot);
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let mut stream = TcpStream::connect(fixture.addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(
            format!(
                "POST {base}v2/pair HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\nOrigin: {ORIGIN}\r\nContent-Type: application/octet-stream\r\nContent-Length: 100\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut writer_stream = stream.try_clone().unwrap();
    let writer = thread::spawn(move || {
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(80));
            if writer_stream.write_all(b"x").is_err() {
                break;
            }
        }
    });
    let started = std::time::Instant::now();
    let mut response = Vec::new();
    while !response.ends_with(b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(error) => panic!("unexpected read error: {error}"),
        }
    }
    let elapsed = started.elapsed();
    let _ = writer.join();
    assert!(elapsed < Duration::from_secs(2), "elapsed {elapsed:?}");
    assert_eq!(parse_http(&response).status, 408);
    host.close_clean();
}

#[test]
fn slow_client_write_times_out() {
    let fixture = Fixture::with_config("slow-write", |config| {
        config.write_timeout = Duration::from_millis(250);
    });
    let mut host = connect_host(&fixture);
    let slot = slot_id(23);
    bind_slot(&mut host, &slot);
    let version = expected_version(&fixture.public);
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let request =
        format!("GET {base}mobile.css?v={version} HTTP/1.1\r\nHost: {ORIGIN_HOST}\r\n\r\n");
    let total_requests = 1200usize;
    let payload = request.repeat(total_requests);
    let asset_size = fs::read(fixture.public.join("mobile.css")).unwrap().len();
    let one_response = asset_size + 600;
    let mut stream = TcpStream::connect(fixture.addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let writer_stream = stream.try_clone().unwrap();
    writer_stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let writer = thread::spawn(move || {
        let _ = (&writer_stream).write_all(payload.as_bytes());
    });
    thread::sleep(Duration::from_millis(900));
    let mut received = Vec::new();
    let mut buffer = [0u8; 65536];
    let started = std::time::Instant::now();
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => received.extend_from_slice(&buffer[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                ) =>
            {
                break;
            }
            Err(error) => panic!("unexpected read error: {error}"),
        }
    }
    let elapsed = started.elapsed();
    let _ = writer.join();
    assert!(elapsed < Duration::from_secs(2), "elapsed {elapsed:?}");
    assert!(
        received.len() < total_requests * one_response,
        "received {} bytes",
        received.len()
    );
    assert_eq!(simple_get(fixture.addr, "/healthz", None).status, 200);
    host.close_clean();
}

#[test]
fn non_minimal_websocket_length_rejected() {
    let fixture = Fixture::new("ws-minimal", None);
    for (length_code, encoded) in [
        (126u8, vec![0x00, 0x01]),
        (127u8, 1u64.to_be_bytes().to_vec()),
    ] {
        let mut client = WsClient::connect(
            fixture.addr,
            "/_relay/host",
            Some(ORIGIN_HOST),
            None,
            None,
            Some("nx.relay.v1"),
        )
        .expect("handshake");
        let mut frame = vec![0x82, 0x80 | length_code];
        frame.extend_from_slice(&encoded);
        frame.extend_from_slice(&[0, 0, 0, 0]);
        frame.push(b'A');
        client.stream.write_all(&frame).expect("write raw frame");
        let event = client
            .recv_event(Duration::from_secs(2))
            .expect("close event");
        assert!(matches!(event, WsEvent::Close(Some(1002))), "{event:?}");
    }
}

#[test]
fn reconnect_generation_isolates_old_phone_cleanup() {
    let fixture = Fixture::new("generation", None);
    let slot = slot_id(24);
    let cookie = cookie_value();
    let base = format!("/h/{}/{slot}/", fixture.host_id);
    let cookie_header = format!("__Host-nx_{}={cookie}", fixture.host_id);
    let mut host1 = connect_host(&fixture);
    bind_slot(&mut host1, &slot);
    let old_phone = WsClient::connect(
        fixture.addr,
        &format!("{base}v2/control"),
        Some(ORIGIN_HOST),
        Some(ORIGIN),
        Some(&cookie_header),
        None,
    )
    .expect("old phone handshake");
    let open = host1.recv_json(Duration::from_secs(2)).expect("old open");
    let old_id = open.as_array().unwrap()[1].as_integer().unwrap();
    host1.close_clean();

    let mut host2 = None;
    for _ in 0..80 {
        thread::sleep(Duration::from_millis(25));
        if let Ok(candidate) = try_connect_host(&fixture) {
            host2 = Some(candidate);
            break;
        }
    }
    let mut host2 = host2.expect("reconnected host");
    assert_eq!(
        bind_slot(&mut host2, &slot).as_array().unwrap()[0].as_str(),
        Some("bound")
    );
    let mut new_phone = WsClient::connect(
        fixture.addr,
        &format!("{base}v2/control"),
        Some(ORIGIN_HOST),
        Some(ORIGIN),
        Some(&cookie_header),
        None,
    )
    .expect("new phone handshake");
    let open = host2.recv_json(Duration::from_secs(2)).expect("new open");
    let fields = open.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("open"));
    let new_id = fields[1].as_integer().unwrap();
    assert!(
        new_id > old_id,
        "stream generation reused: old={old_id}, new={new_id}"
    );

    drop(old_phone);
    thread::sleep(Duration::from_millis(200));

    let context16 = [0x11u8; 16];
    host2.send_json(&Json::Array(vec![
        Json::from("data"),
        Json::Int(new_id),
        Json::from(crypto::base64url_encode(&context16)),
    ]));
    assert_eq!(
        new_phone
            .recv_binary(Duration::from_secs(2))
            .expect("new phone context"),
        context16
    );

    let down = [0x33u8; 64];
    host2.send_json(&Json::Array(vec![
        Json::from("data"),
        Json::Int(new_id),
        Json::from(crypto::base64url_encode(&down)),
    ]));
    assert_eq!(
        new_phone
            .recv_binary(Duration::from_secs(2))
            .expect("new phone data"),
        down
    );
    let up = [0x44u8; 48];
    new_phone.send_binary(&up);
    let record = host2
        .recv_json(Duration::from_secs(2))
        .expect("data record");
    let fields = record.as_array().unwrap();
    assert_eq!(fields[0].as_str(), Some("data"));
    assert_eq!(fields[1].as_integer(), Some(new_id));
    assert_eq!(
        fields[2].as_str(),
        Some(crypto::base64url_encode(&up).as_str())
    );
    new_phone.close_clean();
    host2.close_clean();
}
