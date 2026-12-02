/// Number of 100ns ticks between 1601-01-01 UTC (NTFS/FILETIME epoch) and
/// 1970-01-01 UTC (Unix epoch).
pub const NTFS_UNIX_EPOCH_DIFFERENCE: u64 = 116_444_736_000_000_000;

/// FILETIME and NTFS timestamps are the same 100ns-tick epoch representation.
/// The input is the bit-exact unsigned FILETIME assembly; the result is the
/// signed `ntfs-time` representation used by the workspace contract.
pub fn filetime_to_ntfs_time(filetime: u64) -> i64 {
    filetime as i64
}

/// Inverse of [`filetime_to_ntfs_time`], preserving the exact bit pattern.
pub fn ntfs_time_to_filetime(ntfs_time: i64) -> u64 {
    ntfs_time as u64
}

/// Convert signed NTFS 100ns ticks to Unix nanoseconds, returning `None` if
/// either the epoch subtraction or the i64 nanoseconds result overflows.
pub fn ntfs_time_to_unix_nanos(ntfs_time: i64) -> Option<i64> {
    let unix_ticks = i128::from(ntfs_time).checked_sub(i128::from(NTFS_UNIX_EPOCH_DIFFERENCE))?;
    let nanos = unix_ticks.checked_mul(100)?;
    i64::try_from(nanos).ok()
}

/// Convert Unix nanoseconds to signed NTFS 100ns ticks. Conversion uses
/// Euclidean division so pre-epoch negative nanoseconds are rounded
/// consistently to 100ns ticks rather than toward zero.
pub fn unix_nanos_to_ntfs_time(unix_nanos: i64) -> Option<i64> {
    let ticks = i128::from(unix_nanos).div_euclid(100);
    let ntfs_ticks = ticks.checked_add(i128::from(NTFS_UNIX_EPOCH_DIFFERENCE))?;
    i64::try_from(ntfs_ticks).ok()
}

/// Convert NTFS ticks to whole Unix seconds plus positive nanoseconds within
/// that second.
pub fn ntfs_time_to_unix_parts(ntfs_time: i64) -> Option<(i64, u32)> {
    let nanos = ntfs_time_to_unix_nanos(ntfs_time)?;
    let seconds = nanos.div_euclid(1_000_000_000);
    let subnanos = nanos.rem_euclid(1_000_000_000);
    Some((seconds, u32::try_from(subnanos).ok()?))
}
