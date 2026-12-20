use std::fmt;

/// Errors are safe to display: no stored secret or raw OS diagnostic is kept.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(crate::json::JsonError),
    Credential(&'static str),
    Invalid(&'static str),
    Unsupported(&'static str),
    /// The replacement was already committed to disk, but tightening the
    /// parent directory ACL afterwards failed. Callers must treat the new
    /// bytes as live and must not report a failed write or roll back.
    CommittedAcl(&'static str),
}

impl Error {
    pub fn credential(message: &'static str) -> Self {
        Self::Credential(message)
    }

    pub fn invalid(message: &'static str) -> Self {
        Self::Invalid(message)
    }

    /// True when the write was committed before this error occurred.
    pub fn is_committed(&self) -> bool {
        matches!(self, Self::CommittedAcl(_))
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
            Self::CommittedAcl(message) => write!(
                f,
                "Write committed but parent directory permissions were not restricted: {message}"
            ),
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
