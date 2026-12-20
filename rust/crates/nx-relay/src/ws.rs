//! Minimal RFC 6455 server-side WebSocket implementation without external
//! crates. The relay uses binary messages, ping/pong keepalive and close codes.
use crate::crypto::{self, base64_encode};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const OP_CONT: u8 = 0;
pub const OP_TEXT: u8 = 1;
pub const OP_BINARY: u8 = 2;
pub const OP_CLOSE: u8 = 8;
pub const OP_PING: u8 = 9;
pub const OP_PONG: u8 = 10;

const MAX_QUEUED: usize = 262_144;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_GRACE: Duration = Duration::from_secs(1);

pub fn accept_key(key: &str) -> String {
    let input = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64_encode(&crypto::sha1(input.as_bytes()))
}

pub fn encode_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x80 | (opcode & 0x0f));
    if payload.len() <= 125 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= 65_535 {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

enum Out {
    Frame {
        frame: Vec<u8>,
        payload_len: usize,
        close: bool,
    },
    Kill,
}

struct WsShared {
    open: AtomicBool,
    terminated: AtomicBool,
    queued: AtomicUsize,
    stream: TcpStream,
}

impl WsShared {
    fn terminate(&self) {
        self.open.store(false, Ordering::Release);
        if !self.terminated.swap(true, Ordering::AcqRel) {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }
}

fn writer_loop(shared: Arc<WsShared>, receiver: mpsc::Receiver<Out>) {
    while let Ok(message) = receiver.recv() {
        match message {
            Out::Kill => {
                shared.terminate();
                break;
            }
            Out::Frame {
                frame,
                payload_len,
                close,
            } => {
                let result = {
                    let mut stream = &shared.stream;
                    stream.write_all(&frame)
                };
                if result.is_err() {
                    shared.terminate();
                    break;
                }
                if payload_len > 0 {
                    subtract_queued(&shared, payload_len);
                }
                if close {
                    let _ = shared.stream.shutdown(Shutdown::Write);
                    break;
                }
            }
        }
    }
}

pub struct WsConn {
    pub id: u64,
    shared: Arc<WsShared>,
    sender: Sender<Out>,
    close_deadline: Mutex<Option<Instant>>,
    close_sent: AtomicBool,
    auth_pending: AtomicBool,
    auth_deadline: Mutex<Option<Instant>>,
    alive_ms: AtomicU64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

impl WsConn {
    pub fn spawn(id: u64, writer_stream: TcpStream) -> Arc<Self> {
        let _ = writer_stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let _ = writer_stream.set_nodelay(true);
        let shared = Arc::new(WsShared {
            open: AtomicBool::new(true),
            terminated: AtomicBool::new(false),
            queued: AtomicUsize::new(0),
            stream: writer_stream,
        });
        let (sender, receiver) = mpsc::channel();
        let writer_shared = shared.clone();
        let _ = thread::Builder::new()
            .name(format!("nx-relay-ws-writer-{id}"))
            .spawn(move || writer_loop(writer_shared, receiver));
        Arc::new(Self {
            id,
            shared,
            sender,
            close_deadline: Mutex::new(None),
            close_sent: AtomicBool::new(false),
            auth_pending: AtomicBool::new(false),
            auth_deadline: Mutex::new(None),
            alive_ms: AtomicU64::new(now_ms()),
        })
    }

    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire)
    }

    pub fn close_sent(&self) -> bool {
        self.close_sent.load(Ordering::Acquire)
    }

    pub fn mark_alive(&self, milliseconds: u64) {
        self.alive_ms.store(milliseconds, Ordering::Relaxed);
    }

    pub fn alive_expired(&self, milliseconds: u64, timeout: u64) -> bool {
        milliseconds.saturating_sub(self.alive_ms.load(Ordering::Relaxed)) > timeout
    }

    pub fn begin_auth(&self, deadline: Instant) {
        self.auth_pending.store(true, Ordering::Release);
        *self.auth_deadline.lock().unwrap_or_else(|e| e.into_inner()) = Some(deadline);
    }

    pub fn finish_auth_pending(&self) -> bool {
        let was_pending = self.auth_pending.swap(false, Ordering::AcqRel);
        if was_pending {
            *self.auth_deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        was_pending
    }

    pub fn auth_expired(&self, now: Instant) -> bool {
        if !self.auth_pending.load(Ordering::Acquire) {
            return false;
        }
        let guard = self.auth_deadline.lock().unwrap_or_else(|e| e.into_inner());
        guard.is_some_and(|deadline| now >= deadline)
    }

    pub fn close_expired(&self, now: Instant) -> bool {
        if self.is_open() {
            return false;
        }
        let guard = self
            .close_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.is_some_and(|deadline| now >= deadline)
    }

    pub fn send_binary(&self, payload: &[u8]) -> bool {
        if !self.shared.open.load(Ordering::Acquire) {
            self.terminate();
            return false;
        }
        let length = payload.len();
        let mut queued = self.shared.queued.load(Ordering::Acquire);
        loop {
            if queued.saturating_add(length) > MAX_QUEUED {
                self.terminate();
                return false;
            }
            match self.shared.queued.compare_exchange_weak(
                queued,
                queued + length,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) => queued = current,
            }
        }
        let frame = encode_frame(OP_BINARY, payload);
        if self
            .sender
            .send(Out::Frame {
                frame,
                payload_len: length,
                close: false,
            })
            .is_err()
        {
            subtract_queued(&self.shared, length);
            self.terminate();
            return false;
        }
        true
    }

    pub fn send_control(&self, opcode: u8, payload: &[u8]) -> bool {
        if !self.shared.open.load(Ordering::Acquire) {
            return false;
        }
        let frame = encode_frame(opcode, payload);
        if self
            .sender
            .send(Out::Frame {
                frame,
                payload_len: 0,
                close: false,
            })
            .is_err()
        {
            self.terminate();
            return false;
        }
        true
    }

    pub fn send_ping(&self) -> bool {
        self.send_control(OP_PING, &[])
    }

    pub fn send_pong(&self, payload: &[u8]) -> bool {
        self.send_control(OP_PONG, payload)
    }

    fn send_close_payload(&self, payload: &[u8]) {
        if !self.shared.open.swap(false, Ordering::AcqRel) {
            return;
        }
        self.close_sent.store(true, Ordering::Release);
        *self
            .close_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + CLOSE_GRACE);
        let frame = encode_frame(OP_CLOSE, payload);
        let _ = self.sender.send(Out::Frame {
            frame,
            payload_len: 0,
            close: true,
        });
    }

    pub fn close(&self, code: u16) {
        let payload = code.to_be_bytes();
        self.send_close_payload(&payload);
    }

    pub fn echo_close(&self, payload: &[u8]) {
        let payload = if payload.len() >= 2 {
            payload.to_vec()
        } else {
            1000u16.to_be_bytes().to_vec()
        };
        self.send_close_payload(&payload);
    }

    pub fn terminate(&self) {
        self.shared.terminate();
        let _ = self.sender.send(Out::Kill);
    }
}

