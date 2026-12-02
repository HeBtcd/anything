use anyhow::Context;
use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(about = "Compare two snapshot JSONL files and emit a machine-readable diff report")]
struct Args {
    /// First snapshot JSONL.
    a: PathBuf,
    /// Second snapshot JSONL.
    b: PathBuf,
    /// Explicitly exclude created/modified timestamp comparisons.
    #[arg(long)]
    exclude_timestamps: bool,
    /// Suppress the human-readable one-line summary on stderr.
    #[arg(long)]
    quiet_summary: bool,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let report = oracle::diff_files(
        &args.a,
        &args.b,
        oracle::DiffOptions {
            exclude_timestamps: args.exclude_timestamps,
        },
    )
    .with_context(|| format!("diff {} and {}", args.a.display(), args.b.display()))?;
    println!("{}", serde_json::to_string(&report)?);
    if !args.quiet_summary {
        eprintln!("{}", report.human_summary());
    }
    Ok(())
}
