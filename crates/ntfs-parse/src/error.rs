pub type Result<T> = core::result::Result<T, ParseError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Truncated {
        offset: usize,
        needed: usize,
        available: usize,
    },

    InvalidOemId,

    InvalidBytesPerSector(u16),

    InvalidSectorsPerCluster(u8),

    InvalidBootField,

    InvalidSize,

    InvalidFileRecordMagic([u8; 4]),

    InvalidUsa,

    InvalidFileRecord,

    InvalidAttribute {
        offset: usize,
    },

    InvalidAttributePayload,

    InvalidDataRun {
        offset: usize,
    },

    InvalidUsnRecord {
        offset: usize,
    },

    InvalidReparsePoint,

    InvalidUpcaseLength {
        length: usize,
        expected: usize,
    },

    IntegerOverflow,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl std::error::Error for ParseError {}
