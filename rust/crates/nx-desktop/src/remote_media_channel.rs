use std::io::{self, ErrorKind};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Instant;

use nx_media::{EncoderHealth, Tier};
use nx_proto::{Frame, Input, Message, Proof};
use nx_vault::json::Json;
use nx_win::WindowEntry;

use crate::remote_input::{Event, Held, InputController, InputGuard};
use crate::remote_media::{RemoteMedia, WindowId};

mod phone;
pub(crate) use phone::annex_offered;
#[cfg(windows)]
use phone::annex_packet;
use phone::{phone_button, phone_events, phone_packet};

pub trait CapturePipeline {
    fn jpeg(&mut self, _proof: Proof, _now: u64, _tier: Tier) -> io::Result<Frame> {
        Err(ErrorKind::Unsupported.into())
    }
    fn annex(&mut self, _proof: Proof, _now: u64, _idr: bool, _tier: Tier) -> io::Result<Frame> {
        Err(ErrorKind::Unsupported.into())
    }
    fn frame(&mut self, proof: Proof, now: u64, idr: bool, tier: Tier) -> io::Result<Frame>;
}

pub trait MediaBackend: Send + Sync {
    fn windows(&self) -> io::Result<Vec<WindowEntry>>;
    fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>>;
}

struct Request {
    window: WindowId,
    proof: Proof,
    now: u64,
    idr: bool,
    phone: bool,
    annex: bool,
    tier: Tier,
}
struct Captured {
    proof: Proof,
    annex: bool,
    result: io::Result<Frame>,
}

struct Worker {
    requests: mpsc::SyncSender<Request>,
    frames: mpsc::Receiver<Captured>,
}

