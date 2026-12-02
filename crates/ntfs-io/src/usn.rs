use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_MORE_DATA};

use crate::error::{Error, OsError, Result};
use crate::ffi::{
    device_io_control_once, read_i64_le, read_u16_le, read_u32_le, read_u64_le, MftEnumDataV0,
    MftEnumDataV1, ReadUsnJournalDataV0, ReadUsnJournalDataV1, FSCTL_ENUM_USN_DATA,
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
};
use crate::volume::Volume;

const DEFAULT_USN_BUFFER_SIZE: usize = 64 * 1024;
const USN_COMMON_HEADER_LEN: usize = 8;

/// Versioned journal metadata returned by `FSCTL_QUERY_USN_JOURNAL`.
///
/// The first seven fields are the stable `USN_JOURNAL_DATA_V0` prefix. Later
/// fields are optional because Windows versions return V0, V1, or V2-sized
/// output. `bytes_returned` records the actual kernel-reported size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnJournalData {
    pub usn_journal_id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
    pub lowest_valid_usn: i64,
    pub max_usn: i64,
    pub maximum_size: u64,
    pub allocation_delta: u64,
    pub min_supported_major_version: Option<u16>,
    pub max_supported_major_version: Option<u16>,
    pub flags: Option<u32>,
    pub range_track_chunk_size: Option<u64>,
    pub range_track_file_size_threshold: Option<i64>,
    pub bytes_returned: usize,
}

/// Parameters for one FSCTL_READ_USN_JOURNAL stream.
///
/// `bytes_to_wait_for == 0` is immediate mode: the ioctl returns at the end of
/// the journal even when there is no matching record. Nonzero
/// `bytes_to_wait_for` is the blocking mode documented by Microsoft; timeout
/// is expressed in seconds and is ignored when bytes_to_wait_for is zero.
///
/// When `major_version_range` is `None`, the V0-compatible input structure is
/// used. When it is `Some((min, max))`, the V1 input structure is used. The V1
/// struct has 4 bytes of trailing C alignment padding and a 48-byte sizeof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadUsnOptions {
    pub start_usn: i64,
    pub reason_mask: u32,
    pub return_only_on_close: bool,
    pub timeout_seconds: u64,
    pub bytes_to_wait_for: u64,
    pub usn_journal_id: u64,
    pub buffer_size: usize,
    pub major_version_range: Option<(u16, u16)>,
}

impl ReadUsnOptions {
    /// Immediate mode: return whatever matching records already exist.
    pub fn immediate(start_usn: i64, reason_mask: u32, usn_journal_id: u64) -> Self {
        Self {
            start_usn,
            reason_mask,
            return_only_on_close: false,
            timeout_seconds: 0,
            bytes_to_wait_for: 0,
            usn_journal_id,
            buffer_size: DEFAULT_USN_BUFFER_SIZE,
            major_version_range: None,
        }
    }

    /// Blocking-with-bytes-to-wait-for mode. See the Microsoft timeout rules
    /// summarized in this type's documentation.
    pub fn blocking(
        start_usn: i64,
        reason_mask: u32,
        usn_journal_id: u64,
        bytes_to_wait_for: u64,
        timeout_seconds: u64,
    ) -> Self {
        Self {
            start_usn,
            reason_mask,
            return_only_on_close: false,
            timeout_seconds,
            bytes_to_wait_for,
            usn_journal_id,
            buffer_size: DEFAULT_USN_BUFFER_SIZE,
            major_version_range: None,
        }
    }

    pub fn return_only_on_close(mut self, value: bool) -> Self {
        self.return_only_on_close = value;
        self
    }

    pub fn buffer_size(mut self, value: usize) -> Self {
        self.buffer_size = value;
        self
    }

    /// Uses READ_USN_JOURNAL_DATA_V1 with the supplied inclusive major-version
    /// range. Use `(2, 2)` for classic NTFS V2 records or `(2, 3)` when V3
    /// records must also be admitted.
    pub fn major_version_range(mut self, min: u16, max: u16) -> Self {
        self.major_version_range = Some((min, max));
        self
    }

    fn validate(&self, operation: &'static str) -> Result<()> {
        validate_buffer_size(self.buffer_size, operation)?;
        if let Some((min, max)) = self.major_version_range {
            if min > max {
                return Err(Error::invalid_input(
                    operation,
                    "minimum USN major version exceeds maximum",
                ));
            }
        }
        Ok(())
    }
}

