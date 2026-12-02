//! Fuzz-entry helpers. These functions contain no parsing logic of their own;
//! they simply fan one byte input into every total parser and force decoded
//! values to be materialized.
//!
//! A future cargo-fuzz target can be one line:
//! `let _ = ntfs_parse::fuzz::parse_all(data);`
//! or, for structured generation:
//! `let _ = ntfs_parse::fuzz::parse_structured(&input);`

use arbitrary::Arbitrary;

use crate::boot::BootSector;
use crate::data_runs;
use crate::file_record::{attributes, FileRecord};
use crate::upcase::{upcase, UpCaseTable};
use crate::usn;

/// Structured input useful for `cargo-fuzz` with the `arbitrary` crate.
#[derive(Debug, Clone, Arbitrary)]
pub struct FuzzInput {
    pub boot_sector: Vec<u8>,
    pub file_record: Vec<u8>,
    pub data_runs: Vec<u8>,
    pub usn_records: Vec<u8>,
    pub upcase_payload: Vec<u8>,
    pub apply_fixup: bool,
}

/// Exercise every parser over one raw byte slice and return a small checksum
/// of how much was decoded. The return value exists so fuzzers and tests do not
/// optimize all parsing away; it has no semantic meaning.
pub fn parse_all(data: &[u8]) -> usize {
    let mut decoded = 0usize;

    if BootSector::parse(data).is_ok() {
        decoded = decoded.saturating_add(1);
    }

    for apply_fixup in [true, false] {
        if let Ok(record) = FileRecord::parse(data, apply_fixup) {
            decoded = decoded.saturating_add(record.data().len());
            if let Ok(attrs) = attributes(&record) {
                decoded = decoded.saturating_add(attrs.len());
                for attr in attrs {
                    if let Ok(Some(value)) = attr.standard_information() {
                        decoded = decoded.saturating_add(value.file_attributes as usize);
                    }
                    if let Ok(Some(value)) = attr.file_name() {
                        decoded = decoded.saturating_add(value.name_units.len());
                    }
                    if let Ok(Some(value)) = attr.attribute_list() {
                        match value {
                            crate::attribute_types::AttributeListPayload::Resident(entries) => {
                                decoded = decoded.saturating_add(entries.len());
                            }
                            crate::attribute_types::AttributeListPayload::NonResident {
                                data_runs,
                            } => {
                                decoded = decoded.saturating_add(data_runs.len());
                            }
                        }
                    }
                    if let Ok(Some(value)) = attr.data_attribute() {
                        decoded = decoded.saturating_add(
                            usize::try_from(value.authoritative_size()).unwrap_or(usize::MAX),
                        );
                    }
                    if let Ok(Some(value)) = attr.reparse_point() {
                        decoded = decoded.saturating_add(value.data.len());
                    }
                }
            }
        }
    }

    if let Ok(runs) = data_runs::decode(data) {
        decoded = decoded.saturating_add(runs.len());
    }

    for item in usn::iterate(data) {
        match item {
            Ok(record) => {
                decoded = decoded
                    .saturating_add(usize::try_from(record.record_length()).unwrap_or(usize::MAX));
            }
            Err(_) => {
                decoded = decoded.saturating_add(1);
            }
        }
    }

    if let Ok(table) = UpCaseTable::parse(data) {
        decoded = decoded.saturating_add(upcase(&table, "AaZz").len());
    }

    decoded
}

/// Exercise parsers using structured arbitrary input.
pub fn parse_structured(input: &FuzzInput) -> usize {
    let mut decoded = 0usize;
    decoded = decoded.saturating_add(parse_all(&input.boot_sector));
    decoded = decoded.saturating_add(parse_all(&input.file_record));
    decoded = decoded.saturating_add(parse_all(&input.data_runs));
    decoded = decoded.saturating_add(parse_all(&input.usn_records));
    decoded = decoded.saturating_add(parse_all(&input.upcase_payload));
    if input.apply_fixup {
        decoded = decoded.saturating_add(1);
    }
    decoded
}
