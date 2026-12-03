pub const NTFS_UNIX_EPOCH_DIFFERENCE: u64 = 116_444_736_000_000_000;

pub fn filetime_to_ntfs_time(filetime: u64) -> i64 {
    filetime as i64
}

pub fn ntfs_time_to_filetime(ntfs_time: i64) -> u64 {
    ntfs_time as u64
}

pub fn ntfs_time_to_unix_nanos(ntfs_time: i64) -> Option<i64> {
    let unix_ticks = i128::from(ntfs_time).checked_sub(i128::from(NTFS_UNIX_EPOCH_DIFFERENCE))?;
    let nanos = unix_ticks.checked_mul(100)?;
    i64::try_from(nanos).ok()
}

pub fn unix_nanos_to_ntfs_time(unix_nanos: i64) -> Option<i64> {
    let ticks = i128::from(unix_nanos).div_euclid(100);
    let ntfs_ticks = ticks.checked_add(i128::from(NTFS_UNIX_EPOCH_DIFFERENCE))?;
    i64::try_from(ntfs_ticks).ok()
}

pub fn ntfs_time_to_unix_parts(ntfs_time: i64) -> Option<(i64, u32)> {
    let nanos = ntfs_time_to_unix_nanos(ntfs_time)?;
    let seconds = nanos.div_euclid(1_000_000_000);
    let subnanos = nanos.rem_euclid(1_000_000_000);
    Some((seconds, u32::try_from(subnanos).ok()?))
}