/// Parameters for FSCTL_ENUM_USN_DATA.
///
/// `major_version_range = None` uses MFT_ENUM_DATA_V0 (24 bytes). `Some` uses
/// MFT_ENUM_DATA_V1 (32-byte sizeof including trailing alignment padding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumUsnOptions {
    pub start_file_reference_number: u64,
    pub low_usn: i64,
    pub high_usn: i64,
    pub buffer_size: usize,
    pub major_version_range: Option<(u16, u16)>,
}

impl EnumUsnOptions {
    pub fn new(low_usn: i64, high_usn: i64) -> Self {
        Self {
            start_file_reference_number: 0,
            low_usn,
            high_usn,
            buffer_size: DEFAULT_USN_BUFFER_SIZE,
            major_version_range: None,
        }
    }

    pub fn buffer_size(mut self, value: usize) -> Self {
        self.buffer_size = value;
        self
    }

    pub fn major_version_range(mut self, min: u16, max: u16) -> Self {
        self.major_version_range = Some((min, max));
        self
    }

    fn validate(&self, operation: &'static str) -> Result<()> {
        validate_buffer_size(self.buffer_size, operation)?;
        if self.low_usn > self.high_usn {
            return Err(Error::invalid_input(
                operation,
                "low USN boundary exceeds high USN boundary",
            ));
        }
        if let Some((min, max)) = self.major_version_range {
            if min > max {
                return Err(Error::invalid_input(
                    operation,
                    "minimum USN major version exceeds maximum",
                ));
            }
        }
        Ok(())
    }
}

fn validate_buffer_size(size: usize, operation: &'static str) -> Result<()> {
    if size < 8 {
        return Err(Error::invalid_input(
            operation,
            "output buffer must at least contain the 8-byte continuation token",
        ));
    }
    if size > u32::MAX as usize {
        return Err(Error::BufferTooLarge {
            operation,
            len: size,
        });
    }
    Ok(())
}

/// One output buffer returned by a USN ioctl.
///
/// The first 8 bytes of `raw_output` are the continuation token. For
/// FSCTL_READ_USN_JOURNAL interpret it with `continuation_usn`; for
/// FSCTL_ENUM_USN_DATA interpret it with `continuation_file_reference_number`.
/// `records()` yields complete raw record byte slices, including the padding
/// accounted for in each record's RecordLength. If the kernel reported a
/// partial trailing record or malformed tail, those bytes are not invented as
/// a record; they remain available through `trailing_bytes`.
#[derive(Debug, Clone)]
pub struct UsnBatch {
    raw_output: Vec<u8>,
    continuation_raw: u64,
    os_error: Option<OsError>,
    operation: &'static str,
}

impl UsnBatch {
    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn continuation_usn(&self) -> i64 {
        self.continuation_raw as i64
    }

    pub fn continuation_file_reference_number(&self) -> u64 {
        self.continuation_raw
    }

    /// The exact byte slice reported by DeviceIoControl, beginning with the
    /// 8-byte continuation token.
    pub fn raw_output(&self) -> &[u8] {
        &self.raw_output
    }

    /// A data-bearing Windows status such as ERROR_MORE_DATA, when the kernel
    /// returned partial data with a failing DeviceIoControl status. The raw OS
    /// code is preserved here; successful batches return None.
    pub fn os_error(&self) -> Option<&OsError> {
        self.os_error.as_ref()
    }

    /// Iterates complete records as raw byte slices. The iterator performs no
    /// copying and does not interpret record versions.
    pub fn records(&self) -> UsnRecordSlices<'_> {
        UsnRecordSlices::new(&self.raw_output[8..])
    }

    pub fn record_count(&self) -> usize {
        self.records().count()
    }

    /// Bytes after the last complete record that cannot themselves be framed
    /// as a complete 8-byte-aligned USN record.
    pub fn trailing_bytes(&self) -> &[u8] {
        let payload = &self.raw_output[8..];
        &payload[valid_records_end(payload)..]
    }
}

/// Borrowing iterator over the complete record slices in one batch.
pub struct UsnRecordSlices<'a> {
    payload: &'a [u8],
    offset: usize,
    end: usize,
}

impl<'a> UsnRecordSlices<'a> {
    fn new(payload: &'a [u8]) -> Self {
        let end = valid_records_end(payload);
        Self {
            payload,
            offset: 0,
            end,
        }
    }
}

