//! Translation layer: parsed NTFS attributes -> core `RecordData`.
//!
//! Authority rules (per project spec):
//! - timestamps/dos-attrs: `$STANDARD_INFORMATION` is authoritative
//! - file size: unnamed `$DATA` real/initialized size is authoritative
//! - names: ALL `$FILE_NAME` attributes feed the link list; namespace
//!   dedup happens inside the index (win32-class shadows DOS 8.3 aliases)

use crate::index::RecordData;
use ntfs_parse::{
    parse_reparse_point, parse_standard_information, AttributeType, DataAttributeForm, FileRecord,
};

/// Extract the core-index-shaped view of one parsed base file record.
/// Best-effort by design: a single corrupt attribute must not lose the whole
/// record, and total failure yields a mostly-empty RecordData which the
/// independent oracle diff will surface rather than hide. Attribute-list
/// following (extension records) is the scan layer's job; this function sees
/// exactly one record's own attributes.
pub fn extract(rec: &FileRecord) -> RecordData {
    let mut out = RecordData {
        is_dir: rec.is_dir(),
        ..Default::default()
    };

    let attrs = match ntfs_parse::attributes(rec) {
        Ok(a) => a,
        Err(_) => return out,
    };

    for attr in &attrs {
        match attr.attribute_type {
            AttributeType::StandardInformation => {
                if let Some(value) = attr.resident_value() {
                    if let Ok(si) = parse_standard_information(value) {
                        out.created = si.creation_time;
                        out.modified = si.modification_time;
                        out.attrs = si.file_attributes;
                    }
                }
            }
            AttributeType::FileName => {
                if let Ok(Some(n)) = attr.file_name() {
                    out.names
                        .push((n.parent.raw, n.name_units, n.namespace_raw));
                }
            }
            AttributeType::Data if attr.name.is_none() => {
                if let Ok(Some(data)) = attr.data_attribute() {
                    out.size = match data.form {
                        DataAttributeForm::Resident { value } => value.len() as u64,
                        DataAttributeForm::NonResident { real_size, .. } => real_size,
                    };
                }
            }
            AttributeType::ReparsePoint => {
                if let Some(value) = attr.resident_value() {
                    if let Ok(rp) = parse_reparse_point(value) {
                        out.reparse_tag = rp.tag;
                    }
                }
            }
            _ => {}
        }
    }
    out
}
