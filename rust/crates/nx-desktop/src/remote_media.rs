use std::io;

use nx_media::{FrameQueue, Keyframes, Quality, Tier};
use nx_proto::{Frame, Input, Proof};
use nx_session::Session;
pub use nx_win::{CaptureSource, VideoEncoder, WindowCatalog, WindowId};

use crate::remote_input::{Event, InputGuard};

const MAX_AGE_US: u64 = 1_000_000;
const QUEUE_DEPTH: usize = 4;

pub struct RemoteMedia {
    epoch: u64,
    session: Option<Session>,
    target: Option<WindowId>,
    input: InputGuard,
    frames: FrameQueue,
    keyframes: Keyframes,
    quality: Quality,
    last_submitted: u64,
    presented: Option<Proof>,
    pending: Option<Proof>,
}

impl RemoteMedia {
    pub fn new(input: InputGuard) -> Self {
        Self {
            epoch: 0,
            session: None,
            target: None,
            input,
            frames: FrameQueue::new(QUEUE_DEPTH, MAX_AGE_US),
            keyframes: Keyframes::default(),
            quality: Quality::default(),
            last_submitted: 0,
            presented: None,
            pending: None,
        }
    }

    pub fn attach(&mut self, target: WindowId, now: u64) -> io::Result<Proof> {
        self.revoke();
        let epoch = self
            .epoch
            .checked_add(1)
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.epoch = epoch;
        let mut session = Session::new(epoch, MAX_AGE_US);
        session
            .grant(epoch, epoch, u64::MAX, now)
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        let target_rev = session
            .switch_target()
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        self.session = Some(session);
        self.target = Some(target);
        Ok(Proof {
            session_epoch: epoch,
            target_rev,
            seq: 1,
        })
    }

    pub fn revoke(&mut self) {
        self.input.release_all();
        if let Some(mut session) = self.session.take() {
            session.revoke();
        }
        self.target = None;
        self.frames = FrameQueue::new(QUEUE_DEPTH, MAX_AGE_US);
        self.keyframes = Keyframes::default();
        self.last_submitted = 0;
        self.presented = None;
        self.pending = None;
    }

    pub fn quality(&mut self, now: u64, rtt_ms: u32, ack_lag_ms: u32) -> Tier {
        self.quality.observe(now, rtt_ms, ack_lag_ms)
    }

    pub fn request_idr(&mut self, now: u64) -> bool {
        if self.frames.needs_idr() {
            self.keyframes.request();
        }
        self.keyframes.poll(now)
    }

    pub fn submit(&mut self, frame: Frame, now: u64) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        if frame.proof.session_epoch != session.auth_epoch()
            || frame.proof.target_rev != session.target_rev()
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
        let session = self.session.as_mut()?;
        if self.pending.is_some() {
            return None;
        }
        let frame = self.frames.pop(now)?;
        if session.record_frame(&frame, now).is_err() {
            self.frames.invalidate_reference();
            return None;
        }
        if frame.is_keyframe {
            self.keyframes.on_idr(now);
        }
        self.pending = Some(frame.proof);
        Some(frame)
    }

    pub fn presented(&mut self, proof: Proof) -> bool {
        if self.pending != Some(proof) {
            return false;
        }
        self.pending = None;
        self.presented = Some(proof);
        true
    }

    pub fn recover(&mut self) {
        self.input.release_all();
        self.frames = FrameQueue::new(QUEUE_DEPTH, MAX_AGE_US);
        self.keyframes.request();
        self.pending = None;
        self.presented = None;
    }

    pub fn input(&mut self, input: Input, event: Event, now: u64, paused: bool) -> io::Result<()> {
        if paused {
            self.revoke();
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let denied = io::ErrorKind::PermissionDenied;
        let session = self.session.as_mut().ok_or(denied)?;
        if self.presented != Some(input.proof) {
            return Err(denied.into());
        }
        session.accept_input(input, now).map_err(|_| denied)?;
        let result = self.input.execute(self.target.ok_or(denied)?, event);
        if result.is_err() {
            self.revoke();
        }
        result
    }
}
