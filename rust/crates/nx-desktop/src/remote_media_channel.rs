use std::io::{self, ErrorKind};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, Weak};
use std::time::Instant;

use nx_media::{EncoderHealth, Tier};
use nx_proto::{Frame, Input, Message, Proof};
use nx_vault::json::Json;
use nx_win::WindowEntry;

use crate::remote_input::{Event, Held, InputController, InputGuard};
use crate::remote_media::{RemoteMedia, WindowId};

mod phone;
mod quality;
pub(crate) use phone::annex_offered;
#[cfg(windows)]
use phone::annex_packet;
pub use phone::AnnexMode;
use phone::{bind_packet, phone_button, phone_events, phone_packet};
use quality::Fragments;
pub use quality::Viewport;

pub(crate) struct ChannelLease {
    live: Mutex<bool>,
    media_slot: Mutex<(u64, Weak<AtomicBool>)>,
}

impl ChannelLease {
    pub(crate) fn new() -> Self {
        Self {
            live: Mutex::new(true),
            media_slot: Mutex::default(),
        }
    }

    pub(crate) fn live(&self) -> bool {
        self.live.lock().is_ok_and(|live| *live)
    }

    pub(crate) fn revoke(&self) {
        *self.live.lock().unwrap_or_else(|error| error.into_inner()) = false;
    }

    pub(crate) fn while_live<T>(&self, operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let live = self.live.lock().map_err(|_| ErrorKind::PermissionDenied)?;
        if !*live {
            return Err(ErrorKind::PermissionDenied.into());
        }
        operation()
    }

    fn reserve_media(&self, generation: u64) -> Option<Arc<AtomicBool>> {
        let mut slot = self.media_slot.try_lock().ok()?;
        if slot.0 == generation && slot.1.strong_count() != 0 {
            return None;
        }
        let reservation = Arc::new(AtomicBool::new(false));
        *slot = (generation, Arc::downgrade(&reservation));
        Some(reservation)
    }
}

#[derive(Default)]
struct DeliveryGeneration {
    number: AtomicU64,
    submit: Mutex<()>,
}

impl DeliveryGeneration {
    fn lock(&self) -> MutexGuard<'_, ()> {
        self.submit
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn invalidate(&self) {
        let _submit = self.lock();
        self.number.fetch_add(1, Ordering::Release);
    }

    fn current(&self) -> u64 {
        self.number.load(Ordering::Acquire)
    }
}

pub trait CapturePipeline {
    fn viewport_frame(&mut self, request: ViewportCapture) -> io::Result<Frame> {
        if let Some(mode) = request.annex {
            self.annex(request.proof, request.now, request.idr, request.tier, mode)
        } else {
            phone_packet(self.jpeg(request.proof, request.now, request.tier)?)
        }
    }

    fn jpeg(&mut self, _proof: Proof, _now: u64, _tier: Tier) -> io::Result<(Frame, [i64; 2])> {
        Err(ErrorKind::Unsupported.into())
    }
    fn annex(
        &mut self,
        _proof: Proof,
        _now: u64,
        _idr: bool,
        _tier: Tier,
        _mode: AnnexMode,
    ) -> io::Result<Frame> {
        Err(ErrorKind::Unsupported.into())
    }
    fn frame(&mut self, proof: Proof, now: u64, idr: bool, tier: Tier) -> io::Result<Frame>;
}

pub trait MediaBackend: Send + Sync {
    fn windows(&self) -> io::Result<Vec<WindowEntry>>;
    fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>>;
    fn verify_target(&self, _: WindowId) -> io::Result<()> {
        Err(ErrorKind::WouldBlock.into())
    }
}

pub struct ViewportCapture {
    pub proof: Proof,
    pub now: u64,
    pub idr: bool,
    pub tier: Tier,
    pub annex: Option<AnnexMode>,
    pub viewport: Viewport,
    pub previous: Option<u64>,
}

