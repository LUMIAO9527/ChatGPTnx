//! One host connection owns exactly one authorization epoch.
use nx_media::FrameQueue;
use nx_proto::{Capabilities, Message, Proof, Stage, MAX_FRAME, VERSION};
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
pub struct Lifecycle {
    #[cfg(all(windows, target_pointer_width = "64"))]
    native: Option<native::Native>,
    offered: Option<Capabilities>,
    caps: Option<Capabilities>,
    session: Option<Session>,
    queue: Option<FrameQueue>,
    pending: Option<Proof>,
    closed: bool,
}
impl Lifecycle {
    pub fn active(&self) -> bool {
        self.session.is_some()
    }
    pub fn close(&mut self) {
        if let Some(mut session) = self.session.take() {
            session.revoke()
        }
        *self = Self {
            closed: true,
            ..Default::default()
        };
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
            Message::Revoke(_) => return Ok(None),
            Message::Heartbeat(n) if n == epoch => return Ok(Some(msg)),
            Message::TargetSwitch {
                epoch: e,
                target_rev,
            } if e == epoch && session.switch_target().map_err(|_| invalid())? == target_rev => {
                self.queue = Some(FrameQueue::new(1, AGE));
                1
            }
            Message::Ack {
                proof,
                stage: Stage::Presented,
            } if self.pending == Some(proof) => proof.seq.checked_add(1).ok_or_else(invalid)?,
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
            session_epoch: epoch,
            target_rev: session.target_rev(),
            seq,
        };
        let queue = self.queue.as_mut().ok_or_else(invalid)?;
        let idr = queue.needs_idr();
        let mut fallback = || {
            let surface = src.capture(proof.target_rev, seq)?;
            Ok::<_, io::Error>((enc.encode(surface, proof, now, idr)?, now))
        };
        #[cfg(all(windows, target_pointer_width = "64"))]
        let (frame, now) = match &mut self.native {
            Some(native) => native.frame(proof, idr)?,
            None => fallback()?,
        };
        #[cfg(not(all(windows, target_pointer_width = "64")))]
        let (frame, now) = fallback()?;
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
