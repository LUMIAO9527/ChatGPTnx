use nx_proto::{Frame, Proof};
use std::io;

#[cfg(windows)]
mod desktop;
#[cfg(windows)]
pub use desktop::{monotonic_qpc_us, Desktop};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId {
    pub hwnd: isize,
    pub pid: u32,
    pub created_filetime: u64,
}
#[derive(Debug)]
pub struct WindowEntry {
    pub id: WindowId,
    pub title: String,
}
pub trait WindowCatalog {
    fn enumerate(&self) -> io::Result<Vec<WindowEntry>>;
}

/// Request one diagnostic probe per continuous dark interval, never a source switch.
#[derive(Default)]
pub struct BlackFrameDetector {
    size: Option<(u32, u32)>,
    since: Option<u64>,
    probed: bool,
    next_probe: u64,
}
impl BlackFrameDetector {
    pub fn observe(&mut self, now_us: u64, size: (u32, u32), peak_luma: u8) -> bool {
        if self.size != Some(size) || size.0 < 16 || size.1 < 16 || peak_luma > 8 {
            self.size = Some(size);
            self.since = None;
            self.probed = false;
            return false;
        }
        let start = *self.since.get_or_insert(now_us);
        if self.probed || now_us.saturating_sub(start) < 1_000_000 || now_us < self.next_probe {
            return false;
        }
        self.probed = true;
        self.next_probe = now_us.saturating_add(5_000_000);
        true
    }
}
pub trait CaptureSource {
    type Surface;
    fn capture(&mut self, target_rev: u64, seq: u64) -> io::Result<Self::Surface>;
}
pub trait VideoEncoder<S> {
    fn encode(
        &mut self,
        surface: S,
        proof: Proof,
        sample_us: u64,
        force_idr: bool,
    ) -> io::Result<Frame>;
}
pub struct SyntheticSource;
pub struct SyntheticEncoder;
impl CaptureSource for SyntheticSource {
    type Surface = [u8; 16];
    fn capture(&mut self, target_rev: u64, seq: u64) -> io::Result<Self::Surface> {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&target_rev.to_be_bytes());
        bytes[8..].copy_from_slice(&seq.to_be_bytes());
        Ok(bytes)
    }
}
impl VideoEncoder<[u8; 16]> for SyntheticEncoder {
    fn encode(
        &mut self,
        surface: [u8; 16],
        proof: Proof,
        sample_us: u64,
        force_idr: bool,
    ) -> io::Result<Frame> {
        Ok(Frame {
            proof,
            sample_qpc_us: sample_us,
            config_rev: 1,
            is_keyframe: force_idr,
            payload: surface.into(),
        })
    }
}
/// Native binding points. The surface will own the D3D11 texture until encode returns.
pub mod native {
    use super::*;
    pub struct D3d11Surface {
        _private: (),
    }
    pub struct WgcSource(pub WindowId);
    pub struct MftEncoder;
    impl CaptureSource for WgcSource {
        type Surface = D3d11Surface;
        fn capture(&mut self, _: u64, _: u64) -> io::Result<Self::Surface> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    impl VideoEncoder<D3d11Surface> for MftEncoder {
        fn encode(&mut self, _: D3d11Surface, _: Proof, _: u64, _: bool) -> io::Result<Frame> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

#[test]
fn dark_probe_is_latched_and_resize_restarts_observation() {
    let mut d = BlackFrameDetector::default();
    let a = (640, 480);
    let b = (800, 600);
    for t in [0, 2_000_000, 4_000_000] {
        assert!(!d.observe(t, (0, 0), 0))
    }
    assert!(!d.observe(5_000_000, a, 0));
    assert!(!d.observe(5_100_000, a, 0));
    assert!(!d.observe(6_200_000, b, 0));
    assert!(!d.observe(6_300_000, b, 8));
    assert!(d.observe(7_300_000, b, 2));
    assert!(!d.observe(7_400_000, b, 50));
    assert!(!d.observe(7_500_000, b, 0));
    assert!(!d.observe(9_000_000, b, 0));
    assert!(d.observe(12_300_000, b, 0));
    assert!(!d.observe(30_000_000, b, 0));
}
