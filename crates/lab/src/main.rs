use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::json;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, CreateSymbolicLinkW, DeleteFileW, FileStandardInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetShortPathNameW, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, MoveFileExW, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STANDARD_INFO, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE, SYMBOLIC_LINK_FLAG_DIRECTORY,
};
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, TerminateProcess, DETACHED_PROCESS, PROCESS_INFORMATION,
    STARTUPINFOW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

const WIN32_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const WIN32_FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

static STDOUT_SERIALIZER: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Parser)]
#[command(about = "Deterministic NTFS pathology seeder and concurrent churn driver")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Create a deterministic pathology tree below <root>\lab-seed.
    Seed {
        root: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, value_enum, default_value_t = Scenario::All)]
        scenario: Scenario,
        #[arg(long, default_value_t = 128)]
        hardlink_count: usize,
        #[arg(long, default_value_t = 220)]
        deep_levels: usize,
        #[arg(long, default_value_t = 10_000)]
        wide_count: usize,
        #[arg(long, default_value_t = 32)]
        frag_files: usize,
        #[arg(long, default_value_t = 96)]
        frag_chunks: usize,
        #[arg(long, default_value_t = 4096)]
        frag_chunk_bytes: usize,
        /// Keep a helper process alive for this many seconds so the
        /// delete-pending object remains observable after seed exits.
        #[arg(long, default_value_t = 0)]
        pending_hold_secs: u64,
    },
    /// Run concurrent create/rename/delete writers for a fixed duration.
    Churn {
        root: PathBuf,
        #[arg(long)]
        duration_secs: u64,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 4)]
        writers: usize,
    },
    #[command(hide = true)]
    HoldOpen {
        path: PathBuf,
        #[arg(long)]
        duration_secs: u64,
        #[arg(long)]
        ready_file: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Scenario {
    All,
    Hardlinks,
    Shortnames,
    Case,
    Reparse,
    Atomic,
    Deep,
    Wide,
    Frag,
    #[value(name = "pending-delete")]
    PendingDelete,
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Scenario::All => "all",
            Scenario::Hardlinks => "hardlinks",
            Scenario::Shortnames => "shortnames",
            Scenario::Case => "case",
            Scenario::Reparse => "reparse",
            Scenario::Atomic => "atomic",
            Scenario::Deep => "deep",
            Scenario::Wide => "wide",
            Scenario::Frag => "frag",
            Scenario::PendingDelete => "pending-delete",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SeedConfig {
    seed: u64,
    scenario: Scenario,
    hardlink_count: usize,
    deep_levels: usize,
    wide_count: usize,
    frag_files: usize,
    frag_chunks: usize,
    frag_chunk_bytes: usize,
    pending_hold_secs: u64,
}

#[derive(Clone, Copy)]
struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn emit(value: serde_json::Value) {
    let lock = STDOUT_SERIALIZER.get_or_init(|| Mutex::new(()));
    let _guard = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{value}").expect("write lab JSONL event to stdout");
    stdout.flush().expect("flush lab JSONL event to stdout");
}

fn emit_event(
    seed: u64,
    scenario: &str,
    op: &str,
    path: Option<&Path>,
    status: &str,
    detail: serde_json::Value,
) {
    emit(json!({
        "seed": seed,
        "scenario": scenario,
        "op": op,
        "path": path.map(|p| p.display().to_string()),
        "status": status,
        "detail": detail,
    }));
}

fn emit_created(seed: u64, scenario: &str, path: &Path, kind: &str) {
    emit_event(
        seed,
        scenario,
        "create",
        Some(path),
        "ok",
        json!({ "kind": kind }),
    );
}

fn wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn extended_path(path: &Path) -> PathBuf {
    let absolute = absolute_path(path);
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

fn wp(path: &Path) -> PathBuf {
    extended_path(path)
}

fn create_dir_logged(path: &Path, cfg: SeedConfig, scenario: &str, kind: &str) -> Result<()> {
    fs::create_dir(wp(path)).with_context(|| format!("create directory {}", path.display()))?;
    emit_created(cfg.seed, scenario, path, kind);
    Ok(())
}

fn write_file_logged(
    path: &Path,
    bytes: &[u8],
    cfg: SeedConfig,
    scenario: &str,
    kind: &str,
) -> Result<()> {
    fs::write(wp(path), bytes).with_context(|| format!("write file {}", path.display()))?;
    emit_created(cfg.seed, scenario, path, kind);
    Ok(())
}

fn os_error(context: &str) -> anyhow::Error {
    let code = unsafe { GetLastError() };
    anyhow!("{context}: OS error {code}")
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // Unsafe: the handle is exclusively owned and closed exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn open_handle(path: &Path, desired: u32, extra_flags: u32) -> Result<OwnedHandle> {
    let wide = wide_null(wp(path).as_os_str());
    // Unsafe: the wide path is NUL-terminated and outlives the call. The
    // handle is checked and then owned by OwnedHandle.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            desired,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | extra_flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(os_error("CreateFileW"));
    }
    Ok(OwnedHandle(handle))
}

fn read_nlinks(path: &Path) -> Result<u32> {
    let handle = open_handle(path, GENERIC_READ, 0)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // Unsafe: info is writable storage of the exact expected type.
    let ok = unsafe { GetFileInformationByHandle(handle.0, &mut info) };
    if ok == 0 {
        return Err(os_error("GetFileInformationByHandle"));
    }
    Ok(info.nNumberOfLinks)
}

fn is_reparse_metadata(path: &Path) -> Result<(bool, bool)> {
    let metadata = fs::symlink_metadata(wp(path))
        .with_context(|| format!("symlink_metadata {}", path.display()))?;
    let attrs = metadata.file_attributes();
    Ok((
        (attrs & WIN32_FILE_ATTRIBUTE_DIRECTORY) != 0,
        (attrs & WIN32_FILE_ATTRIBUTE_REPARSE_POINT) != 0,
    ))
}

fn remove_tree_no_follow(path: &Path) -> Result<()> {
    let extended = wp(path);
    let metadata = match fs::symlink_metadata(&extended) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("metadata {}", path.display())),
    };
    let attrs = metadata.file_attributes();
    let is_dir = (attrs & WIN32_FILE_ATTRIBUTE_DIRECTORY) != 0;
    let is_plain_dir = is_dir && (attrs & WIN32_FILE_ATTRIBUTE_REPARSE_POINT) == 0;
    if is_plain_dir {
        for entry in
            fs::read_dir(&extended).with_context(|| format!("read_dir {}", path.display()))?
        {
            let entry = entry?;
            remove_tree_no_follow(&entry.path())?;
        }
        fs::remove_dir(&extended).with_context(|| format!("remove_dir {}", path.display()))?;
    } else if is_dir {
        fs::remove_dir(&extended)
            .with_context(|| format!("remove reparse directory {}", path.display()))?;
    } else {
        fs::remove_file(&extended).with_context(|| format!("remove_file {}", path.display()))?;
    }
    Ok(())
}

