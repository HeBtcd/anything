use crate::error::{ParseError, Result};
use crate::file_record::FileReference;
use crate::read::{i64_at, lossy_utf16, slice, u16_at, u32_at, u64_at, utf16_units};

/// Opaque 128-bit file identifier used by USN_RECORD_V3/V4.
///
/// winnt.h defines this as `BYTE Identifier[16]`; it is not formally an
/// integer. The raw bytes are therefore authoritative. Convenience accessors
/// interpret adjacent eight-byte halves as little-endian only for callers that
/// need numeric comparison or legacy FRN compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId128 {
    pub raw: [u8; 16],
}

impl FileId128 {
    pub fn as_u128_le(self) -> u128 {
        u128::from_le_bytes(self.raw)
    }

    pub fn low_u64(self) -> u64 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.raw[..8]);
        u64::from_le_bytes(bytes)
    }

    pub fn high_u64(self) -> u64 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.raw[8..]);
        u64::from_le_bytes(bytes)
    }

    /// Interpret the low 64 bits as a legacy FRN with sequence in bits 48..63.
    pub fn as_legacy_file_reference(self) -> FileReference {
        FileReference::new(self.low_u64())
    }
}

/// USN_RECORD_V2. Filename length/offset are byte-based exactly as in
/// winioctl.h; the decoded UTF-16 units are additionally exposed.
#[derive(Debug, Clone)]
pub struct UsnRecordV2<'a> {
    pub record_length: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    pub usn: i64,
    pub timestamp: i64,
    pub reason: u32,
    pub source_info: u32,
    pub security_id: u32,
    pub file_attributes: u32,
    pub file_name_length: u16,
    pub file_name_offset: u16,
    pub file_name_units: Vec<u16>,
    pub file_name: String,
    pub raw: &'a [u8],
}

/// USN_RECORD_V3, same broad shape as V2 but with FILE_ID_128 identifiers.
#[derive(Debug, Clone)]
pub struct UsnRecordV3<'a> {
    pub record_length: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub file_reference_number: FileId128,
    pub parent_file_reference_number: FileId128,
    pub usn: i64,
    pub timestamp: i64,
    pub reason: u32,
    pub source_info: u32,
    pub security_id: u32,
    pub file_attributes: u32,
    pub file_name_length: u16,
    pub file_name_offset: u16,
    pub file_name_units: Vec<u16>,
    pub file_name: String,
    pub raw: &'a [u8],
}

/// One byte range in a USN_RECORD_V4 range-tracking record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsnRecordExtent {
    pub offset: i64,
    pub length: i64,
}

/// USN_RECORD_V4. This format omits filename, timestamp, security id, and file
/// attributes from the record header; those are therefore represented on the
/// version-specific structs rather than invented here.
#[derive(Debug, Clone)]
pub struct UsnRecordV4<'a> {
    pub record_length: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub file_reference_number: FileId128,
    pub parent_file_reference_number: FileId128,
    pub usn: i64,
    pub reason: u32,
    pub source_info: u32,
    pub remaining_extents: u32,
    pub number_of_extents: u16,
    pub extent_size: u16,
    pub extents: Vec<UsnRecordExtent>,
    pub raw: &'a [u8],
}

/// A record whose major version is not 2, 3, or 4. The raw payload is yielded
/// so callers can implement forward-compatible handling using major/minor.
#[derive(Debug, Clone)]
pub struct UnsupportedUsnRecord<'a> {
    pub record_length: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub raw: &'a [u8],
}

