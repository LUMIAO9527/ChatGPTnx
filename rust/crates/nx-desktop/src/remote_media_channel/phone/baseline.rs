use std::io::{self, ErrorKind};

struct Bits {
    bytes: Vec<u8>,
    offset: usize,
}

impl Bits {
    fn rbsp(nal: &[u8]) -> Self {
        let mut bytes = Vec::new();
        let mut zeros = 0;
        for &byte in nal.iter().skip(1) {
            if zeros == 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            bytes.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        Self { bytes, offset: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let value = *self.bytes.get(self.offset / 8)? >> (7 - self.offset % 8) & 1;
        self.offset += 1;
        Some(value.into())
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 15 {
                return None;
            }
        }
        let mut value = 1;
        for _ in 0..zeros {
            value = (value << 1) | self.bit()?;
        }
        Some(value - 1)
    }
}

fn sps(nal: &[u8], hd: bool) -> Option<(u32, [i64; 2])> {
    let mut bits = Bits::rbsp(nal);
    if bits.bytes.get(..3)? != [0x42, 0xc0, if hd { 0x1f } else { 0x0d }] {
        return None;
    }
    bits.offset = 24;
    let id = bits.ue()?;
    if id > 31 || bits.ue()? > 12 {
        return None;
    }
    match bits.ue()? {
        0 if bits.ue()? <= 12 => {}
        2 => {}
        _ => return None,
    }
    bits.ue()?; // max_num_ref_frames
    bits.bit()?; // gaps_in_frame_num_value_allowed_flag
    let width = i64::from(bits.ue()? + 1) * 16;
    let height = i64::from(bits.ue()? + 1) * 16;
    if bits.bit()? != 1 {
        return None; // progressive, 4:2:0 baseline only
    }
    bits.bit()?; // direct_8x8_inference_flag
    let (mut width, mut height) = (width, height);
    if bits.bit()? == 1 {
        width -= 2 * i64::from(bits.ue()? + bits.ue()?);
        height -= 2 * i64::from(bits.ue()? + bits.ue()?);
    }
    Some((id, [width, height]))
}

fn baseline_dimensions([width, height]: [i64; 2], hd: bool) -> bool {
    let edge = if hd { 1280 } else { 352 };
    (16..=edge).contains(&width)
        && (16..=edge).contains(&height)
        && width % 2 == 0
        && height % 2 == 0
        && ((width + 15) / 16) * ((height + 15) / 16) <= if hd { 3600 } else { 396 }
}

pub(super) fn validate(
    units: &[(u8, &[u8])],
    encoded: [i64; 2],
    key: bool,
    hd: bool,
) -> io::Result<()> {
    let invalid = ErrorKind::InvalidData;
    if !baseline_dimensions(encoded, hd)
        || units
            .iter()
            .any(|(kind, nal)| !matches!(kind, 1 | 5..=9 | 12) || nal[0] & 0x80 != 0)
    {
        return Err(invalid.into());
    }
    let mut sequence = units.iter().filter(|(kind, _)| *kind == 7);
    let mut picture = units.iter().filter(|(kind, _)| *kind == 8);
    if !key {
        if sequence.next().is_none() && picture.next().is_none() {
            return Ok(());
        }
        return Err(invalid.into());
    }
    let sps_at = units
        .iter()
        .position(|(kind, _)| *kind == 7)
        .ok_or(invalid)?;
    let pps_at = units
        .iter()
        .position(|(kind, _)| *kind == 8)
        .ok_or(invalid)?;
    let idr_at = units
        .iter()
        .position(|(kind, _)| *kind == 5)
        .ok_or(invalid)?;
    if !(sps_at < pps_at && pps_at < idr_at) {
        return Err(invalid.into());
    }
    let (sps_id, size) = sps(sequence.next().ok_or(invalid)?.1, hd).ok_or(invalid)?;
    let mut pps = Bits::rbsp(picture.next().ok_or(invalid)?.1);
    let pps_id = pps.ue().filter(|id| *id <= 255).ok_or(invalid)?;
    if size != encoded
        || pps.ue() != Some(sps_id)
        || pps.bit() != Some(0)
        || sequence.next().is_some()
        || picture.next().is_some()
    {
        return Err(invalid.into());
    }
    for (kind, nal) in units.iter().filter(|(kind, _)| matches!(kind, 1 | 5)) {
        let mut slice = Bits::rbsp(nal);
        if *kind != 5 || slice.ue().is_none() || slice.ue().is_none() || slice.ue() != Some(pps_id)
        {
            return Err(invalid.into());
        }
    }
    Ok(())
}
