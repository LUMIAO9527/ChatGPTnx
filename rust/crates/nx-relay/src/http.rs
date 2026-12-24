//! Minimal HTTP/1.1 connection parser and relay response encoder.
use crate::pages;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_HEADER_BYTES: usize = 8192;

#[derive(Debug)]
pub enum HttpError {
    Io,
    Timeout,
    TooLarge,
    Malformed,
}

impl From<io::Error> for HttpError {
    fn from(error: io::Error) -> Self {
        if matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ) {
            Self::Timeout
        } else {
            Self::Io
        }
    }
}

#[derive(Debug)]
pub enum BodyError {
    TooLarge,
    HeadersTooLarge,
    Timeout,
    Malformed,
    Io,
}

impl From<io::Error> for BodyError {
    fn from(error: io::Error) -> Self {
        if matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ) {
            Self::Timeout
        } else {
            Self::Io
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub target: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn header_count(&self, name: &str) -> usize {
        self.headers
            .iter()
            .filter(|(candidate, _)| candidate == name)
            .count()
    }

    pub fn connection_has(&self, token: &str) -> bool {
        self.header("connection").is_some_and(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|candidate| candidate.eq_ignore_ascii_case(token))
        })
    }

    pub fn is_upgrade(&self) -> bool {
        self.header("upgrade").is_some() && self.connection_has("upgrade")
    }

    pub fn wants_keep_alive(&self) -> bool {
        if self.version == "HTTP/1.0" {
            self.connection_has("keep-alive")
        } else {
            !self.connection_has("close")
        }
    }

    pub fn is_chunked(&self) -> bool {
        self.header_count("transfer-encoding") == 1
            && self
                .header("transfer-encoding")
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("chunked"))
    }

    pub fn has_invalid_framing(&self) -> bool {
        let content_lengths = self.header_count("content-length");
        let transfer_encodings = self.header_count("transfer-encoding");
        if content_lengths > 1 || transfer_encodings > 1 {
            return true;
        }
        if content_lengths > 0 && transfer_encodings > 0 {
            return true;
        }
        if let Some(value) = self.header("content-length") {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || !trimmed.bytes().all(|byte| byte.is_ascii_digit())
                || trimmed.parse::<usize>().is_err()
            {
                return true;
            }
        }
        if let Some(value) = self.header("transfer-encoding") {
            if !value.trim().eq_ignore_ascii_case("chunked") {
                return true;
            }
        }
        false
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

pub struct Conn {
    stream: TcpStream,
    buffer: Vec<u8>,
    position: usize,
    read_deadline: Option<Instant>,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
            position: 0,
            read_deadline: None,
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) {
        let _ = self.stream.set_write_timeout(timeout);
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut stream = &self.stream;
        stream.write_all(data)
    }

    pub fn into_parts(self) -> (TcpStream, Vec<u8>) {
        (self.stream, self.buffer[self.position..].to_vec())
    }

    fn available(&self) -> &[u8] {
        &self.buffer[self.position..]
    }

    fn fill(&mut self) -> io::Result<usize> {
        if self.position > 0 {
            self.buffer.drain(..self.position);
            self.position = 0;
        }
        if let Some(deadline) = self.read_deadline {
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "read deadline exceeded",
                ));
            }
            let remaining = deadline.saturating_duration_since(now);
            self.stream
                .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))?;
        }
        let mut temporary = [0u8; 8192];
        let count = self.stream.read(&mut temporary)?;
        if count > 0 {
            self.buffer.extend_from_slice(&temporary[..count]);
        }
        Ok(count)
    }

    fn read_line(&mut self, budget: &mut usize) -> Result<Option<Vec<u8>>, HttpError> {
        loop {
            if let Some(index) = self.available().iter().position(|byte| *byte == b'\n') {
                let consumed = index + 1;
                if consumed > *budget {
                    return Err(HttpError::TooLarge);
                }
                *budget -= consumed;
                let mut line = self.available()[..consumed].to_vec();
                self.position += consumed;
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            if self.available().len() > *budget {
                return Err(HttpError::TooLarge);
            }
            let count = self.fill()?;
            if count == 0 {
                if self.available().is_empty() {
                    return Ok(None);
                }
                return Err(HttpError::Malformed);
            }
        }
    }

    fn read_line_unbounded(&mut self, max: usize) -> Result<Vec<u8>, BodyError> {
        loop {
            if let Some(index) = self.available().iter().position(|byte| *byte == b'\n') {
                let consumed = index + 1;
                if consumed > max {
                    return Err(BodyError::Malformed);
                }
                let mut line = self.available()[..consumed].to_vec();
                self.position += consumed;
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }
            if self.available().len() > max {
                return Err(BodyError::Malformed);
            }
            let count = self.fill()?;
            if count == 0 {
                return Err(BodyError::Malformed);
            }
        }
    }

    fn read_line_with_budget(&mut self, budget: &mut usize) -> Result<Vec<u8>, BodyError> {
        loop {
            if let Some(index) = self.available().iter().position(|byte| *byte == b'\n') {
                let consumed = index + 1;
                if consumed > *budget {
                    return Err(BodyError::HeadersTooLarge);
                }
                *budget -= consumed;
                let mut line = self.available()[..consumed].to_vec();
                self.position += consumed;
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }
            if self.available().len() >= *budget {
                return Err(BodyError::HeadersTooLarge);
            }
            let count = self.fill()?;
            if count == 0 {
                return Err(BodyError::Malformed);
            }
        }
    }

    pub fn read_request_bounded(
        &mut self,
        header_timeout: Duration,
        request_timeout: Duration,
        idle_timeout: Option<Duration>,
    ) -> Result<Option<Request>, HttpError> {
        if let Some(idle) = idle_timeout {
            if self.available().is_empty() {
                self.read_deadline = None;
                let _ = self.stream.set_read_timeout(Some(idle));
                match self.fill() {
                    Ok(0) => return Ok(None),
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        return Ok(None);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let start = Instant::now();
        let header_limit = header_timeout.min(request_timeout);
        self.read_deadline = Some(start + header_limit);
        let request_deadline = start + request_timeout;
        let result = self.read_request_inner();
        match result {
            Ok(Some(request)) => {
                self.read_deadline = Some(request_deadline);
                Ok(Some(request))
            }
            other => other,
        }
    }

    fn read_request_inner(&mut self) -> Result<Option<Request>, HttpError> {
        let mut budget = MAX_HEADER_BYTES;
        let Some(request_line) = self.read_line(&mut budget)? else {
            return Ok(None);
        };
        if request_line.is_empty() {
            return Err(HttpError::Malformed);
        }
        let line = latin1(&request_line);
        let mut parts = line.split(' ');
        let Some(method) = parts.next() else {
            return Err(HttpError::Malformed);
        };
        let Some(target) = parts.next() else {
            return Err(HttpError::Malformed);
        };
        let Some(version) = parts.next() else {
            return Err(HttpError::Malformed);
        };
        if parts.next().is_some()
            || method.is_empty()
            || target.is_empty()
            || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        {
            return Err(HttpError::Malformed);
        }
        let mut headers = Vec::new();
        loop {
            let Some(raw) = self.read_line(&mut budget)? else {
                return Err(HttpError::Malformed);
            };
            if raw.is_empty() {
                break;
            }
            if raw[0] == b' ' || raw[0] == b'\t' {
                return Err(HttpError::Malformed);
            }
            let Some(colon) = raw.iter().position(|byte| *byte == b':') else {
                return Err(HttpError::Malformed);
            };
            let name_bytes = &raw[..colon];
            if name_bytes.is_empty()
                || !name_bytes.iter().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(
                            byte,
                            b'!' | b'#'
                                | b'$'
                                | b'%'
                                | b'&'
                                | b'\''
                                | b'*'
                                | b'+'
                                | b'-'
                                | b'.'
                                | b'^'
                                | b'_'
                                | b'`'
                                | b'|'
                                | b'~'
                        )
                })
            {
                return Err(HttpError::Malformed);
            }
            let name = String::from_utf8_lossy(name_bytes).to_ascii_lowercase();
            let value_bytes = &raw[colon + 1..];
            let value = latin1(value_bytes).trim_matches([' ', '\t']).to_owned();
            headers.push((name, value));
        }
        Ok(Some(Request {
            method: method.to_owned(),
            target: target.to_owned(),
            version: version.to_owned(),
            headers,
        }))
    }

    pub fn read_body(
        &mut self,
        limit: usize,
        content_length: Option<usize>,
        chunked: bool,
    ) -> Result<Vec<u8>, BodyError> {
        if chunked {
            let mut body = Vec::new();
            loop {
                let line = self.read_line_unbounded(256)?;
                let text = String::from_utf8_lossy(&line);
                let size_text = text.split(';').next().unwrap_or("").trim();
                if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(BodyError::Malformed);
                }
                let size =
                    usize::from_str_radix(size_text, 16).map_err(|_| BodyError::Malformed)?;
                if size == 0 {
                    let mut trailer_budget = MAX_HEADER_BYTES;
                    loop {
                        let trailer = self.read_line_with_budget(&mut trailer_budget)?;
                        if trailer.is_empty() {
                            break;
                        }
                        if trailer[0] == b' ' || trailer[0] == b'\t' {
                            return Err(BodyError::Malformed);
                        }
                        if !trailer.contains(&b':') || trailer[0] == b':' {
                            return Err(BodyError::Malformed);
                        }
                    }
                    return Ok(body);
                }
                if body.len().saturating_add(size) > limit {
                    return Err(BodyError::TooLarge);
                }
                let mut remaining = size;
                while remaining > 0 {
                    if self.available().is_empty() {
                        let count = self.fill()?;
                        if count == 0 {
                            return Err(BodyError::Malformed);
                        }
                    }
                    let take = remaining.min(self.available().len());
                    let start = self.position;
                    self.position += take;
                    body.extend_from_slice(&self.buffer[start..self.position]);
                    remaining -= take;
                }
                let mut crlf = [0u8; 2];
                for slot in &mut crlf {
                    while self.available().is_empty() {
                        if self.fill()? == 0 {
                            return Err(BodyError::Malformed);
                        }
                    }
                    *slot = self.available()[0];
                    self.position += 1;
                }
                if &crlf != b"\r\n" {
                    return Err(BodyError::Malformed);
                }
            }
        }
        let Some(length) = content_length else {
            return Ok(Vec::new());
        };
        if length > limit {
            return Err(BodyError::TooLarge);
        }
        let mut body = Vec::with_capacity(length);
        while body.len() < length {
            if self.available().is_empty() {
                let count = self.fill()?;
                if count == 0 {
                    return Err(BodyError::Malformed);
                }
            }
            let take = (length - body.len()).min(self.available().len());
            let start = self.position;
            self.position += take;
            body.extend_from_slice(&self.buffer[start..self.position]);
        }
        Ok(body)
    }

    pub fn is_peer_closed(&mut self) -> bool {
        let _ = self.stream.set_read_timeout(Some(Duration::from_millis(1)));
        let mut byte = [0u8; 1];
        let closed = matches!(self.stream.peek(&mut byte), Ok(0));
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(5)));
        closed
    }
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_type: &'static str,
    pub set_cookie: Option<String>,
    pub immutable: bool,
    pub authorization: Option<&'static str>,
}