#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    Protocol(u16),
    TooLarge,
}

impl From<io::Error> for ReadError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub enum Event {
    Message { data: Vec<u8>, binary: bool },
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Vec<u8>),
}

#[derive(Default)]
pub struct FragState {
    opcode: Option<u8>,
    buffer: Vec<u8>,
}

pub struct Input {
    stream: TcpStream,
    buffer: Vec<u8>,
    position: usize,
}

impl Input {
    pub fn new(stream: TcpStream, leftover: Vec<u8>) -> Self {
        let _ = stream.set_read_timeout(None);
        Self {
            stream,
            buffer: leftover,
            position: 0,
        }
    }

    fn available(&self) -> &[u8] {
        &self.buffer[self.position..]
    }

    fn fill(&mut self) -> io::Result<usize> {
        if self.position > 0 {
            self.buffer.drain(..self.position);
            self.position = 0;
        }
        let mut temporary = [0u8; 8192];
        let count = self.stream.read(&mut temporary)?;
        if count > 0 {
            self.buffer.extend_from_slice(&temporary[..count]);
        }
        Ok(count)
    }

    fn ensure(&mut self, needed: usize) -> Result<bool, ReadError> {
        while self.available().len() < needed {
            let count = self.fill()?;
            if count == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn take(&mut self, count: usize) -> Vec<u8> {
        let data = self.available()[..count].to_vec();
        self.position += count;
        data
    }

    fn read_frame(&mut self, max_payload: usize) -> Result<Option<(bool, u8, Vec<u8>)>, ReadError> {
        if !self.ensure(2)? {
            if self.available().is_empty() {
                return Ok(None);
            }
            return Err(ReadError::Io(io::Error::new(
                ErrorKind::UnexpectedEof,
                "truncated frame header",
            )));
        }
        let header = self.take(2);
        let first = header[0];
        let second = header[1];
        let fin = first & 0x80 != 0;
        let rsv = first & 0x70;
        let opcode = first & 0x0f;
        if rsv != 0
            || !matches!(
                opcode,
                OP_CONT | OP_TEXT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG
            )
        {
            return Err(ReadError::Protocol(1002));
        }
        if second & 0x80 == 0 {
            return Err(ReadError::Protocol(1002));
        }
        let length_code = second & 0x7f;
        let payload_length: u64 = match length_code {
            126 => {
                if !self.ensure(2)? {
                    return Err(ReadError::Io(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "truncated frame length",
                    )));
                }
                let bytes = self.take(2);
                u64::from(u16::from_be_bytes([bytes[0], bytes[1]]))
            }
            127 => {
                if !self.ensure(8)? {
                    return Err(ReadError::Io(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "truncated frame length",
                    )));
                }
                let bytes = self.take(8);
                if bytes[0] & 0x80 != 0 {
                    return Err(ReadError::Protocol(1002));
                }
                u64::from_be_bytes(bytes.try_into().expect("eight bytes"))
            }
            other => u64::from(other),
        };
        if opcode >= 8 && (!fin || payload_length > 125) {
            return Err(ReadError::Protocol(1002));
        }
        if payload_length > max_payload as u64 {
            return Err(ReadError::TooLarge);
        }
        if !self.ensure(4)? {
            return Err(ReadError::Io(io::Error::new(
                ErrorKind::UnexpectedEof,
                "truncated frame mask",
            )));
        }
        let mask = self.take(4);
        if !self.ensure(payload_length as usize)? {
            return Err(ReadError::Io(io::Error::new(
                ErrorKind::UnexpectedEof,
                "truncated frame payload",
            )));
        }
        let mut payload = self.take(payload_length as usize);
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
        Ok(Some((fin, opcode, payload)))
    }