/// Typed USN record payload.
#[derive(Debug, Clone)]
pub enum Record<'a> {
    V2(UsnRecordV2<'a>),
    V3(UsnRecordV3<'a>),
    V4(UsnRecordV4<'a>),
    Unsupported(UnsupportedUsnRecord<'a>),
}

impl<'a> Record<'a> {
    pub fn major_version(&self) -> u16 {
        match self {
            Record::V2(r) => r.major_version,
            Record::V3(r) => r.major_version,
            Record::V4(r) => r.major_version,
            Record::Unsupported(r) => r.major_version,
        }
    }

    pub fn minor_version(&self) -> u16 {
        match self {
            Record::V2(r) => r.minor_version,
            Record::V3(r) => r.minor_version,
            Record::V4(r) => r.minor_version,
            Record::Unsupported(r) => r.minor_version,
        }
    }

    pub fn record_length(&self) -> u32 {
        match self {
            Record::V2(r) => r.record_length,
            Record::V3(r) => r.record_length,
            Record::V4(r) => r.record_length,
            Record::Unsupported(r) => r.record_length,
        }
    }

    pub fn usn(&self) -> Option<i64> {
        match self {
            Record::V2(r) => Some(r.usn),
            Record::V3(r) => Some(r.usn),
            Record::V4(r) => Some(r.usn),
            Record::Unsupported(_) => None,
        }
    }

    pub fn reason(&self) -> Option<u32> {
        match self {
            Record::V2(r) => Some(r.reason),
            Record::V3(r) => Some(r.reason),
            Record::V4(r) => Some(r.reason),
            Record::Unsupported(_) => None,
        }
    }

    pub fn timestamp(&self) -> Option<i64> {
        match self {
            Record::V2(r) => Some(r.timestamp),
            Record::V3(r) => Some(r.timestamp),
            Record::V4(_) | Record::Unsupported(_) => None,
        }
    }

    pub fn file_id128(&self) -> Option<FileId128> {
        match self {
            Record::V2(r) => Some(FileId128 {
                raw: u128::from(r.file_reference_number).to_le_bytes(),
            }),
            Record::V3(r) => Some(r.file_reference_number),
            Record::V4(r) => Some(r.file_reference_number),
            Record::Unsupported(_) => None,
        }
    }

    pub fn parent_file_id128(&self) -> Option<FileId128> {
        match self {
            Record::V2(r) => Some(FileId128 {
                raw: u128::from(r.parent_file_reference_number).to_le_bytes(),
            }),
            Record::V3(r) => Some(r.parent_file_reference_number),
            Record::V4(r) => Some(r.parent_file_reference_number),
            Record::Unsupported(_) => None,
        }
    }

    pub fn file_name(&self) -> Option<&str> {
        match self {
            Record::V2(r) => Some(&r.file_name),
            Record::V3(r) => Some(&r.file_name),
            Record::V4(_) | Record::Unsupported(_) => None,
        }
    }

    pub fn file_attributes(&self) -> Option<u32> {
        match self {
            Record::V2(r) => Some(r.file_attributes),
            Record::V3(r) => Some(r.file_attributes),
            Record::V4(_) | Record::Unsupported(_) => None,
        }
    }
}

/// Iterator over aligned, zero-padded USN records. Kernel-produced
/// `RecordLength` values include the zero tail padding and are multiples of
/// eight. Each item is either a typed record or one terminal parse error.
/// After an inconsistency the iterator always ends, so malformed input cannot
/// cause an unbounded loop.
#[derive(Debug)]
pub struct UsnRecordIter<'a> {
    input: &'a [u8],
    offset: usize,
    done: bool,
    pending_error: Option<ParseError>,
}

impl<'a> Iterator for UsnRecordIter<'a> {
    type Item = Result<Record<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(err) = self.pending_error.take() {
            self.done = true;
            return Some(Err(err));
        }
        if self.done {
            return None;
        }

        if self.offset >= self.input.len() {
            self.done = true;
            return None;
        }

        let remaining_slice = self.input.get(self.offset..).unwrap_or(&[]);
        if remaining_slice.iter().all(|byte| *byte == 0) {
            self.done = true;
            return None;
        }
        let remaining = remaining_slice.len();
        if remaining < 8 {
            self.done = true;
            return Some(Err(ParseError::Truncated {
                context: "USN record common header",
                offset: self.offset,
                needed: 8,
                available: remaining,
            }));
        }

        let offset = self.offset;
        let record_length = match u32_at(self.input, offset, "USN record length") {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        if record_length == 0 {
            self.done = true;
            return Some(Err(ParseError::InvalidUsnRecord {
                offset,
                reason: "zero record length in non-zero padding",
            }));
        }
        let record_len = match usize::try_from(record_length) {
            Ok(v) => v,
            Err(_) => {
                self.done = true;
                return Some(Err(ParseError::InvalidUsnRecord {
                    offset,
                    reason: "record length does not fit usize",
                }));
            }
        };
        if record_len < 8 {
            self.done = true;
            return Some(Err(ParseError::InvalidUsnRecord {
                offset,
                reason: "record length smaller than common header",
            }));
        }
        if !record_len.is_multiple_of(8) {
            self.done = true;
            return Some(Err(ParseError::InvalidUsnRecord {
                offset,
                reason: "record length is not eight-byte aligned",
            }));
        }
        if record_len > remaining {
            self.done = true;
            return Some(Err(ParseError::Truncated {
                context: "USN record",
                offset,
                needed: record_len,
                available: remaining,
            }));
        }

        let raw = match slice(self.input, offset, record_len, "USN record bytes") {
            Ok(v) => v,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        };
        let parsed = parse_record(raw, offset);

        if parsed.is_ok() {
            self.advance_after_record(record_len);
        } else {
            self.done = true;
        }
        Some(parsed)
    }
}

impl<'a> UsnRecordIter<'a> {
    fn strict(input: &'a [u8]) -> UsnRecordIter<'a> {
        UsnRecordIter {
            input,
            offset: 0,
            done: false,
            pending_error: None,
        }
    }

    fn with_offset(input: &'a [u8], offset: usize) -> UsnRecordIter<'a> {
        UsnRecordIter {
            input,
            offset,
            done: false,
            pending_error: None,
        }
    }

    fn advance_after_record(&mut self, record_len: usize) {
        let padded_len = record_len.checked_add(7).map(|n| n & !7usize);
        let Some(padded_len) = padded_len else {
            self.pending_error = Some(ParseError::IntegerOverflow("USN aligned record length"));
            return;
        };
        let record_end = match self.offset.checked_add(record_len) {
            Some(v) => v,
            None => {
                self.pending_error = Some(ParseError::IntegerOverflow("USN record end"));
                return;
            }
        };
        let padded_end = match self.offset.checked_add(padded_len) {
            Some(v) => v,
            None => {
                self.pending_error = Some(ParseError::IntegerOverflow("USN padding end"));
                return;
            }
        };

        if padded_end <= self.input.len() && padded_end > record_end {
            if let Some(padding) = self.input.get(record_end..padded_end) {
                if padding.iter().any(|byte| *byte != 0) {
                    self.pending_error = Some(ParseError::InvalidUsnRecord {
                        offset: record_end,
                        reason: "non-zero bytes in inter-record alignment padding",
                    });
                }
            }
        }
        self.offset = padded_end.min(self.input.len());
    }
}

/// Iterate a byte slice containing USN records.
///
/// This constructor is tolerant of raw FSCTL_READ_USN_JOURNAL output: if the
/// bytes at offset zero are not a plausible record but bytes at offset eight
/// are, the leading eight-byte next-USN prefix is skipped. Use
/// [`iterate_records`] for strict record-only input or [`parse_read_output`]
/// to explicitly retain that leading next USN.
pub fn iterate(input: &[u8]) -> UsnRecordIter<'_> {
    if !plausible_record_at(input, 0) && plausible_record_at(input, 8) {
        UsnRecordIter::with_offset(input, 8)
    } else {
        UsnRecordIter::strict(input)
    }
}

/// Strictly iterate input whose first byte is the first USN record.
pub fn iterate_records(input: &[u8]) -> UsnRecordIter<'_> {
    UsnRecordIter::strict(input)
}

/// Raw FSCTL_READ_USN_JOURNAL output with its leading next-USN value retained.
#[derive(Debug)]
pub struct UsnReadOutput<'a> {
    pub next_usn: i64,
    pub records: UsnRecordIter<'a>,
}

pub fn parse_read_output(input: &[u8]) -> Result<UsnReadOutput<'_>> {
    let next_usn = i64_at(input, 0, "USN read output next USN")?;
    Ok(UsnReadOutput {
        next_usn,
        records: UsnRecordIter::with_offset(input, 8),
    })
}