struct Request {
    window: WindowId,
    proof: Proof,
    now: u64,
    idr: bool,
    phone: bool,
    annex: Option<AnnexMode>,
    tier: Tier,
    media_epoch: u64,
    viewport: Option<Viewport>,
    previous: Option<u64>,
}
struct Captured {
    proof: Proof,
    annex: Option<AnnexMode>,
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
                let mut generation = None;
                let mut starved_since = None;
                loop {
                    let request =
                        match incoming.recv_timeout(std::time::Duration::from_millis(1500)) {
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
                    let target = (request.proof.session_epoch, request.proof.target_rev);
                    if generation != Some(target) {
                        pipeline = None;
                        generation = Some(target);
                        starved_since = None;
                    }
                    let reopen = pipeline.is_none();
                    let result = (|| {
                        if reopen {
                            pipeline = Some(backend.open(request.window)?);
                        }
                        let pipeline = pipeline.as_mut().ok_or(ErrorKind::NotConnected)?;
                        if let Some(viewport) = request.viewport {
                            return pipeline
                                .viewport_frame(ViewportCapture {
                                    viewport,
                                    proof: request.proof,
                                    now: request.now,
                                    idr: request.idr || reopen,
                                    tier: request.tier,
                                    annex: request.annex,
                                    previous: request.previous,
                                })
                                .and_then(|frame| bind_packet(frame, request.media_epoch, true));
                        }
                        if let Some(mode) = request.annex {
                            return pipeline
                                .annex(
                                    request.proof,
                                    request.now,
                                    request.idr || reopen,
                                    request.tier,
                                    mode,
                                )
                                .and_then(|frame| bind_packet(frame, request.media_epoch, false));
                        }
                        if request.phone {
                            return pipeline
                                .jpeg(request.proof, request.now, request.tier)
                                .and_then(phone_packet)
                                .and_then(|frame| bind_packet(frame, request.media_epoch, false));
                        }
                        pipeline.frame(
                            request.proof,
                            request.now,
                            request.idr || reopen,
                            request.tier,
                        )
                    })();
                    // Static windows can stop delivering WGC updates. Reopen the
                    // same verified target before the relay's idle deadline.
                    if result
                        .as_ref()
                        .is_err_and(|e| e.kind() == ErrorKind::WouldBlock)
                    {
                        if request.phone
                            && request
                                .now
                                .saturating_sub(*starved_since.get_or_insert(request.now))
                                >= 650_000
                        {
                            pipeline = None;
                            starved_since = None;
                        }
                    } else {
                        starved_since = None;
                        if result.is_err() {
                            pipeline = None;
                        }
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
    title: String,
    proof: Proof,
    ordered: bool,
    // Fully written predecessors awaiting ordered paint receipts.
    prior: std::collections::VecDeque<(Proof, u64, u64)>,
    draining: bool,
    sent_at: Option<u64>,
    written: bool,
    next_at: u64,
    tier: Tier,
    phone: bool,
    annex: Option<AnnexMode>,
    delivered: Option<(Proof, u64)>,
    presented: Option<(Proof, u64)>,
    lease: Option<String>,
    next_lease: u64,
    sequence: u64,
    request: u64,
    gesture: Option<String>,
    media_epoch: u64,
    discarded_through: u64,
    input_paused: Option<&'static str>,
    viewport: Option<Viewport>,
    fragments: Option<Fragments>,
    sending_final: bool,
    deferred_paint: Option<PaintReceipt>,
}

struct PaintReceipt {
    ack: u64,
    action: Option<&'static str>,
    received: u64,
}

struct Selection {
    epoch: u64,
    request_id: String,
    target: String,
    reply: Json,
}

#[derive(Clone)]
pub struct MediaChannels {
    state: Arc<Mutex<State>>,
    closing: Arc<AtomicBool>,
    delivery_generation: Arc<DeliveryGeneration>,
    input: Arc<Mutex<InputGuard>>,
}

type DesktopAvailability = dyn Fn() -> bool + Send + Sync;

struct State {
    media: RemoteMedia,
    backend: Arc<dyn MediaBackend>,
    worker: Option<Worker>,
    waiting: bool,
    control: Option<(String, Arc<ChannelLease>)>,
    frames: Option<Arc<ChannelLease>>,
    active: Option<Active>,
    selection: Option<Selection>,
    target_gone: Option<u64>,
    selected_window: Option<(String, WindowEntry)>,
    clock: Instant,
    health: EncoderHealth<()>,
    pause: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    desktop_available: Arc<DesktopAvailability>,
    native_clock: bool,
    delivery_generation: Arc<DeliveryGeneration>,
}

impl State {
    fn revoke_channels(&mut self) {
        if let Some((_, lease)) = self.control.take() {
            lease.revoke();
        }
        if let Some(lease) = self.frames.take() {
            lease.revoke();
        }
    }

    fn paused(&self) -> bool {
        self.closing.load(Ordering::Acquire) || self.pause.load(Ordering::Acquire)
    }

    fn stop(&mut self) {
        self.delivery_generation.invalidate();
        self.active = None;
        if self.closing.load(Ordering::Acquire) {
            self.media.retire();
        } else {
            self.media.revoke();
        }
    }

    fn rebind(
        &mut self,
        target: WindowEntry,
        proof: Proof,
        now: u64,
        phone: bool,
        annex: Option<AnnexMode>,
        ordered: bool,
        media_epoch: u64,
    ) {
        let WindowEntry { id: window, title } = target;
        let viewport = self.active.as_ref().and_then(|active| active.viewport);

        let title: String = title.chars().take(96).collect();
        self.target_gone = None;
        self.selected_window = self.control.as_ref().map(|(owner, _)| {
            (
                owner.clone(),
                WindowEntry {
                    id: window,
                    title: title.clone(),
                },
            )
        });
        self.health.reset(&());
        self.delivery_generation.invalidate();
        self.active = Some(Active {
            window,
            title,
            proof,
            ordered,
            phone,
            annex,
            media_epoch,
            prior: Default::default(),
            draining: false,
            sent_at: None,
            written: false,
            next_at: now,
            tier: Tier::Medium,
            delivered: None,
            presented: None,
            lease: None,
            next_lease: 0,
            sequence: 0,
            request: 0,
            gesture: None,
            discarded_through: 0,
            input_paused: None,
            viewport,
            fragments: None,
            sending_final: false,
            deferred_paint: None,
        });
    }

    fn selection_reply(&self, mut reply: Json) -> Json {
        if reply.get("error").is_some() {
            let binding = self
                .active
                .as_ref()
                .filter(|active| active.media_epoch != 0)
                .map(|active| {
                    Json::object([
                        ("windowId", window_id(active.window).into()),
                        ("title", active.title.as_str().into()),
                        ("media_epoch", Json::Int(active.media_epoch as i64)),
                        ("epoch", Json::Int(active.proof.session_epoch as i64)),
                    ])
                })
                .unwrap_or(Json::Null);
            reply.set("binding", binding);
        }
        reply
    }

    fn now(&self) -> u64 {
        if self.native_clock {
            #[cfg(windows)]
            return nx_win::monotonic_qpc_us();
        }
        self.clock.elapsed().as_micros() as u64
    }

    fn permitted(&self) -> bool {
        !self.paused()
            && (self.desktop_available)()
            && self.control.as_ref().is_some_and(|(_, lease)| lease.live())
            && self.frames.as_ref().is_some_and(|lease| lease.live())
    }

    fn input_authorized<T>(
        &mut self,
        owner: &Arc<ChannelLease>,
        execute: impl FnOnce(&mut Self, u64) -> io::Result<T>,
    ) -> io::Result<T> {
        let denied = ErrorKind::PermissionDenied;
        let (_, control) = self.control.as_ref().ok_or(denied)?;
        if !Arc::ptr_eq(control, owner) {
            return Err(denied.into());
        }
        let control = control.clone();
        let frames = self.frames.clone().ok_or(denied)?;
        self.check_deadline(self.now())?;
        let result = control.while_live(|| {
            frames.while_live(|| {
                if self.paused() || !(self.desktop_available)() {
                    return Err(denied.into());
                }
                execute(self, self.now())
            })
        });
        if !control.live() || !frames.live() || !self.media.active() {
            self.stop();
            frames.revoke();
        }
        result
    }

    fn phone_control(&mut self, message: &Json, now: u64) -> io::Result<Json> {
        let denied = ErrorKind::PermissionDenied;
        let active = self.active.as_mut().ok_or(denied)?;
        let kind = message.str_at("type").ok_or(ErrorKind::InvalidData)?;
        let epoch = active.proof.session_epoch;
        if active.media_epoch != 0 && number(message, "media_epoch")? != active.media_epoch {
            return Err(denied.into());
        }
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
        if active.media_epoch != 0 {
            receipt.set("media_epoch", Json::Int(active.media_epoch as i64));
        }
        if kind == "releaseTargetInput"
            && active.media_epoch != 0
            && number(message, "epoch")? == epoch
        {
            active.lease = None;
            active.gesture = None;
            self.media.release_input()?;
            receipt.set("type", Json::from("released"));
            receipt.set("left", Json::Bool(false));
            receipt.set("state", Json::from("VIEWING"));
            return Ok(receipt);
        }
        if kind == "release" && owns_lease {
            let released = self.media.release_input();
            active.lease = None;
            active.gesture = None;
            released?;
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
            self.media.release_input()?;
            active.gesture = None;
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
                if active.media_epoch != 0 {
                    receipt.set("claim_id", Json::Int(number(message, "claim_id")? as i64));
                }
                if ![
                    active
                        .delivered
                        .filter(|_| active.written && active.media_epoch == 0),
                    active.presented,
                ]
                .into_iter()
                .flatten()
                .any(|(proof, at)| proof.seq == seq && now.saturating_sub(at) <= 1_000_000)
                {
                    // A slow first paint is not a transport error. Keep the
                    // scoped viewer alive, without granting any input.
                    receipt.set("type", Json::from("focus"));
                    receipt.set("error", Json::from("stale_frame"));
                    return Ok(receipt);
                }
                // Versioned clients must explicitly opt in to foreground activation.
                let automatic = if active.media_epoch != 0 {
                    message.bool_at("automatic") != Some(false)
                } else {
                    message.bool_at("automatic") == Some(true)
                };
                if self.media.acquire_input(automatic).is_err() {
                    receipt.set("type", Json::from("focus"));
                    return Ok(receipt);
                }
                active.next_lease += 1;
                active.input_paused = None;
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
            // A local foreground change withdraws input, not permission
            // to keep watching this same window. Never reactivate on input.
            if self
                .media
                .acquire_input(true)
                .is_err_and(|e| e.kind() == denied)
            {
                active.gesture = None;
                receipt.set("leaseId", Json::from(active.lease.take().unwrap().as_str()));
                if let Err(error) = self.media.release_input() {
                    self.media.revoke();
                    return Err(error);
                }
                receipt.set("type", Json::from("rejected"));
                receipt.set("seq", Json::Int(request as i64));
                receipt.set("state", Json::from("VIEWING"));
                receipt.set("confirm", Json::Bool(true));
                receipt.set("error", Json::from("focus_lost"));
                return Ok(receipt);
            }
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
                let released = self.media.release_input();
                if kind == "move"
                    && active.gesture.is_none()
                    && released.is_ok()
                    && self.media.active()
                {
                    // No button was held. Drop this sample, never replay it;
                    // the next absolute coordinate can still be verified.
                    receipt.set("error", Json::from("move_skipped"));
                    receipt.set("leaseId", Json::from(active.lease.as_deref().unwrap()));
                }
                active.gesture = None;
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

    fn check_deadline(&mut self, now: u64) -> io::Result<()> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        let oldest = active.prior.front().map(|entry| entry.2).or(active.sent_at);
        let timed_out = oldest.is_some_and(|sent| now.saturating_sub(sent) >= 1_500_000);
        let fragment_expired = active.fragments.is_some()
            && active.delivered.is_some_and(|(_, sampled)| {
                now.saturating_sub(sampled) >= crate::remote_media::MAX_AGE_US
            });
        if timed_out || fragment_expired {
            if !active.phone {
                self.stop();
                if let Some(frames) = self.frames.take() {
                    frames.revoke();
                }
                return Err(ErrorKind::TimedOut.into());
            }
            self.drop_pending_media(now);
            self.pause_input("stale_frame");
        }
        Ok(())
    }

    fn drop_pending_media(&mut self, now: u64) {
        let Some(active) = &mut self.active else {
            return;
        };
        self.delivery_generation.invalidate();
        active.discarded_through = active.proof.seq.saturating_sub(1);
        active.prior.clear();
        active.fragments = None;
        active.sending_final = false;
        active.deferred_paint = None;
        active.sent_at = None;
        active.delivered = None;
        active.written = false;
        active.draining = false;
        active.tier = Tier::Low;
        active.next_at = now + 125_000;
        self.media.discard_pending();
    }

    fn phone_painted(&mut self, receipt: PaintReceipt) -> io::Result<()> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        let PaintReceipt {
            ack,
            action,
            received,
        } = receipt;
        let prior = active.prior.front().copied();
        let (proof, sampled, sent) = if let Some(front) = prior {
            front
        } else {
            let (proof, sampled) = active.delivered.ok_or(ErrorKind::InvalidData)?;
            if !active.written {
                // A paint on the control socket can race completion of the final
                // media write. Only use it after the transport accepts that write.
                if active.sending_final && ack == proof.seq && active.deferred_paint.is_none() {
                    active.deferred_paint = Some(receipt);
                    return Ok(());
                }
                return Err(ErrorKind::InvalidData.into());
            }
            (
                proof,
                sampled,
                active.sent_at.ok_or(ErrorKind::InvalidData)?,
            )
        };
        if ack != proof.seq {
            return Err(ErrorKind::InvalidData.into());
        }
        if prior.is_some() {
            active.prior.pop_front();
        } else {
            active.sent_at = None;
        }
        if action.is_some() || active.draining {
            if action == Some("jpeg") {
                active.annex = None;
            }
            // Drain already submitted deltas without accepting them as presented.
            active.draining = active.sent_at.is_some();
            if !active.draining {
                active.delivered = active.presented;
            }
            self.media.discard_pending();
        } else {
            active.presented = Some((proof, sampled));
            if !self.media.presented(proof) {
                return Err(ErrorKind::InvalidData.into());
            }
        }
        let lag = (received.saturating_sub(sent) / 1000) as u32;
        active.tier = self.media.phone_quality(received, lag);
        Ok(())
    }

    fn pause_input(&mut self, reason: &'static str) {
        let Some(active) = &mut self.active else {
            return;
        };
        if active.lease.take().is_some() {
            active.input_paused = Some(reason);
            active.gesture = None;
            let _ = self.media.release_input();
        }
    }

    fn pump(&mut self, now: u64) -> io::Result<()> {
        self.check_deadline(now)?;
        if !self.permitted() {
            self.stop();
            return Err(ErrorKind::PermissionDenied.into());
        }
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        let worker = self.worker.as_ref().ok_or(ErrorKind::NotConnected)?;
        let mut submitted = false;
        match worker.frames.try_recv() {
            Ok(Captured {
                proof,
                annex,
                result,
            }) => {
                self.waiting = false;
                if active.proof == proof && (annex.is_none() || annex == active.annex) {
                    match result {
                        Ok(frame) => {
                            if self.media.submit(frame, now) {
                                submitted = true;
                                active.proof.seq = active
                                    .proof
                                    .seq
                                    .checked_add(1)
                                    .ok_or(ErrorKind::InvalidData)?;
                            } else if active.phone && annex.is_some() {
                                // Never encode deltas against an unsent stale frame.
                                self.media.discard_queued();
                            }
                            self.health.reset(&());
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            // A new pool rarely has a frame on the opening poll.
                            if active.phone && active.delivered.is_none() {
                                active.next_at = now;
                            }
                        }
                        // The worker has dropped the old frame pool. Reopen
                        // this exact window and start a new reference chain.
                        Err(error)
                            if active.media_epoch != 0 && error.kind() == ErrorKind::NotFound =>
                        {
                            self.target_gone = Some(active.media_epoch);
                            self.stop();
                            return Ok(());
                        }
                        Err(error) if active.phone && error.kind() == ErrorKind::Interrupted => {
                            let target = WindowEntry {
                                id: active.window,
                                title: active.title.clone(),
                            };
                            let (annex, ordered, media_epoch) =
                                (active.annex, active.ordered, active.media_epoch);
                            let proof = self.media.attach(target.id, now)?;
                            self.rebind(target, proof, now, true, annex, ordered, media_epoch);
                            return Ok(());
                        }
                        Err(_) if annex.is_some() => {
                            active.annex = None;
                            self.media.discard_queued();
                        }
                        Err(_) if active.media_epoch != 0 => {
                            self.health.failed((), now);
                            self.drop_pending_media(now);
                            return Ok(());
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
        // Encode at most one
        // successor so a delayed ACK cannot exhaust the delta reference queue.
        let buffered = active.phone
            && active.sent_at.is_some()
            && active
                .delivered
                .is_some_and(|(p, _)| active.proof.seq.saturating_sub(p.seq) > 1);
        // Bootstrap JPEG must finish before a second capture. Otherwise
        // a queued JPEG can race the first hardware-decoded H.264 frame.
        let bootstrap = active.phone && active.annex.is_some() && active.presented.is_none();
        let fragmented_busy = active.viewport.is_some() && (submitted || active.sent_at.is_some());
        if !self.waiting
            && !fragmented_busy
            && !(bootstrap && (submitted || active.sent_at.is_some()))
            && !buffered
            && !active.draining
            && now >= active.next_at
            && self.health.available(&(), now)
        {
            let delay = if let Some(view) = active.viewport {
                view.plan(active.tier, active.annex.is_some()).2
            } else {
                match active.tier {
                    Tier::Medium | Tier::High if active.ordered && active.annex.is_some() => 33_333,
                    Tier::Low => 125_000,
                    Tier::Medium if active.phone => 55_556,
                    Tier::Medium => 80_000,
                    Tier::High => 55_556,
                }
            };
            // Absorb timer quantization without accumulating a catch-up burst.
            active.next_at = active
                .next_at
                .max(now.saturating_sub(10_000))
                .saturating_add(delay);
            worker
                .requests
                .try_send(Request {
                    window: active.window,
                    proof: active.proof,
                    now,
                    idr: self.media.request_idr(now),
                    phone: active.phone,
                    annex: active.annex.filter(|_| active.presented.is_some()),
                    tier: active.tier,
                    media_epoch: active.media_epoch,
                    viewport: active.viewport,
                    previous: active.presented.map(|(proof, _)| proof.seq),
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
        Self::with_gate(
            backend,
            InputGuard::new(input),
            Arc::default(),
            || true,
            false,
        )
    }

    pub fn with_gates(
        backend: impl MediaBackend + 'static,
        input: impl InputController + 'static,
        paused: Arc<AtomicBool>,
        desktop_available: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        let desktop_available = Mutex::new(desktop_available);
        Self::with_gate(
            backend,
            InputGuard::new(input),
            paused,
            move || desktop_available.lock().is_ok_and(|probe| probe()),
            false,
        )
    }

    fn with_gate(
        backend: impl MediaBackend + 'static,
        input: InputGuard,
        pause: Arc<AtomicBool>,
        desktop_available: impl Fn() -> bool + Send + Sync + 'static,
        native_clock: bool,
    ) -> Self {
        let closing = Arc::new(AtomicBool::new(false));
        let delivery_generation = Arc::new(DeliveryGeneration::default());
        let input = Arc::new(Mutex::new(input));
        Self {
            state: Arc::new(Mutex::new(State {
                media: RemoteMedia::with_input(input.clone()),
                backend: Arc::new(backend),
                worker: None,
                waiting: false,
                control: None,
                frames: None,
                active: None,
                selection: None,
                target_gone: None,
                selected_window: None,
                clock: Instant::now(),
                health: EncoderHealth::default(),
                pause,
                closing: closing.clone(),
                desktop_available: Arc::new(desktop_available),
                native_clock,
                delivery_generation: delivery_generation.clone(),
            })),
            input,
            closing,
            delivery_generation,
        }
    }

    #[cfg(windows)]
    pub(crate) fn native(pause: Arc<AtomicBool>) -> Self {
        Self::with_gate(
            Native,
            InputGuard::native(Native),
            pause,
            crate::mobile_ws::interactive_desktop,
            true,
        )
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| {
            let mut state = poisoned.into_inner();
            state.stop();
            state
        })
    }

    pub(crate) fn revoke(&self) {
        let mut state = self.lock();
        state.revoke_channels();
        state.stop();
        state.selected_window = None;
        state.selection = None;
        state.target_gone = None;
    }

    #[cfg(test)]
    pub(crate) fn test_hold(&self, held: &[Held]) -> (Connection, Connection, DeliveryPermit) {
        let control = self
            .connect("fixture", Arc::new(ChannelLease::new()), true)
            .unwrap();
        let frames = self
            .connect("fixture", Arc::new(ChannelLease::new()), false)
            .unwrap();
        let id = window_id(self.windows().unwrap()[0].id);
        let proof = frames.attach(&id, true, None).unwrap();
        let mut state = self.lock();
        let frame = Frame {
            proof,
            sample_qpc_us: 0,
            config_rev: 1,
            is_keyframe: true,
            payload: vec![1],
        };
        assert!(state.media.submit(frame, 0));
        state.media.next_frame(0).unwrap();
        assert!(state.media.presented(proof));
        for (seq, held) in held.iter().copied().enumerate() {
            state
                .media
                .input(
                    Input {
                        request_id: seq as u64 + 1,
                        lease_id: proof.session_epoch,
                        proof,
                    },
                    Event::Down(held),
                    0,
                    false,
                )
                .unwrap();
        }
        let now = state.now();
        let active = state.active.as_mut().unwrap();
        active.delivered = Some((proof, now));
        active.sent_at = Some(now);
        let permit = DeliveryPermit::new(
            self,
            &frames.lease,
            &state.delivery_generation,
            proof,
            None,
            true,
            Arc::default(),
        );
        (control, frames, permit)
    }

    #[cfg(test)]
    pub(crate) fn admission_stopped(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    pub(crate) fn stop_admission(&self) {
        let _submit = self.delivery_generation.lock();
        self.closing.store(true, Ordering::Release);
    }

    pub(crate) fn shutdown_input(&self, deadline: Instant) -> io::Result<()> {
        // Capture and carrier writes never own this mutex. Only an already
        // authorized input or cleanup can delay taking its ownership.
        self.input
            .lock()
            .map_err(|_| ErrorKind::PermissionDenied)?
            .shutdown(deadline)
    }

    pub(crate) fn revoke_expired(&self) {
        let mut state = self.lock();
        if state.closing.load(Ordering::Acquire) {
            return;
        }
        let _ = state.media.retry_cleanup();
        if state
            .control
            .as_ref()
            .is_some_and(|(_, lease)| !lease.live())
            || state.frames.as_ref().is_some_and(|lease| !lease.live())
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
        lease: Arc<ChannelLease>,
        control: bool,
    ) -> io::Result<Connection> {
        let mut state = self.lock();
        if !lease.live() || state.paused() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if control {
            if state
                .control
                .as_ref()
                .is_some_and(|(_, lease)| lease.live())
            {
                return Err(ErrorKind::AlreadyExists.into());
            }
            if let Some(frames) = state.frames.take() {
                frames.revoke();
            }
            state.stop();
            state.selection = None;
            state.target_gone = None;
            if state
                .selected_window
                .as_ref()
                .is_some_and(|(owner, _)| owner != id)
            {
                state.selected_window = None;
            }
            state.control = Some((id.into(), lease.clone()));
        } else {
            if !state
                .control
                .as_ref()
                .is_some_and(|(owner, lease)| owner == id && lease.live())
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
    lease: Arc<ChannelLease>,
    control: bool,
}

impl Connection {
    #[cfg(windows)]
    pub(crate) fn has_pending_fragments(&self) -> bool {
        let state = self.hub.lock();
        state
            .frames
            .as_ref()
            .is_some_and(|frames| Arc::ptr_eq(frames, &self.lease))
            && state
                .active
                .as_ref()
                .is_some_and(|active| active.fragments.is_some())
    }

    pub(crate) fn attach_phone(
        &self,
        hello: &Json,
        annex: Option<AnnexMode>,
        ordered: bool,
    ) -> io::Result<Proof> {
        let media_epoch = match hello.get("media_epoch") {
            Some(_) => media_epoch(hello)?,
            None => 0,
        };
        self.attach_target(
            hello.str_at("windowId").ok_or(ErrorKind::InvalidData)?,
            true,
            annex,
            ordered,
            media_epoch,
            hello
                .get("viewport")
                .and_then(Viewport::parse)
                .filter(|_| hello.str_at("mediaFragments") == Some("frame-v1") && media_epoch != 0),
        )
    }

    pub(crate) fn attach(
        &self,
        id: &str,
        phone: bool,
        annex: Option<AnnexMode>,
    ) -> io::Result<Proof> {
        self.attach_target(id, phone, annex, false, 0, None)
    }

    fn attach_target(
        &self,
        id: &str,
        phone: bool,
        annex: Option<AnnexMode>,
        ordered: bool,
        media_epoch: u64,
        viewport: Option<Viewport>,
    ) -> io::Result<Proof> {
        let listed = self
            .hub
            .windows()
            .unwrap_or_default()
            .into_iter()
            .find(|entry| window_id(entry.id) == id);
        let mut state = self.hub.lock();
        if !self.lease.live() || self.control || !state.permitted() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let target = listed
            .or_else(|| {
                let (_, previous) = state.selected_window.as_ref()?;
                (media_epoch != 0 && window_id(previous.id) == id).then(|| WindowEntry {
                    id: previous.id,
                    title: previous.title.clone(),
                })
            })
            .ok_or(ErrorKind::NotFound)?;
        if media_epoch != 0
            && state
                .selection
                .as_ref()
                .is_some_and(|s| media_epoch <= s.epoch)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if state.worker.is_none() {
            state.worker = Some(Worker::start(state.backend.clone())?);
        }
        let now = state.now();
        let proof = if state.active.as_ref().is_some_and(|active| !active.phone) && !phone {
            match state.media.switch_target(target.id, now) {
                Ok(proof) => proof,
                Err(error) => {
                    state.stop();
                    return Err(error);
                }
            }
        } else {
            state.media.attach(target.id, now)?
        };
        state.rebind(target, proof, now, phone, annex, ordered, media_epoch);
        state.active.as_mut().unwrap().viewport = viewport;
        Ok(proof)
    }

    fn select_target(&self, message: &Json) -> io::Result<Option<Json>> {
        let epoch = media_epoch(message)?;
        let request_id = message
            .str_at("request_id")
            .filter(|id| !id.is_empty() && id.len() <= 64)
            .ok_or(ErrorKind::InvalidData)?;
        let id = message.str_at("windowId").ok_or(ErrorKind::InvalidData)?;
        let target = parse_window_id(id);
        let backend = self.hub.lock().backend.clone();
        let listed = target.and_then(|target| {
            backend
                .windows()
                .ok()?
                .into_iter()
                .find(|entry| entry.id == target)
        });
        let destroyed = listed.is_none()
            && target.is_some_and(|target| {
                backend
                    .verify_target(target)
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
            });
        let mut state = self.hub.lock();
        if !state
            .control
            .as_ref()
            .is_some_and(|(_, lease)| Arc::ptr_eq(lease, &self.lease))
            || !self.lease.live()
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let protected = state.paused() || !(state.desktop_available)();
        if !state.permitted() && state.active.is_some() {
            state.stop();
        }
        if let Some(previous) = &state.selection {
            if epoch <= previous.epoch {
                if epoch != previous.epoch
                    || request_id != previous.request_id
                    || id != previous.target
                {
                    return Ok(None);
                }
                if previous.reply.str_at("error") != Some("target_pending") {
                    return Ok(Some(state.selection_reply(previous.reply.clone())));
                }
            }
        }
        let mut reply = Json::object([
            ("type", Json::from("targetSelected")),
            ("media_epoch", Json::Int(epoch as i64)),
            ("request_id", Json::from(request_id)),
            ("windowId", Json::from(id)),
        ]);
        let Some(active) = &mut state.active else {
            let error = if protected {
                "capture_unavailable"
            } else if target.is_none() {
                "target_invalid"
            } else if destroyed {
                "target_gone"
            } else if state.target_gone.is_some() {
                "capture_unavailable"
            } else {
                // The initial frame channel might still be attaching.
                "target_pending"
            };
            reply.set("error", error.into());
            return Ok(Some(state.selection_reply(reply)));
        };
        if active.media_epoch == 0 || epoch <= active.media_epoch {
            return Ok(None);
        }
        let (annex, ordered) = (active.annex, active.ordered);
        active.lease = None;
        active.gesture = None;
        let now = state.now();
        match (state.media.release_input(), listed) {
            (Ok(()), Some(target)) => match state.media.attach(target.id, now) {
                Ok(proof) => {
                    state.rebind(target, proof, now, true, annex, ordered, epoch);
                    reply.set("epoch", Json::Int(proof.session_epoch as i64));
                }
                Err(_) => {
                    state.stop();
                    reply.set("error", Json::from("capture_unavailable"));
                }
            },
            (Ok(()), None) => reply.set(
                "error",
                Json::from(if target.is_none() {
                    "target_invalid"
                } else if destroyed {
                    "target_gone"
                } else {
                    "target_pending"
                }),
            ),
            (Err(_), _) => {
                state.stop();
                reply.set("error", Json::from("cleanup_pending"));
            }
        };
        state.selection = Some(Selection {
            epoch,
            request_id: request_id.into(),
            target: id.into(),
            reply: reply.clone(),
        });
        Ok(Some(state.selection_reply(reply)))
    }

    fn command(&self, message: &Json) -> io::Result<bool> {
        if !self.lease.live() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut state = self.hub.lock();
        if !state.permitted() {
            state.stop();
            return Err(ErrorKind::PermissionDenied.into());
        }
        let now = state.now();
        state.check_deadline(now)?;
        if self.control {
            if message.str_at("type") == Some("leave") {
                state.stop();
                return Ok(true);
            }
            let input = Input {
                request_id: number(message, "seq")?,
                lease_id: number(message, "lease")?,
                proof: proof(message)?,
            };
            state.input_authorized(&self.lease, |state, now| {
                state.media.input(input, event(message)?, now, false)
            })?;
            return Ok(true);
        }
        let ack = proof(message)?;
        if state.active.as_ref().is_some_and(|active| {
            ack.session_epoch < active.proof.session_epoch
                && ack.target_rev < active.proof.target_rev
        }) {
            return Ok(false);
        }
        if !state.active.as_ref().is_some_and(|active| active.written)
            || !state.media.presented(ack)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
        let lag = ((now.saturating_sub(active.sent_at.take().unwrap_or(now))) / 1000) as u32;
        let tier = state.media.quality(now, lag, lag);
        state.active.as_mut().ok_or(ErrorKind::NotConnected)?.tier = tier;
        if message.str_at("video") == Some("idr") {
            state.media.recover();
        }
        Ok(true)
    }

    #[cfg(test)]
    fn ordered_frames(&self) -> io::Result<()> {
        let mut state = self.hub.lock();
        if self.control
            || !state
                .frames
                .as_ref()
                .is_some_and(|f| Arc::ptr_eq(f, &self.lease))
            || !state.permitted()
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        state
            .active
            .as_mut()
            .ok_or(ErrorKind::NotConnected)?
            .ordered = true;
        Ok(())
    }

    pub(crate) fn reply(&self, message: &Json) -> io::Result<Option<Json>> {
        let kind = message.str_at("type").unwrap_or("");
        if self.control && kind == "selectTarget" {
            return self.select_target(message);
        }
        if self.control && kind == "viewport" {
            let epoch = media_epoch(message)?;
            let Some(view) = message.get("viewport").and_then(Viewport::parse) else {
                return Ok(None);
            };
            let mut state = self.hub.lock();
            if self.lease.live()
                && state.permitted()
                && state
                    .control
                    .as_ref()
                    .is_some_and(|(_, lease)| Arc::ptr_eq(lease, &self.lease))
            {
                if let Some(active) = state
                    .active
                    .as_mut()
                    .filter(|active| active.media_epoch == epoch)
                {
                    if active
                        .viewport
                        .is_some_and(|previous| view.revision > previous.revision)
                    {
                        active.viewport = Some(view);
                        active.next_at = 0;
                    }
                }
            }
            return Ok(None);
        }
        if self.control && matches!(kind, "ping" | "windows" | "hideWindows") {
            let mut reply = response("pong");
            let mut state = self.hub.lock();
            if !self.lease.live() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            if state.paused() || !(state.desktop_available)() {
                state.stop();
                state.selected_window = None;
                reply.set("mediaProtected", Json::Bool(true));
            } else if let Some(epoch) = state.target_gone {
                reply.set("targetGone", Json::Int(epoch as i64));
            } else {
                if state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.media_epoch != 0 && active.lease.is_some())
                    && state.media.acquire_input(true).is_err()
                {
                    state.pause_input("focus_lost");
                }
                if let Some(active) = &state.active {
                    if let Some(reason) = active.input_paused {
                        reply.set("inputPaused", reason.into());
                        reply.set("media_epoch", Json::Int(active.media_epoch as i64));
                        reply.set("epoch", Json::Int(active.proof.session_epoch as i64));
                    }
                }
            }
            return Ok(Some(reply));
        }
        if !self.control && kind == "attach" {
            if self
                .hub
                .lock()
                .active
                .as_ref()
                .is_none_or(|active| active.phone)
            {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let proof = self.attach(
                message.str_at("windowId").ok_or(ErrorKind::InvalidData)?,
                false,
                None,
            )?;
            return Ok(Some(Json::object([
                ("type", Json::from("ack")),
                ("epoch", Json::Int(proof.session_epoch as i64)),
                ("targetRev", Json::Int(proof.target_rev as i64)),
            ])));
        }
        if !self.control && kind == "framePing" && self.lease.live() {
            return Ok(None);
        }
        if (!self.control && message.get("ack").is_some()) || (self.control && kind == "painted") {
            let mut state = self.hub.lock();
            let owner = if self.control {
                state.control.as_ref().map(|(_, lease)| lease)
            } else {
                state.frames.as_ref()
            };
            if !owner.is_some_and(|lease| Arc::ptr_eq(lease, &self.lease)) || !state.permitted() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let now = state.now();
            state.check_deadline(now)?;
            let Some(active) = state.active.as_mut() else {
                return Ok(None);
            };
            let ack = number(message, "ack")?;
            if active.media_epoch != 0
                && (number(message, "media_epoch")? != active.media_epoch
                    || number(message, "epoch")? != active.proof.session_epoch)
            {
                return Ok(None);
            }
            if ack <= active.discarded_through
                || active.presented.is_some_and(|(proof, _)| ack <= proof.seq)
            {
                return Ok(None);
            }
            if !active.phone
                || active.ordered != self.control
                || (active.ordered
                    && (number(message, "epoch")? != active.proof.session_epoch
                        || message.str_at("windowId") != Some(&window_id(active.window))))
            {
                return Err(ErrorKind::InvalidData.into());
            }
            let action = match message.str_at("video") {
                Some("idr") => Some("idr"),
                Some("jpeg") => Some("jpeg"),
                None => None,
                _ => return Err(ErrorKind::InvalidData.into()),
            };
            state.phone_painted(PaintReceipt {
                ack,
                action,
                received: now,
            })?;
            return Ok(None);
        }
        if self.control {
            let mut state = self.hub.lock();
            if self.lease.live() && kind == "leave" {
                if let Some(active) = &state.active {
                    if active.media_epoch != 0 && media_epoch(message)? < active.media_epoch {
                        return Ok(None);
                    }
                }
                state.stop();
                state.selected_window = None;
                state.target_gone = None;
                if let Some(frames) = state.frames.take() {
                    frames.revoke();
                }
                return Ok(Some(Json::object([
                    ("type", Json::from("released")),
                    ("left", Json::Bool(true)),
                ])));
            }
            if state.active.as_ref().is_some_and(|active| active.phone) {
                return state
                    .input_authorized(&self.lease, |state, now| state.phone_control(message, now))
                    .map(Some);
            }
        }
        let accepted = self.command(message)?;
        Ok(Some(response(if accepted { "ack" } else { "rejected" })))
    }

    pub(crate) fn deliver(
        &self,
        send: impl FnOnce(&[u8], DeliveryPermit) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.control {
            return Ok(());
        }
        let mut state = self.hub.lock();
        let now = state.now();
        if !self.lease.live() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let generation = state.delivery_generation.clone();
        let result = (|| -> io::Result<_> {
            state.pump(now)?;
            // Reservations serialize one generation. A retired reservation
            // cannot hold the new binding's slot while its carrier unwinds.
            let Some(reservation) = self.lease.reserve_media(generation.current()) else {
                return Ok(None);
            };
            let permit = |proof, index, last| {
                DeliveryPermit::new(
                    &self.hub,
                    &self.lease,
                    &generation,
                    proof,
                    index,
                    last,
                    reservation,
                )
            };
            let Some(active) = state.active.as_mut() else {
                return Ok(None);
            };
            if let Some(fragments) = &active.fragments {
                let proof = active.delivered.ok_or(ErrorKind::InvalidData)?.0;
                let (packet, final_chunk) =
                    fragments.chunk(active.media_epoch, proof.session_epoch, proof.seq);
                return Ok(Some((
                    packet,
                    permit(proof, Some(fragments.index), final_chunk),
                )));
            }
            if active.draining || (active.sent_at.is_some() && !active.written) {
                return Ok(None);
            }
            let depth = if active.viewport.is_none()
                && active.ordered
                && active.presented.is_some()
                && active.annex.is_some()
            {
                3
            } else {
                1
            };
            if let Some(frame) = state.media.next_windowed(now, depth) {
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
                let (packet, permit) = if active.viewport.is_some() {
                    let fragments = Fragments { payload, index: 0 };
                    let (packet, final_chunk) =
                        fragments.chunk(active.media_epoch, proof.session_epoch, proof.seq);
                    active.fragments = Some(fragments);
                    (packet, permit(proof, Some(0), final_chunk))
                } else {
                    (payload, permit(proof, None, true))
                };
                if let Some(sent) = active.sent_at {
                    let (previous, at) = active.delivered.ok_or(ErrorKind::InvalidData)?;
                    active.prior.push_back((previous, at, sent));
                }
                active.sent_at = Some(now);
                active.written = false;
                active.delivered = Some((proof, sampled));
                return Ok(Some((packet, permit)));
            }
            Ok(None)
        })();
        if result.is_err() {
            state.stop();
        }
        drop(state);
        if let Some((packet, permit)) = result? {
            send(&packet, permit)?;
        }
        Ok(())
    }

    pub(crate) fn send_frame(&self, stream: &mut TcpStream) -> io::Result<()> {
        let mut packet = None;
        self.deliver(|payload, permit| {
            packet = Some((payload.to_vec(), permit));
            Ok(())
        })?;
        if let Some((payload, permit)) = packet {
            match permit
                .write_fenced(|commit| crate::mobile_ws::send_media(stream, &payload, commit))
            {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                result => result?,
            }
        }
        Ok(())
    }
}

#[cfg_attr(test, derive(Clone))]
pub(crate) struct DeliveryPermit {
    hub: MediaChannels,
    frames: Arc<ChannelLease>,
    proof: Proof,
    generation: Arc<DeliveryGeneration>,
    issued: u64,
    chunk_index: Option<usize>,
    reservation: Arc<AtomicBool>,
    submitted: Arc<AtomicBool>,
    completion: Option<Arc<AtomicU8>>,
    final_chunk: bool,
}

pub(crate) struct FrameWrite {
    result: Arc<AtomicU8>,
    generation: Arc<DeliveryGeneration>,
    issued: u64,
    submitted: Arc<AtomicBool>,
}

impl FrameWrite {
    // A successful carrier write consumes the encrypted sequence even if the
    // binding was retired before the media state could accept the completion.
    pub(crate) fn result(&self) -> Option<bool> {
        match self.result.load(Ordering::Acquire) {
            0 if self.generation.current() != self.issued
                && !self.submitted.load(Ordering::Acquire) =>
            {
                Some(false)
            }
            0 => None,
            result => Some(result == 1),
        }
    }

    pub(crate) fn retiring_in_flight(&self) -> bool {
        self.generation.current() != self.issued && self.submitted.load(Ordering::Acquire)
    }
}

pub(crate) struct MediaCommit<'a> {
    permit: &'a DeliveryPermit,
    control: &'a ChannelLease,
    pause: &'a AtomicBool,
    desktop_available: &'a DesktopAvailability,
    relay: Option<(&'a ChannelLease, &'a ChannelLease)>,
}

impl MediaCommit<'_> {
    fn route_live(&self) -> bool {
        self.relay
            .is_none_or(|(carrier, route)| carrier.live() && route.live())
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        if !self.route_live()
            || !self.control.live()
            || !self.permit.frames.live()
            || self.pause.load(Ordering::Acquire)
            || self.permit.hub.closing.load(Ordering::Acquire)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if !self.permit.current() {
            return Err(ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    /// Submit to a nonblocking transport or its bounded queue. Completion waits
    /// belong outside this gate so cancellation never waits for socket progress.
    pub(crate) fn submit<T>(&self, enqueue: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let enqueue = || {
            self.control.while_live(|| {
                self.permit.frames.while_live(|| {
                    let _submit = self.permit.generation.lock();
                    if self.pause.load(Ordering::Acquire)
                        || self.permit.hub.closing.load(Ordering::Acquire)
                    {
                        return Err(ErrorKind::PermissionDenied.into());
                    }
                    if !self.permit.current() {
                        return Err(ErrorKind::Interrupted.into());
                    }
                    if !(self.desktop_available)() {
                        return Err(ErrorKind::PermissionDenied.into());
                    }
                    let submitted = enqueue()?;
                    self.permit.submitted.store(true, Ordering::Release);
                    Ok(submitted)
                })
            })
        };
        match self.relay {
            Some((carrier, route)) => carrier.while_live(|| route.while_live(enqueue)),
            None => enqueue(),
        }
    }
}

impl Drop for DeliveryPermit {
    fn drop(&mut self) {
        if let Some(completion) = &self.completion {
            let _ = completion.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

impl DeliveryPermit {
    fn new(
        hub: &MediaChannels,
        frames: &Arc<ChannelLease>,
        generation: &Arc<DeliveryGeneration>,
        proof: Proof,
        chunk_index: Option<usize>,
        final_chunk: bool,
        reservation: Arc<AtomicBool>,
    ) -> Self {
        Self {
            hub: hub.clone(),
            frames: frames.clone(),
            proof,
            generation: generation.clone(),
            issued: generation.current(),
            chunk_index,
            reservation,
            submitted: Arc::default(),
            completion: None,
            final_chunk,
        }
    }

    pub(crate) fn track(&mut self) -> FrameWrite {
        let result = Arc::new(AtomicU8::new(0));
        self.completion = Some(result.clone());
        FrameWrite {
            result,
            generation: self.generation.clone(),
            issued: self.issued,
            submitted: self.submitted.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn write(self, send: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.write_fenced(|commit| commit.submit(send))
    }

    pub(crate) fn write_fenced(
        self,
        send: impl FnOnce(&MediaCommit<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        self.write_on(None, send)
    }

    fn current(&self) -> bool {
        self.generation.current() == self.issued
    }

    fn is_current_delivery(&self, state: &State) -> bool {
        self.current()
            && state.active.as_ref().is_some_and(|active| {
                !active.written
                    && active
                        .delivered
                        .is_some_and(|(proof, _)| proof == self.proof)
                    && active.fragments.as_ref().map(|f| f.index) == self.chunk_index
            })
    }

    fn validate(&self, state: &State) -> io::Result<()> {
        if !state.permitted()
            || !state
                .frames
                .as_ref()
                .is_some_and(|frames| Arc::ptr_eq(frames, &self.frames))
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if !self.is_current_delivery(state) {
            return Err(ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    pub(crate) fn write_on(
        self,
        relay: Option<(&ChannelLease, &ChannelLease)>,
        send: impl FnOnce(&MediaCommit<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.reservation.swap(true, Ordering::AcqRel) {
            return Err(ErrorKind::WouldBlock.into());
        }
        let (control, pause, desktop_available) = {
            let mut state = self.hub.lock();
            self.validate(&state)?;
            let now = state.now();
            let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
            let (_, sampled) = active.delivered.ok_or(ErrorKind::NotConnected)?;
            if now
                .checked_sub(sampled)
                .is_none_or(|age| age > crate::remote_media::MAX_AGE_US)
            {
                if active.media_epoch != 0 {
                    state.drop_pending_media(now);
                    state.pause_input("stale_frame");
                    return Err(ErrorKind::Interrupted.into());
                }
                return Err(ErrorKind::TimedOut.into());
            }
            active.sending_final = self.final_chunk;
            let (_, control) = state.control.as_ref().ok_or(ErrorKind::PermissionDenied)?;
            (
                control.clone(),
                state.pause.clone(),
                state.desktop_available.clone(),
            )
        };
        let commit = MediaCommit {
            permit: &self,
            control: &control,
            pause: &pause,
            desktop_available: desktop_available.as_ref(),
            relay,
        };
        let written = commit.check().and_then(|()| send(&commit));

        let committed = (|| {
            let mut state = self.hub.lock();
            let deferred_paint = if self.is_current_delivery(&state) {
                let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
                active.sending_final = false;
                active.deferred_paint.take()
            } else {
                None
            };
            self.validate(&state)?;
            let now = state.now();
            state.check_deadline(now)?;
            self.validate(&state)?;
            let active = state.active.as_mut().ok_or(ErrorKind::NotConnected)?;
            if !commit.route_live() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            if written.is_ok() {
                if self.final_chunk {
                    active.fragments = None;
                    active.written = true;
                    if active.viewport.is_none() {
                        active.sent_at = Some(now);
                    }
                } else if let Some(fragments) = &mut active.fragments {
                    fragments.index += 1;
                }
                if let Some(receipt) = deferred_paint {
                    state.phone_painted(receipt)?;
                }
            }
            Ok(())
        })();
        if written.is_ok() {
            if let Some(completion) = &self.completion {
                completion.store(1, Ordering::Release);
            }
        }
        written.and(committed)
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
                lease.revoke();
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
        self.lease.revoke();
    }
}

pub(crate) fn window_id(window: WindowId) -> String {
    format!(
        "{:x}-{:x}-{:x}",
        window.hwnd, window.pid, window.created_filetime
    )
}

fn parse_window_id(id: &str) -> Option<WindowId> {
    let (hwnd, rest) = id.split_once('-')?;
    let (pid, created) = rest.split_once('-')?;
    let target = WindowId {
        hwnd: usize::from_str_radix(hwnd, 16).ok()? as isize,
        pid: u32::from_str_radix(pid, 16).ok()?,
        created_filetime: u64::from_str_radix(created, 16).ok()?,
    };
    (window_id(target) == id).then_some(target)
}

fn response(kind: &str) -> Json {
    Json::object([("type", Json::from(kind))])
}

fn media_epoch(value: &Json) -> io::Result<u64> {
    let epoch = number(value, "media_epoch")?;
    if !(1..=9_007_199_254_740_991).contains(&epoch) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(epoch)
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
    retained: Option<(nx_win::in_process::Surface, u64)>,
    stillness: quality::Stillness,
    sharp: Option<(u64, i64, u64, u64)>,
    reset_video: bool,
}

#[cfg(windows)]
impl MediaBackend for Native {
    fn windows(&self) -> io::Result<Vec<WindowEntry>> {
        use nx_win::WindowCatalog;
        nx_win::Desktop.enumerate()
    }

    fn verify_target(&self, target: WindowId) -> io::Result<()> {
        nx_win::in_process::verify_window(target)
    }

    fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
        Ok(Box::new(NativePipeline {
            encoder: nx_win::in_process::MftEncoder::default(),
            source: nx_win::in_process::WgcSource::open(target)?,
            jpeg: None,
            retained: None,
            stillness: Default::default(),
            sharp: None,
            reset_video: false,
        }))
    }
}

#[cfg(windows)]
impl CapturePipeline for NativePipeline {
    fn viewport_frame(&mut self, request: ViewportCapture) -> io::Result<Frame> {
        use nx_win::{in_process::Surface, CaptureSource};
        use std::hash::{DefaultHasher, Hash, Hasher};

        let ViewportCapture {
            proof,
            now,
            idr,
            tier,
            annex,
            viewport,
            previous,
        } = request;
        let fresh = match self.source.capture(proof.target_rev, proof.seq) {
            Ok(surface) => {
                let mut hash = DefaultHasher::new();
                [surface.width, surface.height].hash(&mut hash);
                surface.bgra.hash(&mut hash);
                self.retained = Some((surface, hash.finish()));
                true
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && self.retained.is_some() => false,
            Err(error) => return Err(error),
        };
        let (source, digest) = self.retained.as_ref().ok_or(ErrorKind::WouldBlock)?;
        let digest = *digest;
        let dimensions = [source.width, source.height];
        let size = dimensions.map(|n| n as i64);
        let still = self.stillness.ready(digest, viewport.revision, now) && previous.is_some();
        let (edge, bitrate, _) = viewport.plan(tier, annex.is_some());
        let visible = viewport.crop(dimensions);
        let sampled = source.sample_us;
        if !fresh && now.saturating_sub(sampled) >= 650_000 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let output = |payload, image| {
            phone::encode_phone_packet(
                Frame {
                    proof,
                    sample_qpc_us: sampled,
                    config_rev: 1,
                    is_keyframe: true,
                    payload,
                },
                size,
                None,
                image,
                quality::FRAME_BYTES,
            )
        };
        if !still {
            self.sharp = None;
        }
        if let Some((_, _, seq, sent)) = self.sharp.filter(|(pixels, rev, seq, _)| {
            *pixels == digest && *rev == viewport.revision && previous == Some(*seq)
        }) {
            if now.saturating_sub(sent) < 350_000 {
                return Err(ErrorKind::WouldBlock.into());
            }
            let packet = output(
                Vec::new(),
                Json::object([
                    ("kind", "repeat".into()),
                    ("revision", Json::Int(viewport.revision)),
                    ("base", Json::Int(seq as i64)),
                    ("fallback", Json::Bool(annex.is_none())),
                ]),
            )?;
            self.sharp = Some((digest, viewport.revision, proof.seq, now));
            return Ok(packet);
        }
        if !fresh && !still {
            return Err(ErrorKind::WouldBlock.into());
        }
        if still || annex.is_none() {
            if self.jpeg.is_none() {
                self.jpeg = Some(nx_win::in_process::JpegEncoder::new()?);
            }
            let crop = visible.filter(|_| still);
            let region = crop.map(|[left, top, width, height]| {
                let mut bgra = Vec::with_capacity(width * height * 4);
                for row in top..top + height {
                    let offset = (row * source.width + left) * 4;
                    bgra.extend_from_slice(&source.bgra[offset..offset + width * 4]);
                }
                Surface {
                    width,
                    height,
                    sample_us: source.sample_us,
                    bgra,
                }
            });
            let raster = region.as_ref().unwrap_or(source);
            let encoder = self.jpeg.as_ref().unwrap();
            let mut edge = viewport.fit([raster.width, raster.height], edge);
            let budget = quality::FRAME_BYTES - 4096;
            let payload = loop {
                match encoder.encode_bounded(raster, edge, budget, still) {
                    Err(error) if error.kind() == ErrorKind::InvalidData && edge > 480 => {
                        edge = (edge * 4 / 5).max(480);
                    }
                    result => break result?,
                }
            };
            let mut image = Json::object([
                ("kind", if still { "png" } else { "jpeg" }.into()),
                ("revision", Json::Int(viewport.revision)),
                ("fallback", Json::Bool(annex.is_none())),
            ]);
            if let Some(crop) = crop {
                image.set(
                    "roi",
                    Json::Array(crop.map(|n| Json::Int(n as i64)).to_vec()),
                );
            }
            self.reset_video = true;
            if still {
                self.sharp = Some((digest, viewport.revision, proof.seq, now));
            }
            return output(payload, image);
        }
        let mode = annex.ok_or(ErrorKind::Unsupported)?;
        let (level, limit, macroblocks) = match mode {
            AnnexMode::FullHd => (40, 1920, 8192),
            AnnexMode::Hd => (31, 1280, 3600),
            _ => return Err(ErrorKind::Unsupported.into()),
        };
        let mut edge = viewport.fit(dimensions, edge.min(limit));
        while (dimensions[0] * edge / dimensions[0].max(dimensions[1]))
            .max(16)
            .div_ceil(16)
            * (dimensions[1] * edge / dimensions[0].max(dimensions[1]))
                .max(16)
                .div_ceil(16)
            > macroblocks
        {
            edge -= 16;
        }
        self.encoder.h264_level(Some(level));
        self.encoder.quality(edge, bitrate);
        let reset = std::mem::take(&mut self.reset_video);
        let mut frame = self.encoder.encode_surface(source, proof, idr || reset)?;
        while frame.payload.len() > quality::FRAME_BYTES - 4096 && edge > 640 {
            edge = (edge * 4 / 5).max(640);
            self.encoder.quality(edge, bitrate);
            frame = self.encoder.encode_surface(source, proof, true)?;
        }
        let (width, height) = self.encoder.encoded_size();
        phone::annex_packet_bounded(
            frame,
            size,
            [width as i64, height as i64],
            mode,
            quality::FRAME_BYTES,
        )
    }

    fn jpeg(&mut self, proof: Proof, _now: u64, tier: Tier) -> io::Result<(Frame, [i64; 2])> {
        use nx_win::CaptureSource;
        let edge = match tier {
            Tier::Low => 720,
            Tier::Medium => 960,
            Tier::High => 1280,
        };
        let surface = self.source.capture(proof.target_rev, proof.seq)?;
        if self.jpeg.is_none() {
            self.jpeg = Some(nx_win::in_process::JpegEncoder::new()?);
        }
        let encoder = self.jpeg.as_ref().unwrap();
        let mut edge = edge;
        let payload = loop {
            match encoder.encode(&surface, edge) {
                Err(error) if error.kind() == ErrorKind::InvalidData && edge > 480 => {
                    edge = match edge {
                        1280 => 960,
                        960 => 720,
                        _ => 480,
                    };
                }
                result => break result?,
            }
        };
        Ok((
            Frame {
                proof,
                sample_qpc_us: surface.sample_us,
                config_rev: 1,
                is_keyframe: true,
                payload,
            },
            [surface.width as i64, surface.height as i64],
        ))
    }

    fn annex(
        &mut self,
        proof: Proof,
        now: u64,
        idr: bool,
        tier: Tier,
        mode: AnnexMode,
    ) -> io::Result<Frame> {
        use nx_win::{CaptureSource, VideoEncoder};
        let (edge, bitrate) = match tier {
            Tier::Low => (480, 350_000),
            Tier::Medium => (720, 750_000),
            Tier::High => (960, 1_200_000),
        };
        if mode == AnnexMode::Hd {
            self.encoder.h264_level(Some(31));
        } else {
            self.encoder.quality(edge, bitrate);
            self.encoder.h264_level(None);
        }
        let surface = self.source.capture(proof.target_rev, proof.seq)?;
        if mode == AnnexMode::Hd {
            let (mut edge, rate) = match tier {
                Tier::Low => (720, 1_100_000),
                Tier::Medium => (960, 1_900_000),
                Tier::High => (1280, 3_000_000),
            };
            // Level 3.1 allows 3600 macroblocks, including padding on portrait and square windows.
            let largest = surface.width.max(surface.height);
            while (surface.width * edge / largest).div_ceil(16)
                * (surface.height * edge / largest).div_ceil(16)
                > 3600
            {
                edge -= 16;
            }
            self.encoder.quality(edge, rate);
        }
        let size = [surface.width as i64, surface.height as i64];
        let frame = self.encoder.encode(surface, proof, now, idr)?;
        let (width, height) = self.encoder.encoded_size();
        annex_packet(frame, size, [width as i64, height as i64], mode)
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

    fn release(&mut self, held: Held) -> io::Result<()> {
        use nx_win::in_process::input;
        if !crate::mobile_ws::interactive_desktop() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        match held {
            Held::Mouse(button) => input::mouse_button(None, button, false),
            Held::Key(key) => input::keyboard(None, key, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: WindowId = WindowId {
        hwnd: 1,
        pid: 2,
        created_filetime: 3,
    };
    const SECOND: WindowId = WindowId { hwnd: 5, ..WINDOW };

    struct Fixture;
    impl MediaBackend for Fixture {
        fn windows(&self) -> io::Result<Vec<WindowEntry>> {
            Ok([WINDOW, SECOND]
                .into_iter()
                .map(|id| WindowEntry {
                    id,
                    title: "isolated fixture".into(),
                })
                .collect())
        }

        fn open(&self, _: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
            Err(ErrorKind::Unsupported.into())
        }
    }

    impl InputController for Fixture {
        fn execute(&mut self, _: WindowId, _: &Event) -> io::Result<()> {
            Ok(())
        }

        fn release(&mut self, _: Held) -> io::Result<()> {
            Ok(())
        }
    }

    fn channels(hub: &MediaChannels) -> (Connection, Connection, DeliveryPermit) {
        let control = hub
            .connect("fixture", Arc::new(ChannelLease::new()), true)
            .unwrap();
        let frames = hub
            .connect("fixture", Arc::new(ChannelLease::new()), false)
            .unwrap();
        let proof = frames.attach(&window_id(WINDOW), true, None).unwrap();
        let mut state = hub.lock();
        let now = state.now();
        let active = state.active.as_mut().unwrap();
        active.delivered = Some((proof, now));
        active.sent_at = Some(now);
        let permit = DeliveryPermit::new(
            hub,
            &frames.lease,
            &state.delivery_generation,
            proof,
            None,
            true,
            Arc::default(),
        );
        (control, frames, permit)
    }

    #[test]
    fn fragmented_delivery_keeps_control_available_and_expires_the_old_frame() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, _) = channels(&hub);
        let payload = vec![0x71; 800 * 1024];
        let seed = || {
            let mut state = hub.lock();
            let now = state.now();
            let active = state.active.as_mut().unwrap();
            active.media_epoch = 1;
            active.sent_at = Some(now);
            active.written = false;
            active.delivered = Some((active.proof, now));
            active.fragments = Some(Fragments {
                payload: payload.clone(),
                index: 0,
            });
            active.next_at = u64::MAX;
        };
        seed();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut direct, _) = listener.accept().unwrap();
        let mut receiver = crate::mobile_ws::Frames::new(false, quality::CHUNK_BYTES + 34);
        let mut joined = Vec::new();
        while joined.len() < payload.len() {
            frames.send_frame(&mut direct).unwrap();
            let ping = Json::object([("type", "ping".into())]);
            assert_eq!(
                control.reply(&ping).unwrap().unwrap().str_at("type"),
                Some("pong")
            );
            let chunk = receiver
                .recv(
                    &mut phone,
                    std::time::Instant::now() + std::time::Duration::from_secs(1),
                )
                .unwrap();
            assert_eq!(chunk.opcode, 2);
            assert_eq!(&chunk.body[..4], b"NXF1");
            joined.extend_from_slice(&chunk.body[34..]);
        }
        assert_eq!(joined, payload);
        assert!(hub.lock().active.as_ref().unwrap().written);

        seed();
        let mut stale = None;
        frames
            .deliver(|_, permit| {
                stale = Some(permit);
                Ok(())
            })
            .unwrap();
        {
            let mut state = hub.lock();
            let expired = state.now() + crate::remote_media::MAX_AGE_US;
            state.check_deadline(expired).unwrap();
            assert!(state.active.as_ref().unwrap().fragments.is_none());
        }
        assert_eq!(
            stale
                .take()
                .unwrap()
                .write(|| panic!("expired fragment was sent"))
                .unwrap_err()
                .kind(),
            ErrorKind::Interrupted
        );
        assert!(control.lease.live() && frames.lease.live());

        seed();
        frames
            .deliver(|_, permit| {
                stale = Some(permit);
                Ok(())
            })
            .unwrap();
        control
            .reply(&select(2, SECOND, "fragment-switch"))
            .unwrap();
        assert_eq!(
            stale
                .unwrap()
                .write(|| panic!("old epoch was sent"))
                .unwrap_err()
                .kind(),
            ErrorKind::Interrupted
        );
        assert!(control.lease.live() && frames.lease.live());
    }

    #[test]
    fn blocked_fragment_does_not_delay_input_or_target_switch() {
        use std::io::Read;
        use std::net::{Shutdown, TcpListener};
        use std::time::Duration;

        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, seed) = hub.test_hold(&[]);
        let proof = seed.proof;
        drop(seed);
        let epoch = Json::Int(proof.session_epoch as i64);
        let mut input = Json::object([
            ("type", "acquire".into()),
            ("windowId", window_id(WINDOW).into()),
            ("media_epoch", Json::Int(1)),
            ("epoch", epoch.clone()),
            ("generation", epoch.clone()),
            ("protection", epoch),
            ("frameId", Json::Int(1)),
            ("claim_id", Json::Int(1)),
        ]);
        {
            let mut state = hub.lock();
            let now = state.now();
            let active = state.active.as_mut().unwrap();
            active.media_epoch = 1;
            active.presented = Some((proof, now));
            active.delivered = Some((Proof { seq: 2, ..proof }, now));
            active.proof.seq = 3;
            active.fragments = Some(Fragments {
                payload: vec![0x71; 800 * 1024],
                index: 0,
            });
            active.next_at = u64::MAX;
        }
        let lease = control.reply(&input).unwrap().unwrap();
        assert_eq!(lease.str_at("type"), Some("acquired"));
        input.set("type", "move".into());
        input.set("leaseId", lease.get("leaseId").unwrap().clone());
        input.set("seq", Json::Int(1));
        input.set("x", Json::Int(0));
        input.set("y", Json::Int(1));

        let mut packet = None;
        frames
            .deliver(|bytes, permit| {
                assert_eq!(bytes.len(), quality::CHUNK_BYTES + 34);
                packet = Some((bytes.to_vec(), permit));
                Ok(())
            })
            .unwrap();
        let (old_packet, mut permit) = packet.unwrap();
        let write = permit.track();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut carrier, _) = listener.accept().unwrap();
        let mut old_carrier = carrier.try_clone().unwrap();
        let mut receiver = crate::mobile_ws::Frames::new(false, quality::CHUNK_BYTES + 34);
        let (entered, writing) = mpsc::sync_channel(0);
        let (release, blocked) = mpsc::channel();
        let (ack, receipts) = mpsc::channel();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                permit.write_fenced(|commit| {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(3)).unwrap();
                    crate::mobile_ws::send_media(&mut old_carrier, &old_packet, commit)
                })
            });
            writing.recv().unwrap();
            let control = &control;
            let controller = scope.spawn(move || {
                let movement = control.reply(&input);
                let ping = control.reply(&Json::object([("type", "ping".into())]));
                let selected = control.reply(&select(2, SECOND, "concurrent-switch"));
                ack.send((movement, ping, selected)).unwrap();
            });
            let before_release = receipts.recv_timeout(Duration::from_millis(500));
            let mut new_write = None;
            if before_release.is_ok() {
                {
                    let mut state = hub.lock();
                    let now = state.now();
                    let active = state.active.as_mut().unwrap();
                    active.delivered = Some((active.proof, now));
                    active.sent_at = Some(now);
                    active.fragments = Some(Fragments {
                        payload: vec![0x72; 16],
                        index: 0,
                    });
                    active.next_at = u64::MAX;
                }
                frames
                    .deliver(|bytes, permit| {
                        new_write = Some(permit.write_fenced(|commit| {
                            crate::mobile_ws::send_media(&mut carrier, bytes, commit)
                        }));
                        Ok(())
                    })
                    .unwrap();
            }
            let before_old_finished =
                receiver.recv(&mut phone, Instant::now() + Duration::from_millis(500));
            let cancelled_before_old_finished = write.result();
            let _ = release.send(());
            let write_result = writer.join().unwrap();
            controller.join().unwrap();
            let (movement, ping, selected) =
                before_release.expect("control stalled behind media I/O");
            let movement = movement.unwrap().unwrap();
            assert_eq!(movement.str_at("type"), Some("ack"));
            assert!(movement.get("error").is_none());
            assert_eq!(ping.unwrap().unwrap().str_at("type"), Some("pong"));
            assert_eq!(selected.unwrap().unwrap().int_at("media_epoch"), Some(2));
            new_write
                .expect("new binding was held behind the old reservation")
                .unwrap();
            let new_packet = before_old_finished.unwrap();
            assert_eq!(new_packet.opcode, 2);
            assert_eq!(&new_packet.body[..4], b"NXF1");
            assert_eq!(&new_packet.body[4..12], &2u64.to_be_bytes());
            assert_eq!(cancelled_before_old_finished, Some(false));
            carrier.shutdown(Shutdown::Write).unwrap();
            phone
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let mut unexpected = Vec::new();
            phone.read_to_end(&mut unexpected).unwrap();
            assert!(unexpected.is_empty(), "retired binding committed bytes");
            assert_eq!(write_result.unwrap_err().kind(), ErrorKind::Interrupted);
            assert_eq!(write.result(), Some(false));
        });
        {
            let mut state = hub.lock();
            let active = state.active.as_mut().unwrap();
            assert_eq!(active.window, SECOND);
            assert!(active.fragments.is_none() && active.written);
            active.next_at = u64::MAX;
        }
        frames
            .deliver(|_, _| panic!("a fragment from the old binding was still queued"))
            .unwrap();
        assert!(control.lease.live() && frames.lease.live());
    }

    #[test]
    fn paint_during_final_write_is_applied_only_when_the_write_succeeds() {
        for completed in [true, false] {
            let hub = MediaChannels::new(Fixture, Fixture);
            let (control, frames, seed) = channels(&hub);
            let proof = seed.proof;
            drop(seed);
            frames.ordered_frames().unwrap();
            {
                let mut state = hub.lock();
                let now = state.now();
                let active = state.active.as_mut().unwrap();
                active.media_epoch = 1;
                active.delivered = None;
                active.sent_at = None;
                active.next_at = u64::MAX;
                assert!(state.media.submit(
                    Frame {
                        proof,
                        sample_qpc_us: now,
                        config_rev: 1,
                        is_keyframe: true,
                        payload: vec![1],
                    },
                    now
                ));
            }
            let mut permit = None;
            frames
                .deliver(|_, queued| {
                    permit = Some(queued);
                    Ok(())
                })
                .unwrap();
            let ack = Json::object([
                ("type", "painted".into()),
                ("windowId", window_id(WINDOW).into()),
                ("media_epoch", Json::Int(1)),
                ("epoch", Json::Int(proof.session_epoch as i64)),
                ("ack", Json::Int(proof.seq as i64)),
            ]);
            assert!(control.reply(&ack).is_err());
            let write = permit.unwrap().write_fenced(|commit| {
                assert!(hub.state.try_lock().is_ok());
                assert!(control.reply(&ack).unwrap().is_none());
                assert!(hub.lock().active.as_ref().unwrap().presented.is_none());
                commit.submit(|| {
                    if completed {
                        Ok(())
                    } else {
                        Err(ErrorKind::WouldBlock.into())
                    }
                })
            });
            assert_eq!(write.is_ok(), completed);
            let state = hub.lock();
            let active = state.active.as_ref().unwrap();
            assert_eq!(
                active.presented.map(|(proof, _)| proof),
                completed.then_some(proof)
            );
            assert!(active.deferred_paint.is_none() && !active.sending_final);
        }
    }

    #[test]
    fn queued_media_cannot_write_after_revocation_or_reconnect() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (old_control, old_frames, old_permit) = channels(&hub);
        // Model the carrier queue with an explicit handoff before revoking.
        let (queued, pending) = mpsc::sync_channel(1);
        queued.send(old_permit).unwrap();
        hub.revoke();
        let (_control, _frames, current) = channels(&hub);
        drop((old_control, old_frames));
        assert_eq!(
            pending
                .recv()
                .unwrap()
                .write(|| panic!("retired frame wrote on the carrier"))
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
        current.write(|| Ok(())).unwrap();
    }

    #[test]
    fn revocation_invalidates_a_blocked_write_without_waiting_for_io() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, permit) = channels(&hub);
        let (entered, writing) = mpsc::sync_channel(0);
        let (finish, finishing) = mpsc::sync_channel(0);
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                permit.write_fenced(|commit| {
                    entered.send(()).unwrap();
                    finishing.recv().unwrap();
                    commit.submit(|| panic!("revoked frame reached the carrier"))
                })
            });
            writing.recv().unwrap();
            let locks_free = hub.state.try_lock().is_ok()
                && control.lease.live.try_lock().is_ok()
                && frames.lease.live.try_lock().is_ok();
            if locks_free {
                hub.revoke();
            }
            finish.send(()).unwrap();
            assert!(locks_free);
            assert_eq!(
                writer.join().unwrap().unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
        });
        assert!(!frames.lease.live());
    }

    #[test]
    fn input_execution_holds_both_expiring_channel_leases() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, _permit) = channels(&hub);
        hub.lock()
            .input_authorized(&control.lease, |_, _| {
                assert!(control.lease.live.try_lock().is_err());
                assert!(frames.lease.live.try_lock().is_err());
                Ok(())
            })
            .unwrap();
        frames.lease.revoke();
        assert!(hub
            .lock()
            .input_authorized(&control.lease, |_, _| {
                panic!("expired frames lease allowed input")
            })
            .map(|_: ()| ())
            .is_err());
    }

    #[cfg(windows)]
    #[test]
    fn carrier_and_frame_route_shutdown_block_queued_final_sends() {
        for close_carrier in [false, true] {
            let hub = MediaChannels::new(Fixture, Fixture);
            let (_control, _frames, permit) = channels(&hub);
            let carrier = ChannelLease::new();
            let route = ChannelLease::new();
            let (queued, next) = mpsc::sync_channel(1);
            queued
                .send(crate::relay_winhttp::QueuedFrame {
                    raw: vec![1],
                    permit,
                })
                .ok()
                .unwrap();
            if close_carrier {
                carrier.revoke();
            } else {
                route.revoke();
            }
            crate::relay_winhttp::write_frames(&carrier, &route, &next, |_, _| {
                panic!("closed relay path wrote a queued frame")
            });
            assert!(next.try_recv().is_ok());
        }
    }

    #[cfg(windows)]
    #[test]
    fn relay_route_revocation_does_not_wait_for_blocked_socket() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (_control, _frames, mut permit) = channels(&hub);
        let write = permit.track();
        let carrier = ChannelLease::new();
        let route = ChannelLease::new();
        let (queued, next) = mpsc::sync_channel(1);
        queued
            .try_send(crate::relay_winhttp::QueuedFrame {
                raw: vec![1],
                permit,
            })
            .ok()
            .unwrap();
        drop(queued);
        let (entered, writing) = mpsc::sync_channel(0);
        let (finish, finishing) = mpsc::sync_channel(0);
        std::thread::scope(|scope| {
            let (worker_carrier, worker_route) = (&carrier, &route);
            scope.spawn(move || {
                crate::relay_winhttp::write_frames(
                    worker_carrier,
                    worker_route,
                    &next,
                    |commit, _| {
                        entered.send(()).unwrap();
                        finishing.recv().unwrap();
                        commit.submit(|| Ok(()))
                    },
                )
            });
            writing.recv().unwrap();
            let locks_free = carrier.live.try_lock().is_ok() && route.live.try_lock().is_ok();
            if locks_free {
                route.revoke();
            }
            finish.send(()).unwrap();
            assert!(locks_free);
        });
        assert!(carrier.live() && !route.live());
        assert_eq!(write.result(), Some(false));
        assert!(!hub.lock().active.as_ref().unwrap().written);
    }

    #[test]
    fn final_writer_rejects_old_sample_before_ack_deadline() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (_control, _frames, permit) = channels(&hub);
        hub.lock().clock -= std::time::Duration::from_millis(1100);
        assert_eq!(
            permit
                .write(|| panic!("stale capture reached the socket"))
                .unwrap_err()
                .kind(),
            ErrorKind::TimedOut
        );
    }

    #[test]
    fn ordered_paint_and_move_follow_the_visible_frame() {
        use nx_win::{SyntheticEncoder, VideoEncoder};
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, permit) = channels(&hub);
        frames.ordered_frames().unwrap();
        let proof = permit.proof;
        let epoch = proof.session_epoch as i64;
        let mut message = Json::object([
            ("windowId", Json::from(window_id(WINDOW).as_str())),
            ("epoch", Json::Int(epoch)),
            ("generation", Json::Int(epoch)),
            ("protection", Json::Int(epoch)),
            ("x", Json::Int(0)),
            ("y", Json::Int(1)),
        ]);
        {
            let mut state = hub.lock();
            let active = state.active.as_mut().unwrap();
            active.annex = Some(AnnexMode::V1);
            active.next_at = u64::MAX;
            active.delivered = None;
            active.sent_at = None;
        }
        let send = |seq| {
            let mut state = hub.lock();
            let now = state.now();
            let frame = SyntheticEncoder
                .encode([0; 16], Proof { seq, ..proof }, now, seq <= 2)
                .unwrap();
            assert!(state.media.submit(frame, now));
            drop(state);
            let mut pending = None;
            frames
                .deliver(|_, p| {
                    pending = Some(p);
                    Ok(())
                })
                .unwrap();
            pending.unwrap().write(|| Ok(())).unwrap();
        };
        send(1);
        for seq in 1..=4 {
            message.set("type", Json::from("painted"));
            message.set("ack", Json::Int(seq));
            control.reply(&message).unwrap();
            message.set("frameId", Json::Int(seq));
            if seq == 1 {
                message.set("type", Json::from("acquire"));
                let grant = control.reply(&message).unwrap().unwrap();
                message.set("leaseId", grant.get("leaseId").unwrap().clone());
                for next in 2..=4 {
                    send(next);
                }
            } else {
                message.set("type", Json::from("move"));
                message.set("seq", Json::Int(seq - 1));
                let reply = control.reply(&message).unwrap().unwrap();
                assert_eq!(reply.str_at("type"), Some("ack"));
            }
        }
    }

    #[test]
    fn ordered_phone_paint_requires_written_fifo_and_epoch() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, permit) = channels(&hub);
        frames.ordered_frames().unwrap();
        let proof = permit.proof;
        let ack = |seq, epoch| {
            Json::object([
                ("type", Json::from("painted")),
                ("windowId", Json::from(window_id(WINDOW).as_str())),
                ("epoch", Json::Int(epoch)),
                ("ack", Json::Int(seq)),
            ])
        };
        let epoch = proof.session_epoch as i64;
        assert!(control.reply(&ack(1, epoch)).is_err());
        permit.write(|| Ok(())).unwrap();
        {
            let mut state = hub.lock();
            let active = state.active.as_mut().unwrap();
            active.prior.push_back((proof, 0, 0));
            active.delivered = Some((Proof { seq: 2, ..proof }, 0));
        }
        assert!(frames.reply(&ack(1, epoch)).is_err());
        assert!(control.reply(&ack(2, epoch)).is_err());
        assert!(control.reply(&ack(1, epoch + 1)).is_err());
        let mut lost = ack(1, epoch);
        lost.set("video", Json::from("idr"));
        control.reply(&lost).unwrap();
        assert!(hub.lock().active.as_ref().unwrap().draining);
        control.reply(&ack(2, epoch)).unwrap();
        let state = hub.lock();
        let active = state.active.as_ref().unwrap();
        assert!(!active.draining && active.presented.is_none() && active.sent_at.is_none());
    }

    #[test]
    fn stale_phone_claim_keeps_viewer_without_a_lease() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, permit) = channels(&hub);
        permit.write(|| Ok(())).unwrap();
        let mut state = hub.lock();
        let epoch = state.active.as_ref().unwrap().proof.session_epoch as i64;
        let msg = Json::object([
            ("type", Json::from("acquire")),
            ("windowId", Json::from(window_id(WINDOW).as_str())),
            ("epoch", Json::Int(epoch)),
            ("generation", Json::Int(epoch)),
            ("protection", Json::Int(epoch)),
            ("frameId", Json::Int(1)),
        ]);
        let now = state.now() + 1_100_000;
        let reply = state.phone_control(&msg, now).unwrap();
        assert_eq!(reply.str_at("error"), Some("stale_frame"));
        assert!(state.active.as_ref().unwrap().lease.is_none());
        assert!(control.lease.live() && frames.lease.live());
        drop(state);
    }

    #[test]
    fn late_ack_throttles_capture_without_retiring_viewer() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, permit) = channels(&hub);
        permit.write(|| Ok(())).unwrap();
        {
            let mut state = hub.lock();
            state.clock -= std::time::Duration::from_secs(2);
            state.active.as_mut().unwrap().proof.seq = 2;
        }
        let ack = Json::object([("ack", Json::Int(1))]);
        assert!(frames.reply(&ack).unwrap().is_none());
        let state = hub.lock();
        let active = state.active.as_ref().unwrap();
        assert_eq!(active.tier, Tier::Low);
        assert!(!active.written && active.sent_at.is_none());
        assert!(control.lease.live() && frames.lease.live());
    }

    fn select(epoch: i64, target: WindowId, request_id: &str) -> Json {
        Json::object([
            ("type", "selectTarget".into()),
            ("request_id", request_id.into()),
            ("windowId", window_id(target).into()),
            ("media_epoch", Json::Int(epoch)),
        ])
    }

    #[test]
    fn versioned_switch_is_idempotent_and_keeps_both_carriers() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, mut old) = channels(&hub);
        {
            let mut state = hub.lock();
            let active = state.active.as_mut().unwrap();
            active.media_epoch = 1;
            active.lease = Some("old".into());
            active.gesture = Some("drag".into());
        }
        let write = old.track();
        let change = select(2, SECOND, "switch");
        let reply = control.reply(&change).unwrap().unwrap();
        assert_eq!(reply.str_at("request_id"), Some("switch"));
        assert_eq!(reply.int_at("media_epoch"), Some(2));
        assert_eq!(control.reply(&change).unwrap(), Some(reply));
        assert!(control
            .reply(&select(2, WINDOW, "same-version"))
            .unwrap()
            .is_none());
        assert!(control
            .reply(&select(1, WINDOW, "delayed"))
            .unwrap()
            .is_none());
        assert_eq!(
            old.write(|| panic!("old pixels reached the carrier"))
                .unwrap_err()
                .kind(),
            ErrorKind::Interrupted
        );
        assert_eq!(write.result(), Some(false));
        let state = hub.lock();
        let active = state.active.as_ref().unwrap();
        assert_eq!(active.window, SECOND);
        assert!(active.lease.is_none() && active.gesture.is_none() && active.presented.is_none());
        assert!(control.lease.live() && frames.lease.live());
    }

