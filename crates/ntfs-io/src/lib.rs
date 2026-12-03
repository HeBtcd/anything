mod error;
mod ffi;
mod guid;
mod usn;
mod volume;

pub use error::{Error, OsError, Result};
pub use guid::{volume_guid, volume_guid_path, Uuid};
pub use usn::{
    raw_record_version, EnumUsnBatchIterator, EnumUsnOptions, EnumUsnRecordIterator,
    FlattenedUsnRecordIterator, ReadUsnOptions, UsnBatch, UsnJournal, UsnJournalData,
    UsnReadBatchIterator, UsnReadRecordIterator, UsnRecordBytes, UsnRecordSlices,
};
pub use volume::{
    fsctl_get_ntfs_file_record, fsctl_get_ntfs_file_record_detailed, query_ntfs_volume_data,
    NtfsFileRecord, NtfsVolumeData, Volume,
};
