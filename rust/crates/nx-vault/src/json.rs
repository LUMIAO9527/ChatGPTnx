//! Zero-dependency JSON compatible with serde_json documents.
//!
//! Objects keep insertion order so reading and rewriting a fixture stays
//! deterministic. Duplicate keys resolve to the last value, matching Python's
//! `json.loads` and `serde_json::Value` maps.
use std::fmt;

const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone, Default)]
pub enum Json {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl PartialEq for Json {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left == right,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Array(left), Self::Array(right)) => left == right,
            (Self::Object(left), Self::Object(right)) => {
                left.len() == right.len()
                    && left.iter().all(|(key, value)| {
                        right
                            .iter()
                            .find(|(other_key, _)| other_key == key)
                            .is_some_and(|(_, other_value)| other_value == value)
                    })
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonError {
    UnexpectedEnd,
    UnexpectedByte,
    TrailingData,
    InvalidNumber,
    NonFiniteNumber,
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
            Self::NonFiniteNumber => "non-finite JSON number",
            Self::InvalidString => "invalid JSON string",
            Self::InvalidEscape => "invalid JSON escape",
            Self::InvalidUnicode => "invalid Unicode escape",
            Self::NestingTooDeep => "JSON nesting is too deep",
            Self::UnicodeError => "JSON input is not valid UTF-8",
        })
    }
}

impl std::error::Error for JsonError {}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for Json {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<i32> for Json {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Self::Float(value as f64)
    }
}

impl From<f64> for Json {
    fn from(value: f64) -> Self {
        Self::Float(value)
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

impl From<&String> for Json {
    fn from(value: &String) -> Self {
        Self::Str(value.clone())
    }
}

impl From<Vec<Json>> for Json {
    fn from(value: Vec<Json>) -> Self {
        Self::Array(value)
    }
}

impl From<Option<String>> for Json {
    fn from(value: Option<String>) -> Self {
        value.map(Self::Str).unwrap_or(Self::Null)
    }
}

impl Json {
    pub fn parse(text: &str) -> Result<Json, JsonError> {
        parse(text)
    }

    pub fn parse_bytes(raw: &[u8]) -> Result<Json, JsonError> {
        parse_bytes(raw)
    }

    pub fn object<I, K>(entries: I) -> Self
    where
        I: IntoIterator<Item = (K, Json)>,
        K: Into<String>,
    {
        let mut object = Self::Object(Vec::new());
        for (key, value) in entries {
            object.set(&key.into(), value);
        }
        object
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// Python `number()` semantics: an int or a finite float, never a bool.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Int(value) => Some(*value as f64),
            Self::Float(value) if value.is_finite() => Some(*value),
            _ => None,
        }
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

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Json>> {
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

    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, Json)>> {
        match self {
            Self::Object(value) => Some(value),
            _ => None,
        }
    }

    /// Python truthiness for values persisted in continuation rows.
    pub fn truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(value) => *value,
            Self::Int(value) => *value != 0,
            Self::Float(value) => *value != 0.0,
            Self::Str(value) => !value.is_empty(),
            Self::Array(value) => !value.is_empty(),
            Self::Object(value) => !value.is_empty(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        let entries = self.as_object()?;
        entries
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        let entries = self.as_object_mut()?;
        entries
            .iter_mut()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn get_path(&self, path: &[&str]) -> Option<&Json> {
        let mut current = self;
        for key in path {
            current = current.get(key)?;
        }
        Some(current)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn set(&mut self, key: &str, value: Json) {
        if !matches!(self, Self::Object(_)) {
            *self = Self::Object(Vec::new());
        }
        if let Some(entries) = self.as_object_mut() {
            if let Some((_, existing)) = entries.iter_mut().find(|(name, _)| name == key) {
                *existing = value;
            } else {
                entries.push((key.to_owned(), value));
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        let entries = self.as_object_mut()?;
        let position = entries.iter().position(|(name, _)| name == key)?;
        Some(entries.remove(position).1)
    }

    pub fn str_at(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Json::as_str)
    }

    pub fn string_or(&self, key: &str, default: &str) -> String {
        self.str_at(key).unwrap_or(default).to_owned()
    }

    pub fn number_at(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Json::as_number)
    }

    pub fn int_at(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Json::as_i64)
    }

    pub fn bool_at(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Json::as_bool)
    }

    pub fn to_compact(&self) -> Result<String, JsonError> {
        let mut output = String::new();
        write_value(self, &mut output, None, 0)?;
        Ok(output)
    }

    pub fn to_pretty(&self) -> Result<String, JsonError> {
        let mut output = String::new();
        write_value(self, &mut output, Some(2), 0)?;
        Ok(output)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, JsonError> {
        Ok(self.to_compact()?.into_bytes())
    }
}

fn escape_string(value: &str, output: &mut String) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            control if (control as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(output, "\\u{:04x}", control as u32);
            }
            other => output.push(other),
        }
    }
    output.push('"');
}