    #[test]
    fn selection_retries_a_live_catalog_gap_and_only_commits_confirmed_destruction() {
        struct Catalog(Arc<AtomicU8>);
        impl MediaBackend for Catalog {
            fn windows(&self) -> io::Result<Vec<WindowEntry>> {
                Ok(Fixture
                    .windows()?
                    .into_iter()
                    .filter(|entry| entry.id != SECOND || self.0.load(Ordering::Acquire) == 1)
                    .collect())
            }

            fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
                Fixture.open(target)
            }

            fn verify_target(&self, target: WindowId) -> io::Result<()> {
                assert_eq!(target, SECOND);
                match self.0.load(Ordering::Acquire) {
                    2 => Err(ErrorKind::NotFound.into()),
                    3 => Err(ErrorKind::PermissionDenied.into()),
                    _ => Ok(()),
                }
            }
        }

        let catalog = Arc::new(AtomicU8::new(0));
        let hub = MediaChannels::new(Catalog(catalog.clone()), Fixture);
        let (control, frames, old) = channels(&hub);
        hub.lock().active.as_mut().unwrap().media_epoch = 1;
        let change = select(3, SECOND, "switch");
        let retry = || control.reply(&change).unwrap().unwrap();
        assert_eq!(retry().str_at("error"), Some("target_pending"));
        assert!(control.reply(&select(2, WINDOW, "late")).unwrap().is_none());
        assert_eq!(hub.lock().active.as_ref().unwrap().window, WINDOW);
        old.write(|| Ok(())).unwrap();
        catalog.store(3, Ordering::Release);
        assert_eq!(retry().str_at("error"), Some("target_pending"));
        catalog.store(1, Ordering::Release);
        let committed = retry();
        assert!(committed.get("error").is_none());
        assert_eq!(committed, retry());
        assert_eq!(hub.lock().active.as_ref().unwrap().window, SECOND);

