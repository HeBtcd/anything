use crate::error::{ParseError, Result};

pub(crate) fn slice<'a>(
    data: &'a [u8],
    offset: usize,
    len: usize,
    context: &'static str,
) -> Result<&'a [u8]> {
    let end = offset.checked_add(len).ok_or(ParseError::Truncated {
        context,
        offset,
        needed: len,
        available: data.len(),
    })?;
    data.get(offset..end).ok_or(ParseError::Truncated {
        context,
        offset,
        needed: len,
        available: data.len(),
    })
}

pub(crate) fn u16_at(data: &[u8], offset: usize, context: &'static str) -> Result<u16> {
    let b = slice(data, offset, 2, context)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

pub(crate) fn i16_at(data: &[u8], offset: usize, context: &'static str) -> Result<i16> {
    Ok(u16_at(data, offset, context)? as i16)
}

pub(crate) fn u32_at(data: &[u8], offset: usize, context: &'static str) -> Result<u32> {
    let b = slice(data, offset, 4, context)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

pub(crate) fn i32_at(data: &[u8], offset: usize, context: &'static str) -> Result<i32> {
    Ok(u32_at(data, offset, context)? as i32)
}

pub(crate) fn u64_at(data: &[u8], offset: usize, context: &'static str) -> Result<u64> {
    let b = slice(data, offset, 8, context)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

pub(crate) fn i64_at(data: &[u8], offset: usize, context: &'static str) -> Result<i64> {
    Ok(u64_at(data, offset, context)? as i64)
}

pub(crate) fn u128_at(data: &[u8], offset: usize, context: &'static str) -> Result<u128> {
    let b = slice(data, offset, 16, context)?;
    let mut out = [0u8; 16];
    out.copy_from_slice(b);
    Ok(u128::from_le_bytes(out))
}

pub(crate) fn utf16_units(bytes: &[u8]) -> Result<Vec<u16>> {
    if bytes.len() % 2 != 0 {
        return Err(ParseError::InvalidAttributePayload(
            "odd-length UTF-16 byte string",
        ));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        out.push(u16::from_le_bytes([pair[0], pair[1]]));
    }
    Ok(out)
}

pub(crate) fn lossy_utf16(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}