fn plausible_record_at(input: &[u8], offset: usize) -> bool {
    let Some(bytes) = input.get(offset..) else {
        return false;
    };
    if bytes.len() < 8 {
        return false;
    }
    let Ok(record_len) = u32_at(bytes, 0, "candidate USN length") else {
        return false;
    };
    let Ok(major) = u16_at(bytes, 4, "candidate USN major version") else {
        return false;
    };
    let minimum = match major {
        2 => 0x3c,
        3 => 0x4c,
        4 => 0x40,
        _ => 8,
    };
    usize::try_from(record_len).is_ok_and(|len| len >= minimum && len <= bytes.len())
}

fn parse_record<'a>(raw: &'a [u8], absolute_offset: usize) -> Result<Record<'a>> {
    let record_length = u32_at(raw, 0, "USN record length")?;
    let major_version = u16_at(raw, 4, "USN major version")?;
    let minor_version = u16_at(raw, 6, "USN minor version")?;
    match major_version {
        2 => parse_v2(
            raw,
            record_length,
            major_version,
            minor_version,
            absolute_offset,
        ),
        3 => parse_v3(
            raw,
            record_length,
            major_version,
            minor_version,
            absolute_offset,
        ),
        4 => parse_v4(
            raw,
            record_length,
            major_version,
            minor_version,
            absolute_offset,
        ),
        _ => Ok(Record::Unsupported(UnsupportedUsnRecord {
            record_length,
            major_version,
            minor_version,
            raw,
        })),
    }
}

