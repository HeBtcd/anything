use crate::error::{ParseError, Result};
use crate::read::{slice, u16_at, u64_at};

/// Parsed NTFS BIOS parameter block/boot sector fields.
///
/// Multi-byte fields retain their little-endian on-disk meaning. The two LCN
/// fields are exposed as bit-exact `u64` values; valid volumes always contain
/// non-negative LCNs there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootSector {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub cluster_size: u32,
    pub total_sectors: u64,
    pub mft_lcn: u64,
    pub mft_mirror_lcn: u64,
    /// Raw signed byte at offset 0x40.
    pub clusters_per_file_record: i8,
    /// Raw signed byte at offset 0x44.
    pub clusters_per_index_record: i8,
    pub file_record_size: u32,
    pub index_record_size: u32,
    pub volume_serial_number: u64,
    /// Bytes at offsets 0x1fe..0x200, normally 0xaa55. This is exposed rather
    /// than enforced because the contract only requires NTFS/BPB validation.
    pub boot_signature: u16,
}

impl BootSector {
    /// Parse an NTFS boot sector. The input must contain at least one
    /// 512-byte sector; extra bytes are ignored.
    pub fn parse(input: &[u8]) -> Result<BootSector> {
        const MIN_BOOT_SECTOR: usize = 512;
        if input.len() < MIN_BOOT_SECTOR {
            return Err(ParseError::Truncated {
                context: "boot sector",
                offset: 0,
                needed: MIN_BOOT_SECTOR,
                available: input.len(),
            });
        }

        let oem = slice(input, 0x03, 8, "boot sector OEM id")?;
        if oem != b"NTFS    " {
            return Err(ParseError::InvalidOemId);
        }

        let bytes_per_sector = u16_at(input, 0x0b, "bytes per sector")?;
        if !(512..=4096).contains(&bytes_per_sector) || !bytes_per_sector.is_power_of_two() {
            return Err(ParseError::InvalidBytesPerSector(bytes_per_sector));
        }

        let sectors_per_cluster = *slice(input, 0x0d, 1, "sectors per cluster")?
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
            .ok_or(ParseError::InvalidSize("cluster size overflow"))?;

        let total_sectors = u64_at(input, 0x28, "total sectors")?;
        let mft_lcn = u64_at(input, 0x30, "$MFT LCN")?;
        let mft_mirror_lcn = u64_at(input, 0x38, "$MFTMirr LCN")?;
        let cluster_count = total_sectors / u64::from(sectors_per_cluster);
        if cluster_count == 0 {
            return Err(ParseError::InvalidBootField(
                "total sectors is smaller than one cluster",
            ));
        }
        if mft_lcn >= cluster_count {
            return Err(ParseError::InvalidBootField("$MFT LCN outside volume"));
        }
        if mft_mirror_lcn >= cluster_count {
            return Err(ParseError::InvalidBootField("$MFTMirr LCN outside volume"));
        }

        let clusters_per_file_record = *slice(input, 0x40, 1, "clusters per file record")?
            .first()
            .ok_or(ParseError::InvalidSize(
            "missing clusters-per-file-record byte",
        ))? as i8;
        let clusters_per_index_record = *slice(input, 0x44, 1, "clusters per index record")?
            .first()
            .ok_or(ParseError::InvalidSize(
                "missing clusters-per-index-record byte",
            ))? as i8;

        let file_record_size =
            derive_ntfs_record_size(clusters_per_file_record, cluster_size, "file record size")?;
        let index_record_size =
            derive_ntfs_record_size(clusters_per_index_record, cluster_size, "index record size")?;

        let volume_serial_number = u64_at(input, 0x48, "volume serial number")?;
        let boot_signature = u16_at(input, 0x1fe, "boot sector signature")?;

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

    /// Alias using the NTFS metadata-file spelling `$MFTMirr`.
    pub fn mftmirr_lcn(&self) -> u64 {
        self.mft_mirror_lcn
    }
}

fn derive_ntfs_record_size(encoded: i8, cluster_size: u32, what: &'static str) -> Result<u32> {
    if encoded == 0 {
        return Err(ParseError::InvalidSize("zero encoded record size"));
    }
    if encoded > 0 {
        return cluster_size
            .checked_mul(u32::try_from(encoded).map_err(|_| ParseError::InvalidSize(what))?)
            .ok_or(ParseError::InvalidSize("positive record size overflow"));
    }

    let shift = u32::from(encoded.unsigned_abs());
    if shift >= 32 {
        return Err(ParseError::InvalidSize(
            "negative record size exponent too large",
        ));
    }
    1u32.checked_shl(shift)
        .ok_or(ParseError::InvalidSize("negative record size overflow"))
}
