//! One host connection owns exactly one authorization epoch.
use nx_media::FrameQueue;
use nx_proto::{Capabilities, Frame, Message, Proof, Stage, MAX_FRAME, VERSION};
use nx_session::Session;
use nx_win::{CaptureSource, VideoEncoder};
use std::io::{self, ErrorKind};

#[cfg(all(windows, target_pointer_width = "64"))]
mod native;
#[cfg(windows)]
pub mod pipe;
pub const SYNTHETIC: Capabilities = Capabilities {
    major: VERSION,
    minor: 0,
    codecs: 1 << 31,
    max_frame: MAX_FRAME as u32,
};
const AGE: u64 = 1_000_000;

fn invalid() -> io::Error {
    ErrorKind::InvalidData.into()
}

#[derive(Default)]
pub struct PipeCapture {
    #[cfg(all(windows, target_pointer_width = "64"))]
    native: Option<native::Native>,
}

pub struct Lifecycle<C = PipeCapture> {
    capture: C,
    capture_frame: CaptureFrame<C>,
    offered: Option<Capabilities>,
    caps: Option<Capabilities>,
    session: Option<Session>,
    queue: Option<FrameQueue>,
    pending: Option<Proof>,
    closed: bool,
    external: bool,
}
impl Default for Lifecycle {
    fn default() -> Self {
        Self::new(
            PipeCapture::default(),
            |capture, proof, idr| {
                #[cfg(all(windows, target_pointer_width = "64"))]
                if let Some(native) = &mut capture.native {
                    return native.frame(proof, idr).map(Some);
                }
                let _ = (capture, proof, idr);
                Ok(None)
            },
            false,
        )
    }
}

impl Lifecycle<()> {
    /// Capture and pacing are owned by the embedding host.
    pub fn in_process() -> Self {
        Self::new((), |_, _, _| Ok(None), true)
    }
}

type CaptureFrame<C> = fn(&mut C, Proof, bool) -> io::Result<Option<(Frame, u64)>>;

impl<C: Default> Lifecycle<C> {
    fn new(capture: C, capture_frame: CaptureFrame<C>, external: bool) -> Self {
        Self {
            capture,
            capture_frame,
            external,
            offered: None,
            caps: None,
            session: None,
            queue: None,
            pending: None,
            closed: false,
        }
    }

    pub fn record_external_frame(&mut self, frame: &Frame, now: u64) -> io::Result<()> {
        if !self.external || frame.payload.len() > self.caps.ok_or_else(invalid)?.max_frame as usize
        {
            return Err(invalid());
        }
        self.session
            .as_mut()
            .ok_or_else(invalid)?
            .record_frame(frame, now)
            .map_err(|_| invalid())
    }

    pub fn epoch(&self) -> Option<u64> {
        self.session.as_ref().map(Session::auth_epoch)
    }

    pub fn target_rev(&self) -> Option<u64> {
        self.session.as_ref().map(Session::target_rev)
    }

