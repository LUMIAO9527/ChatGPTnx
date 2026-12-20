use std::fmt;

/// Errors are safe to display: no stored secret or raw OS diagnostic is kept.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(crate::json::JsonError),
    Credential(&'static str),
    Invalid(&'static str),
    Unsupported(&'static str),
}

impl Error {
    pub fn credential(message: &'static str) -> Self {
        Self::Credential(message)
    }

    pub fn invalid(message: &'static str) -> Self {
        Self::Invalid(message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Json(error) => write!(f, "{error}"),
            Self::Credential(message) | Self::Invalid(message) | Self::Unsupported(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<crate::json::JsonError> for Error {
    fn from(error: crate::json::JsonError) -> Self {
        Self::Json(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