impl<'a> Iterator for UsnRecordSlices<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.end {
            return None;
        }
        let record_len = read_u32_le(self.payload, self.offset)? as usize;
        let end = self.offset.checked_add(record_len)?;
        if end > self.end {
            self.offset = self.end;
            return None;
        }
        let record = self.payload.get(self.offset..end)?;
        self.offset = end;
        Some(record)
    }
}

fn next_record_range(payload: &[u8], offset: usize) -> Option<(usize, usize)> {
    let remaining = payload.len().checked_sub(offset)?;
    if remaining < USN_COMMON_HEADER_LEN {
        return None;
    }
    let record_len = read_u32_le(payload, offset)? as usize;
    // The object store block-aligns USN RecordLength values to 8 bytes and
    // includes trailing zero padding in that length. A shorter, excessive, or
    // unaligned length cannot be framed reliably.
    if record_len < USN_COMMON_HEADER_LEN || !record_len.is_multiple_of(8) || record_len > remaining
    {
        return None;
    }
    let end = offset.checked_add(record_len)?;
    Some((offset, end))
}

fn valid_records_end(payload: &[u8]) -> usize {
    let mut offset = 0usize;
    while let Some((_, end)) = next_record_range(payload, offset) {
        if end == offset {
            break;
        }
        offset = end;
    }
    offset
}

/// Returns the major/minor version in a raw USN record's common header.
pub fn raw_record_version(record: &[u8]) -> Option<(u16, u16)> {
    Some((read_u16_le(record, 4)?, read_u16_le(record, 6)?))
}

/// One raw USN record plus the continuation token of the batch that carried
/// it.
///
/// The bytes are owned because Rust's standard `Iterator` cannot lend slices
/// out of an internal output buffer that later iterations replace. `as_slice`
/// exposes the exact uninterpreted record bytes, including RecordLength's
/// trailing alignment padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecordBytes {
    bytes: Vec<u8>,
    continuation_raw: u64,
    os_error: Option<OsError>,
}

impl UsnRecordBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn continuation_usn(&self) -> i64 {
        self.continuation_raw as i64
    }

    pub fn continuation_file_reference_number(&self) -> u64 {
        self.continuation_raw
    }

    /// Data-bearing OS status of the batch that carried this record, normally
    /// ERROR_MORE_DATA when that paging status occurs.
    pub fn os_error(&self) -> Option<&OsError> {
        self.os_error.as_ref()
    }

    pub fn version(&self) -> Option<(u16, u16)> {
        raw_record_version(&self.bytes)
    }
}

impl AsRef<[u8]> for UsnRecordBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl core::ops::Deref for UsnRecordBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// Flattens any batch iterator whose item is `Result<UsnBatch>` into owned raw
/// records. Malformed trailing bytes in a batch are surfaced once as an error
/// instead of being silently dropped.
pub struct FlattenedUsnRecordIterator<I> {
    batches: I,
    current_batch: Option<UsnBatch>,
    payload_offset: usize,
    tail_reported: bool,
}

impl<I> FlattenedUsnRecordIterator<I> {
    fn new(batches: I) -> Self {
        Self {
            batches,
            current_batch: None,
            payload_offset: 0,
            tail_reported: false,
        }
    }

    /// Borrows the underlying batch iterator, allowing operation-specific
    /// state such as the enum EOF status to be inspected.
    pub fn batch_iterator(&self) -> &I {
        &self.batches
    }

    /// Consumes this adapter and returns the underlying batch iterator.
    pub fn into_batch_iterator(self) -> I {
        self.batches
    }
}

impl<I> Iterator for FlattenedUsnRecordIterator<I>
where
    I: Iterator<Item = Result<UsnBatch>>,
{
    type Item = Result<UsnRecordBytes>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.current_batch.is_none() {
                match self.batches.next() {
                    Some(Ok(batch)) => {
                        self.current_batch = Some(batch);
                        self.payload_offset = 0;
                        self.tail_reported = false;
                    }
                    Some(Err(error)) => return Some(Err(error)),
                    None => return None,
                }
            }

            let Some(batch) = self.current_batch.as_ref() else {
                continue;
            };
            let payload = &batch.raw_output()[8..];
            if let Some((start, end)) = next_record_range(payload, self.payload_offset) {
                let bytes = payload[start..end].to_vec();
                let continuation_raw = batch.continuation_raw;
                let os_error = batch.os_error().cloned();
                self.payload_offset = end;
                return Some(Ok(UsnRecordBytes {
                    bytes,
                    continuation_raw,
                    os_error,
                }));
            }

            let valid_end = valid_records_end(payload);
            if valid_end < payload.len() && !self.tail_reported {
                let operation = batch.operation();
                let trailing = payload.len() - valid_end;
                let error = Error::malformed(
                    operation,
                    format!("{trailing} unframed trailing byte(s) after complete USN records"),
                );
                self.tail_reported = true;
                self.current_batch = None;
                return Some(Err(error));
            }
            self.current_batch = None;
        }
    }
}

