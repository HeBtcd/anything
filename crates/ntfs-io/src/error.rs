#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsError {
    pub operation: &'static str,
    pub code: u32,
}

impl OsError {
    pub(crate) fn new(operation: &'static str, code: u32) -> Self {
        Self { operation, code }
    }
}

#[derive(Debug)]
pub enum Error {
    Os(OsError),

    InvalidVolumePath(String),

    InvalidGuid(String),

    InvalidInput {
        operation: &'static str,
    },

    BufferTooLarge {
        operation: &'static str,
        len: usize,
    },

    TruncatedOutput {
        operation: &'static str,
        expected_at_least: usize,
        returned: usize,
    },

    MalformedOutput {
        operation: &'static str,
    },

    NoProgress {
        operation: &'static str,
    },

    LockPoisoned,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn invalid_input(operation: &'static str) -> Self {
        Self::InvalidInput { operation }
    }

    pub(crate) fn malformed(operation: &'static str) -> Self {
        Self::MalformedOutput { operation }
    }
}

impl std::fmt::Display for OsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl std::error::Error for OsError {}

impl From<OsError> for Error {
    fn from(e: OsError) -> Self {
        Error::Os(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl std::error::Error for Error {}
