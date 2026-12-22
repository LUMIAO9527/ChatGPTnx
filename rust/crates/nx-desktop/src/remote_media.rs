use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use nx_media::{Keyframes, Quality, Tier};
use nx_proto::{Frame, Input, Message, Proof, Stage};
use nx_remote::{Lifecycle, SYNTHETIC};
use nx_transport::{FrameSender, Sender};
pub use nx_win::{CaptureSource, VideoEncoder, WindowCatalog, WindowId};
use nx_win::{SyntheticEncoder, SyntheticSource};

use crate::remote_input::{Event, InputGuard};

pub(crate) const MAX_AGE_US: u64 = 1_000_000;

pub struct RemoteMedia {
    epoch: u64,
    session: Lifecycle<()>,
    target: Option<WindowId>,
    input: Arc<Mutex<InputGuard>>,
    frames: FrameSender,
    keyframes: Keyframes,
    quality: Quality,
    phone_lag: Option<u32>,
    last_submitted: u64,
    presented: Option<Proof>,
}

impl RemoteMedia {
    pub fn new(input: InputGuard) -> Self {
        Self::with_input(Arc::new(Mutex::new(input)))
    }

    pub(crate) fn with_input(input: Arc<Mutex<InputGuard>>) -> Self {
        Self {
            epoch: 0,
            session: Lifecycle::in_process(),
            target: None,
            input,
            frames: Sender::frames(MAX_AGE_US),
            keyframes: Keyframes::default(),
            quality: Quality::default(),
            phone_lag: None,
            last_submitted: 0,
            presented: None,
        }
    }

