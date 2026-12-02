use core::ffi::c_void;

use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::error::{Error, OsError, Result};

// Values from winioctl.h. They are restated here so the IOCTL interface does
// not depend on whether a particular windows-sys release exposes every one of
// the corresponding NTFS structures.
pub(crate) const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;
pub(crate) const FSCTL_GET_NTFS_FILE_RECORD: u32 = 0x0009_0068;
pub(crate) const FSCTL_ENUM_USN_DATA: u32 = 0x0009_00B3;
pub(crate) const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00BB;
pub(crate) const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;

pub(crate) fn wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(core::iter::once(0))
        .collect()
}

pub(crate) fn last_os_error(operation: &'static str) -> OsError {
    // SAFETY: GetLastError is a thread-local query with no memory-safety
    // requirements. It is called immediately after the failing Win32 API call,
    // before any other Win32 API can overwrite the thread's error state.
    let code = unsafe { GetLastError() };
    OsError::new(operation, code)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NtfsVolumeDataBuffer {
    pub volume_serial_number: i64,
    pub number_sectors: i64,
    pub total_clusters: i64,
    pub free_clusters: i64,
    pub total_reserved: i64,
    pub bytes_per_sector: u32,
    pub bytes_per_cluster: u32,
    pub bytes_per_file_record_segment: u32,
    pub clusters_per_file_record_segment: u32,
    pub mft_valid_data_length: i64,
    pub mft_start_lcn: i64,
    pub mft2_start_lcn: i64,
    pub mft_zone_start: i64,
    pub mft_zone_end: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NtfsFileRecordInputBuffer {
    pub file_reference_number: i64,
}

// This mirrors winioctl.h. In particular, FileRecordBuffer starts at offset
// 12 even though sizeof(NTFS_FILE_RECORD_OUTPUT_BUFFER) is 16 on x64 because
// the structure itself is 8-byte aligned. The padding is trailing alignment
// padding, not part of the variable-length payload prefix.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NtfsFileRecordOutputBuffer {
    pub file_reference_number: i64,
    pub file_record_length: u32,
    pub file_record_buffer: [u8; 1],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ReadUsnJournalDataV0 {
    pub start_usn: i64,
    pub reason_mask: u32,
    pub return_only_on_close: u32,
    pub timeout: u64,
    pub bytes_to_wait_for: u64,
    pub usn_journal_id: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ReadUsnJournalDataV1 {
    pub start_usn: i64,
    pub reason_mask: u32,
    pub return_only_on_close: u32,
    pub timeout: u64,
    pub bytes_to_wait_for: u64,
    pub usn_journal_id: u64,
    pub min_major_version: u16,
    pub max_major_version: u16,
    // C's sizeof(READ_USN_JOURNAL_DATA_V1) is 48 on both x86 and x64: four
    // bytes of trailing alignment padding follow the two WORDs. Making the
    // padding explicit keeps every input byte passed to the kernel initialized.
    pub trailing_padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct MftEnumDataV0 {
    pub start_file_reference_number: u64,
    pub low_usn: i64,
    pub high_usn: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct MftEnumDataV1 {
    pub start_file_reference_number: u64,
    pub low_usn: i64,
    pub high_usn: i64,
    pub min_major_version: u16,
    pub max_major_version: u16,
    // As above, this preserves C's 32-byte sizeof while avoiding uninitialized
    // trailing padding bytes in the kernel input buffer.
    pub trailing_padding: u32,
}

pub(crate) struct IoctlOutcome {
    pub bytes_returned: usize,
    pub os_error: Option<OsError>,
}

/// Calls DeviceIoControl once and reports both the byte count and failure
/// status. Expected protocol statuses are left for the caller to interpret.
pub(crate) fn device_io_control_once<T>(
    handle: HANDLE,
    code: u32,
    input: Option<&T>,
    output: &mut [u8],
    operation: &'static str,
) -> Result<IoctlOutcome> {
    let input_len = if input.is_some() {
        core::mem::size_of::<T>()
    } else {
        0
    };
    if input_len > u32::MAX as usize {
        return Err(Error::BufferTooLarge {
            operation,
            len: input_len,
        });
    }
    if output.len() > u32::MAX as usize {
        return Err(Error::BufferTooLarge {
            operation,
            len: output.len(),
        });
    }

    let input_ptr = input.map_or(core::ptr::null(), |value| {
        value as *const T as *const c_void
    });
    let output_ptr = if output.is_empty() {
        core::ptr::null_mut()
    } else {
        output.as_mut_ptr() as *mut c_void
    };
    let mut bytes_returned = 0u32;

    // SAFETY: `handle` is a live volume handle owned by Volume. `input_ptr`,
    // when present, points to an initialized repr(C) input structure for
    // exactly input_len bytes. `output_ptr` points to the writable output
    // slice for exactly output.len() bytes. `bytes_returned` is a valid out
    // parameter, and lpOverlapped is null because the handle is synchronous.
    // The kernel is not permitted to retain these pointers after the call.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            code,
            input_ptr,
            input_len as u32,
            output_ptr,
            output.len() as u32,
            &mut bytes_returned,
            core::ptr::null_mut(),
        )
    };

    if ok == 0 {
        let os_error = last_os_error(operation);
        Ok(IoctlOutcome {
            bytes_returned: bytes_returned as usize,
            os_error: Some(os_error),
        })
    } else {
        Ok(IoctlOutcome {
            bytes_returned: bytes_returned as usize,
            os_error: None,
        })
    }
}

pub(crate) fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes: [u8; 2] = buf.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

pub(crate) fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes: [u8; 4] = buf.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub(crate) fn read_u64_le(buf: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let bytes: [u8; 8] = buf.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

pub(crate) fn read_i64_le(buf: &[u8], offset: usize) -> Option<i64> {
    read_u64_le(buf, offset).map(|value| value as i64)
}
