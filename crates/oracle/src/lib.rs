//! Independent filesystem ground truth and snapshot differ.
//!
//! This crate deliberately uses Win32 enumeration and handle metadata only. It
//! does not import or reimplement any NTFS on-disk parser logic.
//!
//! Timestamp volatility note: NTFS file times are not all equally stable. The
//! last-access time is intentionally omitted because last-access updates are
//! commonly disabled or lazy. Creation and last-write times are emitted because
//! they are part of the exchange contract, but the NTFS tunnel cache can carry
//! them across delete/recreate sequences and lazy metadata flushing can make
//! last-write ordering surprising. `diff` compares them by default; callers may
//! explicitly exclude timestamp fields when comparing volatile scenarios.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use thiserror::Error;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_NOT_ALL_ASSIGNED, ERROR_NO_MORE_FILES,
    FILETIME, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_BACKUP_NAME, SE_PRIVILEGE_ENABLED,
    SE_RESTORE_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindFirstFileW, FindNextFileW, GetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::DeviceIoControl;

const MAX_REPARSE_DATA_BUFFER_SIZE: usize = 16 * 1024;
const FRN_SLOT_MASK: u64 = 0x0000_ffff_ffff_ffff;

#[derive(Debug, Error)]
pub enum OracleError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{context} failed for `{path}` with OS error {code}")]
    Os {
        context: &'static str,
        path: String,
        code: u32,
    },
    #[error("malformed snapshot input at line {line}: {message}")]
    MalformedInput { line: usize, message: String },
    #[error("duplicate path `{0}` in snapshot input")]
    DuplicatePath(String),
    #[error("malformed reparse buffer for `{0}`")]
    MalformedReparseBuffer(String),
}

