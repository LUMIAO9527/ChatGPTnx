//! Minimal RFC 1951 inflater for the single-file official Codex archives.
//! Kept in-crate so the desktop has no extra archive dependency at runtime.

pub(super) struct InflateError;

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bits: 0,
            count: 0,
        }
    }

    fn read(&mut self, n: u32) -> Result<u32, InflateError> {
        if n == 0 {
            return Ok(0);
        }
        while self.count < n {
            if self.pos >= self.data.len() {
                return Err(InflateError);
            }
            self.bits |= u32::from(self.data[self.pos]) << self.count;
            self.pos += 1;
            self.count += 8;
        }
        let value = self.bits & ((1u32 << n) - 1);
        self.bits >>= n;
        self.count -= n;
        Ok(value)
    }

    fn align(&mut self) {
        self.bits = 0;
        self.count = 0;
    }
}

struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, InflateError> {
        let mut count = [0u16; 16];
        for &length in lengths {
            if length > 15 {
                return Err(InflateError);
            }
            count[length as usize] += 1;
        }
        let mut left: i32 = 1;
        for length in 1..=15 {
            left <<= 1;
            let used = count[length] as i32;
            if used > left {
                return Err(InflateError);
            }
            left -= used;
        }
        let total = lengths.iter().filter(|&&length| length != 0).count();
        let mut symbol = vec![0u16; total];
        let mut offsets = [0usize; 16];
        for length in 1..15 {
            offsets[length + 1] = offsets[length] + count[length] as usize;
        }
        for (value, &length) in lengths.iter().enumerate() {
            if length != 0 {
                let index = offsets[length as usize];
                symbol[index] = value as u16;
                offsets[length as usize] += 1;
            }
        }
        Ok(Self { count, symbol })
    }

    fn decode(&self, bits: &mut Bits) -> Result<u16, InflateError> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for length in 1..=15 {
            code |= bits.read(1)? as i32;
            let count = self.count[length] as i32;
            if code - count < first {
                let position = index + (code - first) as usize;
                return self.symbol.get(position).copied().ok_or(InflateError);
            }
            index += count as usize;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(InflateError)
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn decode_block(
    bits: &mut Bits,
    out: &mut Vec<u8>,
    limit: usize,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), InflateError> {
    loop {
        let symbol = lit.decode(bits)?;
        if symbol < 256 {
            if out.len() >= limit {
                return Err(InflateError);
            }
            out.push(symbol as u8);
        } else if symbol == 256 {
            return Ok(());
        } else if symbol <= 285 {
            let index = (symbol - 257) as usize;
            let length =
                LENGTH_BASE[index] as usize + bits.read(u32::from(LENGTH_EXTRA[index]))? as usize;
            let distance_symbol = dist.decode(bits)? as usize;
            if distance_symbol >= 30 {
                return Err(InflateError);
            }
            let distance = DIST_BASE[distance_symbol] as usize
                + bits.read(u32::from(DIST_EXTRA[distance_symbol]))? as usize;
            if distance == 0
                || distance > out.len()
                || out.len().checked_add(length).is_none_or(|end| end > limit)
            {
                return Err(InflateError);
            }
            for _ in 0..length {
                let byte = out[out.len() - distance];
                out.push(byte);
            }
        } else {
            return Err(InflateError);
        }
    }
}

/// Inflate one raw DEFLATE stream, returning the bytes and the consumed
/// input byte count. `limit` bounds the decompressed output.
pub(super) fn inflate(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize), InflateError> {
    let mut bits = Bits::new(data);
    let mut out = Vec::new();
    loop {
        let last = bits.read(1)? != 0;
        let kind = bits.read(2)?;
        match kind {
            0 => {
                bits.align();
                let pos = bits.pos;
                if pos + 4 > data.len() {
                    return Err(InflateError);
                }
                let length = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
                let inverse = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
                if length as u16 != !inverse {
                    return Err(InflateError);
                }
                let start = pos + 4;
                let end = start.checked_add(length).ok_or(InflateError)?;
                if end > data.len()
                    || out
                        .len()
                        .checked_add(length)
                        .is_none_or(|size| size > limit)
                {
                    return Err(InflateError);
                }
                out.extend_from_slice(&data[start..end]);
                bits.pos = end;
                bits.bits = 0;
                bits.count = 0;
            }
            1 => {
                let mut lengths = [0u8; 288];
                lengths[..144].fill(8);
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                lengths[280..].fill(8);
                let lit = Huffman::new(&lengths)?;
                let dist = Huffman::new(&[5u8; 32])?;
                decode_block(&mut bits, &mut out, limit, &lit, &dist)?;
            }
            2 => {
                let hlit = bits.read(5)? as usize + 257;
                let hdist = bits.read(5)? as usize + 1;
                let hclen = bits.read(4)? as usize + 4;
                if hlit > 286 || hdist > 32 {
                    return Err(InflateError);
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut lengths = [0u8; 19];
                for &slot in &ORDER[..hclen] {
                    lengths[slot] = bits.read(3)? as u8;
                }
                let tree = Huffman::new(&lengths)?;
                let total = hlit + hdist;
                let mut code_lengths = Vec::with_capacity(total);
                while code_lengths.len() < total {
                    match tree.decode(&mut bits)? {
                        value @ 0..=15 => code_lengths.push(value as u8),
                        16 => {
                            let previous = *code_lengths.last().ok_or(InflateError)?;
                            let repeat = bits.read(2)? as usize + 3;
                            if code_lengths.len() + repeat > total {
                                return Err(InflateError);
                            }
                            code_lengths.extend(std::iter::repeat(previous).take(repeat));
                        }
                        17 => {
                            let repeat = bits.read(3)? as usize + 3;
                            if code_lengths.len() + repeat > total {
                                return Err(InflateError);
                            }
                            code_lengths.extend(std::iter::repeat(0).take(repeat));
                        }
                        18 => {
                            let repeat = bits.read(7)? as usize + 11;
                            if code_lengths.len() + repeat > total {
                                return Err(InflateError);
                            }
                            code_lengths.extend(std::iter::repeat(0).take(repeat));
                        }
                        _ => return Err(InflateError),
                    }
                }
                // The end-of-block symbol must be present in the literal tree.
                if code_lengths[256] == 0 {
                    return Err(InflateError);
                }
                let lit = Huffman::new(&code_lengths[..hlit])?;
                let dist = Huffman::new(&code_lengths[hlit..])?;
                decode_block(&mut bits, &mut out, limit, &lit, &dist)?;
            }
            _ => return Err(InflateError),
        }
        if last {
            break;
        }
    }
    Ok((out, bits.pos))
}