fn count_tree_no_follow(path: &Path) -> Result<u64> {
    let metadata = fs::symlink_metadata(wp(path))
        .with_context(|| format!("count metadata {}", path.display()))?;
    let attrs = metadata.file_attributes();
    let mut count = 1u64;
    let is_plain_dir = (attrs & WIN32_FILE_ATTRIBUTE_DIRECTORY) != 0
        && (attrs & WIN32_FILE_ATTRIBUTE_REPARSE_POINT) == 0;
    if is_plain_dir {
        for entry in
            fs::read_dir(wp(path)).with_context(|| format!("count read_dir {}", path.display()))?
        {
            count += count_tree_no_follow(&entry?.path())?;
        }
    }
    Ok(count)
}

fn unmount_known_mountpoint(base: &Path) -> Result<()> {
    for name in ["mountpoint", "mountpoint_b", "mountpoint_c"] {
        let mountpoint = base.join("reparse").join(name);
        let Ok((_, is_reparse)) = is_reparse_metadata(&mountpoint) else {
            continue;
        };
        if !is_reparse {
            continue;
        }
        let output = Command::new("mountvol.exe")
            .arg(&mountpoint)
            .arg("/d")
            .output()
            .context("run mountvol /d")?;
        if !output.status.success() {
            bail!(
                "mountvol /d {} failed: {}{}",
                mountpoint.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    Ok(())
}

fn prepare_base(root: &Path, cfg: SeedConfig) -> Result<PathBuf> {
    if !root.exists() {
        bail!("seed root {} does not exist", root.display());
    }
    let base = absolute_path(root).join("lab-seed");
    if base.exists() {
        unmount_known_mountpoint(&base)?;
        remove_tree_no_follow(&base)?;
    }
    create_dir_logged(&base, cfg, "setup", "seed-root")?;
    Ok(base)
}

fn finish_seed(base: &Path, cfg: SeedConfig, scenario: Scenario) -> Result<()> {
    let count = count_tree_no_follow(base)?;
    emit_event(
        cfg.seed,
        scenario.name(),
        "scenario-summary",
        Some(base),
        "ok",
        json!({
            "expected_final_objects_including_seed_root": count,
            "note": "count does not follow junctions, symlinks, or mount points"
        }),
    );
    Ok(())
}

fn scenario_hardlinks(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "hardlinks";
    let dir = base.join("hardlinks");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    let target = dir.join("target.dat");
    let payload = format!("hardlink target seed={:016x}\n", cfg.seed);
    write_file_logged(&target, payload.as_bytes(), cfg, scenario, "file")?;
    for index in 0..cfg.hardlink_count {
        let link = dir.join(format!("link_{index:04}.dat"));
        fs::hard_link(wp(&target), wp(&link))
            .with_context(|| format!("create hardlink {}", link.display()))?;
        emit_created(cfg.seed, scenario, &link, "hardlink");
    }
    let observed = read_nlinks(&target)?;
    if observed as usize != cfg.hardlink_count + 1 {
        bail!(
            "hardlink verification failed: expected {} links, observed {}",
            cfg.hardlink_count + 1,
            observed
        );
    }
    emit_event(
        cfg.seed,
        scenario,
        "verify-nlinks",
        Some(&target),
        "ok",
        json!({ "expected": cfg.hardlink_count + 1, "observed": observed }),
    );
    Ok(())
}

fn short_path_name(path: &Path) -> Result<Option<String>> {
    let normal = absolute_path(path);
    let wide = wide_null(normal.as_os_str());
    let mut buf = vec![0u16; 1024];
    // Unsafe: buf is writable UTF-16 storage. The return protocol is the
    // documented GetShortPathNameW length protocol.
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        let code = unsafe { GetLastError() };
        if code == 0 {
            return Ok(None);
        }
        return Err(os_error("GetShortPathNameW"));
    }
    if len as usize >= buf.len() {
        buf.resize(len as usize + 1, 0);
        let len2 = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if len2 == 0 || len2 as usize >= buf.len() {
            return Err(os_error("GetShortPathNameW retry"));
        }
        return Ok(Some(String::from_utf16_lossy(&buf[..len2 as usize])));
    }
    Ok(Some(String::from_utf16_lossy(&buf[..len as usize])))
}

fn scenario_case(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "case";
    let dir = base.join("case");
    create_dir_logged(&dir, cfg, scenario, "directory")?;

    let fsutil = Command::new("fsutil.exe")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(&dir)
        .arg("enable")
        .output();
    match fsutil {
        Ok(output) if output.status.success() => emit_event(
            cfg.seed,
            scenario,
            "set-case-sensitive",
            Some(&dir),
            "ok",
            json!({ "stdout": String::from_utf8_lossy(&output.stdout) }),
        ),
        Ok(output) => emit_event(
            cfg.seed,
            scenario,
            "set-case-sensitive",
            Some(&dir),
            "failed",
            json!({
                "stdout": String::from_utf8_lossy(&output.stdout),
                "stderr": String::from_utf8_lossy(&output.stderr),
                "note": "case-only pair creation will still be attempted"
            }),
        ),
        Err(err) => emit_event(
            cfg.seed,
            scenario,
            "set-case-sensitive",
            Some(&dir),
            "failed",
            json!({ "error": err.to_string() }),
        ),
    }

    let upper = dir.join("CaseOnly.TXT");
    let lower = dir.join("caseonly.txt");
    write_file_logged(&upper, b"upper-case variant\n", cfg, scenario, "file")?;
    match fs::write(wp(&lower), b"lower-case variant\n") {
        Ok(()) => emit_created(cfg.seed, scenario, &lower, "file"),
        Err(err) => emit_event(
            cfg.seed,
            scenario,
            "create",
            Some(&lower),
            "failed",
            json!({ "kind": "file", "error": err.to_string(), "note": "directory case sensitivity is unavailable or disabled" }),
        ),
    }

    let unicode = dir.join(format!("café--🦀-{:08x}.txt", cfg.seed as u32));
    write_file_logged(
        &unicode,
        "unicode name\n".as_bytes(),
        cfg,
        scenario,
        "unicode-file",
    )?;
    let long_component = format!("long-{}-{:016x}.txt", "x".repeat(180), cfg.seed);
    let long_path = dir.join(long_component);
    write_file_logged(&long_path, b"long name\n", cfg, scenario, "long-name-file")?;
    Ok(())
}

fn scenario_shortnames(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "shortnames";
    let dir = base.join("shortnames");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    for index in 0..12usize {
        let path = dir.join(format!(
            "LongFileNameCollision{:02}_{:016x}.txt",
            index, cfg.seed
        ));
        write_file_logged(
            &path,
            format!("short-name candidate {index}\n").as_bytes(),
            cfg,
            scenario,
            "file",
        )?;
        match short_path_name(&path) {
            Ok(Some(short)) => {
                let short_name = Path::new(&short)
                    .file_name()
                    .map(|x| x.to_string_lossy().into_owned())
                    .unwrap_or(short);
                emit_event(
                    cfg.seed,
                    scenario,
                    "short-name-observation",
                    Some(&path),
                    "ok",
                    json!({
                        "short_name": short_name,
                        "note": "NTFS short-name generation cannot be forced by user mode; collisions are only probed"
                    }),
                );
            }
            Ok(None) => emit_event(
                cfg.seed,
                scenario,
                "short-name-observation",
                Some(&path),
                "unavailable",
                json!({ "note": "GetShortPathNameW returned no error detail" }),
            ),
            Err(err) => emit_event(
                cfg.seed,
                scenario,
                "short-name-observation",
                Some(&path),
                "failed",
                json!({ "error": err.to_string() }),
            ),
        }
    }
    Ok(())
}

fn normal_target_string(path: &Path) -> String {
    absolute_path(path).display().to_string()
}

fn create_junction(link: &Path, target: &Path) -> Result<()> {
    // Build a MountPointReparseBuffer explicitly. The substitute name uses the
    // kernel-visible \??\ prefix and the print name is the user-facing path.
    let print = normal_target_string(target);
    let substitute = format!(r"\??\{}", print);
    let sub_units: Vec<u16> = substitute.encode_utf16().collect();
    let print_units: Vec<u16> = print.encode_utf16().collect();
    let sub_len = sub_units.len() * 2;
    let print_len = print_units.len() * 2;
    let print_offset = sub_len + 2;
    let path_bytes_len = sub_len + 2 + print_len + 2;
    let data_len = 8 + path_bytes_len;
    let total_len = 8 + data_len;
    if total_len > 16 * 1024 || data_len > u16::MAX as usize {
        bail!("junction target is too long for a reparse data buffer");
    }
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&(data_len as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&(sub_len as u16).to_le_bytes());
    buf.extend_from_slice(&(print_offset as u16).to_le_bytes());
    buf.extend_from_slice(&(print_len as u16).to_le_bytes());
    for unit in sub_units {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
    for unit in print_units {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());

    let handle = open_handle(link, GENERIC_WRITE, FILE_FLAG_OPEN_REPARSE_POINT)?;
    let mut returned = 0u32;
    // Unsafe: buf is readable for total_len bytes and DeviceIoControl receives
    // a null output buffer, which is correct for FSCTL_SET_REPARSE_POINT.
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            FSCTL_SET_REPARSE_POINT,
            buf.as_ptr().cast(),
            total_len as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(os_error(
            "DeviceIoControl(FSCTL_SET_REPARSE_POINT junction)",
        ));
    }
    Ok(())
}

fn create_directory_symlink(link: &Path, target: &Path) -> Result<()> {
    let link_wide = wide_null(wp(link).as_os_str());
    let target_text = normal_target_string(target);
    let target_wide: Vec<u16> = target_text
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // Unsafe: both buffers are NUL-terminated and live for the call.
    let ok = unsafe {
        CreateSymbolicLinkW(
            link_wide.as_ptr(),
            target_wide.as_ptr(),
            SYMBOLIC_LINK_FLAG_DIRECTORY | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
        )
    };
    if ok == 0 {
        return Err(os_error("CreateSymbolicLinkW"));
    }
    Ok(())
}

fn volume_guid_for_path(path: &Path) -> Result<String> {
    let input = wide_null(absolute_path(path).as_os_str());
    let mut root_buf = vec![0u16; 1024];
    // Unsafe: output buffers are writable and sized as passed.
    let ok =
        unsafe { GetVolumePathNameW(input.as_ptr(), root_buf.as_mut_ptr(), root_buf.len() as u32) };
    if ok == 0 {
        return Err(os_error("GetVolumePathNameW"));
    }
    let root_len = root_buf
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(root_buf.len());
    let mut volume_root: Vec<u16> = root_buf[..root_len].to_vec();
    if !volume_root.ends_with(&[b'\\' as u16]) {
        volume_root.push(b'\\' as u16);
    }
    volume_root.push(0);
    let mut volume_buf = vec![0u16; 1024];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            volume_root.as_ptr(),
            volume_buf.as_mut_ptr(),
            volume_buf.len() as u32,
        )
    };
    if ok == 0 {
        return Err(os_error("GetVolumeNameForVolumeMountPointW"));
    }
    let len = volume_buf
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(volume_buf.len());
    Ok(String::from_utf16_lossy(&volume_buf[..len]))
}