pub type Result<T> = std::result::Result<T, OracleError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReparseInfo {
    pub tag: u32,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub path: String,
    pub frn: u64,
    pub parent_frn: u64,
    pub size: u64,
    pub is_dir: bool,
    pub reparse: Option<ReparseInfo>,
    pub file_id128: Option<u128>,
    pub nlinks: u32,
    pub created: i64,
    pub modified: i64,
    pub attrs: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DiffOptions {
    /// Timestamp fields are compared unless this is explicitly set.
    pub exclude_timestamps: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MismatchKind {
    MissingInA,
    MissingInB,
    TypeMismatch,
    SizeMismatch,
    TimeMismatch,
    AttrsMismatch,
    NlinksMismatch,
    ReparseMismatch,
    FrnMismatch,
    FileId128Mismatch,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiffMismatch {
    pub kind: MismatchKind,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiffReport {
    /// Machine output health. A completed comparison is `ready`; input parse
    /// failures are returned as errors rather than hidden in this field.
    pub health: String,
    pub records_in_a: usize,
    pub records_in_b: usize,
    pub compared: usize,
    pub mismatch_count: usize,
    pub exclude_timestamps: bool,
    pub mismatches: Vec<DiffMismatch>,
}

impl DiffReport {
    pub fn human_summary(&self) -> String {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for mismatch in &self.mismatches {
            let key = serde_json::to_string(&mismatch.kind)
                .unwrap_or_else(|_| "\"unknown\"".to_string())
                .trim_matches('"')
                .to_string();
            *counts.entry(key).or_default() += 1;
        }
        let mut out = format!(
            "diff health={} compared={} records_a={} records_b={} mismatches={}",
            self.health, self.compared, self.records_in_a, self.records_in_b, self.mismatch_count
        );
        for (kind, count) in counts {
            out.push_str(&format!(" {}={}", kind, count));
        }
        out
    }
}

impl fmt::Display for DiffReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.human_summary())
    }
}

/// Enable backup and restore privileges on this process token, best effort.
/// Failures are intentionally reported to stderr rather than silently ignored.
pub fn enable_backup_privileges() {
    if let Err(err) = enable_backup_privileges_inner() {
        eprintln!("oracle: warning: could not enable backup/restore privileges: {err}");
    }
}

fn enable_backup_privileges_inner() -> std::result::Result<(), String> {
    // Unsafe is confined to Win32 token manipulation. All handles are closed
    // in all paths and all structs use the exact SDK layouts supplied by
    // windows-sys.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err(format!("OpenProcessToken os error {}", GetLastError()));
        }
        let mut result = Ok(());
        for privilege in [SE_BACKUP_NAME, SE_RESTORE_NAME] {
            let mut luid = std::mem::zeroed();
            if LookupPrivilegeValueW(std::ptr::null(), privilege, &mut luid) == 0 {
                result = Err(format!("LookupPrivilegeValueW os error {}", GetLastError()));
                break;
            }
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [windows_sys::Win32::Security::LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            if AdjustTokenPrivileges(
                token,
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == 0
            {
                result = Err(format!("AdjustTokenPrivileges os error {}", GetLastError()));
                break;
            }
            let err = GetLastError();
            if err == ERROR_NOT_ALL_ASSIGNED {
                result =
                    Err("backup/restore privilege was not present in the process token".into());
                break;
            }
        }
        CloseHandle(token);
        result
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // Unsafe: the handle is owned by this wrapper and is closed exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        // Unsafe: this is a search handle owned by the wrapper. Search handles
        // require FindClose rather than CloseHandle.
        unsafe {
            FindClose(self.0);
        }
    }
}

fn wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn extended_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        PathBuf::from(path)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => PathBuf::from(path),
        }
    };
    let text = absolute.as_os_str().to_string_lossy();
    if text.starts_with(r"\\?\") {
        return absolute;
    }
    let mut out = std::ffi::OsString::new();
    if text.starts_with(r"\\") {
        out.push(r"\\?\UNC\");
        out.push(text.trim_start_matches('\\'));
    } else {
        out.push(r"\\?\");
        out.push(absolute.as_os_str());
    }
    PathBuf::from(out)
}

fn os_error(context: &'static str, path: &Path, code: u32) -> OracleError {
    OracleError::Os {
        context,
        path: path.display().to_string(),
        code,
    }
}

fn open_object(path: &Path, open_reparse: bool) -> Result<OwnedHandle> {
    let extended = extended_path(path);
    let wide = wide_null(extended.as_os_str());
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if open_reparse {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    // Unsafe: inputs are a valid NUL-terminated UTF-16 path and null security
    // attributes. The returned handle is validated before being wrapped.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let code = unsafe { GetLastError() };
        return Err(os_error("CreateFileW", path, code));
    }
    Ok(OwnedHandle(handle))
}

fn filetime_to_i64(value: FILETIME) -> i64 {
    (((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64) as i64
}

#[derive(Clone, Copy)]
struct ObjectInfo {
    frn: u64,
    size: u64,
    nlinks: u32,
    created: i64,
    modified: i64,
    attrs: u32,
    is_dir: bool,
}

fn query_object_info(handle: HANDLE, path: &Path) -> Result<ObjectInfo> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // Unsafe: info points at writable memory of the exact expected struct size.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(os_error("GetFileInformationByHandle", path, code));
    }
    Ok(ObjectInfo {
        frn: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
        size: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
        nlinks: info.nNumberOfLinks,
        created: filetime_to_i64(info.ftCreationTime),
        modified: filetime_to_i64(info.ftLastWriteTime),
        attrs: info.dwFileAttributes,
        is_dir: (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0,
    })
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    buf.get(offset..offset + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    buf.get(offset..offset + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn utf16_field(buf: &[u8], byte_offset: usize, byte_len: usize) -> Option<String> {
    let bytes = buf.get(byte_offset..byte_offset.checked_add(byte_len)?)?;
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

fn parse_reparse_target(tag: u32, buf: &[u8]) -> String {
    // SDK layout note: mount points use tag 0xA0000003 and symlinks use
    // 0xA000000C. CONTRACTS.md transposes those two hexadecimal values; its
    // preamble says SDK/WDK behavior wins when documents disagree.
    if tag != IO_REPARSE_TAG_MOUNT_POINT && tag != IO_REPARSE_TAG_SYMLINK {
        return String::new();
    }

    let path_buffer_base = if tag == IO_REPARSE_TAG_SYMLINK {
        20usize
    } else {
        16usize
    };
    let Some(substitute_offset) = read_u16_le(buf, 8) else {
        return String::new();
    };
    let Some(substitute_len) = read_u16_le(buf, 10) else {
        return String::new();
    };
    let Some(print_offset) = read_u16_le(buf, 12) else {
        return String::new();
    };
    let Some(print_len) = read_u16_le(buf, 14) else {
        return String::new();
    };

    let print = utf16_field(
        buf,
        path_buffer_base + print_offset as usize,
        print_len as usize,
    );
    let substitute = utf16_field(
        buf,
        path_buffer_base + substitute_offset as usize,
        substitute_len as usize,
    );
    let mut target = print
        .filter(|s| !s.is_empty())
        .or(substitute)
        .unwrap_or_default();
    if let Some(stripped) = target.strip_prefix(r"\??\") {
        target = stripped.to_string();
    }
    target
}

fn query_reparse(handle: HANDLE, path: &Path, attrs: u32) -> Result<Option<ReparseInfo>> {
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
        return Ok(None);
    }
    let mut buf = vec![0u8; MAX_REPARSE_DATA_BUFFER_SIZE];
    let mut returned = 0u32;
    // Unsafe: the output buffer is writable for its full length and the input
    // buffer is correctly null/empty for FSCTL_GET_REPARSE_POINT.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(os_error(
            "DeviceIoControl(FSCTL_GET_REPARSE_POINT)",
            path,
            code,
        ));
    }
    let used = (returned as usize).min(buf.len());
    if used < 8 {
        return Err(OracleError::MalformedReparseBuffer(
            path.display().to_string(),
        ));
    }
    let tag = read_u32_le(&buf[..used], 0)
        .ok_or_else(|| OracleError::MalformedReparseBuffer(path.display().to_string()))?;
    let data_len = read_u16_le(&buf[..used], 4)
        .ok_or_else(|| OracleError::MalformedReparseBuffer(path.display().to_string()))?
        as usize;
    let reparse_end = 8usize.saturating_add(data_len).min(used);
    let target = parse_reparse_target(tag, &buf[..reparse_end]);
    Ok(Some(ReparseInfo { tag, target }))
}

fn find_data_name(data: &WIN32_FIND_DATAW) -> String {
    let len = data
        .cFileName
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(data.cFileName.len());
    String::from_utf16_lossy(&data.cFileName[..len])
}

fn join_logical(parent: &str, child: &str) -> String {
    if parent == "\\" {
        format!("\\{child}")
    } else {
        format!("{parent}\\{child}")
    }
}

/// Locale-independent one-to-one uppercase approximation used only when the
/// caller cannot supply a volume `$UpCase` fold. Multi-character Unicode
/// expansions are left unexpanded because NTFS `$UpCase` is a UTF-16-unit
/// table, not a locale-sensitive string expansion table.
pub fn simple_ntfsish_upcase(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        let mut upper = ch.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(single), None) => out.push(single),
            _ => out.push(ch),
        }
    }
    out
}

