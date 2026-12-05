use crate::error::{ParseError, Result};
use crate::read::{slice, u16_at, u64_at};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootSector {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub cluster_size: u32,
    pub total_sectors: u64,
    pub mft_lcn: u64,
    pub mft_mirror_lcn: u64,
    pub clusters_per_file_record: i8,
    pub clusters_per_index_record: i8,
    pub file_record_size: u32,
    pub index_record_size: u32,
    pub volume_serial_number: u64,
    pub boot_signature: u16,
}

impl BootSector {
    pub fn parse(input: &[u8]) -> Result<BootSector> {
        const MIN_BOOT_SECTOR: usize = 512;
        if input.len() < MIN_BOOT_SECTOR {
            return Err(ParseError::Truncated {
                offset: 0,
                needed: MIN_BOOT_SECTOR,
                available: input.len(),
            });
        }

        let oem = slice(input, 0x03, 8)?;
        if oem != b"NTFS    " {
            return Err(ParseError::InvalidOemId);
        }

        let bytes_per_sector = u16_at(input, 0x0b)?;
        if !(512..=4096).contains(&bytes_per_sector) || !bytes_per_sector.is_power_of_two() {
            return Err(ParseError::InvalidBytesPerSector(bytes_per_sector));
        }

        let sectors_per_cluster = *slice(input, 0x0d, 1)?
            .first()
            .ok_or(ParseError::InvalidSectorsPerCluster(0))?;
        if sectors_per_cluster == 0
            || sectors_per_cluster > 128
            || !sectors_per_cluster.is_power_of_two()
        {
            return Err(ParseError::InvalidSectorsPerCluster(sectors_per_cluster));
        }

        let cluster_size = u32::from(bytes_per_sector)
            .checked_mul(u32::from(sectors_per_cluster))
            .ok_or(ParseError::InvalidSize)?;

        let total_sectors = u64_at(input, 0x28)?;
        let mft_lcn = u64_at(input, 0x30)?;
        let mft_mirror_lcn = u64_at(input, 0x38)?;
        let cluster_count = total_sectors / u64::from(sectors_per_cluster);
        if cluster_count == 0 {
            return Err(ParseError::InvalidBootField);
        }
        if mft_lcn >= cluster_count {
            return Err(ParseError::InvalidBootField);
        }
        if mft_mirror_lcn >= cluster_count {
            return Err(ParseError::InvalidBootField);
        }

        let clusters_per_file_record = *slice(input, 0x40, 1)?
            .first()
            .ok_or(ParseError::InvalidSize)? as i8;
        let clusters_per_index_record = *slice(input, 0x44, 1)?
            .first()
            .ok_or(ParseError::InvalidSize)? as i8;

        let file_record_size =
            derive_ntfs_record_size(clusters_per_file_record, cluster_size)?;
        let index_record_size =
            derive_ntfs_record_size(clusters_per_index_record, cluster_size)?;

        let volume_serial_number = u64_at(input, 0x48)?;
        let boot_signature = u16_at(input, 0x1fe)?;

        Ok(BootSector {
            bytes_per_sector,
            sectors_per_cluster,
            cluster_size,
            total_sectors,
            mft_lcn,
            mft_mirror_lcn,
            clusters_per_file_record,
            clusters_per_index_record,
            file_record_size,
            index_record_size,
            volume_serial_number,
            boot_signature,
        })
    }

    pub fn mftmirr_lcn(&self) -> u64 {
        self.mft_mirror_lcn
    }
}

fn derive_ntfs_record_size(encoded: i8, cluster_size: u32) -> Result<u32> {
    if encoded == 0 {
        return Err(ParseError::InvalidSize);
    }
    if encoded > 0 {
        return cluster_size
            .checked_mul(u32::from(encoded as u8))
            .ok_or(ParseError::InvalidSize);
    }

    let shift = u32::from(encoded.unsigned_abs());
    if shift >= 32 {
        return Err(ParseError::InvalidSize);
    }
    1u32.checked_shl(shift)
        .ok_or(ParseError::InvalidSize)
}