    fn input_guard(&self) -> io::Result<MutexGuard<'_, InputGuard>> {
        self.input
            .lock()
            .map_err(|_| io::ErrorKind::PermissionDenied.into())
    }

    pub fn attach(&mut self, target: WindowId, now: u64) -> io::Result<Proof> {
        self.revoke();
        self.input_guard()?.retry_cleanup()?;
        let epoch = self
            .epoch
            .checked_add(1)
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.epoch = epoch;
        self.session = Lifecycle::in_process();
        let target_rev = 1;
        for message in [
            Message::Hello(SYNTHETIC),
            Message::AuthEpoch(epoch),
            Message::TargetSwitch { epoch, target_rev },
        ] {
            self.lifecycle(message, now)?;
        }
        self.target = Some(target);
        Ok(Proof {
            session_epoch: epoch,
            target_rev,
            seq: 1,
        })
    }

    pub fn switch_target(&mut self, target: WindowId, now: u64) -> io::Result<Proof> {
        let result = self.release_input();
        self.reset_media();
        self.target = None;
        result?;
        let target_rev = self
            .session
            .target_rev()
            .and_then(|revision| revision.checked_add(1))
            .ok_or(io::ErrorKind::NotConnected)?;
        let epoch = self.epoch;
        self.lifecycle(Message::TargetSwitch { epoch, target_rev }, now)?;
        self.epoch = self.session.epoch().ok_or(io::ErrorKind::NotConnected)?;
        self.target = Some(target);
        Ok(Proof {
            session_epoch: self.epoch,
            target_rev,
            seq: 1,
        })
    }

    pub fn revoke(&mut self) {
        let _ = self.release_input();
        self.retire();
    }

    pub(crate) fn retire(&mut self) {
        if self.session.active() {
            let _ = self.lifecycle(Message::Revoke(self.epoch), 0);
        }
        self.target = None;
        self.reset_media();
    }

    fn reset_media(&mut self) {
        self.quality = Quality::default();
        self.phone_lag = None;
        self.frames.reset();
        self.keyframes = Keyframes::default();
        self.last_submitted = 0;
        self.presented = None;
    }

    pub fn quality(&mut self, now: u64, rtt_ms: u32, ack_lag_ms: u32) -> Tier {
        self.quality.observe(now, rtt_ms, ack_lag_ms)
    }

    // Browser ACK includes network, decode and the next animation frame.
    // Ignore isolated spikes; do not count it twice as network-only RTT.
    pub(crate) fn phone_quality(&mut self, now: u64, lag: u32) -> Tier {
        let previous = self.phone_lag.unwrap_or(100);
        let smooth = (3 * previous + lag.min(500)) / 4;
        self.phone_lag = Some(smooth);
        self.quality.observe(now, 0, smooth.saturating_sub(30))
    }

    pub fn request_idr(&mut self, now: u64) -> bool {
        if self.frames.needs_idr() {
            self.keyframes.request();
        }
        self.keyframes.poll(now)
    }

    pub fn submit(&mut self, frame: Frame, now: u64) -> bool {
        if !self.session.active()
            || frame.proof.session_epoch != self.epoch
            || Some(frame.proof.target_rev) != self.session.target_rev()
            || frame.proof.seq <= self.last_submitted
            || frame.payload.len() > nx_proto::MAX_FRAME
            || now
                .checked_sub(frame.sample_qpc_us)
                .is_none_or(|age| age > MAX_AGE_US)
        {
            return false;
        }
        self.last_submitted = frame.proof.seq;
        self.frames.push(frame, now);
        true
    }

    pub fn next_frame(&mut self, now: u64) -> Option<Frame> {
        self.next_windowed(now, 1)
    }

    pub(crate) fn next_windowed(&mut self, now: u64, depth: usize) -> Option<Frame> {
        let frame = self.frames.pop_window(now, depth)?;
        if self.session.record_external_frame(&frame, now).is_err() {
            self.frames.invalidate_reference();
            return None;
        }
        if frame.is_keyframe {
            self.keyframes.on_idr(now);
        }
        self.frames.sent(frame.proof);
        Some(frame)
    }

    pub fn presented(&mut self, proof: Proof) -> bool {
        if !self.frames.presented(proof) {
            return false;
        }
        self.presented = Some(proof);
        true
    }

    fn lifecycle(&mut self, message: Message, now: u64) -> io::Result<Option<Message>> {
        self.session
            .handle(message, now, &mut SyntheticSource, &mut SyntheticEncoder)
    }

    pub fn acquire_input(&mut self, automatic: bool) -> io::Result<()> {
        self.input_guard()?.acquire(
            self.target.ok_or(io::ErrorKind::PermissionDenied)?,
            automatic,
        )
    }

    pub fn active(&self) -> bool {
        self.session.active()
    }

    pub fn release_input(&mut self) -> io::Result<()> {
        self.input_guard()?.release_all()
    }

    pub fn retry_cleanup(&mut self) -> io::Result<()> {
        self.input_guard()?.retry_cleanup()
    }

    pub fn discard_queued(&mut self) {
        self.frames.discard_queued();
        self.keyframes.request();
    }

    pub fn discard_pending(&mut self) {
        self.frames.reset();
        self.keyframes.request();
    }

    pub fn recover(&mut self) {
        let _ = self.release_input();
        self.frames = Sender::frames(MAX_AGE_US);
        self.keyframes.request();
        self.presented = None;
    }

    pub fn input(&mut self, input: Input, event: Event, now: u64, paused: bool) -> io::Result<()> {
        if paused {
            self.revoke();
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let denied = io::ErrorKind::PermissionDenied;
        if self.presented != Some(input.proof) {
            return Err(denied.into());
        }
        if !matches!(
            self.lifecycle(Message::Input(input), now)?,
            Some(Message::Ack {
                stage: Stage::InputExecuted,
                ..
            })
        ) {
            return Err(denied.into());
        }
        let pointer = matches!(event, Event::Move { .. });
        let result = self
            .input_guard()?
            .execute(self.target.ok_or(denied)?, event);
        // A refused pointer position must abort this command (including
        // any following click), without retiring the capture session.
        if result
            .as_ref()
            .is_err_and(|err| !pointer || err.kind() != io::ErrorKind::WouldBlock)
        {
            self.revoke();
        }
        result
    }
}