impl Reply {
    pub fn text(status: u16, body: &str, content_type: &'static str) -> Self {
        Self {
            status,
            body: body.as_bytes().to_vec(),
            content_type,
            set_cookie: None,
            immutable: false,
            authorization: None,
        }
    }

    pub fn bytes(status: u16, body: Vec<u8>, content_type: &'static str) -> Self {
        Self {
            status,
            body,
            content_type,
            set_cookie: None,
            immutable: false,
            authorization: None,
        }
    }

    pub fn offline() -> Self {
        Self::text(503, pages::OFFLINE, "text/plain")
    }
}

pub fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn http_date() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let remaining = seconds % 86_400;
    let hour = remaining / 3600;
    let minute = (remaining % 3600) / 60;
    let second = remaining % 60;
    let weekday = (days + 4).rem_euclid(7) as usize;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[weekday],
        day,
        MONTHS[(month - 1) as usize],
        year,
        hour,
        minute,
        second
    )
}

pub fn encode_response(
    origin_wss: &str,
    reply: &Reply,
    keep_alive: bool,
    head_only: bool,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(reply.body.len() + 768);
    let status_line = format!(
        "HTTP/1.1 {} {}\r\n",
        reply.status,
        status_reason(reply.status)
    );
    output.extend_from_slice(status_line.as_bytes());
    output.extend_from_slice(
        format!("Content-Type: {}; charset=utf-8\r\n", reply.content_type).as_bytes(),
    );
    if reply.immutable {
        output.extend_from_slice(b"Cache-Control: public, max-age=31536000, immutable\r\n");
    } else {
        output.extend_from_slice(b"Cache-Control: no-store, no-cache, must-revalidate\r\nPragma: no-cache\r\nExpires: 0\r\n");
    }
    if let Some(authorization) = reply.authorization {
        output.extend_from_slice(format!("X-NX-Authorization: {authorization}\r\n").as_bytes());
    }
    output.extend_from_slice(b"Referrer-Policy: no-referrer\r\n");
    output.extend_from_slice(b"X-Content-Type-Options: nosniff\r\n");
    output.extend_from_slice(b"X-NX: 2\r\n");
    output.extend_from_slice(
        format!(
            "Content-Security-Policy: {}\r\n",
            pages::content_security_policy(
                origin_wss,
                &if reply.content_type == "text/html" {
                    pages::script_policy(&reply.body)
                } else {
                    String::new()
                }
            )
        )
        .as_bytes(),
    );
    if let Some(cookie) = &reply.set_cookie {
        output.extend_from_slice(format!("Set-Cookie: {cookie}\r\n").as_bytes());
    }
    output.extend_from_slice(format!("Date: {}\r\n", http_date()).as_bytes());
    if keep_alive {
        output.extend_from_slice(b"Connection: keep-alive\r\nKeep-Alive: timeout=5\r\n");
    } else {
        output.extend_from_slice(b"Connection: close\r\n");
    }
    output.extend_from_slice(b"Transfer-Encoding: chunked\r\n\r\n");
    if !head_only {
        if reply.body.is_empty() {
            output.extend_from_slice(b"0\r\n\r\n");
        } else {
            output.extend_from_slice(format!("{:x}\r\n", reply.body.len()).as_bytes());
            output.extend_from_slice(&reply.body);
            output.extend_from_slice(b"\r\n0\r\n\r\n");
        }
    }
    output
}

pub fn switching_protocols(accept: &str, protocol: Option<&str>) -> Vec<u8> {
    let mut output = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
    )
    .into_bytes();
    if let Some(protocol) = protocol {
        output.extend_from_slice(format!("Sec-WebSocket-Protocol: {protocol}\r\n").as_bytes());
    }
    output.extend_from_slice(b"\r\n");
    output
}

pub fn bad_request() -> Vec<u8> {
    let mut output = Vec::new();
    output.extend_from_slice(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n");
    output.extend_from_slice(b"Content-Type: text/plain; charset=utf-8\r\n");
    output.extend_from_slice(b"Content-Length: 0\r\n\r\n");
    output
}

pub fn request_timeout() -> Vec<u8> {
    let mut output = Vec::new();
    output.extend_from_slice(b"HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n");
    output.extend_from_slice(b"Content-Type: text/plain; charset=utf-8\r\n");
    output.extend_from_slice(b"Content-Length: 0\r\n\r\n");
    output
}