/// Stateless namespace for USN journal operations.
pub struct UsnJournal;

impl UsnJournal {
    /// Queries journal identity, bounds, allocation parameters, and supported
    /// record versions when the operating system reports them.
    pub fn query(volume: &Volume) -> Result<UsnJournalData> {
        const OP: &str = "FSCTL_QUERY_USN_JOURNAL";
        const V0_LEN: usize = 56;
        const V2_LEN: usize = 80;

        let mut output = [0u8; V2_LEN];
        let outcome = device_io_control_once::<u8>(
            volume.handle(),
            FSCTL_QUERY_USN_JOURNAL,
            None,
            &mut output,
            OP,
        )?;
        if let Some(os_error) = outcome.os_error {
            return Err(os_error.into());
        }
        if outcome.bytes_returned < V0_LEN {
            return Err(Error::TruncatedOutput {
                operation: OP,
                expected_at_least: V0_LEN,
                returned: outcome.bytes_returned,
            });
        }

        let required_u64 = |offset| {
            read_u64_le(&output, offset).ok_or_else(|| Error::malformed(OP, "missing u64 field"))
        };
        let required_i64 = |offset| {
            read_i64_le(&output, offset).ok_or_else(|| Error::malformed(OP, "missing i64 field"))
        };

        let versions = if outcome.bytes_returned >= 60 {
            Some((
                read_u16_le(&output, 56)
                    .ok_or_else(|| Error::malformed(OP, "missing minimum record version"))?,
                read_u16_le(&output, 58)
                    .ok_or_else(|| Error::malformed(OP, "missing maximum record version"))?,
            ))
        } else {
            None
        };

        Ok(UsnJournalData {
            usn_journal_id: required_u64(0)?,
            first_usn: required_i64(8)?,
            next_usn: required_i64(16)?,
            lowest_valid_usn: required_i64(24)?,
            max_usn: required_i64(32)?,
            maximum_size: required_u64(40)?,
            allocation_delta: required_u64(48)?,
            min_supported_major_version: versions.map(|value| value.0),
            max_supported_major_version: versions.map(|value| value.1),
            flags: if outcome.bytes_returned >= 64 {
                Some(
                    read_u32_le(&output, 60)
                        .ok_or_else(|| Error::malformed(OP, "missing flags field"))?,
                )
            } else {
                None
            },
            range_track_chunk_size: if outcome.bytes_returned >= 72 {
                Some(required_u64(64)?)
            } else {
                None
            },
            range_track_file_size_threshold: if outcome.bytes_returned >= 80 {
                Some(required_i64(72)?)
            } else {
                None
            },
            bytes_returned: outcome.bytes_returned,
        })
    }

