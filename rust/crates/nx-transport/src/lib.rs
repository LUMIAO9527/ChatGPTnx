//! Nonblocking loopback media sender. The host drives poll on its event loop.
#![forbid(unsafe_code)]
use nx_media::FrameQueue;
use nx_proto::{Capabilities, Frame, Message, Proof, Stage, MAX_CONTROL};
use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Read, Write},
    net::{Shutdown, TcpStream},
    time::{Duration, Instant},
};

const CONTROL_DEPTH: usize = 16;
const MEDIA_DEPTH: usize = 3;
/// Media side of a sender, also driven directly by in-process transports.
pub struct FrameSender {
    queue: FrameQueue,
    pending: VecDeque<Proof>,
    age: u64,
}

impl FrameSender {
    pub fn needs_idr(&self) -> bool {
        self.queue.needs_idr()
    }

    pub fn push(&mut self, frame: Frame, now: u64) {
        self.queue.push(frame, now);
    }

    pub fn pop(&mut self, now: u64) -> Option<Frame> {
        self.pop_window(now, 1)
    }

    /// Legacy callers remain stop-and-wait. Only ordered clients may
    /// pipeline frames, and never beyond the bounded media depth.
    pub fn pop_window(&mut self, now: u64, depth: usize) -> Option<Frame> {
        if self.pending.len() >= depth.min(MEDIA_DEPTH) {
            return None;
        }
        self.queue.pop(now)
    }

    pub fn sent(&mut self, proof: Proof) {
        self.pending.push_back(proof);
    }

    pub fn presented(&mut self, proof: Proof) -> bool {
        if self.pending.front() != Some(&proof) {
            return false;
        }
        self.pending.pop_front();
        true
    }

    pub fn invalidate_reference(&mut self) {
        self.queue.invalidate_reference();
    }

    pub fn discard_queued(&mut self) {
        self.queue = FrameQueue::new(MEDIA_DEPTH, self.age);
    }

    pub fn reset(&mut self) {
        *self = Sender::frames(self.age);
    }
}

pub struct Sender {
    socket: TcpStream,
    caps: Capabilities,
    ready: bool,
    epoch: u64,
    target: u64,
    age: u64,
    heartbeat: Instant,
    timeout: Duration,
    control: VecDeque<Message>,
    media: FrameSender,
    sending: Option<(Proof, u64)>,
    input: Vec<u8>,
    output: Vec<u8>,
    written: usize,
    closed: bool,
}

impl Sender {
    pub fn frames(age: u64) -> FrameSender {
        FrameSender {
            queue: FrameQueue::new(MEDIA_DEPTH, age),
            pending: VecDeque::new(),
            age,
        }
    }

