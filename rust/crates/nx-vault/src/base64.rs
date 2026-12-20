//! Base64 encode/decode for the DPAPI envelope and JWT payload decoding.
use std::fmt;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base64Error {
    InvalidLength,
    InvalidCharacter,
    InvalidPadding,
}

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLength => "invalid base64 length",
            Self::InvalidCharacter => "invalid base64 character",
            Self::InvalidPadding => "invalid base64 padding",
        })
    }
}

impl std::error::Error for Base64Error {}

pub fn encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(*chunk.get(1).unwrap_or(&0));
        let third = u32::from(*chunk.get(2).unwrap_or(&0));
        let combined = (first << 16) | (second << 8) | third;
        output.push(ALPHABET[((combined >> 18) & 0x3f) as usize] as char);
        output.push(ALPHABET[((combined >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            output.push(ALPHABET[((combined >> 6) & 0x3f) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(ALPHABET[(combined & 0x3f) as usize] as char);
        } else {
            output.push('=');
        }
    }
    output
}

fn value_of(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

fn decode_with(bytes: &[u8], strict_padding: bool) -> Result<Vec<u8>, Base64Error> {
    let mut data = bytes;
    if data.len() % 4 == 1 {
        return Err(Base64Error::InvalidLength);
    }
    if strict_padding && !data.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength);
    }
    let mut padding = 0usize;
    while matches!(data.last(), Some(b'=')) {
        data = &data[..data.len() - 1];
        padding += 1;
    }
    if padding > 2 || (strict_padding && padding > 0 && !bytes.len().is_multiple_of(4)) {
        return Err(Base64Error::InvalidPadding);
    }
    if data.len() % 4 == 1 {
        return Err(Base64Error::InvalidLength);
    }
    let mut output = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for &byte in data {
        let value = value_of(byte).ok_or(Base64Error::InvalidCharacter)?;
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    let expected_padding = match data.len() % 4 {
        0 => 0,
        2 => 2,
        3 => 1,
        _ => return Err(Base64Error::InvalidLength),
    };
    if padding != 0 && padding != expected_padding {
        return Err(Base64Error::InvalidPadding);
    }
    Ok(output)
}

/// Standard alphabet, strict length and padding (`base64.b64decode(validate=True)`).
pub fn decode(text: &str) -> Result<Vec<u8>, Base64Error> {
    if !text.is_ascii() {
        return Err(Base64Error::InvalidCharacter);
    }
    decode_with(text.as_bytes(), true)
}

/// URL-safe alphabet with optional padding (JWT segments).
pub fn decode_url(text: &str) -> Result<Vec<u8>, Base64Error> {
    if !text.is_ascii() {
        return Err(Base64Error::InvalidCharacter);
    }
    decode_with(text.as_bytes(), false)
}

pub fn encode_url_nopad(bytes: &[u8]) -> String {
    encode(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}
