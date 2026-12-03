use anyhow::Context;
use clap::Parser;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(about = "Dump independent Win32 filesystem ground truth as snapshot JSONL")]
struct Args {
    root: PathBuf,
    out: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let file =
        File::create(&args.out).with_context(|| format!("create output {}", args.out.display()))?;
    let writer = BufWriter::new(file);
    anything_oracle::snapshot(&args.root, writer)
        .with_context(|| format!("snapshot {}", args.root.display()))?;
    Ok(())
}