    /// The host supplies a previously authorized epoch. TCP itself has no authentication.
    pub fn new(
        socket: TcpStream,
        caps: Capabilities,
        epoch: u64,
        age_us: u64,
        timeout: Duration,
    ) -> io::Result<Self> {
        if !socket.peer_addr()?.ip().is_loopback()
            || !socket.local_addr()?.ip().is_loopback()
            || epoch == 0
            || timeout.is_zero()
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        Ok(Self {
            socket,
            caps,
            ready: false,
            epoch,
            target: 0,
            age: age_us,
            heartbeat: Instant::now(),
            timeout,
            control: VecDeque::new(),
            media: Self::frames(age_us),
            sending: None,
            input: vec![],
            output: vec![],
            written: 0,
            closed: false,
        })
    }
    pub fn needs_idr(&self) -> bool {
        self.media.needs_idr()
    }
    pub fn frame(&mut self, f: Frame, now_us: u64) -> io::Result<()> {
        if self.closed
            || !self.ready
            || self.target == 0
            || f.proof.session_epoch != self.epoch
            || f.proof.target_rev != self.target
            || f.payload.len() > self.caps.max_frame as usize
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.media.push(f, now_us);
        Ok(())
    }
    fn enqueue(&mut self, m: Message) -> io::Result<()> {
        if self.control.len() >= CONTROL_DEPTH {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.control.push_back(m);
        Ok(())
    }
    pub fn switch(&mut self) -> io::Result<u64> {
        if self.closed || !self.ready {
            return Err(ErrorKind::NotConnected.into());
        }
        let target_rev = self.target.checked_add(1).ok_or(ErrorKind::InvalidInput)?;
        let next_epoch =
            nx_proto::target_switch_epoch(self.epoch, target_rev).ok_or(ErrorKind::InvalidInput)?;
        self.enqueue(Message::TargetSwitch {
            epoch: self.epoch,
            target_rev,
        })?;
        self.target = target_rev;
        self.epoch = next_epoch;
        self.media.reset();
        // A partially sent packet must finish before the switch on this stream.
        if self.sending.take().is_some() && self.written == 0 {
            self.output.clear()
        }
        Ok(target_rev)
    }
    pub fn revoke(&mut self) {
        self.closed = true;
        self.sending = None;
        self.control.clear();
        self.media.reset();
        self.input.clear();
        self.output.clear();
        let _ = self.socket.shutdown(Shutdown::Both);
    }
    /// Call regularly even without socket readiness to enforce heartbeat expiry.
    /// Returns one inbound event. Revoke is terminal, as are all I/O errors.
    pub fn poll(&mut self, now_us: u64) -> io::Result<Option<Message>> {
        if self.closed {
            return Err(ErrorKind::NotConnected.into());
        }
        let result = self.step(now_us);
        if result.is_err() {
            self.revoke()
        }
        result
    }
    fn step(&mut self, now_us: u64) -> io::Result<Option<Message>> {
        if self.heartbeat.elapsed() >= self.timeout {
            return Err(ErrorKind::TimedOut.into());
        }
        let event = self.receive()?;
        if let Some(ref message) = event {
            match *message {
                Message::Hello(peer) if !self.ready => {
                    self.caps = self
                        .caps
                        .negotiate(peer)
                        .map_err(|_| ErrorKind::InvalidData)?;
                    self.enqueue(Message::Capabilities(self.caps))?;
                    self.ready = true;
                }
                Message::Revoke(e) if e == self.epoch => {
                    self.revoke();
                    return Ok(event);
                }
                Message::Heartbeat(e) if self.ready && e == self.epoch => {
                    self.heartbeat = Instant::now();
                    self.enqueue(Message::Heartbeat(e))?;
                }
                Message::Ack { proof, .. } if self.ready && proof.session_epoch < self.epoch => {
                    return Ok(None);
                }
                Message::Heartbeat(e) | Message::Revoke(e) if self.ready && e < self.epoch => {
                    return Ok(None);
                }
                Message::Ack { proof, stage }
                    if self.ready && proof.session_epoch == self.epoch =>
                {
                    if stage == Stage::Presented {
                        self.media.presented(proof);
                    }
                }
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
        // Even a selected packet can age out while the socket is full.
        // Once a prefix has gone out we must preserve stream framing.
        if self.written == 0
            && self
                .sending
                .is_some_and(|(_, t)| now_us.saturating_sub(t) > self.age)
        {
            self.sending = None;
            self.output.clear();
            self.media.invalidate_reference();
        }
        if self.output.is_empty() {
            let next = self.control.pop_front().or_else(|| {
                let f = self.media.pop(now_us)?;
                self.sending = Some((f.proof, f.sample_qpc_us));
                Some(Message::Frame(f))
            });
            if let Some(m) = next {
                self.output = m.encode().map_err(|_| ErrorKind::InvalidData)?
            }
        }
        if !self.output.is_empty() {
            match self.socket.write(&self.output[self.written..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.written += n;
                    if self.written == self.output.len() {
                        self.output.clear();
                        if let Some((proof, _)) = self.sending.take() {
                            self.media.sent(proof)
                        }
                        self.written = 0
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        Ok(event)
    }
    fn receive(&mut self) -> io::Result<Option<Message>> {
        // This endpoint only receives controls. Never allocate from a wire length.
        let mut buf = [0; MAX_CONTROL + 8];
        loop {
            let need = if self.input.len() < 8 {
                8
            } else {
                let len = u32::from_be_bytes(self.input[4..8].try_into().unwrap()) as usize;
                if self.input[1] == 5 || len > MAX_CONTROL {
                    return Err(ErrorKind::InvalidData.into());
                }
                len + 8
            };
            if self.input.len() == need {
                let m = Message::decode(&self.input).map_err(|_| ErrorKind::InvalidData)?;
                self.input.clear();
                return Ok(Some(m));
            }
            match self.socket.read(&mut buf[..need - self.input.len()]) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.input.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }
}
