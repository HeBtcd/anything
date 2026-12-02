mod gen;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use gen::Op;
use serde::Serialize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// generate ops from seed and execute them against a directory
    Run {
        root: PathBuf,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 300)]
        ops: usize,
        #[arg(long)]
        log: Option<PathBuf>,
    },
    /// replay an op log exactly (for minimized failure reproduction)
    Replay { log: PathBuf, root: PathBuf },
    /// print generated ops without executing
    Plan {
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 300)]
        ops: usize,
    },
}

#[derive(Serialize)]
struct LogEntry<'a> {
    seq: usize,
    op: &'a Op,
    ok: bool,
    err: Option<String>,
}

fn execute(root: &Path, op: &Op) -> Result<()> {
    match op {
        Op::Mkdir { dir } => {
            let p = root.join(dir);
            if !p.exists() {
                fs::create_dir_all(&p)?;
            }
        }
        Op::CreateFile { path, size } => {
            let buf = vec![b'x'; *size];
            fs::write(root.join(path), buf)?;
        }
        Op::Append { path, size } => {
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(root.join(path))?;
            f.write_all(&vec![b'y'; *size])?;
        }
        Op::Rename { from, to } => {
            fs::rename(root.join(from), root.join(to))?;
        }
        Op::CaseRename { path } => {
            // two-step via temp: direct case-only rename is a no-op on some APIs
            let p = root.join(path);
            let tmp = p.with_extension("casetmp");
            fs::rename(&p, &tmp)?;
            let flipped = flip_case_name(&p);
            fs::rename(&tmp, flipped)?;
        }
        Op::Move { from, to_dir } => {
            let fname = Path::new(from)
                .file_name()
                .context("move target has no filename")?;
            fs::rename(root.join(from), root.join(to_dir).join(fname))?;
        }
        Op::Hardlink { existing, link } => {
            let dst = root.join(link);
            if !dst.exists() {
                fs::hard_link(root.join(existing), dst)?;
            }
        }
        Op::Delete { path } => {
            fs::remove_file(root.join(path))?;
        }
        Op::AtomicReplace { victim } => {
            let v = root.join(victim);
            let tmp = v.with_extension("tmp");
            fs::write(&tmp, b"atomic-replacement")?;
            replace_file(&tmp, &v)?;
        }
    }
    Ok(())
}

/// MoveFileExW with REPLACE_EXISTING: true atomic replace semantics.
/// std::fs::rename cannot overwrite on Windows, which would defeat the point.
#[cfg(windows)]
fn replace_file(tmp: &Path, victim: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let ok = unsafe {
        MoveFileExW(
            wide(tmp).as_ptr(),
            wide(victim).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        anyhow::bail!("MoveFileExW failed: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, victim: &Path) -> Result<()> {
    fs::rename(tmp, victim)?;
    Ok(())
}

fn flip_case_name(p: &Path) -> PathBuf {
    let fname = p.file_name().unwrap().to_string_lossy();
    let flipped: String = fname
        .chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect();
    p.with_file_name(flipped)
}

fn run_ops(root: &Path, ops: &[Op], log: &mut dyn Write) -> (usize, usize) {
    let mut ok_n = 0;
    let mut fail_n = 0;
    for (i, op) in ops.iter().enumerate() {
        let res = execute(root, op);
        let entry = LogEntry {
            seq: i,
            op,
            ok: res.is_ok(),
            err: res.err().map(|e| e.to_string()),
        };
        writeln!(log, "{}", serde_json::to_string(&entry).unwrap()).unwrap();
        if entry.ok {
            ok_n += 1;
        } else {
            fail_n += 1;
        }
    }
    (ok_n, fail_n)
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.cmd {
        Cmd::Plan { seed, ops } => {
            for op in gen::generate(seed, ops) {
                println!("{}", serde_json::to_string(&op).unwrap());
            }
        }
        Cmd::Run {
            root,
            seed,
            ops,
            log,
        } => {
            fs::create_dir_all(&root)?;
            let ops = gen::generate(seed, ops);
            let mut logw: Box<dyn Write> = match log {
                Some(p) => Box::new(fs::File::create(p)?),
                None => Box::new(std::io::stdout()),
            };
            let (ok, fail) = run_ops(&root, &ops, &mut logw);
            writeln!(logw, "# summary ok={} fail={}", ok, fail).unwrap();
        }
        Cmd::Replay { log, root } => {
            fs::create_dir_all(&root)?;
            let text = fs::read_to_string(&log)?;
            let mut ops = vec![];
            for line in text.lines() {
                if line.starts_with('#') || line.trim().is_empty() {
                    continue;
                }
                // log lines wrap the op: extract the op payload
                let v: serde_json::Value = serde_json::from_str(line)?;
                ops.push(serde_json::from_value(v["op"].clone())?);
            }
            let mut sink = std::io::stdout();
            let (ok, fail) = run_ops(&root, &ops, &mut sink);
            writeln!(sink, "# replay summary ok={} fail={}", ok, fail).unwrap();
        }
    }
    Ok(())
}