/// Snapshot a tree using the default locale-independent uppercase ordering.
/// Integration code that knows a volume's exact `$UpCase` table can use
/// `snapshot_with_fold` to supply identical folding. The fold affects only
/// output ordering; paths are still emitted verbatim.
pub fn snapshot<W: Write>(root: &Path, out: W) -> Result<()> {
    snapshot_with_fold(root, out, simple_ntfsish_upcase)
}

/// Snapshot a tree. The root itself is followed if it is a mount point or
/// symlink because it is the caller-selected scan root; descendant reparse
/// points are opened with `FILE_FLAG_OPEN_REPARSE_POINT` and are never followed.
pub fn snapshot_with_fold<W, F>(root: &Path, mut out: W, fold: F) -> Result<()>
where
    W: Write,
    F: Fn(&str) -> String,
{
    enable_backup_privileges();
    let mut records = Vec::new();
    enumerate_node(root, "\\", 0, false, &mut records)?;
    records.sort_by_cached_key(|record| {
        (
            fold(&record.path).encode_utf16().collect::<Vec<u16>>(),
            record.path.encode_utf16().collect::<Vec<u16>>(),
        )
    });
    for record in records {
        serde_json::to_writer(&mut out, &record)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}

fn enumerate_node(
    fs_path: &Path,
    logical_path: &str,
    parent_frn: u64,
    open_reparse: bool,
    records: &mut Vec<SnapshotRecord>,
) -> Result<()> {
    let handle = open_object(fs_path, open_reparse)?;
    let info = query_object_info(handle.0, fs_path)?;
    let reparse = query_reparse(handle.0, fs_path, info.attrs)?;
    let is_plain_dir = info.is_dir && reparse.is_none();
    let frn = info.frn;
    records.push(SnapshotRecord {
        path: logical_path.to_string(),
        frn,
        parent_frn,
        size: info.size,
        is_dir: info.is_dir,
        reparse,
        file_id128: None,
        nlinks: info.nlinks,
        created: info.created,
        modified: info.modified,
        attrs: info.attrs,
    });
    if is_plain_dir {
        enumerate_children(fs_path, logical_path, frn, records)?;
    }
    Ok(())
}

fn enumerate_children(
    dir_path: &Path,
    logical_parent: &str,
    parent_frn: u64,
    records: &mut Vec<SnapshotRecord>,
) -> Result<()> {
    let search_path = dir_path.join("*");
    let extended = extended_path(&search_path);
    let wide = wide_null(extended.as_os_str());
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // Unsafe: data is valid writable storage of the exact SDK struct type.
    let find = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    if find == INVALID_HANDLE_VALUE || find.is_null() {
        let code = unsafe { GetLastError() };
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_NO_MORE_FILES {
            return Ok(());
        }
        return Err(os_error("FindFirstFileW", &search_path, code));
    }
    let find_handle = FindHandle(find);
    loop {
        let name = find_data_name(&data);
        if name != "." && name != ".." {
            let child_fs = dir_path.join(&name);
            let child_logical = join_logical(logical_parent, &name);
            enumerate_node(&child_fs, &child_logical, parent_frn, true, records)?;
        }
        // Unsafe: data remains valid writable storage and find_handle is live.
        let more = unsafe { FindNextFileW(find_handle.0, &mut data) };
        if more == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NO_MORE_FILES {
                break;
            }
            return Err(os_error("FindNextFileW", dir_path, code));
        }
    }
    Ok(())
}

