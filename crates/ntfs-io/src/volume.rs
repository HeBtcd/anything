use std::sync::Mutex;

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, SetFilePointerEx, FILE_ATTRIBUTE_NORMAL, FILE_BEGIN, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::error::{Error, Result};
use crate::ffi::{
    device_io_control_once, last_os_error, read_i64_le, read_u32_le, read_u64_le, wide_null,
    NtfsFileRecordInputBuffer, NtfsFileRecordOutputBuffer, NtfsVolumeDataBuffer,
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_GET_NTFS_VOLUME_DATA,
};

/// NTFS volume geometry returned by `FSCTL_GET_NTFS_VOLUME_DATA`.
///
/// The layout corresponds to the 96-byte `NTFS_VOLUME_DATA_BUFFER` in
/// `winioctl.h`. Count-like `LARGE_INTEGER` fields are exposed as u64 bit
/// patterns; LCN fields remain signed because NTFS uses signed LCN values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtfsVolumeData {
    pub volume_serial_number: u64,
    pub number_sectors: u64,
    pub total_clusters: u64,
    pub free_clusters: u64,
    pub total_reserved: u64,
    pub bytes_per_sector: u32,
    pub bytes_per_cluster: u32,
    pub bytes_per_file_record_segment: u32,
    pub clusters_per_file_record_segment: u32,
    pub mft_valid_data_length: u64,
    pub mft_start_lcn: i64,
    pub mft2_start_lcn: i64,
    pub mft_zone_start: i64,
    pub mft_zone_end: i64,
    pub bytes_returned: usize,
}

/// A file record returned by `FSCTL_GET_NTFS_FILE_RECORD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtfsFileRecord {
    /// The file reference number requested by the caller.
    pub requested_file_reference_number: u64,
    /// The in-use file reference number actually selected by NTFS. It can be
    /// lower than the requested value because this IOCTL enumerates downward.
    pub file_reference_number: u64,
    /// The exact bytes of the variable-length file record payload.
    pub bytes: Vec<u8>,
    /// Byte count reported by DeviceIoControl for the output buffer, including
    /// the 12-byte output prefix but excluding trailing C struct alignment.
    pub bytes_returned: usize,
}

/// An owned, read-only handle to a mounted volume.
///
/// `Volume::open` uses `GENERIC_READ`, `FILE_SHARE_READ | FILE_SHARE_WRITE`,
/// and `OPEN_EXISTING`. It does not use write access and this crate exposes no
/// operation that writes to a volume.
///
/// # Privilege
///
/// Directly opening a system NTFS volume such as `\\.\C:` for data read access
/// normally requires an elevated administrator token on Windows. Backup
/// privilege is useful to file-level enumeration code, but it is not a
/// substitute for the volume access check applied to this raw handle. Several
/// NTFS metadata FSCTLs are likewise administrator-only in practice. Callers
/// should treat `ERROR_ACCESS_DENIED` (5) as a capability failure, not as a
/// signal to retry.
pub struct Volume {
    handle: HANDLE,
    path: String,
    position_lock: Mutex<()>,
}

// SAFETY: HANDLE is an opaque kernel object reference. Moving Volume to
// another thread only moves ownership of that reference; Drop closes it once.
unsafe impl Send for Volume {}

// SAFETY: positional reads are serialized by `position_lock`, and the FSCTL
// operations do not depend on the mutable file pointer. Windows kernel handles
// can be used for concurrent synchronous DeviceIoControl calls; no other
// unsynchronized mutable state is exposed through the safe API.
unsafe impl Sync for Volume {}

impl Volume {
    /// Opens a volume by drive letter (`C`, `C:`, `C:\`, or `\\.\C:`) or by a
    /// volume GUID path (`\\?\Volume{guid}` optionally followed by a slash).
    ///
    /// See the type-level documentation for the privilege and sharing model.
    pub fn open(letter_or_path: &str) -> Result<Self> {
        let path = normalize_volume_path(letter_or_path)?;
        let wide = wide_null(&path);

        // SAFETY: `wide` is a valid null-terminated UTF-16 string that lives
        // for the duration of the call. The security attributes and template
        // handle pointers are null as permitted by CreateFileW. The returned
        // handle is checked before being stored or used.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            return Err(last_os_error("CreateFileW").into());
        }