fn write_newline(output: &mut String, indent: Option<usize>, depth: usize) {
    if let Some(width) = indent {
        output.push('\n');
        for _ in 0..(width * depth) {
            output.push(' ');
        }
    }
}

fn write_value(
    value: &Json,
    output: &mut String,
    indent: Option<usize>,
    depth: usize,
) -> Result<(), JsonError> {
    match value {
        Json::Null => output.push_str("null"),
        Json::Bool(true) => output.push_str("true"),
        Json::Bool(false) => output.push_str("false"),
        Json::Int(number) => output.push_str(&number.to_string()),
        Json::Float(number) => {
            if !number.is_finite() {
                return Err(JsonError::NonFiniteNumber);
            }
            let mut text = number.to_string();
            if !text.contains(['.', 'e', 'E']) {
                text.push_str(".0");
            }
            output.push_str(&text);
        }
        Json::Str(text) => escape_string(text, output),
        Json::Array(items) => {
            if items.is_empty() {
                output.push_str("[]");
                return Ok(());
            }
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_newline(output, indent, depth + 1);
                write_value(item, output, indent, depth + 1)?;
            }
            write_newline(output, indent, depth);
            output.push(']');
        }
        Json::Object(entries) => {
            if entries.is_empty() {
                output.push_str("{}");
                return Ok(());
            }
            output.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_newline(output, indent, depth + 1);
                escape_string(key, output);
                output.push(':');
                if indent.is_some() {
                    output.push(' ');
                }
                write_value(item, output, indent, depth + 1)?;
            }
            write_newline(output, indent, depth);
            output.push('}');
        }
    }
    Ok(())
}

struct Parser {
    chars: Vec<char>,
    position: usize,
    exact_decimals: bool,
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
        if self.exact_decimals {
            return Ok(Json::Str(text));
        }
        let number = text.parse::<f64>().map_err(|_| JsonError::InvalidNumber)?;
        if !number.is_finite() {
            return Err(JsonError::NonFiniteNumber);
        }
        Ok(Json::Float(number))
    }
}

pub fn parse(text: &str) -> Result<Json, JsonError> {
    parse_with_decimal_mode(text, false)
}

fn parse_with_decimal_mode(text: &str, exact_decimals: bool) -> Result<Json, JsonError> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        position: 0,
        exact_decimals,
    };
    let value = parser.value(0)?;
    parser.skip_whitespace();
    if parser.position != parser.chars.len() {
        return Err(JsonError::TrailingData);
    }
    Ok(value)
}

pub fn parse_bytes(raw: &[u8]) -> Result<Json, JsonError> {
    let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let text = std::str::from_utf8(raw).map_err(|_| JsonError::UnicodeError)?;
    parse(text)
}

/// Keep fractional numbers and integers outside the i64 range as their exact
/// wire text. Useful when a consumer parses decimal amounts into fixed point.
pub fn parse_bytes_with_exact_decimals(raw: &[u8]) -> Result<Json, JsonError> {
    let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let text = std::str::from_utf8(raw).map_err(|_| JsonError::UnicodeError)?;
    parse_with_decimal_mode(text, true)
}
