use super::*;
use nx_win::{
    monotonic_qpc_us,
    native::{Backend, MftEncoder, WgcSource},
    WindowId,
};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) struct Native {
    api: Rc<Backend>,
    window: WindowId,
    source: Option<WgcSource>,
}

impl Lifecycle {
    pub fn native(api: Rc<Backend>, window: WindowId) -> Self {
        Self {
            capture: PipeCapture {
                native: Some(Native {
                    api,
                    window,
                    source: None,
                }),
            },
            offered: Some(Capabilities {
                codecs: 1,
                ..SYNTHETIC
            }),
            ..Self::default()
        }
    }
}

impl Native {
    fn connect(&self, proof: Proof) -> io::Result<WgcSource> {
        self.api
            .open(
                self.window,
                proof.session_epoch,
                proof.target_rev,
                (640, 480),
            )
            .map_err(|e| {
                if e.kind() == ErrorKind::NotFound {
                    io::Error::other("window identity unavailable")
                } else {
                    e
                }
            })
    }
    pub(super) fn frame(&mut self, proof: Proof, idr: bool) -> io::Result<(nx_proto::Frame, u64)> {
        if proof.seq == 1 {
            self.source = None;
        }
        if self.source.is_none() {
            self.source = Some(self.connect(proof)?);
        }
        let start = Instant::now();
        let mut refreshed = false;
        let mut key = idr;
        loop {
            let encoded = {
                let source = self.source.as_mut().ok_or_else(invalid)?;
                let ticket = source.capture(proof.target_rev, proof.seq)?;
                MftEncoder.encode(ticket, proof, 0, key)
            };
            match encoded {
                Ok(frame) => {
                    // DWM may stamp a surface with its next presentation time.
                    let ahead = frame.sample_qpc_us.saturating_sub(monotonic_qpc_us());
                    if ahead > 100_000 {
                        return Err(io::Error::other("WGC timestamp out of range"));
                    }
                    if ahead > 0 {
                        std::thread::sleep(Duration::from_micros(ahead));
                    }
                    return Ok((frame, monotonic_qpc_us()));
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if start.elapsed() >= Duration::from_secs(2) {
                        return Err(io::Error::other("WGC frame timeout"));
                    }
                    if !refreshed && start.elapsed() >= Duration::from_millis(150) {
                        refreshed = true;
                        let refreshed_ok = match self.source.as_mut().ok_or_else(invalid)?.refresh()
                        {
                            Ok(()) => true,
                            Err(e) if e.kind() == ErrorKind::Unsupported => false,
                            Err(e) => return Err(e),
                        };
                        if !refreshed_ok {
                            // Older ABI 2 helpers lack capture_set_fence. Rebuild the
                            // capture and encoder instead of reusing stale media.
                            self.source = None;
                            self.source = Some(self.connect(proof)?);
                            key = true;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
                Err(e) => return Err(e),
            }
        }
    }
}