    pub fn read_event(
        &mut self,
        max_payload: usize,
        fragments: &mut FragState,
    ) -> Result<Option<Event>, ReadError> {
        loop {
            let Some((fin, opcode, payload)) = self.read_frame(max_payload)? else {
                return Ok(None);
            };
            match opcode {
                OP_CLOSE => {
                    if payload.len() == 1 {
                        return Err(ReadError::Protocol(1002));
                    }
                    if payload.len() >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        if !valid_close_code(code) {
                            return Err(ReadError::Protocol(1002));
                        }
                        if std::str::from_utf8(&payload[2..]).is_err() {
                            return Err(ReadError::Protocol(1007));
                        }
                    }
                    return Ok(Some(Event::Close(payload)));
                }
                OP_PING => return Ok(Some(Event::Ping(payload))),
                OP_PONG => return Ok(Some(Event::Pong(payload))),
                OP_TEXT | OP_BINARY => {
                    if fragments.opcode.is_some() {
                        return Err(ReadError::Protocol(1002));
                    }
                    if fin {
                        if opcode == OP_TEXT && std::str::from_utf8(&payload).is_err() {
                            return Err(ReadError::Protocol(1007));
                        }
                        return Ok(Some(Event::Message {
                            data: payload,
                            binary: opcode == OP_BINARY,
                        }));
                    }
                    fragments.opcode = Some(opcode);
                    fragments.buffer = payload;
                }
                OP_CONT => {
                    let Some(original) = fragments.opcode else {
                        return Err(ReadError::Protocol(1002));
                    };
                    if fragments.buffer.len().saturating_add(payload.len()) > max_payload {
                        return Err(ReadError::TooLarge);
                    }
                    fragments.buffer.extend_from_slice(&payload);
                    if fin {
                        fragments.opcode = None;
                        let data = std::mem::take(&mut fragments.buffer);
                        if original == OP_TEXT && std::str::from_utf8(&data).is_err() {
                            return Err(ReadError::Protocol(1007));
                        }
                        return Ok(Some(Event::Message {
                            data,
                            binary: original == OP_BINARY,
                        }));
                    }
                }
                _ => return Err(ReadError::Protocol(1002)),
            }
        }
    }
}

fn valid_close_code(code: u16) -> bool {
    code == 1000
        || (1001..=1014).contains(&code) && !matches!(code, 1004..=1006)
        || (3000..=4999).contains(&code)
}

fn subtract_queued(shared: &WsShared, amount: usize) {
    loop {
        let current = shared.queued.load(Ordering::Acquire);
        let next = current.saturating_sub(amount);
        if shared
            .queued
            .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break;
        }
    }
}
