use crate::error::{ParseError, Result};
use crate::file_record::{
    attributes, Attribute, AttributeForm, AttributeType, FileRecord, FileReference,
};
use crate::read::{i64_at, lossy_utf16, slice, u16_at, u32_at, u64_at, utf16_units};

pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xa000_000c;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandardInformation {
    pub creation_time: i64,
    pub modification_time: i64,
    pub mft_change_time: i64,
    pub access_time: i64,
    pub file_attributes: u32,
    pub maximum_versions: Option<u32>,
    pub version_number: Option<u32>,
    pub class_id: Option<u32>,
    pub owner_id: Option<u32>,
    pub security_id: Option<u32>,
    pub quota_charged: Option<u64>,
    pub usn: Option<i64>,
}

pub fn parse_standard_information(value: &[u8]) -> Result<StandardInformation> {
    if value.len() < 0x24 {
        return Err(ParseError::Truncated {
            offset: 0,
            needed: 0x24,
            available: value.len(),
        });
    }
    Ok(StandardInformation {
        creation_time: i64_at(value, 0x00)?,
        modification_time: i64_at(value, 0x08)?,
        mft_change_time: i64_at(value, 0x10)?,
        access_time: i64_at(value, 0x18)?,
        file_attributes: u32_at(value, 0x20)?,
        maximum_versions: if value.len() >= 0x28 {
            Some(u32_at(
                value,
                0x24
            )?)
        } else {
            None
        },
        version_number: if value.len() >= 0x2c {
            Some(u32_at(value, 0x28)?)
        } else {
            None
        },
        class_id: if value.len() >= 0x30 {
            Some(u32_at(value, 0x2c)?)
        } else {
            None
        },
        owner_id: if value.len() >= 0x34 {
            Some(u32_at(value, 0x30)?)
        } else {
            None
        },
        security_id: if value.len() >= 0x38 {
            Some(u32_at(value, 0x34)?)
        } else {
            None
        },
        quota_charged: if value.len() >= 0x40 {
            Some(u64_at(value, 0x38)?)
        } else {
            None
        },
        usn: if value.len() >= 0x48 {
            Some(u64_at(value, 0x40)? as i64)
        } else {
            None
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNameNamespace {
    Posix,
    Win32,
    Dos,
    Win32AndDos,
    Unknown(u8),
}

impl FileNameNamespace {
    pub fn from_u8(raw: u8) -> FileNameNamespace {
        match raw {
            0 => FileNameNamespace::Posix,
            1 => FileNameNamespace::Win32,
            2 => FileNameNamespace::Dos,
            3 => FileNameNamespace::Win32AndDos,
            other => FileNameNamespace::Unknown(other),
        }
    }

    pub fn raw(self) -> u8 {
        match self {
            FileNameNamespace::Posix => 0,
            FileNameNamespace::Win32 => 1,
            FileNameNamespace::Dos => 2,
            FileNameNamespace::Win32AndDos => 3,
            FileNameNamespace::Unknown(raw) => raw,
        }
    }

    pub fn is_standalone_dos_8_3(self) -> bool {
        self.raw() == 2
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileNameAttribute {
    pub parent: FileReference,
    pub creation_time: i64,
    pub modification_time: i64,
    pub mft_change_time: i64,
    pub access_time: i64,
    pub allocated_size: u64,
    pub real_size: u64,
    pub flags: u32,
    pub reparse_or_extended_attributes: u32,
    pub name_length_chars: u8,
    pub namespace: FileNameNamespace,
    pub namespace_raw: u8,
    pub name_units: Vec<u16>,
    pub name: String,
}

impl FileNameAttribute {
    pub fn is_dos_8_3(&self) -> bool {
        self.namespace.is_standalone_dos_8_3()
    }
}

pub fn parse_file_name(value: &[u8]) -> Result<FileNameAttribute> {
    if value.len() < 0x42 {
        return Err(ParseError::Truncated {
            offset: 0,
            needed: 0x42,
            available: value.len(),
        });
    }
    let name_length_chars = *slice(value, 0x40, 1)?
        .first()
        .ok_or(ParseError::InvalidAttributePayload)?;
    let namespace_raw = *slice(value, 0x41, 1)?
        .first()
        .ok_or(ParseError::InvalidAttributePayload)?;
    let byte_len = usize::from(name_length_chars)
        .checked_mul(2)
        .ok_or(ParseError::IntegerOverflow)?;
    let name_bytes = slice(value, 0x42, byte_len)?;
    let name_units = utf16_units(name_bytes)?;
    Ok(FileNameAttribute {
        parent: FileReference::new(u64_at(value, 0x00)?),
        creation_time: i64_at(value, 0x08)?,
        modification_time: i64_at(value, 0x10)?,
        mft_change_time: i64_at(value, 0x18)?,
        access_time: i64_at(value, 0x20)?,
        allocated_size: u64_at(value, 0x28)?,
        real_size: u64_at(value, 0x30)?,
        flags: u32_at(value, 0x38)?,
        reparse_or_extended_attributes: u32_at(value, 0x3c)?,
        name_length_chars,
        namespace: FileNameNamespace::from_u8(namespace_raw),
        namespace_raw,
        name: lossy_utf16(&name_units),
        name_units,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeListEntry {
    pub type_code: u32,
    pub attribute_type: AttributeType,
    pub entry_length: u16,
    pub name_length_chars: u8,
    pub name_offset: u8,
    pub lowest_vcn: u64,
    pub base_file_reference: FileReference,
    pub instance: u16,
    pub name_units: Vec<u16>,
    pub name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum AttributeListPayload<'a> {
    Resident(Vec<AttributeListEntry>),
    NonResident { data_runs: &'a [u8] },
}

pub fn parse_attribute_list_entries(value: &[u8]) -> Result<Vec<AttributeListEntry>> {
    const MIN_ENTRY: usize = 0x1a;
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos < value.len() {
        let remaining = value.len() - pos;
        if remaining < 6 {
            if value
                .get(pos..)
                .is_some_and(|tail| tail.iter().all(|b| *b == 0))
            {
                break;
            }
            return Err(ParseError::Truncated {
                offset: pos,
                needed: 6,
                available: remaining,
            });
        }
        let entry_len = usize::from(u16_at(value, pos + 4)?);
        if entry_len < MIN_ENTRY {
            return Err(ParseError::InvalidAttributePayload);
        }
        let entry_end = pos
            .checked_add(entry_len)
            .ok_or(ParseError::IntegerOverflow)?;
        if entry_end > value.len() {
            return Err(ParseError::Truncated {
                offset: pos,
                needed: entry_len,
                available: remaining,
            });
        }
        let entry = slice(value, pos, entry_len)?;
        let type_code = u32_at(entry, 0)?;
        let name_length_chars = *slice(entry, 6, 1)?
            .first()
            .ok_or(ParseError::InvalidAttributePayload)?;
        let name_offset = *slice(entry, 7, 1)?
            .first()
            .ok_or(ParseError::InvalidAttributePayload)?;
        let name_units = if name_length_chars == 0 {
            Vec::new()
        } else {
            let byte_len = usize::from(name_length_chars).checked_mul(2).ok_or(
                ParseError::IntegerOverflow,
            )?;
            let name_bytes = slice(
                entry,
                usize::from(name_offset),
                byte_len
            )
            .map_err(|_| {
                ParseError::InvalidAttributePayload
            })?;
            utf16_units(name_bytes)?
        };
        entries.push(AttributeListEntry {
            type_code,
            attribute_type: AttributeType::from_u32(type_code),
            entry_length: entry_len as u16,
            name_length_chars,
            name_offset,
            lowest_vcn: u64_at(entry, 0x08)?,
            base_file_reference: FileReference::new(u64_at(
                entry,
                0x10
            )?),
            instance: u16_at(entry, 0x18)?,
            name: if name_units.is_empty() && name_length_chars == 0 {
                None
            } else {
                Some(lossy_utf16(&name_units))
            },
            name_units,
        });
        pos = entry_end;
    }
    Ok(entries)
}

#[derive(Debug, Clone)]
pub struct DataAttribute<'a> {
    pub name: Option<String>,
    pub form: DataAttributeForm<'a>,
}

#[derive(Debug, Clone)]
pub enum DataAttributeForm<'a> {
    Resident {
        value: &'a [u8],
    },
    NonResident {
        lowest_vcn: u64,
        highest_vcn: u64,
        allocated_size: u64,
        real_size: u64,
        initialized_size: u64,
        compressed_size: Option<u64>,
        data_runs: &'a [u8],
    },
}

impl<'a> DataAttribute<'a> {
    pub fn authoritative_size(&self) -> u64 {
        match &self.form {
            DataAttributeForm::Resident { value } => value.len() as u64,
            DataAttributeForm::NonResident { real_size, .. } => *real_size,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReparseTarget {
    pub kind: ReparseTargetKind,
    pub substitute_name_units: Vec<u16>,
    pub substitute_name: String,
    pub print_name_units: Vec<u16>,
    pub print_name: String,
    pub flags: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReparseTargetKind {
    MountPointOrJunction,
    Symlink,
}

impl ReparseTarget {
    pub fn target(&self) -> &str {
        if self.print_name.is_empty() {
            &self.substitute_name
        } else {
            &self.print_name
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReparsePoint<'a> {
    pub tag: u32,
    pub data_length: u16,
    pub reserved: u16,
    pub data: &'a [u8],
    pub target: Option<ReparseTarget>,
}

pub fn parse_reparse_point(value: &[u8]) -> Result<ReparsePoint<'_>> {
    if value.len() < 8 {
        return Err(ParseError::Truncated {
            offset: 0,
            needed: 8,
            available: value.len(),
        });
    }
    let tag = u32_at(value, 0)?;
    let data_length = u16_at(value, 4)?;
    let reserved = u16_at(value, 6)?;
    let data_len = usize::from(data_length);
    let data_end = 8usize
        .checked_add(data_len)
        .ok_or(ParseError::IntegerOverflow)?;
    if data_end > value.len() {
        return Err(ParseError::Truncated {
            offset: 8,
            needed: data_len,
            available: value.len().saturating_sub(8),
        });
    }
    let data = slice(value, 8, data_len)?;
    let target = match tag {
        IO_REPARSE_TAG_MOUNT_POINT => parse_mount_point_target(data).ok(),
        IO_REPARSE_TAG_SYMLINK => parse_symlink_target(data).ok(),
        _ => None,
    };
    Ok(ReparsePoint {
        tag,
        data_length,
        reserved,
        data,
        target,
    })
}

pub fn parse_mount_point_target(data: &[u8]) -> Result<ReparseTarget> {
    parse_path_target(data, 8, None, ReparseTargetKind::MountPointOrJunction)
}

pub fn parse_symlink_target(data: &[u8]) -> Result<ReparseTarget> {
    if data.len() < 12 {
        return Err(ParseError::InvalidReparsePoint);
    }
    let flags = u32_at(data, 8)?;
    parse_path_target(data, 12, Some(flags), ReparseTargetKind::Symlink)
}

fn parse_path_target(
    data: &[u8],
    path_buffer_offset: usize,
    flags: Option<u32>,
    kind: ReparseTargetKind,
) -> Result<ReparseTarget> {
    if data.len() < path_buffer_offset {
        return Err(ParseError::InvalidReparsePoint);
    }
    let subst_offset = usize::from(u16_at(data, 0)?);
    let subst_len = usize::from(u16_at(data, 2)?);
    let print_offset = usize::from(u16_at(data, 4)?);
    let print_len = usize::from(u16_at(data, 6)?);

    let subst_start = path_buffer_offset
        .checked_add(subst_offset)
        .ok_or(ParseError::IntegerOverflow)?;
    let print_start = path_buffer_offset
        .checked_add(print_offset)
        .ok_or(ParseError::IntegerOverflow)?;
    let subst_bytes = slice(data, subst_start, subst_len)
        .map_err(|_| ParseError::InvalidReparsePoint)?;
    let print_bytes = slice(data, print_start, print_len)
        .map_err(|_| ParseError::InvalidReparsePoint)?;
    let substitute_name_units = utf16_units(subst_bytes)
        .map_err(|_| ParseError::InvalidReparsePoint)?;
    let print_name_units = utf16_units(print_bytes)
        .map_err(|_| ParseError::InvalidReparsePoint)?;
    let substitute_name = trim_trailing_nul_units(&substitute_name_units);
    let print_name = trim_trailing_nul_units(&print_name_units);
    Ok(ReparseTarget {
        kind,
        substitute_name: lossy_utf16(substitute_name),
        substitute_name_units,
        print_name: lossy_utf16(print_name),
        print_name_units,
        flags,
    })
}

fn trim_trailing_nul_units(units: &[u16]) -> &[u16] {
    let mut end = units.len();
    while end > 0 && units.get(end - 1).copied() == Some(0) {
        end -= 1;
    }
    units.get(..end).unwrap_or(&[])
}

impl<'a> Attribute<'a> {
    pub fn standard_information(&self) -> Result<Option<StandardInformation>> {
        if self.attribute_type != AttributeType::StandardInformation {
            return Ok(None);
        }
        let value = self
            .resident_value()
            .ok_or(ParseError::InvalidAttributePayload)?;
        parse_standard_information(value).map(Some)
    }

    pub fn file_name(&self) -> Result<Option<FileNameAttribute>> {
        if self.attribute_type != AttributeType::FileName {
            return Ok(None);
        }
        let value = self
            .resident_value()
            .ok_or(ParseError::InvalidAttributePayload)?;
        parse_file_name(value).map(Some)
    }

    pub fn attribute_list(&self) -> Result<Option<AttributeListPayload<'a>>> {
        if self.attribute_type != AttributeType::AttributeList {
            return Ok(None);
        }
        match &self.form {
            AttributeForm::Resident(resident) => parse_attribute_list_entries(resident.value)
                .map(AttributeListPayload::Resident)
                .map(Some),
            AttributeForm::NonResident(nonresident) => {
                Ok(Some(AttributeListPayload::NonResident {
                    data_runs: nonresident.data_runs,
                }))
            }
        }
    }

    pub fn data_attribute(&self) -> Result<Option<DataAttribute<'a>>> {
        if self.attribute_type != AttributeType::Data {
            return Ok(None);
        }
        let form = match &self.form {
            AttributeForm::Resident(resident) => DataAttributeForm::Resident {
                value: resident.value,
            },
            AttributeForm::NonResident(nonresident) => DataAttributeForm::NonResident {
                lowest_vcn: nonresident.lowest_vcn,
                highest_vcn: nonresident.highest_vcn,
                allocated_size: nonresident.allocated_size,
                real_size: nonresident.real_size,
                initialized_size: nonresident.initialized_size,
                compressed_size: nonresident.compressed_size,
                data_runs: nonresident.data_runs,
            },
        };
        Ok(Some(DataAttribute {
            name: self.name.clone(),
            form,
        }))
    }

    pub fn reparse_point(&self) -> Result<Option<ReparsePoint<'a>>> {
        if self.attribute_type != AttributeType::ReparsePoint {
            return Ok(None);
        }
        let value = self
            .resident_value()
            .ok_or(ParseError::InvalidAttributePayload)?;
        parse_reparse_point(value).map(Some)
    }
}

pub fn file_names(record: &FileRecord) -> Result<Vec<FileNameAttribute>> {
    let mut out = Vec::new();
    for attr in attributes(record)? {
        if let Some(name) = attr.file_name()? {
            out.push(name);
        }
    }
    Ok(out)
}

pub fn data_attributes(record: &FileRecord) -> Result<Vec<DataAttribute<'_>>> {
    let mut out = Vec::new();
    for attr in attributes(record)? {
        if let Some(data) = attr.data_attribute()? {
            out.push(data);
        }
    }
    Ok(out)
}

pub fn unnamed_data_size(record: &FileRecord) -> Result<Option<u64>> {
    for attr in attributes(record)? {
        if attr.attribute_type == AttributeType::Data && attr.name.is_none() {
            if let Some(data) = attr.data_attribute()? {
                return Ok(Some(data.authoritative_size()));
            }
        }
    }
    Ok(None)
}
