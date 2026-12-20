//! Small zero-dependency JSON codec for relay records and the host registry.
use std::fmt;

const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonError {
    UnexpectedEnd,
    UnexpectedByte,
    TrailingData,
    InvalidNumber,
    InvalidString,
    InvalidEscape,
    InvalidUnicode,
    NestingTooDeep,
    UnicodeError,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnexpectedEnd => "unexpected end of JSON input",
            Self::UnexpectedByte => "unexpected JSON token",
            Self::TrailingData => "trailing data after JSON document",
            Self::InvalidNumber => "invalid JSON number",
            Self::InvalidString => "invalid JSON string",
            Self::InvalidEscape => "invalid JSON escape",
            Self::InvalidUnicode => "invalid Unicode escape",
            Self::NestingTooDeep => "JSON nesting is too deep",
            Self::UnicodeError => "JSON input is not valid UTF-8",
        })
    }
}

impl std::error::Error for JsonError {}

impl Json {
    pub fn parse(text: &str) -> Result<Self, JsonError> {
        let mut parser = Parser {
            chars: text.chars().collect(),
            position: 0,
        };
        let value = parser.value(0)?;
        parser.skip_whitespace();
        if parser.position != parser.chars.len() {
            return Err(JsonError::TrailingData);
        }
        Ok(value)
    }

    pub fn parse_bytes(raw: &[u8]) -> Result<Self, JsonError> {
        let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        let text = std::str::from_utf8(raw).map_err(|_| JsonError::UnicodeError)?;
        Self::parse(text)
    }

    pub fn parse_lossy(raw: &[u8]) -> Result<Self, JsonError> {
        Self::parse(&String::from_utf8_lossy(raw))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Self::Array(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Self::Object(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(value) => Some(*value as f64),
            Self::Float(value) if value.is_finite() => Some(*value),
            _ => None,
        }
    }

    pub fn as_integer(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            Self::Float(value)
                if value.is_finite()
                    && value.fract() == 0.0
                    && *value >= i64::MIN as f64
                    && *value <= i64::MAX as f64 =>
            {
                Some(*value as i64)
            }
            _ => None,
        }
    }

    pub fn truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(value) => *value,
            Self::Int(value) => *value != 0,
            Self::Float(value) => *value != 0.0 && !value.is_nan(),
            Self::Str(value) => !value.is_empty(),
            Self::Array(value) => !value.is_empty(),
            Self::Object(value) => !value.is_empty(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.as_object()?
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn set(&mut self, key: &str, value: Json) {
        if !matches!(self, Self::Object(_)) {
            *self = Self::Object(Vec::new());
        }
        if let Some(entries) = match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        } {
            if let Some((_, existing)) = entries.iter_mut().find(|(name, _)| name == key) {
                *existing = value;
            } else {
                entries.push((key.to_owned(), value));
            }
        }
    }

    pub fn to_compact(&self) -> String {
        let mut output = String::new();
        write_value(self, &mut output);
        output
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Self::Str(value.to_owned())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

impl From<i64> for Json {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Self {
        Self::Int(value as i64)
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Self::Int(value as i64)
    }
}

impl From<Vec<Json>> for Json {
    fn from(value: Vec<Json>) -> Self {
        Self::Array(value)
    }
}

fn escape_string(value: &str, output: &mut String) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(output, "\\u{:04x}", control as u32);
            }
            other => output.push(other),
        }
    }
    output.push('"');
}

fn write_value(value: &Json, output: &mut String) {
    match value {
        Json::Null => output.push_str("null"),
        Json::Bool(true) => output.push_str("true"),
        Json::Bool(false) => output.push_str("false"),
        Json::Int(number) => output.push_str(&number.to_string()),
        Json::Float(number) => {
            if number.fract() == 0.0 && number.is_finite() {
                output.push_str(&(*number as i64).to_string());
            } else {
                output.push_str(&number.to_string());
            }
        }
        Json::Str(text) => escape_string(text, output),
        Json::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_value(item, output);
            }
            output.push(']');
        }
        Json::Object(entries) => {
            output.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                escape_string(key, output);
                output.push(':');
                write_value(item, output);
            }
            output.push('}');
        }
    }
}