        control.reply(&select(4, WINDOW, "back")).unwrap();
        catalog.store(2, Ordering::Release);
        let closed = select(5, SECOND, "closed");
        let denied = control.reply(&closed).unwrap().unwrap();
        assert_eq!(denied.str_at("error"), Some("target_gone"));
        assert_eq!(control.reply(&closed).unwrap(), Some(denied));
        assert_eq!(hub.lock().active.as_ref().unwrap().window, WINDOW);
        assert!(control.lease.live() && frames.lease.live());
    }

    #[test]
    fn failed_switch_reports_the_latest_committed_binding_even_before_its_receipt_arrives() {
        struct Catalog;
        impl MediaBackend for Catalog {
            fn windows(&self) -> io::Result<Vec<WindowEntry>> {
                Fixture.windows()
            }
            fn open(&self, target: WindowId) -> io::Result<Box<dyn CapturePipeline>> {
                Fixture.open(target)
            }
            fn verify_target(&self, _: WindowId) -> io::Result<()> {
                Err(ErrorKind::NotFound.into())
            }
        }

        let hub = MediaChannels::new(Catalog, Fixture);
        let (control, _frames, _) = channels(&hub);
        hub.lock().active.as_mut().unwrap().media_epoch = 1;
        let late = control.reply(&select(2, SECOND, "b")).unwrap().unwrap();
        let closed = select(3, WindowId { hwnd: 23, ..WINDOW }, "c");
        let failed = control.reply(&closed).unwrap().unwrap();
        assert_eq!(failed.str_at("error"), Some("target_gone"));
        let binding = failed.get("binding").unwrap();
        assert_eq!(binding.int_at("media_epoch"), Some(2));
        assert_eq!(binding.int_at("epoch"), late.int_at("epoch"));
        assert_eq!(binding.str_at("windowId"), Some(window_id(SECOND).as_str()));
        assert_eq!(
            binding.str_at("title"),
            hub.windows()
                .unwrap()
                .iter()
                .find(|row| row.id == SECOND)
                .map(|row| row.title.as_str())
        );
        assert_eq!(control.reply(&closed).unwrap(), Some(failed));

        let mut invalid = select(4, SECOND, "invalid");
        invalid.set("windowId", "malformed".into());
        let reply = control.reply(&invalid).unwrap().unwrap();
        assert_eq!(reply.str_at("error"), Some("target_invalid"));
        assert_eq!(reply.get("binding").unwrap().int_at("media_epoch"), Some(2));
        hub.lock().stop();
        let replay = control.reply(&invalid).unwrap().unwrap();
        assert_eq!(replay.get("binding"), Some(&Json::Null));
    }

    #[test]
    fn route_replacement_retains_target_and_requires_new_presented_frame() {
        let hub = MediaChannels::new(Fixture, Fixture);
        let (control, frames, _) = channels(&hub);
        hub.lock().active.as_mut().unwrap().media_epoch = 1;
        control.reply(&select(2, SECOND, "switch")).unwrap();
        let stale = hub.lock().active.as_ref().unwrap().proof;
        drop(frames);
        let frames = hub
            .connect("fixture", Arc::new(ChannelLease::new()), false)
            .unwrap();
        let proof = frames
            .attach_phone(&select(3, SECOND, "restore"), None, true)
            .unwrap();
        assert!(proof.session_epoch > stale.session_epoch);
        let ack = Json::object([
            ("type", "painted".into()),
            ("windowId", window_id(SECOND).into()),
            ("media_epoch", Json::Int(2)),
            ("epoch", Json::Int(stale.session_epoch as i64)),
            ("ack", Json::Int(1)),
        ]);
        assert!(control.reply(&ack).unwrap().is_none());
        let epoch = Json::Int(proof.session_epoch as i64);
        let acquire = Json::object([
            ("type", "acquire".into()),
            ("windowId", window_id(SECOND).into()),
            ("media_epoch", Json::Int(3)),
            ("epoch", epoch.clone()),
            ("generation", epoch.clone()),
            ("protection", epoch),
            ("frameId", Json::Int(1)),
            ("claim_id", Json::Int(8)),
        ]);
        {
            let mut state = hub.lock();
            let now = state.now();
            let active = state.active.as_mut().unwrap();
            active.written = true;
            active.delivered = Some((proof, now));
        }
        let receipt = control.reply(&acquire).unwrap().unwrap();
        assert_eq!(receipt.str_at("error"), Some("stale_frame"));
        assert_eq!(receipt.int_at("claim_id"), Some(8));
        assert!(control.lease.live() && frames.lease.live());
    }

    #[test]
    fn protected_desktop_invalidates_queued_pixels_and_active_input() {
        let locked = Arc::new(AtomicBool::new(false));
        let gate = locked.clone();
        let hub = MediaChannels::with_gates(Fixture, Fixture, Arc::default(), move || {
            !gate.load(Ordering::Acquire)
        });
        let (control, _frames, permit) = hub.test_hold(&[Held::Key(27)]);
        hub.lock().active.as_mut().unwrap().media_epoch = 1;
        locked.store(true, Ordering::Release);
        assert_eq!(
            permit
                .write(|| panic!("locked pixels reached the carrier"))
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
        let pong = control
            .reply(&Json::object([("type", "ping".into())]))
            .unwrap()
            .unwrap();
        assert_eq!(pong.bool_at("mediaProtected"), Some(true));
        let state = hub.lock();
        assert!(state.active.is_none() && !state.media.active());
    }

    #[test]
    fn protected_desktop_after_preflight_rejects_carrier_write() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::time::Duration;

        let locked = Arc::new(AtomicBool::new(false));
        let gate = locked.clone();
        let hub = MediaChannels::with_gates(Fixture, Fixture, Arc::default(), move || {
            !gate.load(Ordering::Acquire)
        });
        let (_control, _frames, mut permit) = channels(&hub);
        let write = permit.track();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut phone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut carrier, _) = listener.accept().unwrap();
        let timeout = Duration::from_secs(3);
        phone.set_read_timeout(Some(timeout)).unwrap();

        let (entered, writing) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let result = std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                permit.write_fenced(|commit| {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(timeout).unwrap();
                    crate::mobile_ws::send_media(&mut carrier, b"captured frame", commit)
                })
            });
            writing.recv_timeout(timeout).unwrap();
            locked.store(true, Ordering::Release);
            release.send(()).unwrap();
            writer.join().unwrap()
        });
        let mut received = Vec::new();
        phone.read_to_end(&mut received).unwrap();
        assert!(
            received.is_empty(),
            "protected desktop submitted {} bytes",
            received.len()
        );
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(write.result(), Some(false));
    }

    #[test]
    fn capture_resize_rebinds_in_place_but_target_destruction_is_reported() {
        struct Foreground(Arc<Mutex<(WindowId, Vec<bool>)>>);
        impl InputController for Foreground {
            fn acquire(&mut self, target: WindowId, automatic: bool) -> io::Result<()> {
                let mut desktop = self.0.lock().unwrap();
                desktop.1.push(automatic);
                if automatic && desktop.0 != target {
                    return Err(ErrorKind::PermissionDenied.into());
                }
                desktop.0 = target;
                Ok(())
            }

            fn execute(&mut self, _: WindowId, _: &Event) -> io::Result<()> {
                Ok(())
            }

            fn release(&mut self, _: Held) -> io::Result<()> {
                Ok(())
            }
        }

        let desktop = Arc::new(Mutex::new((SECOND, Vec::new())));
        let hub = MediaChannels::new(Fixture, Foreground(desktop.clone()));
        let (control, frames, _) = channels(&hub);
        let (output, resized) = {
            let mut state = hub.lock();
            let active = state.active.as_mut().unwrap();
            active.media_epoch = 1;
            active.lease = Some("before-resize".into());
            let old = active.proof;
            let (requests, _receive) = mpsc::sync_channel(1);
            let (output, captured) = mpsc::sync_channel(1);
            state.worker = Some(Worker {
                requests,
                frames: captured,
            });
            output
                .send(Captured {
                    proof: old,
                    annex: None,
                    result: Err(ErrorKind::Interrupted.into()),
                })
                .unwrap();
            let now = state.now();
            state.pump(now).unwrap();
            let active = state.active.as_ref().unwrap();
            assert_eq!(active.window, WINDOW);
            assert_eq!(active.media_epoch, 1);
            assert!(active.proof.session_epoch > old.session_epoch && active.lease.is_none());
            let resized = active.proof;
            assert!(state.media.submit(
                Frame {
                    proof: resized,
                    sample_qpc_us: now,
                    config_rev: 1,
                    is_keyframe: true,
                    payload: vec![1],
                },
                now
            ));
            assert!(state.media.next_frame(now).is_some());
            assert!(state.media.presented(resized));
            state.active.as_mut().unwrap().presented = Some((resized, now));
            (output, resized)
        };
        // There has been no focus or heartbeat message since the resize.
        let epoch = Json::Int(resized.session_epoch as i64);
        let mut acquire = Json::object([
            ("type", "acquire".into()),
            ("windowId", window_id(WINDOW).into()),
            ("media_epoch", Json::Int(1)),
            ("epoch", epoch.clone()),
            ("generation", epoch.clone()),
            ("protection", epoch),
            ("frameId", Json::Int(resized.seq as i64)),
            ("claim_id", Json::Int(1)),
        ]);
        assert_eq!(
            control.reply(&acquire).unwrap().unwrap().str_at("type"),
            Some("focus")
        );
        acquire.set("automatic", Json::Bool(true));
        acquire.set("claim_id", Json::Int(2));
        assert_eq!(
            control.reply(&acquire).unwrap().unwrap().str_at("type"),
            Some("focus")
        );
        assert!(hub.lock().active.as_ref().unwrap().lease.is_none());
        assert_eq!(*desktop.lock().unwrap(), (SECOND, vec![true, true]));
        acquire.set("automatic", Json::Bool(false));
        acquire.set("claim_id", Json::Int(3));
        assert_eq!(
            control.reply(&acquire).unwrap().unwrap().str_at("type"),
            Some("acquired")
        );
        assert_eq!(*desktop.lock().unwrap(), (WINDOW, vec![true, true, false]));

        {
            let mut state = hub.lock();
            output
                .send(Captured {
                    proof: resized,
                    annex: None,
                    result: Err(ErrorKind::NotFound.into()),
                })
                .unwrap();
            let now = state.now();
            state.pump(now).unwrap();
            assert!(state.active.is_none());
        }
        let pong = control
            .reply(&Json::object([("type", "ping".into())]))
            .unwrap()
            .unwrap();
        assert_eq!(pong.int_at("targetGone"), Some(1));
        assert!(control.lease.live() && frames.lease.live());
    }
}