fn parse_v2<'a>(
    raw: &'a [u8],
    record_length: u32,
    major_version: u16,
    minor_version: u16,
    absolute_offset: usize,
) -> Result<Record<'a>> {
    if raw.len() < 0x3c {
        return Err(ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "V2 record shorter than fixed header",
        });
    }
    let file_name_length = u16_at(raw, 0x38, "USN V2 filename length")?;
    let file_name_offset = u16_at(raw, 0x3a, "USN V2 filename offset")?;
    let file_name_units = parse_name(
        raw,
        usize::from(file_name_offset),
        usize::from(file_name_length),
        0x3c,
        absolute_offset,
    )?;
    if minor_version == 0 {
        let name_end = if file_name_length == 0 {
            0x3c
        } else {
            usize::from(file_name_offset)
                .checked_add(usize::from(file_name_length))
                .ok_or(ParseError::IntegerOverflow("USN V2 filename end"))?
        };
        validate_zero_tail(raw, name_end, absolute_offset)?;
    }
    Ok(Record::V2(UsnRecordV2 {
        record_length,
        major_version,
        minor_version,
        file_reference_number: u64_at(raw, 0x08, "USN V2 file reference")?,
        parent_file_reference_number: u64_at(raw, 0x10, "USN V2 parent file reference")?,
        usn: i64_at(raw, 0x18, "USN V2 USN")?,
        timestamp: i64_at(raw, 0x20, "USN V2 timestamp")?,
        reason: u32_at(raw, 0x28, "USN V2 reason")?,
        source_info: u32_at(raw, 0x2c, "USN V2 source info")?,
        security_id: u32_at(raw, 0x30, "USN V2 security id")?,
        file_attributes: u32_at(raw, 0x34, "USN V2 file attributes")?,
        file_name_length,
        file_name_offset,
        file_name: lossy_utf16(&file_name_units),
        file_name_units,
        raw,
    }))
}

fn parse_v3<'a>(
    raw: &'a [u8],
    record_length: u32,
    major_version: u16,
    minor_version: u16,
    absolute_offset: usize,
) -> Result<Record<'a>> {
    if raw.len() < 0x4c {
        return Err(ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "V3 record shorter than fixed header",
        });
    }
    let file_name_length = u16_at(raw, 0x48, "USN V3 filename length")?;
    let file_name_offset = u16_at(raw, 0x4a, "USN V3 filename offset")?;
    let file_name_units = parse_name(
        raw,
        usize::from(file_name_offset),
        usize::from(file_name_length),
        0x4c,
        absolute_offset,
    )?;
    if minor_version == 0 {
        let name_end = if file_name_length == 0 {
            0x4c
        } else {
            usize::from(file_name_offset)
                .checked_add(usize::from(file_name_length))
                .ok_or(ParseError::IntegerOverflow("USN V3 filename end"))?
        };
        validate_zero_tail(raw, name_end, absolute_offset)?;
    }
    Ok(Record::V3(UsnRecordV3 {
        record_length,
        major_version,
        minor_version,
        file_reference_number: file_id128_at(raw, 0x08, "USN V3 file id")?,
        parent_file_reference_number: file_id128_at(raw, 0x18, "USN V3 parent file id")?,
        usn: i64_at(raw, 0x28, "USN V3 USN")?,
        timestamp: i64_at(raw, 0x30, "USN V3 timestamp")?,
        reason: u32_at(raw, 0x38, "USN V3 reason")?,
        source_info: u32_at(raw, 0x3c, "USN V3 source info")?,
        security_id: u32_at(raw, 0x40, "USN V3 security id")?,
        file_attributes: u32_at(raw, 0x44, "USN V3 file attributes")?,
        file_name_length,
        file_name_offset,
        file_name: lossy_utf16(&file_name_units),
        file_name_units,
        raw,
    }))
}

