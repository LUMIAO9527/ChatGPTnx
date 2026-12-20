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
            native: Some(Native {
                api,
                window,
                source: None,
            }),
            offered: Some(Capabilities {
                codecs: 1,
                ..SYNTHETIC
            }),
            ..Self::default()
        }
    }
}

impl Native {
    pub(super) fn frame(&mut self, proof: Proof, idr: bool) -> io::Result<(nx_proto::Frame, u64)> {
        if proof.seq == 1 {
            self.source = None;
            self.source = Some(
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
                    })?,
            );
        }
        let source = self.source.as_mut().ok_or_else(invalid)?;
        let start = Instant::now();
        let mut refreshed = false;
        loop {
            let ticket = source.capture(proof.target_rev, proof.seq)?;
            match MftEncoder.encode(ticket, proof, 0, idr) {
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
                        source.refresh()?;
                        refreshed = true;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
                Err(e) => return Err(e),
            }
        }
    }
}
