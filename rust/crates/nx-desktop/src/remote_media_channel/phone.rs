use std::io::{self, ErrorKind};

use nx_proto::Frame;
use nx_vault::json::Json;

use crate::remote_input::{Event, Held};

const ANNEX_PROTOCOL: &str = "annexb-v1";
const ANNEX_CODEC: &str = "avc1.42401F";
pub(super) const MAX_PHONE_PAYLOAD: usize = 262_144 - 16;
// Leave room for the logical media version added by the capture worker.
const PHONE_VERSION_HEADER: usize = 32;

#[cfg(windows)]
mod baseline;

const BASELINE_PROTOCOL: &str = "annexb-v2";
const BASELINE_CODEC: &str = "avc1.42C00D";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnexMode {
    V1,
    Baseline,
    Hd,
    FullHd,
}

impl AnnexMode {
    fn format(self) -> (&'static str, &'static str, [u8; 3]) {
        match self {
            Self::V1 => (ANNEX_PROTOCOL, ANNEX_CODEC, [0x42, 0x40, 0x1f]),
            Self::FullHd => (BASELINE_PROTOCOL, "avc1.42C028", [0x42, 0xc0, 0x28]),
            Self::Hd => (BASELINE_PROTOCOL, "avc1.42C01F", [0x42, 0xc0, 0x1f]),
            Self::Baseline => (BASELINE_PROTOCOL, BASELINE_CODEC, [0x42, 0xc0, 0x0d]),
        }
    }
}

fn jpeg_size(data: &[u8]) -> Option<(u16, u16)> {
    let mut data = data.strip_prefix(&[0xff, 0xd8])?;
    while let [0xff, marker, high, low, ..] = data {
        let len = u16::from_be_bytes([*high, *low]) as usize;
        let segment = data.get(4..2 + len)?;
        if matches!(marker, 0xc0..=0xc2) {
            let height = u16::from_be_bytes(segment.get(1..3)?.try_into().ok()?);
            let width = u16::from_be_bytes(segment.get(3..5)?.try_into().ok()?);
            return (width != 0 && height != 0).then_some((width, height));
        }
        data = data.get(2 + len..)?;
    }
    None
}

pub(crate) fn annex_offered(hello: &Json) -> Option<AnnexMode> {
    if std::env::var("NX_WSS_H264").as_deref() == Ok("0") {
        return None;
    }
    let fragmented = hello.str_at("mediaFragments") == Some("frame-v1");
    if fragmented && hello.str_at("annexFullHD") == Some("avc1.42C028") {
        return Some(AnnexMode::FullHd);
    }
    if hello.str_at("annexHD") == Some("avc1.42C01F") {
        return Some(AnnexMode::Hd);
    }
    if !fragmented
        && hello.str_at("video") == Some(ANNEX_PROTOCOL)
        && hello.str_at("codec") == Some(ANNEX_CODEC)
    {
        Some(AnnexMode::V1)
    } else {
        None
    }
}

pub(super) fn phone_packet((frame, source): (Frame, [i64; 2])) -> io::Result<Frame> {
    jpeg_size(&frame.payload).ok_or(ErrorKind::InvalidData)?;
    // JPEG is scaled and rounded. Touch layout and hit testing must use
    // the same capture bounds as subsequent H.264 frames.
    encode_phone_packet(frame, source, None, Json::Null, MAX_PHONE_PAYLOAD)
}

