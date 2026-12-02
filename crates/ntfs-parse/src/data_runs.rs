use crate::error::{ParseError, Result};

/// One decoded NTFS cluster run.
///
/// `lcn` is `None` for sparse runs. `delta` is the signed LCN delta exactly as
/// encoded for non-sparse runs. `vcn` is the first virtual cluster covered by
/// this run, accumulated from the start of the runlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRun {
    pub vcn: u64,
    pub length: u64,
    pub lcn: Option<u64>,
    pub delta: Option<i64>,
}

impl DataRun {
    pub fn is_sparse(&self) -> bool {
        self.lcn.is_none()
    }
}

/// Decode an NTFS run-length-encoded cluster runlist.
///
/// The input must contain the zero terminator byte. Bytes after the first
/// terminator are ignored because real attributes often include alignment
/// padding there. Zero-length runs, field widths greater than eight, signed
/// arithmetic overflow, negative resulting LCNs, VCN overflow, and overlapping
/// physical extents are rejected.
pub fn decode(input: &[u8]) -> Result<Vec<DataRun>> {
    let mut pos = 0usize;
    let mut runs = Vec::new();
    let mut current_vcn = 0u64;
    let mut current_lcn = 0i64;

    loop {
        let header_offset = pos;
        let header = *input.get(pos).ok_or(ParseError::Truncated {
            context: "data run terminator",
            offset: pos,
            needed: 1,
            available: input.len(),
        })?;
        pos = pos
            .checked_add(1)
            .ok_or(ParseError::IntegerOverflow("data run cursor"))?;

        if header == 0 {
            break;
        }

        let length_size = usize::from(header & 0x0f);
        let offset_size = usize::from(header >> 4);
        if length_size == 0 {
            return Err(ParseError::InvalidDataRun {
                offset: header_offset,
                reason: "run length field has zero width",
            });
        }
        if length_size > 8 || offset_size > 8 {
            return Err(ParseError::InvalidDataRun {
                offset: header_offset,
                reason: "run field width exceeds eight bytes",
            });
        }

        let length_bytes = input
            .get(
                pos..pos
                    .checked_add(length_size)
                    .ok_or(ParseError::IntegerOverflow("data run length cursor"))?,
            )
            .ok_or(ParseError::Truncated {
                context: "data run length",
                offset: pos,
                needed: length_size,
                available: input.len(),
            })?;
        let mut length = 0u64;
        for (shift, byte) in length_bytes.iter().enumerate() {
            length |= u64::from(*byte)
                .checked_shl(u32::try_from(shift).unwrap_or(0).saturating_mul(8))
                .ok_or(ParseError::IntegerOverflow("data run length"))?;
        }
        pos = pos
            .checked_add(length_size)
            .ok_or(ParseError::IntegerOverflow("data run cursor"))?;

        if length == 0 {
            return Err(ParseError::InvalidDataRun {
                offset: header_offset,
                reason: "zero-length run",
            });
        }

        let offset_bytes = input
            .get(
                pos..pos
                    .checked_add(offset_size)
                    .ok_or(ParseError::IntegerOverflow("data run offset cursor"))?,
            )
            .ok_or(ParseError::Truncated {
                context: "data run signed offset",
                offset: pos,
                needed: offset_size,
                available: input.len(),
            })?;
        let delta = if offset_size == 0 {
            None
        } else {
            Some(decode_signed_little_endian(offset_bytes))
        };
        pos = pos
            .checked_add(offset_size)
            .ok_or(ParseError::IntegerOverflow("data run cursor"))?;

        let vcn = current_vcn;
        current_vcn = current_vcn
            .checked_add(length)
            .ok_or(ParseError::IntegerOverflow("data run VCN accumulation"))?;

        let lcn = if let Some(delta) = delta {
            current_lcn = current_lcn
                .checked_add(delta)
                .ok_or(ParseError::IntegerOverflow("data run LCN accumulation"))?;
            if current_lcn < 0 {
                return Err(ParseError::InvalidDataRun {
                    offset: header_offset,
                    reason: "resulting LCN is negative",
                });
            }
            Some(
                u64::try_from(current_lcn).map_err(|_| ParseError::InvalidDataRun {
                    offset: header_offset,
                    reason: "resulting LCN does not fit u64",
                })?,
            )
        } else {
            None
        };

        runs.push(DataRun {
            vcn,
            length,
            lcn,
            delta,
        });
    }

    reject_overlapping_extents(&runs)?;
    Ok(runs)
}

fn decode_signed_little_endian(bytes: &[u8]) -> i64 {
    let mut value = 0u64;
    for (index, byte) in bytes.iter().enumerate() {
        let shift = index.saturating_mul(8);
        if shift < 64 {
            value |= u64::from(*byte) << shift;
        }
    }

    let bits = bytes.len().saturating_mul(8);
    if bits > 0 && bits < 64 {
        let sign_bit = 1u64 << (bits - 1);
        if value & sign_bit != 0 {
            value |= u64::MAX << bits;
        }
    }
    value as i64
}

fn reject_overlapping_extents(runs: &[DataRun]) -> Result<()> {
    let mut extents = Vec::new();
    for run in runs {
        if let Some(start) = run.lcn {
            let end = start
                .checked_add(run.length)
                .ok_or(ParseError::IntegerOverflow("data run physical extent end"))?;
            extents.push((start, end));
        }
    }
    extents.sort_unstable();
    for pair in extents.windows(2) {
        let previous = pair[0];
        let next = pair[1];
        if next.0 < previous.1 {
            return Err(ParseError::InvalidDataRun {
                offset: 0,
                reason: "non-sparse physical extents overlap",
            });
        }
    }
    Ok(())
}