    /// Compatibility constructor using the V0 input layout. The `bytes`
    /// parameter is `BytesToWaitFor`: zero selects immediate mode and nonzero
    /// selects blocking-with-bytes-to-wait-for mode. The output batch buffer
    /// defaults to 64 KiB. Use `read_with_options` for full control.
    ///
    /// The iterator item is an owned raw record plus the continuation USN of
    /// its batch. Use `read_batches_with_options` when zero-copy borrowing
    /// record slices from each kernel output buffer are preferred.
    pub fn read(
        volume: &Volume,
        start_usn: i64,
        reason_mask: u32,
        bytes: u64,
        return_only_on_close: bool,
        timeout: u64,
    ) -> Result<UsnReadRecordIterator<'_>> {
        let journal = Self::query(volume)?;
        let mut options = if bytes == 0 {
            ReadUsnOptions::immediate(start_usn, reason_mask, journal.usn_journal_id)
        } else {
            ReadUsnOptions::blocking(
                start_usn,
                reason_mask,
                journal.usn_journal_id,
                bytes,
                timeout,
            )
        };
        options.return_only_on_close = return_only_on_close;
        Self::read_with_options(volume, options)
    }

    /// Creates a lazy record iterator for FSCTL_READ_USN_JOURNAL.
    pub fn read_with_options(
        volume: &Volume,
        options: ReadUsnOptions,
    ) -> Result<UsnReadRecordIterator<'_>> {
        Ok(FlattenedUsnRecordIterator::new(
            Self::read_batches_with_options(volume, options)?,
        ))
    }

    /// Creates a lazy batch iterator for FSCTL_READ_USN_JOURNAL.
    ///
    /// Each item is one owned batch. Call `batch.records()` for borrowing raw
    /// record slices and `batch.continuation_usn()` for the continuation USN.
    /// In immediate mode the iterator yields one final empty batch when the
    /// journal end is reached, then ends. In blocking mode successful calls
    /// normally contain at least one record and the stream can be infinite.
    pub fn read_batches_with_options(
        volume: &Volume,
        options: ReadUsnOptions,
    ) -> Result<UsnReadBatchIterator<'_>> {
        options.validate("FSCTL_READ_USN_JOURNAL")?;
        Ok(UsnReadBatchIterator {
            volume,
            options,
            finished: false,
        })
    }

    /// Performs exactly one FSCTL_READ_USN_JOURNAL call. This is the lowest
    /// level safe API and is useful when a caller wants to implement its own
    /// continuation policy.
    pub fn read_batch_once(volume: &Volume, options: &ReadUsnOptions) -> Result<UsnBatch> {
        const OP: &str = "FSCTL_READ_USN_JOURNAL";
        options.validate(OP)?;
        let mut output = vec![0u8; options.buffer_size];

        let outcome = if let Some((min_major, max_major)) = options.major_version_range {
            let input = ReadUsnJournalDataV1 {
                start_usn: options.start_usn,
                reason_mask: options.reason_mask,
                return_only_on_close: u32::from(options.return_only_on_close),
                timeout: options.timeout_seconds,
                bytes_to_wait_for: options.bytes_to_wait_for,
                usn_journal_id: options.usn_journal_id,
                min_major_version: min_major,
                max_major_version: max_major,
                trailing_padding: 0,
            };
            device_io_control_once(
                volume.handle(),
                FSCTL_READ_USN_JOURNAL,
                Some(&input),
                &mut output,
                OP,
            )?
        } else {
            let input = ReadUsnJournalDataV0 {
                start_usn: options.start_usn,
                reason_mask: options.reason_mask,
                return_only_on_close: u32::from(options.return_only_on_close),
                timeout: options.timeout_seconds,
                bytes_to_wait_for: options.bytes_to_wait_for,
                usn_journal_id: options.usn_journal_id,
            };
            device_io_control_once(
                volume.handle(),
                FSCTL_READ_USN_JOURNAL,
                Some(&input),
                &mut output,
                OP,
            )?
        };

        batch_from_ioctl_output(OP, output, outcome.bytes_returned, outcome.os_error)
    }

    /// Creates a lazy record iterator over FSCTL_ENUM_USN_DATA for explicit
    /// options. Continuation is part of the ioctl protocol, not a retry of a
    /// failed call.
    pub fn enum_data(
        volume: &Volume,
        options: EnumUsnOptions,
    ) -> Result<EnumUsnRecordIterator<'_>> {
        Ok(FlattenedUsnRecordIterator::new(Self::enum_batches(
            volume, options,
        )?))
    }

    /// Creates a lazy batch iterator over FSCTL_ENUM_USN_DATA. Use this when
    /// zero-copy record slices, the continuation FRN, data-bearing statuses,
    /// or the EOF termination status must be inspected directly.
    pub fn enum_batches(
        volume: &Volume,
        options: EnumUsnOptions,
    ) -> Result<EnumUsnBatchIterator<'_>> {
        options.validate("FSCTL_ENUM_USN_DATA")?;
        let next_frn = options.start_file_reference_number;
        Ok(EnumUsnBatchIterator {
            volume,
            options,
            next_frn,
            finished: false,
            termination_os_error: None,
        })
    }

    /// Enumerates all MFT USN records in `[start_usn, end_usn]`, starting at
    /// FRN zero and using the V0-compatible input struct. Use `enum_data` for
    /// V1 version negotiation or custom buffer sizing.
    pub fn enum_all(
        volume: &Volume,
        start_usn: i64,
        end_usn: i64,
    ) -> Result<EnumUsnRecordIterator<'_>> {
        Self::enum_data(volume, EnumUsnOptions::new(start_usn, end_usn))
    }
}