struct Parser {
    chars: Vec<char>,
    position: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn next(&mut self) -> Option<char> {
        let value = self.peek()?;
        self.position += 1;
        Some(value)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(' ' | '\n' | '\r' | '\t')) {
            self.position += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::NestingTooDeep);
        }
        self.skip_whitespace();
        match self.peek() {
            Some('n') => self.literal("null", Json::Null),
            Some('t') => self.literal("true", Json::Bool(true)),
            Some('f') => self.literal("false", Json::Bool(false)),
            Some('"') => self.string().map(Json::Str),
            Some('[') => self.array(depth),
            Some('{') => self.object(depth),
            Some('-' | '0'..='9') => self.number(),
            Some(_) => Err(JsonError::UnexpectedByte),
            None => Err(JsonError::UnexpectedEnd),
        }
    }

    fn literal(&mut self, text: &str, value: Json) -> Result<Json, JsonError> {
        for expected in text.chars() {
            if self.next() != Some(expected) {
                return Err(JsonError::UnexpectedByte);
            }
        }
        Ok(value)
    }

    fn array(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.position += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(']') {
            self.position += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.skip_whitespace();
            match self.next() {
                Some(',') => {}
                Some(']') => return Ok(Json::Array(items)),
                Some(_) => return Err(JsonError::UnexpectedByte),
                None => return Err(JsonError::UnexpectedEnd),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.position += 1;
        let mut object = Json::Object(Vec::new());
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.position += 1;
            return Ok(object);
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some('"') {
                return Err(JsonError::UnexpectedByte);
            }
            let key = self.string()?;
            self.skip_whitespace();
            if self.next() != Some(':') {
                return Err(JsonError::UnexpectedByte);
            }
            let value = self.value(depth + 1)?;
            object.set(&key, value);
            self.skip_whitespace();
            match self.next() {
                Some(',') => {}
                Some('}') => return Ok(object),
                Some(_) => return Err(JsonError::UnexpectedByte),
                None => return Err(JsonError::UnexpectedEnd),
            }
        }
    }

    fn string(&mut self) -> Result<String, JsonError> {
        if self.next() != Some('"') {
            return Err(JsonError::InvalidString);
        }
        let mut output = String::new();
        loop {
            let Some(character) = self.next() else {
                return Err(JsonError::UnexpectedEnd);
            };
            match character {
                '"' => return Ok(output),
                '\\' => match self.next() {
                    Some('"') => output.push('"'),
                    Some('\\') => output.push('\\'),
                    Some('/') => output.push('/'),
                    Some('b') => output.push('\u{08}'),
                    Some('f') => output.push('\u{0c}'),
                    Some('n') => output.push('\n'),
                    Some('r') => output.push('\r'),
                    Some('t') => output.push('\t'),
                    Some('u') => {
                        let first = self.hex4()?;
                        let scalar = if (0xD800..=0xDBFF).contains(&first) {
                            if self.next() != Some('\\') || self.next() != Some('u') {
                                return Err(JsonError::InvalidUnicode);
                            }
                            let second = self.hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&second) {
                                return Err(JsonError::InvalidUnicode);
                            }
                            0x10000
                                + ((u32::from(first) - 0xD800) << 10)
                                + (u32::from(second) - 0xDC00)
                        } else if (0xDC00..=0xDFFF).contains(&first) {
                            return Err(JsonError::InvalidUnicode);
                        } else {
                            u32::from(first)
                        };
                        let decoded = char::from_u32(scalar).ok_or(JsonError::InvalidUnicode)?;
                        output.push(decoded);
                    }
                    Some(_) => return Err(JsonError::InvalidEscape),
                    None => return Err(JsonError::UnexpectedEnd),
                },
                control if (control as u32) < 0x20 => return Err(JsonError::InvalidString),
                other => output.push(other),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, JsonError> {
        let mut value = 0u16;
        for _ in 0..4 {
            let digit = self.next().ok_or(JsonError::UnexpectedEnd)?;
            let nibble = digit.to_digit(16).ok_or(JsonError::InvalidUnicode)?;
            value = (value << 4) | nibble as u16;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.position;
        if self.peek() == Some('-') {
            self.position += 1;
        }
        match self.peek() {
            Some('0') => {
                self.position += 1;
                if matches!(self.peek(), Some('0'..='9')) {
                    return Err(JsonError::InvalidNumber);
                }
            }
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.position += 1;
                }
            }
            _ => return Err(JsonError::InvalidNumber),
        }
        let mut float = false;
        if self.peek() == Some('.') {
            float = true;
            self.position += 1;
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(JsonError::InvalidNumber);
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.position += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            float = true;
            self.position += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.position += 1;
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err(JsonError::InvalidNumber);
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.position += 1;
            }
        }
        let text: String = self.chars[start..self.position].iter().collect();
        if !float {
            if let Ok(number) = text.parse::<i64>() {
                return Ok(Json::Int(number));
            }
        }
        let number = text.parse::<f64>().map_err(|_| JsonError::InvalidNumber)?;
        if !number.is_finite() {
            return Err(JsonError::InvalidNumber);
        }
        if number.fract() == 0.0 && number >= i64::MIN as f64 && number <= i64::MAX as f64 {
            Ok(Json::Int(number as i64))
        } else {
            Ok(Json::Float(number))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_surrogates() {
        let value = Json::parse(r#"["http",1,"v2/pair","\u8bf7\u6c42",[],[],""]"#).unwrap();
        assert_eq!(value.as_array().unwrap()[3].as_str(), Some("请求"));
        assert_eq!(Json::parse("1.0").unwrap(), Json::Int(1));
        assert_eq!(Json::parse("-0").unwrap(), Json::Int(0));
        assert_eq!(Json::parse("null").unwrap().to_compact(), "null");
        assert_eq!(
            Json::Array(vec![Json::from("a\"\n"), Json::Null, Json::Int(2)]).to_compact(),
            "[\"a\\\"\\n\",null,2]"
        );
        assert!(Json::parse("1 2").is_err());
    }
}