    pub fn active(&self) -> bool {
        self.session.is_some()
    }
    pub fn close(&mut self) {
        if let Some(mut session) = self.session.take() {
            session.revoke()
        }
        *self = Self::new(C::default(), self.capture_frame, self.external);
        self.closed = true;
    }
    /// None terminates the connection. Rejected input gets no execution receipt.
    pub fn handle<S: CaptureSource, E: VideoEncoder<S::Surface>>(
        &mut self,
        msg: Message,
        now: u64,
        src: &mut S,
        enc: &mut E,
    ) -> io::Result<Option<Message>> {
        let result = self.step(msg, now, src, enc);
        if !matches!(result, Ok(Some(_))) {
            self.close()
        }
        result
    }
    fn step<S: CaptureSource, E: VideoEncoder<S::Surface>>(
        &mut self,
        msg: Message,
        now: u64,
        src: &mut S,
        enc: &mut E,
    ) -> io::Result<Option<Message>> {
        if self.closed {
            return Err(invalid());
        }
        let Some(caps) = self.caps else {
            let Message::Hello(peer) = msg else {
                return Err(invalid());
            };
            self.caps = Some(
                self.offered
                    .unwrap_or(SYNTHETIC)
                    .negotiate(peer)
                    .map_err(|_| invalid())?,
            );
            return Ok(self.caps.map(Message::Capabilities));
        };
        let Some(session) = self.session.as_mut() else {
            let Message::AuthEpoch(epoch) = msg else {
                return Err(invalid());
            };
            if epoch == 0 {
                return Err(invalid());
            }
            let mut session = Session::new(epoch, AGE);
            // B-2 host uses its epoch as lease id. Pipe heartbeat bounds the lease lifetime.
            session
                .grant(epoch, epoch, u64::MAX, now)
                .map_err(|_| invalid())?;
            self.session = Some(session);
            return Ok(Some(msg));
        };
        let epoch = session.auth_epoch();
        let seq = match msg {
            Message::Revoke(n) if n == epoch => return Ok(None),
            Message::Revoke(n) if n < epoch => return Ok(Some(Message::Heartbeat(epoch))),
            Message::Heartbeat(n) if n <= epoch => return Ok(Some(Message::Heartbeat(epoch))),
            Message::TargetSwitch {
                epoch: e,
                target_rev,
            } => {
                session
                    .rotate_target(e, target_rev, now)
                    .map_err(|_| invalid())?;
                self.pending = None;
                if self.external {
                    return Ok(Some(msg));
                }
                self.queue = Some(FrameQueue::new(1, AGE));
                1
            }
            Message::Ack {
                proof,
                stage: Stage::Presented,
            } if self.pending == Some(proof) => proof.seq.checked_add(1).ok_or_else(invalid)?,
            Message::Ack {
                proof,
                stage: Stage::Presented,
            } if proof.session_epoch < epoch => {
                return Ok(Some(Message::Ack {
                    proof,
                    stage: Stage::Received,
                }));
            }
            Message::Input(i) => {
                let stage = if session.accept_input(i, now).is_ok() {
                    Stage::InputExecuted
                } else {
                    Stage::Received
                };
                return Ok(Some(Message::Ack {
                    proof: i.proof,
                    stage,
                }));
            }
            _ => return Err(invalid()),
        };
        let proof = Proof {
            session_epoch: session.auth_epoch(),
            target_rev: session.target_rev(),
            seq,
        };
        let queue = self.queue.as_mut().ok_or_else(invalid)?;
        let idr = queue.needs_idr();
        let mut fallback = || {
            let surface = src.capture(proof.target_rev, seq)?;
            Ok::<_, io::Error>((enc.encode(surface, proof, now, idr)?, now))
        };
        let (frame, now) = match (self.capture_frame)(&mut self.capture, proof, idr)? {
            Some(value) => value,
            None => fallback()?,
        };
        if frame.proof != proof || frame.payload.len() > caps.max_frame as usize {
            return Err(invalid());
        }
        queue.push(frame, now);
        let frame = queue.pop(now).ok_or_else(invalid)?;
        session.record_frame(&frame, now).map_err(|_| invalid())?;
        self.pending = Some(proof);
        Ok(Some(Message::Frame(frame)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nx_win::{SyntheticEncoder, SyntheticSource};
    #[test]
    fn closed_on_bad_order_or_negotiated_limit() {
        for limit in [0, 15, 16] {
            let mut state = Lifecycle::default();
            let mut send = |m| state.handle(m, 0, &mut SyntheticSource, &mut SyntheticEncoder);
            if limit != 0 {
                send(Message::Hello(Capabilities {
                    max_frame: limit,
                    ..SYNTHETIC
                }))
                .unwrap();
                send(Message::AuthEpoch(2)).unwrap();
            }
            let result = send(Message::TargetSwitch {
                epoch: 2,
                target_rev: 1,
            });
            if limit == 16 {
                assert!(result.is_ok());
                assert!(send(Message::Ack {
                    proof: Proof {
                        session_epoch: 2,
                        target_rev: 1,
                        seq: 2
                    },
                    stage: Stage::Presented
                })
                .is_err());
            } else {
                assert!(result.is_err())
            }
            assert!(send(Message::Hello(SYNTHETIC)).is_err());
            assert!(!state.active());
        }
    }
}
