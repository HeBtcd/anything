use thiserror::Error;

/// Result type used by all parsers in this crate.
pub type Result<T> = core::result::Result<T, ParseError>;

/// Errors produced while decoding NTFS on-disk structures.
///
/// The offsets are relative to the input slice passed to the parser unless the
/// variant documentation says otherwise. Error strings are stable enough for
/// tests, but programmatic consumers should match on variants rather than on
/// display text.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error(
        "truncated {context}: need {needed} bytes at offset {offset}, input has {available} bytes"
    )]
    Truncated {
        context: &'static str,
        offset: usize,
        needed: usize,
        available: usize,
    },

    #[error("invalid NTFS boot sector OEM id")]
    InvalidOemId,

    #[error("invalid bytes-per-sector value {0}")]
    InvalidBytesPerSector(u16),

    #[error("invalid sectors-per-cluster value {0}")]
    InvalidSectorsPerCluster(u8),

    #[error("invalid NTFS boot field: {0}")]
    InvalidBootField(&'static str),

    #[error("invalid cluster size or derived record size: {0}")]
    InvalidSize(&'static str),

    #[error("invalid file record magic {0:02x?}")]
    InvalidFileRecordMagic([u8; 4]),

    #[error("invalid update sequence array: {0}")]
    InvalidUsa(&'static str),

    #[error("invalid file record layout: {0}")]
    InvalidFileRecord(&'static str),

    #[error("invalid attribute at offset {offset}: {reason}")]
    InvalidAttribute { offset: usize, reason: &'static str },

    #[error("invalid attribute payload: {0}")]
    InvalidAttributePayload(&'static str),

    #[error("invalid data run at byte offset {offset}: {reason}")]
    InvalidDataRun { offset: usize, reason: &'static str },

    #[error("invalid USN record at byte offset {offset}: {reason}")]
    InvalidUsnRecord { offset: usize, reason: &'static str },

    #[error("invalid reparse point payload: {0}")]
    InvalidReparsePoint(&'static str),

    #[error("invalid $UpCase payload length {length}; expected at least {expected} bytes")]
    InvalidUpcaseLength { length: usize, expected: usize },

    #[error("integer overflow while computing {0}")]
    IntegerOverflow(&'static str),
}
