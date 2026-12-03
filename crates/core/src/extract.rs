use crate::index::RecordData;
use anything_ntfs_parse::{
    parse_reparse_point, parse_standard_information, AttributeType, DataAttributeForm, FileRecord,
};

pub fn extract(rec: &FileRecord) -> RecordData {
    let mut out = RecordData {
        is_dir: rec.is_dir(),
        ..Default::default()
    };

    let attrs = match anything_ntfs_parse::attributes(rec) {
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
