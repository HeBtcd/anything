use crate::error::{ParseError, Result};

pub const UPCASE_ENTRY_COUNT: usize = 65_536;
pub const UPCASE_BYTE_LEN: usize = UPCASE_ENTRY_COUNT * 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpCaseTable {
    entries: Vec<u16>,
}

impl UpCaseTable {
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

    pub fn map_unit(&self, unit: u16) -> u16 {
        self.entries.get(usize::from(unit)).copied().unwrap_or(unit)
    }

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

pub fn upcase(table: &UpCaseTable, s: &str) -> Vec<u16> {
    s.encode_utf16().map(|unit| table.map_unit(unit)).collect()
}