fn parse_v4<'a>(
    raw: &'a [u8],
    record_length: u32,
    major_version: u16,
    minor_version: u16,
    absolute_offset: usize,
) -> Result<Record<'a>> {
    if raw.len() < 0x40 {
        return Err(ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "V4 record shorter than fixed header",
        });
    }
    let remaining_extents = u32_at(raw, 0x38, "USN V4 remaining extents")?;
    let number_of_extents = u16_at(raw, 0x3c, "USN V4 number of extents")?;
    let extent_size = u16_at(raw, 0x3e, "USN V4 extent size")?;
    let count = usize::from(number_of_extents);
    let stride = usize::from(extent_size);
    let mut extents = Vec::with_capacity(count);
    let mut extents_end = 0x40usize;
    if count != 0 {
        if stride < 16 {
            return Err(ParseError::InvalidUsnRecord {
                offset: absolute_offset,
                reason: "V4 extent size smaller than USN_RECORD_EXTENT",
            });
        }
        let total = count
            .checked_mul(stride)
            .ok_or(ParseError::IntegerOverflow("USN V4 extents byte length"))?;
        let end = 0x40usize
            .checked_add(total)
            .ok_or(ParseError::IntegerOverflow("USN V4 extents end"))?;
        if end > raw.len() {
            return Err(ParseError::InvalidUsnRecord {
                offset: absolute_offset,
                reason: "V4 extents extend beyond record length",
            });
        }
        extents_end = end;
        for index in 0..count {
            let extent_offset = 0x40usize
                .checked_add(
                    index
                        .checked_mul(stride)
                        .ok_or(ParseError::IntegerOverflow(
                            "USN V4 extent offset multiplication",
                        ))?,
                )
                .ok_or(ParseError::IntegerOverflow("USN V4 extent offset"))?;
            extents.push(UsnRecordExtent {
                offset: i64_at(raw, extent_offset, "USN V4 extent offset")?,
                length: i64_at(raw, extent_offset + 8, "USN V4 extent length")?,
            });
        }
    }

    if minor_version == 0 {
        validate_zero_tail(raw, extents_end, absolute_offset)?;
    }

    Ok(Record::V4(UsnRecordV4 {
        record_length,
        major_version,
        minor_version,
        file_reference_number: file_id128_at(raw, 0x08, "USN V4 file id")?,
        parent_file_reference_number: file_id128_at(raw, 0x18, "USN V4 parent file id")?,
        usn: i64_at(raw, 0x28, "USN V4 USN")?,
        reason: u32_at(raw, 0x30, "USN V4 reason")?,
        source_info: u32_at(raw, 0x34, "USN V4 source info")?,
        remaining_extents,
        number_of_extents,
        extent_size,
        extents,
        raw,
    }))
}

fn file_id128_at(data: &[u8], offset: usize, context: &'static str) -> Result<FileId128> {
    let bytes = slice(data, offset, 16, context)?;
    let mut raw = [0u8; 16];
    raw.copy_from_slice(bytes);
    Ok(FileId128 { raw })
}

fn validate_zero_tail(raw: &[u8], start: usize, absolute_offset: usize) -> Result<()> {
    if start > raw.len() {
        return Err(ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "variable payload extends beyond record length",
        });
    }
    if raw
        .get(start..)
        .is_some_and(|tail| tail.iter().any(|byte| *byte != 0))
    {
        return Err(ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "non-zero bytes in record tail padding",
        });
    }
    Ok(())
}

fn parse_name(
    raw: &[u8],
    offset: usize,
    byte_len: usize,
    fixed_header_end: usize,
    absolute_offset: usize,
) -> Result<Vec<u16>> {
    if byte_len == 0 {
        return Ok(Vec::new());
    }
    if offset < fixed_header_end {
        return Err(ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "filename overlaps fixed record header",
        });
    }
    let bytes =
        slice(raw, offset, byte_len, "USN filename").map_err(|_| ParseError::InvalidUsnRecord {
            offset: absolute_offset,
            reason: "filename extends beyond record length",
        })?;
    utf16_units(bytes).map_err(|_| ParseError::InvalidUsnRecord {
        offset: absolute_offset,
        reason: "filename byte length is odd",
    })
}
