use std::io::{self, ErrorKind};

use nx_proto::Frame;
use nx_vault::json::Json;

use crate::remote_input::{Event, Held};

const ANNEX_PROTOCOL: &str = "annexb-v1";
const ANNEX_CODEC: &str = "avc1.42401F";
const MAX_PHONE_PAYLOAD: usize = 262_144 - 16;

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

pub(crate) fn annex_offered(hello: &Json) -> bool {
    hello.str_at("video") == Some(ANNEX_PROTOCOL)
        && hello.str_at("codec") == Some(ANNEX_CODEC)
        && std::env::var("NX_WSS_H264").as_deref() != Ok("0")
}

pub(super) fn phone_packet(frame: Frame) -> io::Result<Frame> {
    let (width, height) = jpeg_size(&frame.payload).ok_or(ErrorKind::InvalidData)?;
    encode_phone_packet(frame, [width.into(), height.into()], None)
}

fn encode_phone_packet(
    mut frame: Frame,
    size: [i64; 2],
    encoded: Option<[i64; 2]>,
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
        ("confirm", Json::Bool(false)),
        ("overlay", Json::Bool(false)),
        ("timestamp", Json::Int(frame.sample_qpc_us as i64)),
    ]);
    if let Some(encoded) = encoded {
        meta.set("version", Json::Int(2));
        meta.set("video", Json::from(ANNEX_PROTOCOL));
        meta.set("codec", Json::from(ANNEX_CODEC));
        meta.set("key", Json::Bool(frame.is_keyframe));
        meta.set("encoded", array(&encoded));
        meta.set("contentRect", array(&[0, 0, encoded[0], encoded[1]]));
    }
    let meta = meta.to_bytes().map_err(io::Error::other)?;
    let len = 4 + meta.len() + frame.payload.len();
    if len > MAX_PHONE_PAYLOAD {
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
    mut frame: Frame,
    size: [i64; 2],
    encoded: [i64; 2],
) -> io::Result<Frame> {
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
                .any(|(kind, unit)| *kind == 7 && unit.get(1..4) == Some(&[0x42, 0x40, 0x1f]))
                || !units.iter().any(|(kind, _)| *kind == 8)))
    {
        return Err(ErrorKind::Unsupported.into());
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
    encode_phone_packet(frame, size, Some(encoded))
}

pub(super) fn phone_button(value: Option<&str>) -> io::Result<u8> {
    match value {
        Some("left") => Ok(0),
        Some("right") => Ok(2),
        Some("middle") => Ok(1),
        _ => Err(ErrorKind::InvalidData.into()),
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
            let chord: &[u16] = match value.str_at("value").ok_or(invalid)? {
                "Enter" => &[13],
                "Esc" => &[27],
                "Tab" => &[9],
                "Backspace" => &[8],
                "Delete" => &[46],
                "Home" => &[36],
                "End" => &[35],
                "PageUp" => &[33],
                "PageDown" => &[34],
                "ArrowLeft" => &[37],
                "ArrowUp" => &[38],
                "ArrowRight" => &[39],
                "ArrowDown" => &[40],
                "Alt+Tab" => &[18, 9],
                "Ctrl+C" => &[17, 67],
                "Ctrl+V" => &[17, 86],
                "Ctrl+Z" => &[17, 90],
                "Ctrl+Y" => &[17, 89],
                "Ctrl+A" => &[17, 65],
                "Ctrl+S" => &[17, 83],
                "Ctrl+X" => &[17, 88],
                _ => return Err(invalid.into()),
            };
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