pub fn read_snapshot<R: Read>(reader: R) -> Result<Vec<SnapshotRecord>> {
    let reader = BufReader::new(reader);
    let mut records = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let record: SnapshotRecord =
            serde_json::from_str(&line).map_err(|err| OracleError::MalformedInput {
                line: index + 1,
                message: err.to_string(),
            })?;
        records.push(record);
    }
    Ok(records)
}

fn insert_records(
    records: Vec<SnapshotRecord>,
    map: &mut BTreeMap<String, SnapshotRecord>,
) -> Result<()> {
    for record in records {
        if map.insert(record.path.clone(), record.clone()).is_some() {
            return Err(OracleError::DuplicatePath(record.path));
        }
    }
    Ok(())
}

/// Compare two snapshots with strict default timestamp comparison.
pub fn diff<A: Read, B: Read>(a_jsonl: A, b_jsonl: B) -> Result<DiffReport> {
    diff_with_options(a_jsonl, b_jsonl, DiffOptions::default())
}

pub fn diff_files(a: &Path, b: &Path, options: DiffOptions) -> Result<DiffReport> {
    diff_with_options(File::open(a)?, File::open(b)?, options)
}

pub fn diff_with_options<A: Read, B: Read>(
    a_jsonl: A,
    b_jsonl: B,
    options: DiffOptions,
) -> Result<DiffReport> {
    let mut a_map = BTreeMap::new();
    let mut b_map = BTreeMap::new();
    insert_records(read_snapshot(a_jsonl)?, &mut a_map)?;
    insert_records(read_snapshot(b_jsonl)?, &mut b_map)?;

    let mut mismatches = Vec::new();
    let mut compared = 0usize;

    for (path, a_record) in &a_map {
        match b_map.get(path) {
            None => mismatches.push(DiffMismatch {
                kind: MismatchKind::MissingInB,
                path: path.clone(),
                field: None,
                component: None,
                a: Some(serde_json::to_value(a_record)?),
                b: None,
            }),
            Some(b_record) => {
                compared += 1;
                compare_record(path, a_record, b_record, options, &mut mismatches)?;
            }
        }
    }
    for (path, b_record) in &b_map {
        if !a_map.contains_key(path) {
            mismatches.push(DiffMismatch {
                kind: MismatchKind::MissingInA,
                path: path.clone(),
                field: None,
                component: None,
                a: None,
                b: Some(serde_json::to_value(b_record)?),
            });
        }
    }

    let mismatch_count = mismatches.len();
    Ok(DiffReport {
        health: "ready".into(),
        records_in_a: a_map.len(),
        records_in_b: b_map.len(),
        compared,
        mismatch_count,
        exclude_timestamps: options.exclude_timestamps,
        mismatches,
    })
}

