use std::fmt;

use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;

use crate::error::{Error, Result};
use crate::ffi::{last_os_error, wide_null};

/// A UUID in canonical text byte order.
///
/// This crate intentionally avoids pulling in a UUID crate for one small
/// parser. The byte order is the conventional string byte order used in
/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, not the in-memory little-endian
/// layout of the first three Windows GUID fields.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Uuid([u8; 16]);

impl Uuid {
    /// Parses a canonical UUID, with or without surrounding braces.
    pub fn parse(input: &str) -> Result<Self> {
        let original = input;
        let inner = if input.starts_with('{') && input.ends_with('}') && input.len() == 38 {
            &input[1..37]
        } else {
            input
        };
        if inner.len() != 36 {
            return Err(Error::InvalidGuid(original.to_owned()));
        }

        let bytes = inner.as_bytes();
        for hyphen in [8usize, 13, 18, 23] {
            if bytes[hyphen] != b'-' {
                return Err(Error::InvalidGuid(original.to_owned()));
            }
        }

        let mut nibbles = [0u8; 32];
        let mut nibble_index = 0usize;
        for (index, byte) in bytes.iter().copied().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                continue;
            }
            let value = (byte as char)
                .to_digit(16)
                .ok_or_else(|| Error::InvalidGuid(original.to_owned()))?
                as u8;
            nibbles[nibble_index] = value;
            nibble_index += 1;
        }
        if nibble_index != 32 {
            return Err(Error::InvalidGuid(original.to_owned()));
        }

        let mut out = [0u8; 16];
        for index in 0..16 {
            out[index] = (nibbles[index * 2] << 4) | nibbles[index * 2 + 1];
        }
        Ok(Self(out))
    }

    /// Extracts and parses the GUID from `\\?\Volume{guid}\`.
    pub fn parse_volume_path(path: &str) -> Result<Self> {
        let start = path
            .find('{')
            .ok_or_else(|| Error::InvalidGuid(path.to_owned()))?;
        let end = path[start..]
            .find('}')
            .map(|relative| start + relative)
            .ok_or_else(|| Error::InvalidGuid(path.to_owned()))?;
        Self::parse(&path[start..=end])
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub fn to_braced_string(self) -> String {
        format!("{{{self}}}")
    }
}

impl From<[u8; 16]> for Uuid {
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl From<Uuid> for [u8; 16] {
    fn from(uuid: Uuid) -> Self {
        uuid.0
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                formatter.write_str("-")?;
            }
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Uuid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Uuid({self})")
    }
}

impl core::str::FromStr for Uuid {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self> {
        Self::parse(input)
    }
}

/// Resolves a drive letter to the Windows volume GUID path, normally shaped
/// like `\\?\Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}\`.
///
/// This uses `GetVolumeNameForVolumeMountPointW`; `QueryDosDeviceW` is not a
/// substitute because it returns a device object path such as
/// `\Device\HarddiskVolumeN`, not the volume GUID path required by the
/// cross-crate watermark contract.
pub fn volume_guid_path(letter: &str) -> Result<String> {
    const OP: &str = "GetVolumeNameForVolumeMountPointW";
    let mount_point = normalize_mount_point(letter)?;
    let input = wide_null(&mount_point);
    let mut output = [0u16; 256];

    // SAFETY: `input` is a valid null-terminated UTF-16 string. `output` is a
    // writable UTF-16 buffer whose length in characters is supplied exactly.
    // No pointers are retained by the API after the synchronous call.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(input.as_ptr(), output.as_mut_ptr(), output.len() as u32)
    };
    if ok == 0 {
        return Err(last_os_error(OP).into());
    }

    let len = output
        .iter()
        .position(|unit| *unit == 0)
        .ok_or_else(|| Error::malformed(OP, "volume name was not null-terminated"))?;
    String::from_utf16(&output[..len])
        .map_err(|_| Error::malformed(OP, "volume name was not valid UTF-16"))
}

/// Resolves a drive letter and parses the GUID out of its volume GUID path.
pub fn volume_guid(letter: &str) -> Result<Uuid> {
    let path = volume_guid_path(letter)?;
    Uuid::parse_volume_path(&path)
}

fn normalize_mount_point(input: &str) -> Result<String> {
    let trimmed = input.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() == 1 && chars[0].is_ascii_alphabetic() {
        return Ok(format!("{}:\\", chars[0].to_ascii_uppercase()));
    }
    if chars.len() >= 2
        && chars[0].is_ascii_alphabetic()
        && chars[1] == ':'
        && (chars.len() == 2 || (chars.len() == 3 && matches!(chars[2], '\\' | '/')))
    {
        return Ok(format!("{}:\\", chars[0].to_ascii_uppercase()));
    }
    Err(Error::InvalidVolumePath(input.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uuid_text() {
        let uuid = Uuid::parse("{00112233-4455-6677-8899-aabbccddeeff}").unwrap();
        assert_eq!(
            uuid.as_bytes(),
            &[
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ]
        );
        assert_eq!(uuid.to_string(), "00112233-4455-6677-8899-aabbccddeeff");
        assert_eq!(
            Uuid::parse_volume_path("\\\\?\\Volume{00112233-4455-6677-8899-aabbccddeeff}\\")
                .unwrap(),
            uuid
        );
    }
}
