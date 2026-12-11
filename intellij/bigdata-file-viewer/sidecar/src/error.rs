//! Error type shared by all readers. `kind()` is the wire kind sent to the plugin.

use std::fmt;

/// Why a file or request could not be served. Each variant maps to one wire
/// kind (see [`ViewerError::kind`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerError {
    /// The file is damaged, or its structure is beyond a limit (for example
    /// nested too deeply). Carries a readable reason.
    Corrupt(String),
    /// The file uses a compression codec this build does not include.
    UnsupportedCodec(String),
    /// The file has no rows.
    Empty,
    /// The file could not be read, or the request was malformed.
    Io(String),
    /// The request was cancelled before it finished.
    Cancelled,
}

impl ViewerError {
    /// The kind string the plugin receives in an error reply.
    pub fn kind(&self) -> &'static str {
        match self {
            ViewerError::Corrupt(_) => "corrupt",
            ViewerError::UnsupportedCodec(_) => "unsupported_codec",
            ViewerError::Empty => "empty",
            ViewerError::Io(_) => "io",
            ViewerError::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for ViewerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ViewerError::Corrupt(m) => write!(f, "corrupt file: {m}"),
            ViewerError::UnsupportedCodec(m) => write!(f, "unsupported codec: {m}"),
            ViewerError::Empty => write!(f, "file has no rows"),
            ViewerError::Io(m) => write!(f, "io error: {m}"),
            ViewerError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for ViewerError {}
