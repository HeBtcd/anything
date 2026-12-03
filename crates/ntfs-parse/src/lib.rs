#![forbid(unsafe_code)]

pub mod attribute_types;
pub mod boot;
pub mod data_runs;
pub mod error;
pub mod file_record;
pub mod fuzz;
mod read;
pub mod time;
pub mod upcase;
pub mod usn;

pub use attribute_types::{
    data_attributes, file_names, parse_attribute_list_entries, parse_file_name,
    parse_mount_point_target, parse_reparse_point, parse_standard_information,
    parse_symlink_target, unnamed_data_size, AttributeListEntry, AttributeListPayload,
    DataAttribute, DataAttributeForm, FileNameAttribute, FileNameNamespace, ReparsePoint,
    ReparseTarget, ReparseTargetKind, StandardInformation, IO_REPARSE_TAG_MOUNT_POINT,
    IO_REPARSE_TAG_SYMLINK,
};
pub use boot::BootSector;
pub use error::{ParseError, Result};
pub use file_record::{
    attributes, for_each_attribute, Attribute, AttributeForm, AttributeType, FileRecord,
    FileRecordMagic, FileReference, NonResidentAttribute, ResidentAttribute, SectorFixupStatus,
    UPDATE_SEQUENCE_STRIDE,
};
pub use time::{
    filetime_to_ntfs_time, ntfs_time_to_filetime, ntfs_time_to_unix_nanos, ntfs_time_to_unix_parts,
    unix_nanos_to_ntfs_time, NTFS_UNIX_EPOCH_DIFFERENCE,
};
pub use upcase::{upcase, UpCaseTable, UPCASE_BYTE_LEN, UPCASE_ENTRY_COUNT};
