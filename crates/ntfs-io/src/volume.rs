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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtfsFileRecord {
    pub requested_file_reference_number: u64,
    pub file_reference_number: u64,
    pub bytes: Vec<u8>,
    pub bytes_returned: usize,
}

pub struct Volume {
    handle: HANDLE,
    path: String,
    position_lock: Mutex<()>,
}

unsafe impl Send for Volume {}

unsafe impl Sync for Volume {}

impl Volume {
    pub fn open(letter_or_path: &str) -> Result<Self> {
        let path = normalize_volume_path(letter_or_path)?;
        let wide = wide_null(&path);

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

    pub fn path(&self) -> &str {
        &self.path
    }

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

    pub fn query_ntfs_volume_data(&self) -> Result<NtfsVolumeData> {
        query_ntfs_volume_data(self)
    }

    pub fn fsctl_get_ntfs_file_record(&self, frn: u64) -> Result<Vec<u8>> {
        fsctl_get_ntfs_file_record(self, frn)
    }

    pub fn fsctl_get_ntfs_file_record_detailed(&self, frn: u64) -> Result<NtfsFileRecord> {
        fsctl_get_ntfs_file_record_detailed(self, frn)
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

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

pub fn fsctl_get_ntfs_file_record(volume: &Volume, frn: u64) -> Result<Vec<u8>> {
    Ok(fsctl_get_ntfs_file_record_detailed(volume, frn)?.bytes)
}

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
