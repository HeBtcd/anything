use thiserror::Error;

/// A Windows OS error captured immediately after a failed API call.
///
/// `code` is the verbatim `GetLastError` value. This crate never remaps,
/// retries, or hides these errors.
#[derive(Debug, Clone, Error)]
#[error("{operation} failed with OS error {code}: {message}")]
pub struct OsError {
    pub operation: &'static str,
    pub code: u32,
    pub message: String,
}

impl OsError {
    pub(crate) fn new(operation: &'static str, code: u32) -> Self {
        let message = std::io::Error::from_raw_os_error(code as i32).to_string();
        Self {
            operation,
            code,
            message,
        }
    }
}

/// Errors returned by this crate.
#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Os(#[from] OsError),

    #[error("invalid volume path or drive letter: {0:?}")]
    InvalidVolumePath(String),

    #[error("invalid volume GUID: {0:?}")]
    InvalidGuid(String),

    #[error("invalid input for {operation}: {detail}")]
    InvalidInput {
        operation: &'static str,
        detail: String,
    },

    #[error("buffer for {operation} is too large for the Win32 API: {len} bytes")]
    BufferTooLarge {
        operation: &'static str,
        len: usize,
    },

    #[error("{operation} returned {returned} bytes, but at least {expected_at_least} bytes are required")]
    TruncatedOutput {
        operation: &'static str,
        expected_at_least: usize,
        returned: usize,
    },

    #[error("{operation} returned malformed output: {detail}")]
    MalformedOutput {
        operation: &'static str,
        detail: String,
    },

    #[error("{operation} did not advance its continuation token")]
    NoProgress { operation: &'static str },

    #[error("the positional-read mutex is poisoned")]
    LockPoisoned,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn invalid_input(operation: &'static str, detail: impl Into<String>) -> Self {
        Self::InvalidInput {
            operation,
            detail: detail.into(),
        }
    }

    pub(crate) fn malformed(operation: &'static str, detail: impl Into<String>) -> Self {
        Self::MalformedOutput {
            operation,
            detail: detail.into(),
        }
    }
}