fn scenario_reparse(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "reparse";
    let dir = base.join("reparse");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    let target_a = dir.join("target_a");
    let target_b = dir.join("target_b");
    create_dir_logged(&target_a, cfg, scenario, "directory")?;
    create_dir_logged(&target_b, cfg, scenario, "directory")?;
    write_file_logged(
        &target_a.join("payload.txt"),
        b"junction target payload\n",
        cfg,
        scenario,
        "file",
    )?;

    fs::create_dir(wp(&dir.join("junction_a"))).context("create junction_a backing directory")?;
    match create_junction(&dir.join("junction_a"), &target_a) {
        Ok(()) => emit_created(cfg.seed, scenario, &dir.join("junction_a"), "junction"),
        Err(err) => {
            let _ = fs::remove_dir(wp(&dir.join("junction_a")));
            emit_event(
                cfg.seed,
                scenario,
                "create",
                Some(&dir.join("junction_a")),
                "failed",
                json!({ "kind":"junction", "error": err.to_string() }),
            );
        }
    }

    match create_directory_symlink(&dir.join("symlink_a"), &target_b) {
        Ok(()) => emit_created(cfg.seed, scenario, &dir.join("symlink_a"), "symlink"),
        Err(err) => emit_event(
            cfg.seed,
            scenario,
            "create",
            Some(&dir.join("symlink_a")),
            "failed",
            json!({ "kind":"symlink", "error": err.to_string(), "note":"symlink creation requires privilege or developer mode" }),
        ),
    }

    fs::create_dir(wp(&dir.join("cycle"))).context("create cycle backing directory")?;
    match create_junction(&dir.join("cycle"), &dir) {
        Ok(()) => emit_created(cfg.seed, scenario, &dir.join("cycle"), "junction-cycle"),
        Err(err) => {
            let _ = fs::remove_dir(wp(&dir.join("cycle")));
            emit_event(
                cfg.seed,
                scenario,
                "create",
                Some(&dir.join("cycle")),
                "failed",
                json!({ "kind":"junction-cycle", "error": err.to_string() }),
            );
        }
    }

    match volume_guid_for_path(base) {
        Ok(volume) => {
            for name in ["mountpoint", "mountpoint_b", "mountpoint_c"] {
                let mountpoint = dir.join(name);
                fs::create_dir(wp(&mountpoint)).context("create mountpoint backing directory")?;
                let output = Command::new("mountvol.exe")
                    .arg(&mountpoint)
                    .arg(&volume)
                    .output()
                    .context("run mountvol")?;
                if output.status.success() {
                    emit_created(cfg.seed, scenario, &mountpoint, "mountpoint");
                    emit_event(
                        cfg.seed,
                        scenario,
                        "mountpoint-target",
                        Some(&mountpoint),
                        "ok",
                        json!({ "volume": volume, "note":"same volume mounted recursively without an extra volume" }),
                    );
                } else {
                    let _ = fs::remove_dir(wp(&mountpoint));
                    emit_event(
                        cfg.seed,
                        scenario,
                        "create",
                        Some(&mountpoint),
                        "failed",
                        json!({
                            "kind":"mountpoint",
                            "error": format!("mountvol failed: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)),
                            "note":"mountpoint farm is best-effort without an extra test volume"
                        }),
                    );
                }
            }
        }
        Err(err) => emit_event(
            cfg.seed,
            scenario,
            "create",
            Some(&dir),
            "failed",
            json!({ "kind":"mountpoint-farm", "error": err.to_string(), "note":"mountpoint farm is best-effort without an extra test volume" }),
        ),
    }
    Ok(())
}

fn move_file_replace(from: &Path, to: &Path) -> Result<()> {
    let from_wide = wide_null(wp(from).as_os_str());
    let to_wide = wide_null(wp(to).as_os_str());
    // Unsafe: both are valid NUL-terminated UTF-16 paths for the call.
    let ok = unsafe {
        MoveFileExW(
            from_wide.as_ptr(),
            to_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(os_error("MoveFileExW"));
    }
    Ok(())
}

fn scenario_atomic(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "atomic";
    let dir = base.join("atomic");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    let final_path = dir.join("atomic-final.txt");
    for iteration in 0..24u32 {
        let tmp = dir.join(format!("atomic-final.txt.tmp{iteration}"));
        let payload = format!("atomic replace seed={} iteration={}\n", cfg.seed, iteration);
        fs::write(wp(&tmp), payload).with_context(|| format!("write {}", tmp.display()))?;
        move_file_replace(&tmp, &final_path)?;
        emit_event(
            cfg.seed,
            scenario,
            "atomic-replace",
            Some(&final_path),
            "ok",
            json!({ "iteration": iteration, "tmp": tmp.display().to_string() }),
        );
    }
    emit_created(cfg.seed, scenario, &final_path, "atomic-final-file");
    Ok(())
}

fn scenario_deep(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "deep";
    let dir = base.join("deep");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    let mut current = dir.clone();
    for level in 0..cfg.deep_levels {
        current = current.join(format!("d{level:03}"));
        create_dir_logged(&current, cfg, scenario, "deep-directory")?;
    }
    write_file_logged(
        &current.join("leaf.txt"),
        format!("deep leaf seed={}\n", cfg.seed).as_bytes(),
        cfg,
        scenario,
        "deep-leaf-file",
    )?;
    emit_event(
        cfg.seed,
        scenario,
        "deep-depth",
        Some(&current),
        "ok",
        json!({ "levels": cfg.deep_levels }),
    );
    Ok(())
}

fn scenario_wide(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "wide";
    let dir = base.join("wide");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    for index in 0..cfg.wide_count {
        let path = dir.join(format!("w{index:05}-{:016x}.dat", cfg.seed));
        if index % 1000 == 0 {
            write_file_logged(
                &path,
                format!("wide {index}\n").as_bytes(),
                cfg,
                scenario,
                "wide-file",
            )?;
        } else {
            fs::write(wp(&path), format!("wide {index}\n"))
                .with_context(|| format!("write {}", path.display()))?;
            emit_created(cfg.seed, scenario, &path, "wide-file");
        }
    }
    Ok(())
}

fn scenario_frag(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "frag";
    if cfg.frag_files == 0 || cfg.frag_chunks == 0 || cfg.frag_chunk_bytes == 0 {
        bail!("fragmentation file/chunk/byte counts must be nonzero");
    }
    let dir = base.join("frag");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    let mut paths = Vec::new();
    for index in 0..cfg.frag_files {
        let path = dir.join(format!("frag{index:03}-{:016x}.bin", cfg.seed));
        fs::write(wp(&path), b"").with_context(|| format!("create {}", path.display()))?;
        emit_created(cfg.seed, scenario, &path, "fragmented-file");
        paths.push(path);
    }

    // Fixed worker fan-out keeps the generated byte pattern deterministic for
    // a seed across machines; thread timing still intentionally perturbs the
    // physical allocation order.
    let worker_count = 4usize.min(cfg.frag_files).max(1);
    let mut handles = Vec::new();
    for worker in 0..worker_count {
        let paths = paths.clone();
        let cfg = cfg;
        handles.push(thread::spawn(move || -> Result<()> {
            let mut files = Vec::new();
            for (index, path) in paths
                .iter()
                .enumerate()
                .filter(|(index, _)| index % worker_count == worker)
            {
                let file = OpenOptions::new()
                    .append(true)
                    .open(wp(path))
                    .with_context(|| format!("open fragmented file {}", path.display()))?;
                files.push((index, file));
            }
            for chunk in 0..cfg.frag_chunks {
                for (file_index, file) in &mut files {
                    let byte =
                        ((cfg.seed as usize + *file_index * 31 + chunk * 17 + worker) & 0xff) as u8;
                    let data = vec![byte; cfg.frag_chunk_bytes];
                    file.write_all(&data).with_context(|| {
                        format!("write fragment file={file_index} chunk={chunk}")
                    })?;
                }
            }
            for (_, mut file) in files {
                file.flush()?;
            }
            Ok(())
        }));
    }
    for handle in handles {
        handle
            .join()
            .map_err(|_| anyhow!("fragmentation worker panicked"))??;
    }
    emit_event(
        cfg.seed,
        scenario,
        "fragmentation-pattern",
        Some(&dir),
        "ok",
        json!({
            "files": cfg.frag_files,
            "chunks_per_file": cfg.frag_chunks,
            "chunk_bytes": cfg.frag_chunk_bytes,
            "workers": worker_count,
            "note": "files are append-written in small interleaved pieces; physical fragmentation remains volume-dependent"
        }),
    );
    Ok(())
}

struct PendingDeleteProof {
    handle: OwnedHandle,
    probe_reopen_os_error: u32,
}

struct DetachedChild {
    process: OwnedHandle,
    pid: u32,
}

fn quote_process_arg(text: &str) -> String {
    // CommandLineToArgvW quoting, including correct treatment of trailing
    // backslashes. Windows file names cannot contain a quote, but the generic
    // quote escape is implemented anyway.
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in text.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

fn spawn_detached_hold_open(
    exe: &Path,
    path: &Path,
    duration_secs: u64,
    ready_file: &Path,
) -> Result<DetachedChild> {
    let command_line_text = format!(
        "{} hold-open {} --duration-secs {} --ready-file {}",
        quote_process_arg(&exe.display().to_string()),
        quote_process_arg(&path.display().to_string()),
        duration_secs,
        quote_process_arg(&ready_file.display().to_string())
    );
    let application = wide_null(exe.as_os_str());
    let mut command_line: Vec<u16> = command_line_text
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // Unsafe: the command line is mutable, NUL-terminated, and outlives the
    // call. bInheritHandles is false so the helper cannot pin the caller's
    // redirected stdout/stderr handles open. Returned handles are owned below.
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            DETACHED_PROCESS,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process_info,
        )
    };
    if ok == 0 {
        return Err(os_error("CreateProcessW detached hold-open helper"));
    }
    unsafe {
        CloseHandle(process_info.hThread);
    }
    Ok(DetachedChild {
        process: OwnedHandle(process_info.hProcess),
        pid: process_info.dwProcessId,
    })
}

fn detached_child_exit_code(child: &DetachedChild) -> Result<Option<u32>> {
    let mut code = 0u32;
    // Unsafe: process handle is valid for the call and code is writable.
    let ok = unsafe { GetExitCodeProcess(child.process.0, &mut code) };
    if ok == 0 {
        return Err(os_error("GetExitCodeProcess hold-open helper"));
    }
    if code == 259 {
        Ok(None)
    } else {
        Ok(Some(code))
    }
}

fn terminate_detached_child(child: &DetachedChild) -> Result<()> {
    // Unsafe: this is only used on an error path for a helper owned by this
    // seed invocation.
    let ok = unsafe { TerminateProcess(child.process.0, 2) };
    if ok == 0 {
        return Err(os_error("TerminateProcess hold-open helper"));
    }
    Ok(())
}

fn mark_pending_delete(path: &Path) -> Result<PendingDeleteProof> {
    let wide = wide_null(wp(path).as_os_str());
    // Unsafe: the path is valid. FILE_SHARE_DELETE permits DeleteFileW to mark
    // the file while this handle remains open.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(os_error("CreateFileW pending-delete"));
    }
    let owned = OwnedHandle(handle);
    let delete_wide = wide_null(wp(path).as_os_str());
    // Unsafe: delete_wide is a valid NUL-terminated path.
    let ok = unsafe { DeleteFileW(delete_wide.as_ptr()) };
    if ok == 0 {
        return Err(os_error("DeleteFileW pending-delete"));
    }

    let mut standard_info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // Unsafe: standard_info is writable storage of the exact class requested.
    let standard_ok = unsafe {
        GetFileInformationByHandleEx(
            owned.0,
            FileStandardInfo,
            (&mut standard_info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if standard_ok == 0 {
        return Err(os_error("GetFileInformationByHandleEx(FileStandardInfo)"));
    }
    if standard_info.DeletePending == 0 {
        bail!("DeleteFileW succeeded but FileStandardInfo.DeletePending is false");
    }

    // While the original handle is still open, a fresh path open observes the
    // namespace behavior of delete-pending objects. Record the exact OS result
    // rather than assuming one numbered error.
    let probe = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    let probe_error = if probe == INVALID_HANDLE_VALUE || probe.is_null() {
        unsafe { GetLastError() }
    } else {
        unsafe {
            CloseHandle(probe);
        }
        0
    };
    Ok(PendingDeleteProof {
        handle: owned,
        probe_reopen_os_error: probe_error,
    })
}

fn scenario_pending_delete(base: &Path, cfg: SeedConfig) -> Result<()> {
    let scenario = "pending-delete";
    let dir = base.join("pending-delete");
    create_dir_logged(&dir, cfg, scenario, "directory")?;
    let path = dir.join("transient-pending-delete.bin");

    if cfg.pending_hold_secs == 0 {
        fs::write(wp(&path), b"delete me while open").context("create pending-delete candidate")?;
        emit_created(cfg.seed, scenario, &path, "pending-delete-candidate");
        let proof = mark_pending_delete(&path)?;
        emit_event(
            cfg.seed,
            scenario,
            "delete-mark-while-open",
            Some(&path),
            "ok",
            json!({
                "transient": true,
                "delete_pending_verified": true,
                "probe_reopen_os_error": proof.probe_reopen_os_error,
                "probe_reopen_unexpectedly_succeeded": proof.probe_reopen_os_error == 0,
                "note": "the delete state is observable only while a handle remains open; use --pending-hold-secs to keep a helper alive after seed exits"
            }),
        );
        drop(proof.handle);
        return Ok(());
    }

    let exe = std::env::current_exe().context("locate current lab executable")?;
    let ready_file = std::env::temp_dir().join(format!(
        "lab-hold-open-{}-{}.json",
        std::process::id(),
        cfg.seed
    ));
    let _ = fs::remove_file(&ready_file);
    let child = spawn_detached_hold_open(&exe, &path, cfg.pending_hold_secs, &ready_file)?;

    let mut line = String::new();
    for _ in 0..100 {
        if ready_file.exists() {
            line = fs::read_to_string(&ready_file).context("read hold-open readiness file")?;
            break;
        }
        if let Some(status) = detached_child_exit_code(&child)? {
            bail!("hold-open helper exited with code {status} before writing readiness");
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_file(&ready_file);
    if line.is_empty() {
        if let Err(err) = terminate_detached_child(&child) {
            eprintln!("lab: warning: failed to terminate timed-out hold-open helper: {err}");
        }
        bail!("timed out waiting for hold-open helper readiness");
    }
    let ready: serde_json::Value = serde_json::from_str(&line)
        .with_context(|| format!("parse hold-open readiness line: {line}"))?;
    if ready.get("status").and_then(|v| v.as_str()) != Some("ok") {
        if let Err(err) = terminate_detached_child(&child) {
            eprintln!("lab: warning: failed to terminate failed hold-open helper: {err}");
        }
        bail!("hold-open helper failed readiness: {line}");
    }
    emit_event(
        cfg.seed,
        scenario,
        "delete-mark-while-open",
        Some(&path),
        "ok",
        json!({
            "transient": false,
            "delete_pending_verified": true,
            "holder_pid": child.pid,
            "hold_secs": cfg.pending_hold_secs,
            "helper_event": ready,
            "note": "helper process remains alive for the requested duration; the object is deleted when it exits"
        }),
    );
    drop(child);
    Ok(())
}

fn run_hold_open(path: PathBuf, duration_secs: u64, ready_file: Option<PathBuf>) -> Result<()> {
    let result = run_hold_open_inner(&path, duration_secs, ready_file.clone());
    if let Err(err) = &result {
        if let Some(ready_file) = ready_file {
            let failure = json!({
                "op": "hold-open-ready",
                "path": path.display().to_string(),
                "status": "error",
                "error": err.to_string(),
                "duration_secs": duration_secs,
            });
            let _ = fs::write(&ready_file, format!("{failure}\n"));
        }
    }
    result
}

fn run_hold_open_inner(path: &Path, duration_secs: u64, ready_file: Option<PathBuf>) -> Result<()> {
    if duration_secs == 0 {
        bail!("hold-open duration must be nonzero");
    }
    fs::write(wp(path), b"delete me while open")
        .context("create hold-open pending-delete candidate")?;
    let proof = mark_pending_delete(path)?;
    let ready = json!({
        "op": "hold-open-ready",
        "path": path.display().to_string(),
        "status": "ok",
        "delete_pending_verified": true,
        "probe_reopen_os_error": proof.probe_reopen_os_error,
        "duration_secs": duration_secs,
    });
    if let Some(ready_file) = ready_file {
        fs::write(&ready_file, format!("{ready}\n")).context("write hold-open readiness file")?;
    } else {
        emit(ready);
    }
    thread::sleep(Duration::from_secs(duration_secs));
    drop(proof.handle);
    Ok(())
}

fn run_seed(root: PathBuf, cfg: SeedConfig) -> Result<()> {
    let base = prepare_base(&root, cfg)?;
    emit_event(
        cfg.seed,
        "setup",
        "seed-begin",
        Some(&base),
        "ok",
        json!({ "requested_scenario": cfg.scenario.name() }),
    );
    let scenario = cfg.scenario;
    if matches!(scenario, Scenario::All | Scenario::Hardlinks) {
        scenario_hardlinks(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Shortnames) {
        scenario_shortnames(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Case) {
        scenario_case(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Reparse) {
        scenario_reparse(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Atomic) {
        scenario_atomic(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Deep) {
        scenario_deep(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Wide) {
        scenario_wide(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::Frag) {
        scenario_frag(&base, cfg)?;
    }
    if matches!(scenario, Scenario::All | Scenario::PendingDelete) {
        scenario_pending_delete(&base, cfg)?;
    }
    finish_seed(&base, cfg, scenario)
}

fn emit_churn_event(
    seed: u64,
    writer: usize,
    iteration: u64,
    op: &str,
    path: &Path,
    status: &str,
    error: Option<String>,
) {
    emit(json!({
        "seed": seed,
        "scenario": "churn",
        "writer": writer,
        "iteration": iteration,
        "op": op,
        "path": path.display().to_string(),
        "status": status,
        "error": error,
    }));
}

fn churn_writer(root: PathBuf, writer: usize, seed: u64, stop: Arc<AtomicBool>) {
    let base = root.join("lab-churn").join(format!("writer{writer:02}"));
    if let Err(err) = fs::create_dir_all(wp(&base)) {
        emit_churn_event(
            seed,
            writer,
            0,
            "setup",
            &base,
            "error",
            Some(err.to_string()),
        );
        return;
    }
    let mut prng = XorShift64(seed ^ ((writer as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    if prng.0 == 0 {
        prng.0 = 0xfeed_face_cafe_beef;
    }
    let mut iteration = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let slot = (prng.next() % 96) as usize;
        let path = base.join(format!("obj{slot:03}.bin"));
        let renamed = base.join(format!("obj{slot:03}.renamed"));
        let operation = iteration % 4;
        match operation {
            0 => {
                let payload = format!(
                    "writer={writer} iteration={iteration} random={:016x}",
                    prng.next()
                );
                match fs::write(wp(&path), payload) {
                    Ok(()) => {
                        emit_churn_event(seed, writer, iteration, "create-write", &path, "ok", None)
                    }
                    Err(err) => emit_churn_event(
                        seed,
                        writer,
                        iteration,
                        "create-write",
                        &path,
                        "error",
                        Some(err.to_string()),
                    ),
                }
            }
            1 => {
                let result = if renamed.exists() || path.exists() {
                    move_file_replace(
                        if path.exists() { &path } else { &renamed },
                        if path.exists() { &renamed } else { &path },
                    )
                } else {
                    fs::write(wp(&path), b"rename seed").map_err(Into::into)
                };
                match result {
                    Ok(()) => {
                        emit_churn_event(seed, writer, iteration, "rename", &path, "ok", None)
                    }
                    Err(err) => emit_churn_event(
                        seed,
                        writer,
                        iteration,
                        "rename",
                        &path,
                        "error",
                        Some(err.to_string()),
                    ),
                }
            }
            2 => {
                let victim = if iteration % 8 == 2 { renamed } else { path };
                match fs::remove_file(wp(&victim)) {
                    Ok(()) => {
                        emit_churn_event(seed, writer, iteration, "delete", &victim, "ok", None)
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        emit_churn_event(seed, writer, iteration, "delete", &victim, "absent", None)
                    }
                    Err(err) => emit_churn_event(
                        seed,
                        writer,
                        iteration,
                        "delete",
                        &victim,
                        "error",
                        Some(err.to_string()),
                    ),
                }
            }
            _ => {
                let tmp = base.join(format!("atomic{slot:03}.tmp"));
                let final_path = base.join(format!("atomic{slot:03}.bin"));
                let result = fs::write(wp(&tmp), format!("atomic {writer}/{iteration}"))
                    .map_err(Into::into)
                    .and_then(|_| move_file_replace(&tmp, &final_path));
                match result {
                    Ok(()) => emit_churn_event(
                        seed,
                        writer,
                        iteration,
                        "atomic-replace",
                        &final_path,
                        "ok",
                        None,
                    ),
                    Err(err) => emit_churn_event(
                        seed,
                        writer,
                        iteration,
                        "atomic-replace",
                        &final_path,
                        "error",
                        Some(err.to_string()),
                    ),
                }
            }
        }
        iteration = iteration.wrapping_add(1);
        if iteration % 32 == 0 {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn run_churn(root: PathBuf, duration_secs: u64, seed: u64, writers: usize) -> Result<()> {
    if writers == 0 {
        bail!("--writers must be nonzero");
    }
    let root = absolute_path(&root);
    fs::create_dir_all(wp(&root.join("lab-churn"))).context("create lab-churn root")?;
    emit(json!({
        "seed": seed,
        "scenario": "churn",
        "op": "churn-begin",
        "path": root.display().to_string(),
        "status": "ok",
        "duration_secs": duration_secs,
        "writers": writers,
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for writer in 0..writers {
        let root = root.clone();
        let stop = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            churn_writer(root, writer, seed, stop)
        }));
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(duration_secs) {
        thread::sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::Relaxed);
    let mut panicked = 0usize;
    for handle in handles {
        if handle.join().is_err() {
            panicked += 1;
        }
    }
    let status = if panicked == 0 { "ok" } else { "error" };
    emit(json!({
        "seed": seed,
        "scenario": "churn",
        "op": "churn-complete",
        "path": root.display().to_string(),
        "status": status,
        "duration_secs": duration_secs,
        "writers": writers,
        "panicked_writers": panicked,
    }));
    if panicked != 0 {
        bail!("{panicked} churn writer(s) panicked");
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Seed {
            root,
            seed,
            scenario,
            hardlink_count,
            deep_levels,
            wide_count,
            frag_files,
            frag_chunks,
            frag_chunk_bytes,
            pending_hold_secs,
        } => run_seed(
            root,
            SeedConfig {
                seed,
                scenario,
                hardlink_count,
                deep_levels,
                wide_count,
                frag_files,
                frag_chunks,
                frag_chunk_bytes,
                pending_hold_secs,
            },
        ),
        Commands::Churn {
            root,
            duration_secs,
            seed,
            writers,
        } => run_churn(root, duration_secs, seed, writers),
        Commands::HoldOpen {
            path,
            duration_secs,
            ready_file,
        } => run_hold_open(path, duration_secs, ready_file),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xorshift_is_deterministic() {
        let mut a = XorShift64(42);
        let mut b = XorShift64(42);
        for _ in 0..32 {
            assert_eq!(a.next(), b.next());
        }
    }

    #[test]
    fn extended_paths_use_win32_long_path_prefix() {
        let path = Path::new(r"C:\example\file.txt");
        assert_eq!(
            extended_path(path).as_os_str().to_string_lossy(),
            r"\\?\C:\example\file.txt"
        );
    }

    #[test]
    fn count_tree_does_not_need_reparse_points_for_plain_tree() {
        let unique = format!(
            "lab-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        fs::create_dir_all(root.join("a").join("b")).unwrap();
        fs::write(root.join("a").join("f.txt"), b"x").unwrap();
        assert_eq!(count_tree_no_follow(&root).unwrap(), 4);
        remove_tree_no_follow(&root).unwrap();
        assert!(!root.exists());
    }
}