fn batch_from_ioctl_output(
    operation: &'static str,
    output: Vec<u8>,
    bytes_returned: usize,
    os_error: Option<OsError>,
) -> Result<UsnBatch> {
    if let Some(error) = &os_error {
        if error.code != ERROR_MORE_DATA {
            return Err(Error::Os(error.clone()));
        }
    }
    parse_batch(operation, output, bytes_returned, os_error)
}

fn parse_batch(
    operation: &'static str,
    mut output: Vec<u8>,
    bytes_returned: usize,
    os_error: Option<OsError>,
) -> Result<UsnBatch> {
    if bytes_returned < 8 {
        if let Some(error) = os_error {
            return Err(error.into());
        }
        return Err(Error::TruncatedOutput {
            operation,
            expected_at_least: 8,
            returned: bytes_returned,
        });
    }
    if bytes_returned > output.len() {
        return Err(Error::malformed(
            operation,
            "DeviceIoControl reported more bytes than the output buffer capacity",
        ));
    }

    output.truncate(bytes_returned);
    let continuation_raw = read_u64_le(&output, 0)
        .ok_or_else(|| Error::malformed(operation, "missing continuation token"))?;
    Ok(UsnBatch {
        raw_output: output,
        continuation_raw,
        os_error,
        operation,
    })
}

/// Lazy iterator over FSCTL_READ_USN_JOURNAL batches.
pub struct UsnReadBatchIterator<'a> {
    volume: &'a Volume,
    options: ReadUsnOptions,
    finished: bool,
}

impl<'a> Iterator for UsnReadBatchIterator<'a> {
    type Item = Result<UsnBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let previous = self.options.start_usn;
        match UsnJournal::read_batch_once(self.volume, &self.options) {
            Ok(batch) => {
                let next = batch.continuation_usn();
                let has_records = batch.records().next().is_some();
                if next == previous && !has_records {
                    // Normal immediate-mode journal-end response: expose the
                    // explicit continuation-bearing empty batch once, then end.
                    self.finished = true;
                    return Some(Ok(batch));
                }
                if next <= previous {
                    self.finished = true;
                    if let Some(os_error) = batch.os_error() {
                        return Some(Err(Error::Os(os_error.clone())));
                    }
                    return Some(Err(Error::NoProgress {
                        operation: "FSCTL_READ_USN_JOURNAL",
                    }));
                }
                self.options.start_usn = next;
                Some(Ok(batch))
            }
            Err(error) => {
                self.finished = true;
                Some(Err(error))
            }
        }
    }
}

/// Record-level iterator returned by `UsnJournal::read` and
/// `UsnJournal::read_with_options`.
pub type UsnReadRecordIterator<'a> = FlattenedUsnRecordIterator<UsnReadBatchIterator<'a>>;

/// Record-level iterator returned by `UsnJournal::enum_data` and
/// `UsnJournal::enum_all`.
pub type EnumUsnRecordIterator<'a> = FlattenedUsnRecordIterator<EnumUsnBatchIterator<'a>>;

struct EnumStep {
    batch: Option<UsnBatch>,
    end_of_data: bool,
    eof_os_error: Option<OsError>,
}

