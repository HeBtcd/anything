use crate::error::{ParseError, Result};

pub const UPCASE_ENTRY_COUNT: usize = 65_536;
pub const UPCASE_BYTE_LEN: usize = UPCASE_ENTRY_COUNT * 2;

/// NTFS $UpCase table: one little-endian u16 mapping per UTF-16 code unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpCaseTable {
    entries: Vec<u16>,
}

impl UpCaseTable {
    /// Parse the first 131072 bytes of a $UpCase $DATA payload. Extra trailing
    /// bytes are ignored because some capture pipelines preserve stream slack.
    pub fn parse(input: &[u8]) -> Result<UpCaseTable> {
        if input.len() < UPCASE_BYTE_LEN {
            return Err(ParseError::InvalidUpcaseLength {
                length: input.len(),
                expected: UPCASE_BYTE_LEN,
            });
        }
        let mut entries = Vec::with_capacity(UPCASE_ENTRY_COUNT);
        if let Some(bytes) = input.get(..UPCASE_BYTE_LEN) {
            for pair in bytes.as_chunks::<2>().0 {
                entries.push(u16::from_le_bytes(*pair));
            }
        }
        Ok(UpCaseTable { entries })
    }

    /// Map one UTF-16 code unit. The table itself is authoritative; this
    /// function deliberately performs no locale or Unicode fallback.
    pub fn map_unit(&self, unit: u16) -> u16 {
        self.entries.get(usize::from(unit)).copied().unwrap_or(unit)
    }

    /// Upcase a slice of UTF-16 code units code-unit by code-unit. This is the
    /// correct operation for NTFS names, including surrogate code units.
    pub fn upcase_units(&self, units: &[u16]) -> Vec<u16> {
        units
            .iter()
            .copied()
            .map(|unit| self.map_unit(unit))
            .collect()
    }

    pub fn entries(&self) -> &[u16] {
        &self.entries
    }
}

/// Convert a Rust UTF-8 string to UTF-16 and upcase every code unit using the
/// volume table. No locale-sensitive Unicode case conversion is performed.
pub fn upcase(table: &UpCaseTable, s: &str) -> Vec<u16> {
    s.encode_utf16().map(|unit| table.map_unit(unit)).collect()
}