pub(super) fn bind_packet(
    mut frame: Frame,
    media_epoch: u64,
    fragmented: bool,
) -> io::Result<Frame> {
    if media_epoch == 0 {
        return Ok(frame);
    }
    let len = u32::from_be_bytes(
        frame
            .payload
            .get(..4)
            .ok_or(ErrorKind::InvalidData)?
            .try_into()
            .unwrap(),
    ) as usize;
    let header = frame
        .payload
        .get(4..4 + len)
        .ok_or(ErrorKind::InvalidData)?;
    let mut meta = Json::parse_bytes(header).map_err(io::Error::other)?;
    meta.set("media_epoch", Json::Int(media_epoch as i64));
    let meta = meta.to_bytes().map_err(io::Error::other)?;
    let payload = frame.payload.split_off(4 + len);
    if 4 + meta.len() + payload.len()
        > if fragmented {
            super::quality::FRAME_BYTES
        } else {
            MAX_PHONE_PAYLOAD
        }
    {
        return Err(ErrorKind::InvalidData.into());
    }
    frame.payload.clear();
    frame
        .payload
        .extend_from_slice(&(meta.len() as u32).to_be_bytes());
    frame.payload.extend_from_slice(&meta);
    frame.payload.extend_from_slice(&payload);
    Ok(frame)
}