        Ok(Self {
            handle,
            path,
            position_lock: Mutex::new(()),
        })
    }

    /// The canonical device path used to open this volume.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Performs a positional read.
    ///
    /// The implementation serializes `SetFilePointerEx` plus `ReadFile` with a
    /// mutex, making the operation thread-safe. It attempts to fill `buf` and
    /// returns the number of bytes actually read; a short result means the
    /// volume/device returned EOF or a short read. Raw volume devices commonly
    /// require sector-aligned offsets and sector-multiple buffer lengths.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if offset > i64::MAX as u64 {
            return Err(Error::invalid_input(
                "SetFilePointerEx",
                "offset does not fit in the signed LARGE_INTEGER API",
            ));
        }

        let _guard = self.position_lock.lock().map_err(|_| Error::LockPoisoned)?;

        let mut new_position = 0i64;
        // SAFETY: `handle` is live because it is owned by self. `new_position`
        // is a valid writable i64 out parameter. The handle is synchronous and
        // the position lock ensures no other safe API call races this seek.
        let seek_ok =
            unsafe { SetFilePointerEx(self.handle, offset as i64, &mut new_position, FILE_BEGIN) };
        if seek_ok == 0 {
            return Err(last_os_error("SetFilePointerEx").into());
        }

        let mut total = 0usize;
        while total < buf.len() {
            let remaining = &mut buf[total..];
            let chunk_len = remaining.len().min(u32::MAX as usize) as u32;
            let chunk = &mut remaining[..chunk_len as usize];
            let mut bytes_read = 0u32;

            // SAFETY: `handle` is live. `chunk` is writable for chunk_len
            // bytes and `bytes_read` is a valid out parameter. The overlapped
            // pointer is null because the volume handle was opened for
            // synchronous I/O. The position lock prevents another read_at
            // from changing the file pointer during this read sequence.
            let read_ok = unsafe {
                ReadFile(
                    self.handle,
                    chunk.as_mut_ptr(),
                    chunk_len,
                    &mut bytes_read,
                    core::ptr::null_mut(),
                )
            };
            if read_ok == 0 {
                return Err(last_os_error("ReadFile").into());
            }
            if bytes_read == 0 {
                break;
            }
            total += bytes_read as usize;
            if bytes_read < chunk_len {
                break;
            }
        }

        Ok(total)
    }

    /// Reads exactly `buf.len()` bytes or returns an error.
    pub fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let read = self.read_at(offset, buf)?;
        if read != buf.len() {
            return Err(Error::TruncatedOutput {
                operation: "ReadFile",
                expected_at_least: buf.len(),
                returned: read,
            });
        }
        Ok(())
    }

    /// Queries the NTFS volume geometry with `FSCTL_GET_NTFS_VOLUME_DATA`.
    pub fn query_ntfs_volume_data(&self) -> Result<NtfsVolumeData> {
        query_ntfs_volume_data(self)
    }

    /// Fetches an in-use NTFS file record at or below `frn`.
    pub fn fsctl_get_ntfs_file_record(&self, frn: u64) -> Result<Vec<u8>> {
        fsctl_get_ntfs_file_record(self, frn)
    }

    /// Fetches a file record and preserves the output file reference number.
    pub fn fsctl_get_ntfs_file_record_detailed(&self, frn: u64) -> Result<NtfsFileRecord> {
        fsctl_get_ntfs_file_record_detailed(self, frn)
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        // SAFETY: `handle` was returned by CreateFileW, has not been closed
        // before, and is closed exactly once here. CloseHandle has no memory
        // safety requirements beyond ownership of a valid handle.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// Free-function form of `Volume::query_ntfs_volume_data`.
pub fn query_ntfs_volume_data(volume: &Volume) -> Result<NtfsVolumeData> {
    const OP: &str = "FSCTL_GET_NTFS_VOLUME_DATA";
    const EXPECTED: usize = core::mem::size_of::<NtfsVolumeDataBuffer>();

    let mut output = [0u8; EXPECTED];
    let outcome = device_io_control_once::<u8>(
        volume.handle(),
        FSCTL_GET_NTFS_VOLUME_DATA,
        None,
        &mut output,
        OP,
    )?;
    if let Some(os_error) = outcome.os_error {
        return Err(os_error.into());
    }
    if outcome.bytes_returned < EXPECTED {
        return Err(Error::TruncatedOutput {
            operation: OP,
            expected_at_least: EXPECTED,
            returned: outcome.bytes_returned,
        });
    }

    let get_u64 = |offset| {
        read_u64_le(&output, offset).ok_or_else(|| Error::malformed(OP, "missing u64 field"))
    };
    let get_i64 = |offset| {
        read_i64_le(&output, offset).ok_or_else(|| Error::malformed(OP, "missing i64 field"))
    };
    let get_u32 = |offset| {
        read_u32_le(&output, offset).ok_or_else(|| Error::malformed(OP, "missing u32 field"))
    };

    Ok(NtfsVolumeData {
        volume_serial_number: get_u64(0)?,
        number_sectors: get_u64(8)?,
        total_clusters: get_u64(16)?,
        free_clusters: get_u64(24)?,
        total_reserved: get_u64(32)?,
        bytes_per_sector: get_u32(40)?,
        bytes_per_cluster: get_u32(44)?,
        bytes_per_file_record_segment: get_u32(48)?,
        clusters_per_file_record_segment: get_u32(52)?,
        mft_valid_data_length: get_u64(56)?,
        mft_start_lcn: get_i64(64)?,
        mft2_start_lcn: get_i64(72)?,
        mft_zone_start: get_i64(80)?,
        mft_zone_end: get_i64(88)?,
        bytes_returned: outcome.bytes_returned,
    })
}

/// Free-function form returning only the file-record bytes.
pub fn fsctl_get_ntfs_file_record(volume: &Volume, frn: u64) -> Result<Vec<u8>> {
    Ok(fsctl_get_ntfs_file_record_detailed(volume, frn)?.bytes)
}

/// Fetches a file record with `FSCTL_GET_NTFS_FILE_RECORD`.
///
/// The input value is passed to the kernel verbatim; this thin layer does not
/// mask off sequence bits. In the live `file_record_frn5_probe` on Windows 11,
/// requesting ordinal 5 returned output file-reference value 5 rather than a
/// sequence-qualified USN-style FRN, so callers that hold a full FRN must make
/// their own ordinal/sequence policy explicit.
///
/// The output-prefix pitfall is explicit here: `FileRecordBuffer` begins at
/// byte offset 12. `sizeof(NTFS_FILE_RECORD_OUTPUT_BUFFER)` is 16 because of
/// trailing structure alignment, but those four bytes are not part of the
/// header in front of the payload.
pub fn fsctl_get_ntfs_file_record_detailed(volume: &Volume, frn: u64) -> Result<NtfsFileRecord> {
    const OP: &str = "FSCTL_GET_NTFS_FILE_RECORD";
    let data_offset = core::mem::offset_of!(NtfsFileRecordOutputBuffer, file_record_buffer);
    let header_sizeof = core::mem::size_of::<NtfsFileRecordOutputBuffer>();

    let geometry = volume.query_ntfs_volume_data()?;
    let record_len = geometry.bytes_per_file_record_segment as usize;
    if record_len == 0 {
        return Err(Error::malformed(
            OP,
            "FSCTL_GET_NTFS_VOLUME_DATA returned a zero file-record size",
        ));
    }

    // Microsoft documents the conservative allocation expression
    // sizeof(NTFS_FILE_RECORD_OUTPUT_BUFFER) + record_len - 1. The payload
    // itself still starts at FIELD_OFFSET(..., FileRecordBuffer), which is 12.
    let allocation = header_sizeof
        .checked_add(record_len)
        .and_then(|value| value.checked_sub(1))
        .ok_or_else(|| Error::invalid_input(OP, "file-record output size overflow"))?;
    let mut output = vec![0u8; allocation];
    let input = NtfsFileRecordInputBuffer {
        file_reference_number: frn as i64,
    };

    let outcome = device_io_control_once(
        volume.handle(),
        FSCTL_GET_NTFS_FILE_RECORD,
        Some(&input),
        &mut output,
        OP,
    )?;
    if let Some(os_error) = outcome.os_error {
        return Err(os_error.into());
    }
    if outcome.bytes_returned < data_offset {
        return Err(Error::TruncatedOutput {
            operation: OP,
            expected_at_least: data_offset,
            returned: outcome.bytes_returned,
        });
    }
    if outcome.bytes_returned > output.len() {
        return Err(Error::malformed(
            OP,
            "DeviceIoControl reported more bytes than the output buffer capacity",
        ));
    }

    let output_frn = read_u64_le(&output, 0)
        .ok_or_else(|| Error::malformed(OP, "missing output file reference number"))?;
    let actual_len = read_u32_le(&output, 8)
        .ok_or_else(|| Error::malformed(OP, "missing output file-record length"))?
        as usize;
    if actual_len == 0 {
        return Err(Error::malformed(OP, "zero output file-record length"));
    }
    let end = data_offset
        .checked_add(actual_len)
        .ok_or_else(|| Error::malformed(OP, "file-record length overflow"))?;
    if outcome.bytes_returned < end {
        return Err(Error::TruncatedOutput {
            operation: OP,
            expected_at_least: end,
            returned: outcome.bytes_returned,
        });
    }

    Ok(NtfsFileRecord {
        requested_file_reference_number: frn,
        file_reference_number: output_frn,
        bytes: output[data_offset..end].to_vec(),
        bytes_returned: outcome.bytes_returned,
    })
}

fn normalize_volume_path(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(Error::InvalidVolumePath(input.to_owned()));
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let is_letter_colon = chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':';

    if chars.len() == 1 && chars[0].is_ascii_alphabetic() {
        return Ok(format!("\\\\.\\{}:", chars[0].to_ascii_uppercase()));
    }
    if is_letter_colon && (chars.len() == 2 || (chars.len() == 3 && matches!(chars[2], '\\' | '/')))
    {
        return Ok(format!("\\\\.\\{}:", chars[0].to_ascii_uppercase()));
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("\\\\.\\") {
        let rest_chars: Vec<char> = rest.chars().collect();
        if rest_chars.len() == 2 && rest_chars[0].is_ascii_alphabetic() && rest_chars[1] == ':' {
            return Ok(format!("\\\\.\\{}:", rest_chars[0].to_ascii_uppercase()));
        }
    }

    if lower.starts_with("\\\\?\\volume{") {
        let without_trailing = trimmed.trim_end_matches(['\\', '/']);
        if without_trailing.ends_with('}') {
            return Ok(without_trailing.to_owned());
        }
    }

    Err(Error::InvalidVolumePath(input.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::{
        MftEnumDataV0, MftEnumDataV1, NtfsFileRecordInputBuffer, NtfsFileRecordOutputBuffer,
        NtfsVolumeDataBuffer, ReadUsnJournalDataV0, ReadUsnJournalDataV1,
    };

    #[test]
    fn wdk_layout_sizes_are_stable() {
        assert_eq!(core::mem::size_of::<NtfsVolumeDataBuffer>(), 96);
        assert_eq!(
            core::mem::offset_of!(NtfsVolumeDataBuffer, bytes_per_sector),
            40
        );
        assert_eq!(
            core::mem::offset_of!(NtfsVolumeDataBuffer, mft_valid_data_length),
            56
        );
        assert_eq!(core::mem::size_of::<NtfsFileRecordInputBuffer>(), 8);
        assert_eq!(core::mem::size_of::<NtfsFileRecordOutputBuffer>(), 16);
        assert_eq!(
            core::mem::offset_of!(NtfsFileRecordOutputBuffer, file_record_buffer),
            12
        );
        assert_eq!(core::mem::size_of::<ReadUsnJournalDataV0>(), 40);
        assert_eq!(core::mem::size_of::<ReadUsnJournalDataV1>(), 48);
        assert_eq!(
            core::mem::offset_of!(ReadUsnJournalDataV1, min_major_version),
            40
        );
        assert_eq!(core::mem::size_of::<MftEnumDataV0>(), 24);
        assert_eq!(core::mem::size_of::<MftEnumDataV1>(), 32);
        assert_eq!(core::mem::offset_of!(MftEnumDataV1, min_major_version), 24);
    }

    #[test]
    fn volume_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Volume>();
    }

    #[test]
    fn normalizes_drive_letters() {
        assert_eq!(normalize_volume_path("c").unwrap(), "\\\\.\\C:");
        assert_eq!(normalize_volume_path("C:").unwrap(), "\\\\.\\C:");
        assert_eq!(normalize_volume_path("C:\\").unwrap(), "\\\\.\\C:");
        assert_eq!(normalize_volume_path("\\\\.\\c:").unwrap(), "\\\\.\\C:");
    }
}
