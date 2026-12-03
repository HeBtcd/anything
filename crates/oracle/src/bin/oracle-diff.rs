use anyhow::Context;
use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(about = "Compare two snapshot JSONL files and emit a machine-readable diff report")]
struct Args {
    a: PathBuf,
    b: PathBuf,
    #[arg(long)]
    exclude_timestamps: bool,
    #[arg(long)]
    quiet_summary: bool,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let report = anything_oracle::diff_files(
        &args.a,
        &args.b,
        anything_oracle::DiffOptions {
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
