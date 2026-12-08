use anyhow::{Context, Result};
use serde_json::{json, Value};

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = std::mem::zeroed();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

pub fn ntfs_fixed_volumes() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    const DRIVE_FIXED: u32 = 3;
    let mut out = Vec::new();
    unsafe {
        for i in 0..26u8 {
            let letter = (b'A' + i) as char;
            let root = utf16(&format!("{}:\\", letter));
            if GetDriveTypeW(root.as_ptr()) != DRIVE_FIXED {
                continue;
            }
            let mut fs = vec![0u16; 16];
            let ok = GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            );
            if ok == 0 {
                continue;
            }
            let fsname = String::from_utf16_lossy(&fs)
                .trim_end_matches('\0')
                .to_string();
            if fsname == "NTFS" {
                out.push(letter.to_string());
            }
        }
    }
    out
}

fn schtasks(args: &[String]) -> Result<bool> {
    let status = std::process::Command::new("schtasks.exe")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("spawning schtasks")?;
    Ok(status.success())
}

fn task_name(vol: &str) -> String {
    format!("anything-daemon-{}", vol)
}

fn daemon_alive(vol: &str) -> bool {
    crate::daemon::call_daemon(vol, serde_json::json!({"op": "checkpoint"})).is_ok()
}

pub fn run_elevated() -> Result<Value> {
    let exe = std::env::current_exe().context("current_exe")?;
    let launcher = exe.parent().map(|d| d.join("anythingd.exe")).unwrap();
    let launcher = launcher.to_string_lossy().to_string();
    let mut vols = Vec::new();
    for vol in ntfs_fixed_volumes() {
        let tn = task_name(&vol);
        let tr = format!("\"{}\" --vol {}", launcher, vol);
        let registered = schtasks(&[
            "/create".into(),
            "/tn".into(),
            tn.clone(),
            "/tr".into(),
            tr,
            "/sc".into(),
            "onlogon".into(),
            "/rl".into(),
            "highest".into(),
            "/f".into(),
        ])?;
        let already = daemon_alive(&vol);
        let started = if already {
            true
        } else {
            schtasks(&["/run".into(), "/tn".into(), tn])?
        };
        std::thread::sleep(std::time::Duration::from_millis(500));
        let state_file = crate::daemon::state_file(&vol).ok();
        let state_present = state_file.as_ref().map(|p| p.exists()).unwrap_or(false);
        vols.push(json!({
            "volume": vol,
            "task_registered": registered,
            "daemon": if already { "already_running" } else if state_present { "up" } else if started { "launched_scanning" } else { "failed" },
        }));
    }
    Ok(json!({"status": "installed", "volumes": vols}))
}

pub fn self_elevate_and_relay() -> Result<Value> {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().context("current_exe")?;
    let result_path =
        std::env::temp_dir().join(format!("anything-install-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&result_path);
    let params = format!(
        "install --elevated-child --result \"{}\"",
        result_path.display()
    );

    let verb = utf16("runas");
    let file = utf16(&exe.to_string_lossy());
    let parameters = utf16(&params);
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        let status = if err == 1223 {
            "elevation_declined"
        } else {
            "elevation_failed"
        };
        return Ok(json!({"status": status, "os_error": err}));
    }
    let handle = info.hProcess;
    if handle.is_null() {
        anyhow::bail!("elevated child handle missing");
    }
    let mut code = 0u32;
    unsafe {
        WaitForSingleObject(handle, INFINITE);
        GetExitCodeProcess(handle, &mut code);
        windows_sys::Win32::Foundation::CloseHandle(handle);
    }
    let text = std::fs::read_to_string(&result_path)
        .with_context(|| format!("elevated child exit {code}"))?;
    let _ = std::fs::remove_file(&result_path);
    Ok(serde_json::from_str(&text)?)
}

pub fn write_result(path: &str, value: &Value) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(value)?)?;
    Ok(())
}
