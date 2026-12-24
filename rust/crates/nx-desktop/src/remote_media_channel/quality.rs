use nx_media::Tier;
use nx_vault::json::Json;

pub(super) const FRAME_BYTES: usize = 1536 * 1024;
pub(super) const CHUNK_BYTES: usize = 48 * 1024;
const REGION_UNITS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    physical: [usize; 2],
    preset: Preset,
    region: Option<[usize; 4]>,
    pub(super) revision: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Preset {
    Smooth,
    Auto,
    Hd,
}

impl Viewport {
    pub(super) fn parse(value: &Json) -> Option<Self> {
        let number = |name, min, max| {
            value
                .get(name)?
                .as_i64()
                .filter(|n| (min..=max).contains(n))
        };
        let w = number("cssWidth", 1, 4096)? as usize;
        let h = number("cssHeight", 1, 4096)? as usize;
        let dpr = number("dpr", 25, 800)? as usize;
        let zoom = number("zoom", 100, 600)?;
        let revision = number("revision", 1, 9_007_199_254_740_991)?;
        let preset = match value.str_at("preset")? {
            "smooth" => Preset::Smooth,
            "auto" => Preset::Auto,
            "hd" => Preset::Hd,
            _ => return None,
        };
        let region = if zoom > 105 {
            let Json::Array(items) = value.get("roi")? else {
                return None;
            };
            let mut region = [0; 4];
            if items.len() != region.len() {
                return None;
            }
            for (dest, source) in region.iter_mut().zip(items) {
                *dest = usize::try_from(source.as_i64()?).ok()?.min(REGION_UNITS);
            }
            let [l, t, r, b] = region;
            if l >= r || t >= b {
                return None;
            }
            Some(region)
        } else {
            None
        };
        Some(Self {
            physical: [w, h].map(|n| ((n * dpr + 50) / 100).clamp(1, 3072)),
            preset,
            region,
            revision,
        })
    }

    pub(super) fn crop(self, [w, h]: [usize; 2]) -> Option<[usize; 4]> {
        let [l, t, r, b] = self.region?;
        let left = l * w / REGION_UNITS;
        let top = t * h / REGION_UNITS;
        Some([
            left,
            top,
            (r * w).div_ceil(REGION_UNITS) - left,
            (b * h).div_ceil(REGION_UNITS) - top,
        ])
    }

    pub(super) fn plan(self, tier: Tier, video: bool) -> (usize, u32, u64) {
        let (edge, rate, fps) = match (self.preset, tier) {
            (Preset::Smooth, Tier::Low) => (960, 1_500_000, 8),
            (Preset::Smooth, Tier::Medium) => (1120, 2_000_000, 10),
            (Preset::Smooth, Tier::High) => (1280, 2_500_000, 12),
            (Preset::Auto, Tier::Low) => (1280, 3_000_000, 12),
            (Preset::Auto, Tier::Medium) => (1440, 4_000_000, 18),
            (Preset::Auto, Tier::High) => (1600, 5_000_000, 24),
            (Preset::Hd, Tier::Low) => (1600, 5_000_000, 12),
            (Preset::Hd, Tier::Medium) => (1760, 6_500_000, 24),
            (Preset::Hd, Tier::High) => (1920, 8_000_000, 30),
        };
        (edge, rate, 1_000_000 / if video { fps } else { 10 })
    }

    pub(super) fn fit(self, [w, h]: [usize; 2], edge: usize) -> usize {
        let largest = w.max(h);
        largest
            .min(edge)
            .min((largest * self.physical[0]).div_ceil(w))
            .min((largest * self.physical[1]).div_ceil(h))
            .max(1)
    }
}

#[derive(Default)]
pub(super) struct Stillness {
    last: Option<(u64, i64)>,
    since: u64,
}

impl Stillness {
    pub(super) fn ready(&mut self, digest: u64, revision: i64, now: u64) -> bool {
        if self.last != Some((digest, revision)) {
            self.last = Some((digest, revision));
            self.since = now;
        }
        now.saturating_sub(self.since) >= 180_000
    }
}

pub(super) struct Fragments {
    pub(super) payload: Vec<u8>,
    pub(super) index: usize,
}

impl Fragments {
    pub(super) fn chunk(
        &self,
        media_epoch: u64,
        capture_epoch: u64,
        frame_id: u64,
    ) -> (Vec<u8>, bool) {
        let start = self.index * CHUNK_BYTES;
        let end = (start + CHUNK_BYTES).min(self.payload.len());
        let mut packet = Vec::with_capacity(34 + end - start);
        packet.extend_from_slice(b"NXF1");
        for value in [media_epoch, capture_epoch, frame_id] {
            packet.extend_from_slice(&value.to_be_bytes());
        }
        packet.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        packet.extend_from_slice(&(self.index as u16).to_be_bytes());
        packet.extend_from_slice(&self.payload[start..end]);
        (packet, end == self.payload.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dpr_fit_and_roi_round_outward() {
        let view = Viewport::parse(&Json::parse_bytes(br#"{"cssWidth":390,"cssHeight":350,"dpr":300,"zoom":200,"roi":[1250,0,8750,9999],"revision":1,"preset":"hd"}"#).unwrap()).unwrap();
        assert_eq!(view.fit([3840, 2160], view.plan(Tier::High, true).0), 1170);
        assert_eq!(view.fit([320, 240], 1920), 320);
        assert_eq!(view.crop([1921, 1081]), Some([240, 0, 1441, 1081]));
        assert_eq!(view.plan(Tier::High, false).2, 100_000);
        assert_eq!(
            Viewport {
                preset: Preset::Smooth,
                ..view
            }
            .plan(Tier::High, true),
            (1280, 2_500_000, 83_333)
        );
        assert_eq!(
            Viewport {
                preset: Preset::Auto,
                ..view
            }
            .plan(Tier::Medium, true),
            (1440, 4_000_000, 55_555)
        );
        assert_eq!(view.plan(Tier::High, true), (1920, 8_000_000, 33_333));
    }
    #[test]
    fn new_motion_or_view_restarts_still_timer() {
        let mut state = Stillness::default();
        assert!(!state.ready(2, 1, 0));
        assert!(!state.ready(2, 1, 179_999));
        assert!(state.ready(2, 1, 180_000));
        assert!(!state.ready(2, 2, 181_000));
        assert!(!state.ready(3, 2, 361_000));
    }
    #[test]
    fn frame_above_legacy_limit_has_bounded_records() {
        let data: Vec<u8> = (0..FRAME_BYTES).map(|n| (n % 251) as u8).collect();
        let mut fragments = Fragments {
            payload: data.clone(),
            index: 0,
        };
        let mut assembled = Vec::new();
        loop {
            let (chunk, last) = fragments.chunk(20, 35, 7);
            assert!(chunk.len() <= CHUNK_BYTES + 34);
            assert_eq!(&chunk[..4], b"NXF1");
            assert_eq!(&chunk[4..12], &20u64.to_be_bytes());
            assembled.extend_from_slice(&chunk[34..]);
            if last {
                break;
            }
            fragments.index += 1;
        }
        assert_eq!(assembled, data);
    }
}