impl Worker {
    fn start(backend: Arc<dyn MediaBackend>) -> io::Result<Self> {
        let (requests, incoming) = mpsc::sync_channel::<Request>(1);
        let (output, frames) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("nx-window-capture".into())
            .spawn(move || {
                let mut pipeline = None;
                let mut epoch = 0;
                loop {
                    let request = match incoming.recv_timeout(std::time::Duration::from_millis(250))
                    {
                        Ok(request) => request,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            pipeline = None;
                            match incoming.recv() {
                                Ok(request) => request,
                                Err(_) => break,
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if request.proof.session_epoch != epoch {
                        pipeline = None;
                        epoch = request.proof.session_epoch;
                    }
                    let reopen = pipeline.is_none();
                    let result = (|| {
                        if reopen {
                            pipeline = Some(backend.open(request.window)?);
                        }
                        let pipeline = pipeline.as_mut().ok_or(ErrorKind::NotConnected)?;
                        if request.annex {
                            return pipeline.annex(
                                request.proof,
                                request.now,
                                request.idr || reopen,
                                request.tier,
                            );
                        }
                        if request.phone {
                            return pipeline
                                .jpeg(request.proof, request.now, request.tier)
                                .and_then(phone_packet);
                        }
                        pipeline.frame(
                            request.proof,
                            request.now,
                            request.idr || reopen,
                            request.tier,
                        )
                    })();
                    if result
                        .as_ref()
                        .is_err_and(|error| error.kind() != ErrorKind::WouldBlock)
                    {
                        pipeline = None;
                    }
                    if output
                        .send(Captured {
                            proof: request.proof,
                            annex: request.annex,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self { requests, frames })
    }
}

struct Active {
    window: WindowId,
    proof: Proof,
    sent_at: Option<u64>,
    next_at: u64,
    tier: Tier,
    phone: bool,
    annex: bool,
    delivered: Option<(Proof, u64)>,
    presented: Option<(Proof, u64)>,
    lease: Option<String>,
    next_lease: u64,
    sequence: u64,
    request: u64,
    gesture: Option<String>,
}

#[derive(Clone)]
pub struct MediaChannels(Arc<Mutex<State>>);

struct State {
    media: RemoteMedia,
    backend: Arc<dyn MediaBackend>,
    worker: Option<Worker>,
    waiting: bool,
    control: Option<(String, Arc<AtomicBool>)>,
    frames: Option<Arc<AtomicBool>>,
    active: Option<Active>,
    clock: Instant,
    health: EncoderHealth<()>,
    pause: Arc<AtomicBool>,
    desktop_available: Box<dyn Fn() -> bool + Send>,
    native_clock: bool,
}

impl State {
    fn stop(&mut self) {
        self.active = None;
        self.media.revoke();
    }

    fn now(&self) -> u64 {
        if self.native_clock {
            #[cfg(windows)]
            return nx_win::monotonic_qpc_us();
        }
        self.clock.elapsed().as_micros() as u64
    }

    fn permitted(&self) -> bool {
        !self.pause.load(Ordering::Acquire)
            && (self.desktop_available)()
            && self
                .control
                .as_ref()
                .is_some_and(|(_, lease)| lease.load(Ordering::Acquire))
            && self
                .frames
                .as_ref()
                .is_some_and(|lease| lease.load(Ordering::Acquire))
    }

    fn phone_control(&mut self, message: &Json, lease: &AtomicBool) -> io::Result<Json> {
        let denied = ErrorKind::PermissionDenied;
        if !lease.load(Ordering::Acquire) || !self.permitted() {
            self.stop();
            return Err(denied.into());
        }
        let now = self.now();
        let active = self.active.as_mut().ok_or(denied)?;
        let kind = message.str_at("type").ok_or(ErrorKind::InvalidData)?;
        let epoch = active.proof.session_epoch;
        let window = window_id(active.window);
        let owns_lease = active
            .lease
            .as_deref()
            .is_some_and(|id| message.str_at("leaseId") == Some(id));
        let mut receipt = Json::object([
            ("windowId", Json::from(window.as_str())),
            ("epoch", Json::Int(epoch as i64)),
            ("protection", Json::Int(epoch as i64)),
            ("generation", Json::Int(epoch as i64)),
            ("masked", Json::Bool(false)),
        ]);
        if kind == "release" && owns_lease {
            self.media.release_input();
            active.lease = None;
            active.gesture = None;
            receipt.set("type", Json::from("released"));
            receipt.set("left", Json::Bool(false));
            receipt.set("state", Json::from("VIEWING"));
            return Ok(receipt);
        }
        if kind == "mouse_up" && owns_lease {
            let token = active.gesture.as_ref().ok_or(denied)?;
            if message.str_at("gestureId") != Some(token) {
                return Err(denied.into());
            }
            receipt.set("gestureId", Json::from(token.as_str()));
            active.gesture = None;
            self.media.release_input();
        } else {
            if message.str_at("windowId") != Some(&window)
                || number(message, "epoch")? != epoch
                || number(message, "generation")? != epoch
                || number(message, "protection")? != epoch
            {
                return Err(denied.into());
            }
            let seq = number(message, "frameId")?;
            if kind == "acquire" && active.lease.is_none() {
                if ![active.delivered, active.presented]
                    .into_iter()
                    .flatten()
                    .any(|(proof, at)| proof.seq == seq && now.saturating_sub(at) <= 1_000_000)
                {
                    return Err(denied.into());
                }
                if self
                    .media
                    .acquire_input(message.bool_at("automatic") == Some(true))
                    .is_err()
                {
                    receipt.set("type", Json::from("focus"));
                    return Ok(receipt);
                }
                active.next_lease += 1;
                active.lease = Some(format!("{epoch}-{}", active.next_lease));
                active.sequence = 0;
                receipt.set("type", Json::from("acquired"));
                receipt.set("state", Json::from("CONTROLLING"));
                receipt.set("inputAck", Json::from("lease-v1"));
                receipt.set("leaseId", Json::from(active.lease.as_deref().unwrap()));
                return Ok(receipt);
            }
            let request = number(message, "seq")?;
            if !owns_lease || request != active.sequence + 1 {
                return Err(denied.into());
            }
            active.sequence = request;
            let proof = Proof {
                seq,
                ..active.proof
            };
            if kind == "mouse_down" {
                let token = message
                    .str_at("gestureId")
                    .filter(|value| !value.is_empty() && value.len() <= 64)
                    .ok_or(denied)?;
                if active.gesture.is_some() {
                    return Err(denied.into());
                }
                phone_button(message.str_at("button"))?;
                active.gesture = Some(token.into());
                receipt.set("gestureId", Json::from(token));
            } else if let Some(token) = &active.gesture {
                if kind != "move" || message.str_at("gestureId") != Some(token) {
                    return Err(denied.into());
                }
            }
            let result = phone_events(message).and_then(|events| {
                for event in events {
                    active.request += 1;
                    self.media.input(
                        Input {
                            request_id: active.request,
                            lease_id: epoch,
                            proof,
                        },
                        event,
                        now,
                        false,
                    )?;
                }
                Ok(())
            });
            if result.is_err() {
                self.media.release_input();
                active.gesture = None;
                if !self.media.active() {
                    if let Some(frames) = &self.frames {
                        frames.store(false, Ordering::Release);
                    }
                }
                receipt.set("type", Json::from("rejected"));
                receipt.set("seq", Json::Int(request as i64));
                return Ok(receipt);
            }
        }
        receipt.set("type", Json::from("ack"));
        receipt.set("seq", Json::Int(active.sequence as i64));
        receipt.set("leaseId", Json::from(active.lease.as_deref().unwrap()));
        Ok(receipt)
    }

    fn pump(&mut self, now: u64) -> io::Result<()> {
        if !self.permitted() {
            self.stop();
            return Err(ErrorKind::PermissionDenied.into());
        }
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        let worker = self.worker.as_ref().ok_or(ErrorKind::NotConnected)?;
        match worker.frames.try_recv() {
            Ok(Captured {
                proof,
                annex,
                result,
            }) => {
                self.waiting = false;
                if active.proof == proof && (!annex || active.annex) {
                    match result {
                        Ok(frame) => {
                            if self.media.submit(frame, now) {
                                active.proof.seq = active
                                    .proof
                                    .seq
                                    .checked_add(1)
                                    .ok_or(ErrorKind::InvalidData)?;
                            }
                            self.health.reset(&());
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                        Err(_) if annex => {
                            active.annex = false;
                            self.media.discard_queued();
                        }
                        Err(error) => {
                            self.health.failed((), now);
                            self.media.recover();
                            return Err(error);
                        }
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => return Err(ErrorKind::NotConnected.into()),
        }
        if active
            .sent_at
            .is_some_and(|sent| now.saturating_sub(sent) > 1_500_000)
        {
            active.sent_at = None;
            active.delivered = None;
            active.presented = None;
            active.lease = None;
            active.gesture = None;
            self.media.recover();
        }
        if !self.waiting && now >= active.next_at && self.health.available(&(), now) {
            let delay = match active.tier {
                Tier::Low => 125_000,
                Tier::Medium => 80_000,
                Tier::High => 55_556,
            };
            active.next_at = now.saturating_add(delay);
            worker
                .requests
                .try_send(Request {
                    window: active.window,
                    proof: active.proof,
                    now,
                    idr: self.media.request_idr(now),
                    phone: active.phone,
                    annex: active.annex && active.presented.is_some(),
                    tier: active.tier,
                })
                .map_err(io::Error::other)?;
            self.waiting = true;
        }
        Ok(())
    }
}

impl MediaChannels {
    pub fn new(
        backend: impl MediaBackend + 'static,
        input: impl InputController + 'static,
    ) -> Self {
        Self::with_gate(backend, input, Arc::default(), || true, false)
    }

    pub fn with_gates(
        backend: impl MediaBackend + 'static,
        input: impl InputController + 'static,
        paused: Arc<AtomicBool>,
        desktop_available: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        Self::with_gate(backend, input, paused, desktop_available, false)
    }

    fn with_gate(
        backend: impl MediaBackend + 'static,
        input: impl InputController + 'static,
        pause: Arc<AtomicBool>,
        desktop_available: impl Fn() -> bool + Send + 'static,
        native_clock: bool,
    ) -> Self {
        Self(Arc::new(Mutex::new(State {
            media: RemoteMedia::new(InputGuard::new(input)),
            backend: Arc::new(backend),
            worker: None,
            waiting: false,
            control: None,
            frames: None,
            active: None,
            clock: Instant::now(),
            health: EncoderHealth::default(),
            pause,
            desktop_available: Box::new(desktop_available),
            native_clock,
        })))
    }

    #[cfg(windows)]
    pub(crate) fn native(pause: Arc<AtomicBool>) -> Self {
        Self::with_gate(
            Native,
            Native,
            pause,
            crate::mobile_ws::interactive_desktop,
            true,
        )
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poisoned| {
            let mut state = poisoned.into_inner();
            state.stop();
            state
        })
    }

    pub(crate) fn revoke(&self) {
        let mut state = self.lock();
        state.stop();
        if let Some((_, lease)) = state.control.take() {
            lease.store(false, Ordering::Release);
        }
        if let Some(lease) = state.frames.take() {
            lease.store(false, Ordering::Release);
        }
    }

    pub(crate) fn revoke_expired(&self) {
        let mut state = self.lock();
        if state
            .control
            .as_ref()
            .is_some_and(|(_, lease)| !lease.load(Ordering::Acquire))
            || state
                .frames
                .as_ref()
                .is_some_and(|lease| !lease.load(Ordering::Acquire))
        {
            state.stop();
        }
    }
    pub(crate) fn windows(&self) -> io::Result<Vec<WindowEntry>> {
        let backend = self.lock().backend.clone();
        backend.windows()
    }

    pub(crate) fn connect(
        &self,
        id: &str,
        lease: Arc<AtomicBool>,
        control: bool,
    ) -> io::Result<Connection> {
        let mut state = self.lock();
        if !lease.load(Ordering::Acquire) || state.pause.load(Ordering::Acquire) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if control {
            if state
                .control
                .as_ref()
                .is_some_and(|(_, lease)| lease.load(Ordering::Acquire))
            {
                return Err(ErrorKind::AlreadyExists.into());
            }
            if let Some(frames) = state.frames.take() {
                frames.store(false, Ordering::Release);
            }
            state.stop();
            state.control = Some((id.into(), lease.clone()));
        } else {
            if !state
                .control
                .as_ref()
                .is_some_and(|(owner, lease)| owner == id && lease.load(Ordering::Acquire))
                || state.frames.is_some()
            {
                return Err(ErrorKind::PermissionDenied.into());
            }
            state.frames = Some(lease.clone());
        }
        Ok(Connection {
            hub: self.clone(),
            lease,
            control,
        })
    }
}

pub(crate) struct Connection {
    hub: MediaChannels,
    lease: Arc<AtomicBool>,
    control: bool,
}

impl Connection {
    pub(crate) fn attach(&self, id: &str, phone: bool, annex: bool) -> io::Result<Proof> {
        let target = self
            .hub
            .windows()?
            .into_iter()
            .find(|entry| window_id(entry.id) == id)
            .ok_or(ErrorKind::NotFound)?
            .id;
        let mut state = self.hub.lock();
        if !self.lease.load(Ordering::Acquire) || self.control || !state.permitted() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if state.worker.is_none() {
            state.worker = Some(Worker::start(state.backend.clone())?);
        }
        let now = state.now();
        let proof = state.media.attach(target, now)?;
        state.active = Some(Active {
            window: target,
            proof,
            sent_at: None,
            next_at: now,
            tier: Tier::Medium,
            phone,
            annex,
            delivered: None,
            presented: None,
            lease: None,
            next_lease: 0,
            sequence: 0,
            request: 0,
            gesture: None,
        });
        Ok(proof)
    }

    pub(crate) fn command(&self, message: &Json) -> io::Result<()> {
        if !self.control && message.str_at("type") == Some("attach") {
            self.attach(
                message.str_at("windowId").ok_or(ErrorKind::InvalidData)?,
                false,
                false,
            )?;
            return Ok(());
        }
        if !self.lease.load(Ordering::Acquire) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut state = self.hub.lock();
        if !state.permitted() {
            state.stop();
            return Err(ErrorKind::PermissionDenied.into());
        }
        let now = state.now();
        if self.control {
            if message.str_at("type") == Some("leave") {
                state.stop();
                return Ok(());
            }
            let input = Input {
                request_id: number(message, "seq")?,
                lease_id: number(message, "lease")?,
                proof: proof(message)?,
            };
            return state.media.input(input, event(message)?, now, false);
        }
        if !state.media.presented(proof(message)?) {
            return Err(ErrorKind::InvalidData.into());
        }
        let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
        let lag = ((now.saturating_sub(active.sent_at.take().unwrap_or(now))) / 1000) as u32;
        let tier = state.media.quality(now, lag, lag);
        state.active.as_mut().ok_or(ErrorKind::NotConnected)?.tier = tier;
        if message.str_at("video") == Some("idr") {
            state.media.recover();
        }
        Ok(())
    }

    pub(crate) fn reply(&self, message: &Json) -> io::Result<Option<Json>> {
        let kind = message.str_at("type").unwrap_or("");
        if self.control && matches!(kind, "ping" | "windows" | "hideWindows") {
            return Ok(Some(response("pong")));
        }
        if !self.control && message.get("ack").is_some() {
            let mut state = self.hub.lock();
            if !self.lease.load(Ordering::Acquire) || !state.permitted() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let now = state.now();
            let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
            let (proof, sampled) = active.delivered.ok_or(ErrorKind::InvalidData)?;
            if number(message, "ack")? != proof.seq || !active.phone {
                return Err(ErrorKind::InvalidData.into());
            }
            let action = message.str_at("video");
            if !matches!(action, None | Some("idr" | "jpeg")) {
                return Err(ErrorKind::InvalidData.into());
            }
            let lag = (now.saturating_sub(active.sent_at.take().ok_or(ErrorKind::InvalidData)?)
                / 1000) as u32;
            if action.is_some() {
                if action == Some("jpeg") {
                    active.annex = false;
                }
                active.delivered = active.presented;
                state.media.discard_pending();
            } else {
                active.presented = Some((proof, sampled));
                if !state.media.presented(proof) {
                    return Err(ErrorKind::InvalidData.into());
                }
            }
            let tier = state.media.quality(now, lag, lag);
            state.active.as_mut().unwrap().tier = tier;
            return Ok(None);
        }
        if self.control {
            let mut state = self.hub.lock();
            if self.lease.load(Ordering::Acquire) && kind == "leave" {
                state.stop();
                if let Some(frames) = state.frames.take() {
                    frames.store(false, Ordering::Release);
                }
                return Ok(Some(Json::object([
                    ("type", Json::from("released")),
                    ("left", Json::Bool(true)),
                ])));
            }
            if state.active.as_ref().is_some_and(|active| active.phone) {
                return state.phone_control(message, &self.lease).map(Some);
            }
        }
        self.command(message)?;
        Ok(Some(response("ack")))
    }

    pub(crate) fn deliver(&self, send: impl FnOnce(&[u8]) -> io::Result<()>) -> io::Result<()> {
        if self.control {
            return Ok(());
        }
        let mut state = self.hub.lock();
        let now = state.now();
        if !self.lease.load(Ordering::Acquire) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let result = (|| {
            state.pump(now)?;
            if let Some(frame) = state.media.next_frame(now) {
                let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
                let proof = frame.proof;
                let sampled = frame.sample_qpc_us;
                let payload = if active.phone {
                    frame.payload
                } else {
                    Message::Frame(frame)
                        .encode()
                        .map_err(|_| ErrorKind::InvalidData)?
                };
                send(&payload)?;
                active.sent_at = Some(now);
                active.delivered = Some((proof, sampled));
            }
            Ok(())
        })();
        if result.is_err() {
            state.stop();
        }
        result
    }

    pub(crate) fn send_frame(&self, stream: &mut TcpStream) -> io::Result<()> {
        let result = self.deliver(|payload| crate::mobile_ws::send_media(stream, payload));
        if let Err(error) = &result {
            let code = if error.kind() == ErrorKind::PermissionDenied {
                1008u16
            } else {
                1011
            };
            let _ = crate::mobile_ws::send(stream, 8, &code.to_be_bytes(), false);
        }
        result
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let mut state = self.hub.lock();
        if self.control
            && state
                .control
                .as_ref()
                .is_some_and(|(_, lease)| Arc::ptr_eq(lease, &self.lease))
        {
            state.control = None;
            if let Some(lease) = state.frames.take() {
                lease.store(false, Ordering::Release);
            }
            state.stop();
        } else if state
            .frames
            .as_ref()
            .is_some_and(|lease| Arc::ptr_eq(lease, &self.lease))
        {
            state.frames = None;
            state.stop();
        }
        self.lease.store(false, Ordering::Release);
    }
}

pub(crate) fn window_id(window: WindowId) -> String {
    format!(
        "{:x}-{:x}-{:x}",
        window.hwnd, window.pid, window.created_filetime
    )
}

fn response(kind: &str) -> Json {
    Json::object([("type", Json::from(kind))])
}

fn number(value: &Json, name: &str) -> io::Result<u64> {
    value
        .get(name)
        .and_then(Json::as_i64)
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

fn proof(value: &Json) -> io::Result<Proof> {
    Ok(Proof {
        session_epoch: number(value, "epoch")?,
        target_rev: number(value, "targetRev")?,
        seq: number(value, "frameSeq")?,
    })
}

fn event(value: &Json) -> io::Result<Event> {
    let coordinate = |name| {
        u16::try_from(number(value, name)?).map_err(|_| io::Error::from(ErrorKind::InvalidData))
    };
    let button = || -> io::Result<u8> {
        Ok(coordinate("button")?
            .try_into()
            .map_err(|_| ErrorKind::InvalidData)?)
    };
    Ok(match value.str_at("type") {
        Some("move") => Event::Move {
            x: coordinate("x")?,
            y: coordinate("y")?,
        },
        Some("mouse_down") => Event::Down(Held::Mouse(button()?)),
        Some("mouse_up") => Event::Up(Held::Mouse(button()?)),
        Some("click") => Event::Click(button()?),
        Some("drag") => Event::Drag {
            x: coordinate("x")?,
            y: coordinate("y")?,
            button: button()?,
        },
        Some("key_down") => Event::Down(Held::Key(coordinate("key")?)),
        Some("key_up") => Event::Up(Held::Key(coordinate("key")?)),
        Some("wheel") => Event::Wheel(
            value
                .get("delta")
                .and_then(Json::as_i64)
                .and_then(|delta| i16::try_from(delta).ok())
                .ok_or(ErrorKind::InvalidData)?,
        ),
        Some("text") => Event::Text(
            value
                .str_at("text")
                .filter(|text| text.len() <= 1024)
                .ok_or(ErrorKind::InvalidData)?
                .into(),
        ),
        _ => return Err(ErrorKind::InvalidData.into()),
    })
}

#[cfg(windows)]
struct Native;
#[cfg(windows)]
struct NativePipeline {
    encoder: nx_win::in_process::MftEncoder,
    source: nx_win::in_process::WgcSource,
    jpeg: Option<nx_win::in_process::JpegEncoder>,
}

#[cfg(windows)]
impl MediaBackend for Native {
    fn windows(&self) -> io::Result<Vec<WindowEntry>> {
        use nx_win::WindowCatalog;
        nx_win::Desktop.enumerate()
    }

    fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
        Ok(Box::new(NativePipeline {
            encoder: nx_win::in_process::MftEncoder::default(),
            source: nx_win::in_process::WgcSource::open(target)?,
            jpeg: None,
        }))
    }
}

#[cfg(windows)]
impl CapturePipeline for NativePipeline {
    fn jpeg(&mut self, proof: Proof, _now: u64, tier: Tier) -> io::Result<Frame> {
        use nx_win::CaptureSource;
        let edge = match tier {
            Tier::Low => 480,
            Tier::Medium => 720,
            Tier::High => 960,
        };
        let surface = self.source.capture(proof.target_rev, proof.seq)?;
        if self.jpeg.is_none() {
            self.jpeg = Some(nx_win::in_process::JpegEncoder::new()?);
        }
        let encoder = self.jpeg.as_ref().unwrap();
        let payload = match encoder.encode(&surface, edge) {
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                encoder.encode(&surface, 320)?
            }
            result => result?,
        };
        Ok(Frame {
            proof,
            sample_qpc_us: surface.sample_us,
            config_rev: 1,
            is_keyframe: true,
            payload,
        })
    }

    fn annex(&mut self, proof: Proof, now: u64, idr: bool, tier: Tier) -> io::Result<Frame> {
        use nx_win::{CaptureSource, VideoEncoder};
        let (edge, bitrate) = match tier {
            Tier::Low => (480, 350_000),
            Tier::Medium => (720, 750_000),
            Tier::High => (960, 1_200_000),
        };
        self.encoder.quality(edge, bitrate);
        let surface = self.source.capture(proof.target_rev, proof.seq)?;
        let size = [surface.width as i64, surface.height as i64];
        let frame = self.encoder.encode(surface, proof, now, idr)?;
        let (width, height) = self.encoder.encoded_size();
        annex_packet(frame, size, [width as i64, height as i64])
    }

    fn frame(&mut self, proof: Proof, now: u64, idr: bool, tier: Tier) -> io::Result<Frame> {
        use nx_win::{CaptureSource, VideoEncoder};
        let (edge, bitrate) = match tier {
            Tier::Low => (640, 500_000),
            Tier::Medium => (960, 1_200_000),
            Tier::High => (1280, 2_000_000),
        };
        self.encoder.quality(edge, bitrate);
        let surface = self.source.capture(proof.target_rev, proof.seq)?;
        self.encoder.encode(surface, proof, now, idr)
    }
}

#[cfg(windows)]
impl InputController for Native {
    fn acquire(&mut self, target: WindowId, automatic: bool) -> io::Result<()> {
        nx_win::in_process::input::acquire(target, automatic)
    }

    fn execute(&mut self, target: WindowId, event: &Event) -> io::Result<()> {
        use nx_win::in_process::input;
        match event {
            Event::Move { x, y } => input::move_pointer(target, *x, *y),
            Event::Down(Held::Mouse(button)) => input::mouse_button(Some(target), *button, true),
            Event::Up(Held::Mouse(button)) => input::mouse_button(Some(target), *button, false),
            Event::Down(Held::Key(key)) => input::keyboard(Some(target), *key, true),
            Event::Up(Held::Key(key)) => input::keyboard(Some(target), *key, false),
            Event::Wheel(delta) => input::wheel(target, *delta),
            Event::HorizontalWheel(delta) => input::horizontal_wheel(target, *delta),
            Event::Text(text) => input::text(target, text),
            Event::Click(_) | Event::Drag { .. } => Err(ErrorKind::InvalidInput.into()),
        }
    }

    fn release(&mut self, held: Held) {
        use nx_win::in_process::input;
        let _ = match held {
            Held::Mouse(button) => input::mouse_button(None, button, false),
            Held::Key(key) => input::keyboard(None, key, false),
        };
    }
}