fn mismatch(
    kind: MismatchKind,
    path: &str,
    field: &str,
    a: impl Serialize,
    b: impl Serialize,
) -> Result<DiffMismatch> {
    Ok(DiffMismatch {
        kind,
        path: path.to_string(),
        field: Some(field.to_string()),
        component: None,
        a: Some(serde_json::to_value(a)?),
        b: Some(serde_json::to_value(b)?),
    })
}

fn frn_component(a: u64, b: u64) -> &'static str {
    let slot_same = (a & FRN_SLOT_MASK) == (b & FRN_SLOT_MASK);
    let sequence_same = (a >> 48) == (b >> 48);
    match (slot_same, sequence_same) {
        (true, false) => "sequence",
        (false, true) => "slot",
        (false, false) => "slot+sequence",
        (true, true) => "same",
    }
}

fn compare_frn(
    path: &str,
    field: &str,
    a: u64,
    b: u64,
    mismatches: &mut Vec<DiffMismatch>,
) -> Result<()> {
    if a == b {
        return Ok(());
    }
    let mut item = mismatch(MismatchKind::FrnMismatch, path, field, a, b)?;
    item.component = Some(frn_component(a, b).to_string());
    item.a = Some(serde_json::json!({
        "raw": a,
        "slot": a & FRN_SLOT_MASK,
        "sequence": a >> 48,
    }));
    item.b = Some(serde_json::json!({
        "raw": b,
        "slot": b & FRN_SLOT_MASK,
        "sequence": b >> 48,
    }));
    mismatches.push(item);
    Ok(())
}