pub(super) fn encode_phone_packet(
    mut frame: Frame,
    size: [i64; 2],
    encoded: Option<([i64; 2], AnnexMode)>,
    image: Json,
    budget: usize,
) -> io::Result<Frame> {
    let [width, height] = size;
    let epoch = Json::Int(frame.proof.session_epoch as i64);
    let array = |values: &[i64]| Json::Array(values.iter().copied().map(Json::Int).collect());
    let mut meta = Json::object([
        ("epoch", epoch.clone()),
        ("frameId", Json::Int(frame.proof.seq as i64)),
        ("size", array(&size)),
        ("client", array(&[0, 0, width, height])),
        ("generation", epoch.clone()),
        ("protection", epoch),
        ("frameBinding", Json::from("protection-v1")),
        ("paintOrder", Json::from("control-v1")),
        ("confirm", Json::Bool(false)),
        ("overlay", Json::Bool(false)),
        ("timestamp", Json::Int(frame.sample_qpc_us as i64)),
    ]);
    if let Some((encoded, mode)) = encoded {
        let (protocol, codec, _) = mode.format();
        meta.set("version", Json::Int(2));
        meta.set("video", Json::from(protocol));
        meta.set("codec", Json::from(codec));
        if mode != AnnexMode::V1 {
            meta.set("configRev", Json::Int(frame.config_rev.into()));
        }
        meta.set("key", Json::Bool(frame.is_keyframe));
        meta.set("encoded", array(&encoded));
        meta.set("contentRect", array(&[0, 0, encoded[0], encoded[1]]));
    }
    if image != Json::Null {
        meta.set("image", image);
    }
    let meta = meta.to_bytes().map_err(io::Error::other)?;
    let len = 4 + meta.len() + frame.payload.len();
    if len > budget - PHONE_VERSION_HEADER {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut packet = Vec::with_capacity(len);
    packet.extend_from_slice(&(meta.len() as u32).to_be_bytes());
    packet.extend_from_slice(&meta);
    packet.extend_from_slice(&frame.payload);
    frame.payload = packet;
    Ok(frame)
}

#[cfg(windows)]
pub(super) fn annex_packet(
    frame: Frame,
    size: [i64; 2],
    encoded: [i64; 2],
    mode: AnnexMode,
) -> io::Result<Frame> {
    let budget = if mode == AnnexMode::FullHd {
        super::quality::FRAME_BYTES
    } else {
        MAX_PHONE_PAYLOAD
    };
    annex_packet_bounded(frame, size, encoded, mode, budget)
}

#[cfg(windows)]
pub(super) fn annex_packet_bounded(
    mut frame: Frame,
    size: [i64; 2],
    encoded: [i64; 2],
    mode: AnnexMode,
    budget: usize,
) -> io::Result<Frame> {
    if frame.payload.len() >= budget || frame.payload.is_empty() {
        return Err(ErrorKind::InvalidData.into());
    }
    let (_, _, profile) = mode.format();
    let starts: Vec<_> = frame
        .payload
        .windows(3)
        .enumerate()
        .filter_map(|(offset, bytes)| (bytes == [0, 0, 1]).then_some(offset))
        .collect();
    let mut units = Vec::with_capacity(starts.len());
    for (index, start) in starts.iter().copied().enumerate() {
        let end = starts
            .get(index + 1)
            .copied()
            .unwrap_or(frame.payload.len());
        let unit = frame
            .payload
            .get(start + 3..end)
            .ok_or(ErrorKind::InvalidData)?;
        let kind = unit.first().ok_or(ErrorKind::InvalidData)? & 31;
        units.push((kind, unit));
    }
    let key = units.iter().any(|(kind, _)| *kind == 5);
    let aud = units.iter().position(|(kind, _)| *kind == 9);
    if key != frame.is_keyframe
        || (!key && !units.iter().any(|(kind, _)| *kind == 1))
        || (key
            && (!units
                .iter()
                .any(|(kind, unit)| *kind == 7 && unit.get(1..4) == Some(&profile))
                || !units.iter().any(|(kind, _)| *kind == 8)))
    {
        return Err(ErrorKind::Unsupported.into());
    }
    if mode != AnnexMode::V1 {
        baseline::validate(&units, encoded, key, profile[2])?;
    }
    if let Some(index) = aud.filter(|index| *index > 0) {
        let unit = units.remove(index);
        units.insert(0, unit);
        let mut payload = Vec::with_capacity(frame.payload.len());
        for (_, unit) in units {
            payload.extend_from_slice(&[0, 0, 0, 1]);
            payload.extend_from_slice(unit);
        }
        frame.payload = payload;
    }
    encode_phone_packet(frame, size, Some((encoded, mode)), Json::Null, budget)
}

pub(super) fn phone_button(value: Option<&str>) -> io::Result<u8> {
    match value {
        Some("left") => Ok(0),
        Some("right") => Ok(2),
        Some("middle") => Ok(1),
        _ => Err(ErrorKind::InvalidData.into()),
    }
}

fn phone_chord(value: &str) -> Option<Vec<u16>> {
    let mut parts = value.rsplit('+');
    let key = parts.next()?;
    let key_code = match key {
        "Enter" => 13,
        "Esc" => 27,
        "Tab" => 9,
        "Backspace" => 8,
        "Delete" => 46,
        "Space" => 32,
        "Home" => 36,
        "End" => 35,
        "PageUp" => 33,
        "PageDown" => 34,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        _ => match key.as_bytes() {
            [letter @ (b'A'..=b'Z' | b'0'..=b'9')] => u16::from(*letter),
            [b'F', digit @ b'1'..=b'9'] => 111 + u16::from(*digit - b'0'),
            [b'F', b'1', digit @ b'0'..=b'2'] => 121 + u16::from(*digit - b'0'),
            _ => return None,
        },
    };
    let mut chord = Vec::with_capacity(5);
    chord.push(key_code);
    let mut previous = 4;
    for part in parts {
        let (order, code) = match part {
            "Ctrl" => (0, 17),
            "Alt" => (1, 18),
            "Shift" => (2, 16),
            "Win" => (3, 0x5b),
            _ => return None,
        };
        if order >= previous {
            return None;
        }
        previous = order;
        chord.push(code);
    }
    chord.reverse();
    Some(chord)
}

#[test]
fn phone_chords_are_bounded_and_canonical() {
    assert_eq!(phone_chord("Ctrl+Shift+P"), Some(vec![17, 16, 80]));
    assert_eq!(phone_chord("Alt+Win+F12"), Some(vec![18, 0x5b, 123]));
    assert_eq!(phone_chord("Alt+Tab"), Some(vec![18, 9]));
    for invalid in [
        "Ctrl+Ctrl+P",
        "Shift+Ctrl+P",
        "Ctrl+",
        "Ctrl+Shift",
        "F13",
        "Ctrl+VK_01",
    ] {
        assert_eq!(phone_chord(invalid), None);
    }
}

pub(super) fn phone_events(value: &Json) -> io::Result<Vec<Event>> {
    let invalid = ErrorKind::InvalidData;
    let coordinate = |name| {
        value
            .get(name)
            .and_then(Json::as_number)
            .filter(|value| (0.0..=1.0).contains(value))
            .map(|value| (value * f64::from(u16::MAX)).round() as u16)
            .ok_or(invalid)
    };
    let kind = value.str_at("type").ok_or(invalid)?;
    let mut events = Vec::new();
    if matches!(
        kind,
        "move"
            | "tap"
            | "mouse_down"
            | "middle_click"
            | "double_click"
            | "triple_click"
            | "wheel"
            | "xbutton"
    ) {
        events.push(Event::Move {
            x: coordinate("x")?,
            y: coordinate("y")?,
        });
    }
    match kind {
        "move" => {}
        "tap" => events.push(Event::Click(phone_button(value.str_at("value"))?)),
        "mouse_down" => events.push(Event::Down(Held::Mouse(phone_button(
            value.str_at("button"),
        )?))),
        "middle_click" => events.push(Event::Click(1)),
        "double_click" => events.extend([Event::Click(0), Event::Click(0)]),
        "triple_click" => events.extend([Event::Click(0), Event::Click(0), Event::Click(0)]),
        "wheel" => {
            let ticks = value
                .int_at("value")
                .filter(|ticks| (-4..=4).contains(ticks) && *ticks != 0)
                .ok_or(invalid)? as i16;
            events.push(match value.str_at("axis") {
                None | Some("vertical") => Event::Wheel(ticks * 120),
                Some("horizontal") => Event::HorizontalWheel(ticks * 120),
                _ => return Err(invalid.into()),
            });
        }
        "xbutton" => events.push(Event::Click(match value.str_at("value") {
            Some("back") => 3,
            Some("forward") => 4,
            _ => return Err(invalid.into()),
        })),
        "key" => {
            let chord = phone_chord(value.str_at("value").ok_or(invalid)?).ok_or(invalid)?;
            events.extend(chord.iter().map(|key| Event::Down(Held::Key(*key))));
            events.extend(chord.iter().rev().map(|key| Event::Up(Held::Key(*key))));
        }
        "text" => events.push(Event::Text(
            value
                .str_at("value")
                .filter(|text| {
                    !text.is_empty()
                        && text.chars().count() <= 256
                        && !text.chars().any(char::is_control)
                })
                .ok_or(invalid)?
                .into(),
        )),
        _ => return Err(invalid.into()),
    }
    Ok(events)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use nx_proto::Proof;

    // Parameter sets and slice header from the Level 1.3 MFT fixture.
    const KEY: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0d, 0x95, 0xa0, 0x50, 0x7e, 0x84, 0, 0, 3, 0, 4, 0, 0, 3,
        0, 0x90, 0x36, 0x82, 0x21, 0x1a, 0x80, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, 0, 0, 0, 1,
        0x65, 0x88, 0x80, 0x4f,
    ];
    fn frame(payload: &[u8]) -> Frame {
        Frame {
            proof: Proof {
                session_epoch: 41,
                target_rev: 1,
                seq: 1,
            },
            sample_qpc_us: 0,
            config_rev: 2,
            is_keyframe: true,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn scaled_jpeg_keeps_the_same_touch_geometry_as_video() {
        let jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0, 8, 8, 2, 127, 3, 192, 0, 0xff, 0xd9,
        ];
        assert_eq!(jpeg_size(&jpeg), Some((960, 639)));
        let source = [1236, 823];
        let metadata = |packet: Frame| {
            let len = u32::from_be_bytes(packet.payload[..4].try_into().unwrap()) as usize;
            Json::parse_bytes(&packet.payload[4..4 + len]).unwrap()
        };
        let first = metadata(phone_packet((frame(&jpeg), source)).unwrap());
        let video =
            metadata(annex_packet(frame(KEY), source, [320, 240], AnnexMode::Baseline).unwrap());
        for field in ["size", "client"] {
            assert_eq!(first.get(field), video.get(field));
        }
    }

    #[test]
    fn hd_requires_level_31_and_checks_the_decoded_dimensions() {
        let mut key = KEY.to_vec();
        key[7] = 0x1f;
        let size = [320, 240];
        assert!(annex_packet(frame(&key), size, size, AnnexMode::Hd).is_ok());
        assert!(annex_packet(frame(KEY), size, size, AnnexMode::Hd).is_err());
        assert!(annex_packet(frame(&key), size, [1280, 720], AnnexMode::Hd).is_err());
    }

    #[test]
    #[ignore = "requires Windows Media Foundation"]
    fn native_hd_sequence() {
        use nx_win::{
            in_process::{MftEncoder, Surface},
            VideoEncoder,
        };
        let mut enc = MftEncoder::default();
        enc.h264_level(Some(31));
        enc.quality(1280, 3_000_000);
        let started = std::time::Instant::now();
        let mut n = 0;
        for seq in 1..=36 {
            let mut pixels = vec![245; 1280 * 720 * 4];
            for y in 20..700 {
                let x = (seq as usize * 13 + y / 40) % 900;
                pixels[(y * 1280 + x) * 4..(y * 1280 + x + 320) * 4].fill(32);
            }
            let surface = Surface {
                width: 1280,
                height: 720,
                sample_us: seq * 55556,
                bgra: pixels,
            };
            let proof = Proof {
                seq,
                session_epoch: 1,
                target_rev: 1,
            };
            let frame = match enc.encode(surface, proof, seq * 55556, seq == 1) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
                result => result.unwrap(),
            };
            if n == 0 {
                eprintln!(
                    "first sample {:?}",
                    &frame.payload[..24.min(frame.payload.len())]
                );
                assert!(frame.is_keyframe);
            }
            let packet = annex_packet(frame, [1280, 720], [1280, 720], AnnexMode::Hd).unwrap();
            if let Some(dir) = std::env::var_os("NX_HD_FIXTURE") {
                std::fs::write(
                    std::path::PathBuf::from(dir).join(format!("frame-{n:02}.bin")),
                    packet.payload,
                )
                .unwrap();
            }
            n += 1;
        }
        assert!(n >= 30);
        eprintln!("HD {n} frames in {:?}", started.elapsed());
    }

    #[test]
    fn negotiated_baseline_keeps_v1_exact_and_validates_parameter_sets() {
        let size = [320, 240];
        assert!(annex_packet(frame(KEY), size, size, AnnexMode::V1).is_err());
        let packet = annex_packet(frame(KEY), size, size, AnnexMode::Baseline)
            .unwrap()
            .payload;
        let len = u32::from_be_bytes(packet[..4].try_into().unwrap()) as usize;
        let meta = Json::parse_bytes(&packet[4..4 + len]).unwrap();
        assert_eq!(meta.str_at("video"), Some("annexb-v2"));
        assert_eq!(meta.str_at("codec"), Some("avc1.42C00D"));
        assert_eq!(meta.int_at("configRev"), Some(2));
        assert_eq!(&packet[4 + len..], KEY);

        let mut wrong_pps = KEY.to_vec();
        wrong_pps[33] = 0x4e;
        for bad in [frame(&KEY[..28]), frame(&wrong_pps), frame(&KEY[..36])] {
            assert!(annex_packet(bad, size, size, AnnexMode::Baseline).is_err());
        }
        assert!(annex_packet(frame(KEY), size, [352, 256], AnnexMode::Baseline).is_err());
    }

    #[test]
    fn legacy_sps_is_only_accepted_in_v1_and_wrong_baseline_level_is_rejected() {
        // Same parser fixture used by the legacy transport tests. It asserts
        // the wire contract, not whether a decoder can display the sample.
        let legacy = [
            0, 0, 0, 1, 0x27, 0x42, 0x40, 0x1f, 0x95, 0xb0, 0, 0, 0, 1, 0x28, 0xce, 0x3c, 0x80, 0,
            0, 0, 1, 0x25, 0x88,
        ];
        let size = [320, 240];
        let packet = annex_packet(frame(&legacy), size, size, AnnexMode::V1).unwrap();
        let len = u32::from_be_bytes(packet.payload[..4].try_into().unwrap()) as usize;
        let meta = Json::parse_bytes(&packet.payload[4..4 + len]).unwrap();
        assert_eq!(meta.str_at("codec"), Some("avc1.42401F"));
        assert_eq!(&packet.payload[4 + len..], legacy);
        assert!(annex_packet(frame(&legacy), size, size, AnnexMode::Baseline).is_err());
        let mut wrong_level = KEY.to_vec();
        wrong_level[7] = 0x1f; // Synthetic bad input for the validator.
        assert!(annex_packet(frame(&wrong_level), size, size, AnnexMode::Baseline).is_err());
    }

    #[test]
    fn mode_requires_explicit_browser_capability_and_preserves_old_offer() {
        if std::env::var("NX_WSS_H264").as_deref() == Ok("0") {
            return;
        }
        let parse = |text| Json::parse(text).unwrap();
        assert_eq!(
            annex_offered(&parse(r#"{"video":"annexb-v1","codec":"avc1.42401F"}"#)),
            Some(AnnexMode::V1)
        );
        assert_eq!(annex_offered(&parse(r#"{"annexV2":"avc1.42C00D"}"#)), None);
        assert_eq!(
            annex_offered(&parse(r#"{"video":"annexb-v2","codec":"avc1.42C00D"}"#)),
            None
        );
        assert_eq!(annex_offered(&parse(r#"{"annexV2":"avc1.42C01F"}"#)), None);
        assert_eq!(
            annex_offered(&parse(
                r#"{"mediaFragments":"frame-v1","annexFullHD":"avc1.42C028"}"#
            )),
            Some(AnnexMode::FullHd)
        );
        assert_eq!(
            annex_offered(&parse(
                r#"{"mediaFragments":"frame-v1","annexV2":"avc1.42C00D"}"#
            )),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_full_hd_text_frame_encodes_as_lossless_and_annex_b() {
        use nx_win::in_process::{JpegEncoder, MftEncoder, Surface};
        let [width, height] = [1920, 1080];
        let glyphs = [[31, 16, 16, 30, 16, 16, 31], [30, 17, 17, 30, 20, 18, 17]];
        let mut bgra = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let glyph = glyphs[(x / 6) % 2];
                let ink = y % 12 < 7 && x % 6 < 5 && glyph[y % 12] & (16 >> (x % 6)) != 0;
                bgra.extend(if ink {
                    [244, 196, 56, 255]
                } else {
                    [26, 26, 31, 255]
                });
            }
        }
        let surface = Surface {
            width,
            height,
            sample_us: 123_000,
            bgra,
        };
        let png = JpegEncoder::new()
            .unwrap()
            .encode_bounded(&surface, width, 1024 * 1024, true)
            .unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 1920);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 1080);

        let mut encoder = MftEncoder::default();
        encoder.h264_level(Some(40));
        encoder.quality(width, 8_000_000);
        let proof = Proof {
            seq: 1,
            session_epoch: 1,
            target_rev: 1,
        };
        let encoded = encoder.encode_surface(&surface, proof, true).unwrap();
        let packet = annex_packet(encoded, [1920, 1080], [1920, 1080], AnnexMode::FullHd).unwrap();
        assert_eq!(encoder.encoded_size(), (1920, 1080));
        assert!(packet.payload.len() > MAX_PHONE_PAYLOAD);
        eprintln!(
            "1920×1080 text raster: PNG {} B, Annex-B packet {} B",
            png.len(),
            packet.payload.len()
        );
    }
}