fn enum_batch_once(volume: &Volume, options: &EnumUsnOptions) -> Result<EnumStep> {
    const OP: &str = "FSCTL_ENUM_USN_DATA";
    let mut output = vec![0u8; options.buffer_size];

    let outcome = if let Some((min_major, max_major)) = options.major_version_range {
        let input = MftEnumDataV1 {
            start_file_reference_number: options.start_file_reference_number,
            low_usn: options.low_usn,
            high_usn: options.high_usn,
            min_major_version: min_major,
            max_major_version: max_major,
            trailing_padding: 0,
        };
        device_io_control_once(
            volume.handle(),
            FSCTL_ENUM_USN_DATA,
            Some(&input),
            &mut output,
            OP,
        )?
    } else {
        let input = MftEnumDataV0 {
            start_file_reference_number: options.start_file_reference_number,
            low_usn: options.low_usn,
            high_usn: options.high_usn,
        };
        device_io_control_once(
            volume.handle(),
            FSCTL_ENUM_USN_DATA,
            Some(&input),
            &mut output,
            OP,
        )?
    };

    if let Some(error) = outcome.os_error {
        match error.code {
            ERROR_HANDLE_EOF => {
                // ERROR_HANDLE_EOF is the documented enumeration terminator.
                // If the kernel also reported a data-bearing final buffer,
                // preserve it; normally bytes_returned is too small and this
                // is simply the end marker.
                if outcome.bytes_returned > 8 {
                    let batch =
                        parse_batch(OP, output, outcome.bytes_returned, Some(error.clone()))?;
                    return Ok(EnumStep {
                        batch: Some(batch),
                        end_of_data: true,
                        eof_os_error: Some(error),
                    });
                }
                return Ok(EnumStep {
                    batch: None,
                    end_of_data: true,
                    eof_os_error: Some(error),
                });
            }
            ERROR_MORE_DATA if outcome.bytes_returned >= 8 => {
                let batch =
                    batch_from_ioctl_output(OP, output, outcome.bytes_returned, Some(error))?;
                return Ok(EnumStep {
                    batch: Some(batch),
                    end_of_data: false,
                    eof_os_error: None,
                });
            }
            _ => return Err(error.into()),
        }
    }

    let batch = batch_from_ioctl_output(OP, output, outcome.bytes_returned, None)?;
    Ok(EnumStep {
        batch: Some(batch),
        end_of_data: false,
        eof_os_error: None,
    })
}

/// Lazy iterator over FSCTL_ENUM_USN_DATA batches.
///
/// ERROR_MORE_DATA is a data-bearing paging status: it is preserved on the
/// yielded batch while enumeration continues from the continuation FRN.
/// ERROR_HANDLE_EOF is the documented terminal status; it is stored and can be
/// inspected with `termination_os_error` after iteration ends.
pub struct EnumUsnBatchIterator<'a> {
    volume: &'a Volume,
    options: EnumUsnOptions,
    next_frn: u64,
    finished: bool,
    termination_os_error: Option<OsError>,
}

impl<'a> EnumUsnBatchIterator<'a> {
    pub fn termination_os_error(&self) -> Option<&OsError> {
        self.termination_os_error.as_ref()
    }

    pub fn next_file_reference_number(&self) -> u64 {
        self.next_frn
    }
}

impl<'a> Iterator for EnumUsnBatchIterator<'a> {
    type Item = Result<UsnBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        self.options.start_file_reference_number = self.next_frn;
        match enum_batch_once(self.volume, &self.options) {
            Ok(step) => {
                if step.end_of_data {
                    self.finished = true;
                    self.termination_os_error = step.eof_os_error;
                }
                let batch = step.batch?;
                let continuation = batch.continuation_file_reference_number();
                if continuation <= self.next_frn && !step.end_of_data {
                    self.finished = true;
                    if let Some(os_error) = batch.os_error() {
                        return Some(Err(Error::Os(os_error.clone())));
                    }
                    return Some(Err(Error::NoProgress {
                        operation: "FSCTL_ENUM_USN_DATA",
                    }));
                }
                self.next_frn = continuation;
                Some(Ok(batch))
            }
            Err(error) => {
                self.finished = true;
                Some(Err(error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch_with_records(lengths: &[u32], tail: &[u8]) -> Vec<u8> {
        let mut bytes = 123i64.to_le_bytes().to_vec();
        for len in lengths {
            let mut record = vec![0u8; *len as usize];
            record[..4].copy_from_slice(&len.to_le_bytes());
            bytes.extend_from_slice(&record);
        }
        bytes.extend_from_slice(tail);
        bytes
    }

    #[test]
    fn record_iteration_uses_block_aligned_lengths_and_exposes_tail() {
        let raw = batch_with_records(&[64, 80], &[1, 2, 3]);
        let batch = UsnBatch {
            raw_output: raw,
            continuation_raw: 123,
            os_error: None,
            operation: "test",
        };
        let lengths: Vec<usize> = batch.records().map(|record| record.len()).collect();
        assert_eq!(lengths, vec![64, 80]);
        assert_eq!(batch.trailing_bytes(), &[1, 2, 3]);
        assert_eq!(batch.continuation_usn(), 123);
    }

    #[test]
    fn unaligned_record_length_is_not_framed() {
        let raw = batch_with_records(&[65], &[]);
        let batch = UsnBatch {
            raw_output: raw,
            continuation_raw: 123,
            os_error: None,
            operation: "test",
        };
        assert_eq!(batch.record_count(), 0);
        assert_eq!(batch.trailing_bytes().len(), 65);
    }
}