fn compare_record(
    path: &str,
    a: &SnapshotRecord,
    b: &SnapshotRecord,
    options: DiffOptions,
    mismatches: &mut Vec<DiffMismatch>,
) -> Result<()> {
    compare_frn(path, "frn", a.frn, b.frn, mismatches)?;
    compare_frn(path, "parent_frn", a.parent_frn, b.parent_frn, mismatches)?;
    if a.is_dir != b.is_dir {
        mismatches.push(mismatch(
            MismatchKind::TypeMismatch,
            path,
            "is_dir",
            a.is_dir,
            b.is_dir,
        )?);
    }
    if a.size != b.size {
        mismatches.push(mismatch(
            MismatchKind::SizeMismatch,
            path,
            "size",
            a.size,
            b.size,
        )?);
    }
    if !options.exclude_timestamps {
        if a.created != b.created {
            mismatches.push(mismatch(
                MismatchKind::TimeMismatch,
                path,
                "created",
                a.created,
                b.created,
            )?);
        }
        if a.modified != b.modified {
            mismatches.push(mismatch(
                MismatchKind::TimeMismatch,
                path,
                "modified",
                a.modified,
                b.modified,
            )?);
        }
    }
    if a.attrs != b.attrs {
        mismatches.push(mismatch(
            MismatchKind::AttrsMismatch,
            path,
            "attrs",
            a.attrs,
            b.attrs,
        )?);
    }
    if a.nlinks != b.nlinks {
        mismatches.push(mismatch(
            MismatchKind::NlinksMismatch,
            path,
            "nlinks",
            a.nlinks,
            b.nlinks,
        )?);
    }
    if a.reparse != b.reparse {
        mismatches.push(mismatch(
            MismatchKind::ReparseMismatch,
            path,
            "reparse",
            &a.reparse,
            &b.reparse,
        )?);
    }
    if a.file_id128 != b.file_id128 {
        mismatches.push(mismatch(
            MismatchKind::FileId128Mismatch,
            path,
            "file_id128",
            &a.file_id128,
            &b.file_id128,
        )?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(path: &str, frn: u64, size: u64, created: i64, modified: i64) -> SnapshotRecord {
        SnapshotRecord {
            path: path.into(),
            frn,
            parent_frn: 5,
            size,
            is_dir: false,
            reparse: None,
            file_id128: None,
            nlinks: 1,
            created,
            modified,
            attrs: 32,
        }
    }

    fn lines(records: &[SnapshotRecord]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            serde_json::to_writer(&mut out, record).unwrap();
            out.push(b'\n');
        }
        out
    }

    #[test]
    fn simple_upcase_does_not_expand_characters() {
        assert_eq!(simple_ntfsish_upcase("aßc"), "AßC");
    }

    #[test]
    fn diff_detects_size_mismatch() {
        let a = lines(&[record("\\a.txt", 10, 1, 100, 200)]);
        let b = lines(&[record("\\a.txt", 10, 2, 100, 200)]);
        let report = diff(&a[..], &b[..]).unwrap();
        assert_eq!(report.mismatch_count, 1);
        assert_eq!(report.mismatches[0].kind, MismatchKind::SizeMismatch);
    }

    #[test]
    fn diff_frn_sequence_is_reported_separately_from_slot() {
        let base = (1u64 << 48) | 77;
        let same_slot_new_seq = (2u64 << 48) | 77;
        let a = lines(&[record("\\a.txt", base, 1, 100, 200)]);
        let b = lines(&[record("\\a.txt", same_slot_new_seq, 1, 100, 200)]);
        let report = diff(&a[..], &b[..]).unwrap();
        let frn_mismatch = report
            .mismatches
            .iter()
            .find(|m| m.field.as_deref() == Some("frn"))
            .unwrap();
        assert_eq!(frn_mismatch.component.as_deref(), Some("sequence"));
    }

    #[test]
    fn timestamps_compare_by_default_and_are_explicitly_excludable() {
        let a = lines(&[record("\\a.txt", 10, 1, 100, 200)]);
        let b = lines(&[record("\\a.txt", 10, 1, 101, 201)]);
        let strict = diff(&a[..], &b[..]).unwrap();
        assert_eq!(strict.mismatch_count, 2);
        let excluded = diff_with_options(
            &a[..],
            &b[..],
            DiffOptions {
                exclude_timestamps: true,
            },
        )
        .unwrap();
        assert_eq!(excluded.mismatch_count, 0);
    }

    #[test]
    fn snapshot_smoke_tree_has_root_and_file() {
        let unique = format!(
            "oracle-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("child").join("file.txt"), b"abc").unwrap();
        let mut out = Vec::new();
        snapshot(&root, &mut out).unwrap();
        let records = read_snapshot(&out[..]).unwrap();
        assert_eq!(records[0].path, "\\");
        assert!(records
            .iter()
            .any(|r| r.path == "\\child\\file.txt" && r.size == 3));
        assert!(records.iter().all(|r| r.frn != 0));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
