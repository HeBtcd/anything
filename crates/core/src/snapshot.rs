//! Export the index as oracle-format snapshot JSONL for independent diffing.
//!
//! The oracle's enumeration order is path-sorted; ours is slot order, so the
//! differ must sort 鈥?but emitting sorted here keeps downstream trivial.
//! Format per CONTRACTS.md: path/frn/parent_frn/size/is_dir/reparse/nlinks/
//! created/modified/attrs as raw ntfs-time ticks.

use crate::index::{Index, NodeFlags};
use std::io::Write;

pub struct ExportStats {
    pub records: usize,
    pub skipped_unmaterializable: usize,
}

/// Write one JSONL record per (node, link) pair 鈥?hardlinked files appear
/// once per path, matching how the oracle enumerates them.
pub fn export_snapshot(index: &Index, out: &mut dyn Write) -> ExportStats {
    let mut rows: Vec<String> = vec![];
    let mut stats = ExportStats {
        records: 0,
        skipped_unmaterializable: 0,
    };

    for (slot, node) in index.iter_nodes() {
        if node.sequence == 0 || !node.flags.contains(NodeFlags::IN_USE) {
            continue;
        }
        let links = index.links_of(slot);
        if links.is_empty() {
            continue;
        }
        let frn = (slot as u64) | ((node.sequence as u64) << 48);
        let nlinks = links.len();
        for li in 0..links.len() {
            let Some(raw_path) = index.path_of(slot, li) else {
                stats.skipped_unmaterializable += 1;
                continue;
            };
            // the root's own link materializes as `\.`; the oracle reports
            // the volume root as `\`. Same object, canonicalize the spelling.
            let path = if raw_path == "\\." { "\\".to_string() } else { raw_path };
            let parent_frn = {
                let l = links[li];
                // parent sequence comes from the parent node's live occupancy;
                // a vacant parent yields sequence 0 which the differ will
                // flag rather than silently accept
                index.frn_of_slot(l.parent as usize)
            };
            let rtag = index.reparse_tag_of(slot); let reparse = if rtag != 0 {
                // target unknown: the index stores the tag only. Empty string,
                // not null 鈥?the oracle schema types target as a string, and
                // target comparison is where reparse fidelity would surface
                format!("{{\"tag\":{},\"target\":\"\"}}", rtag)
            } else {
                "null".to_string()
            };
            // FILE_ATTRIBUTE_DIRECTORY (0x10) is synthesized by the Win32
            // layer for all directories; it is not reliably present in the
            // on-disk $STANDARD_INFORMATION. The oracle sees the synthesized
            // form, so the export must synthesize identically.
            let is_dir = node.flags.contains(NodeFlags::IS_DIR);
            let attrs = if is_dir {
                node.attrs | 0x10
            } else {
                node.attrs
            };
            // the oracle reports the volume root's parent as 0
            let parent_frn = if path == "\\" { 0 } else { parent_frn };
            rows.push(format!(
                "{{\"path\":{},\"frn\":{},\"parent_frn\":{},\"size\":{},\"is_dir\":{},\"reparse\":{},\"file_id128\":null,\"nlinks\":{},\"created\":{},\"modified\":{},\"attrs\":{}}}",
                json_escape(&path),
                frn,
                parent_frn,
                node.size,
                is_dir,
                reparse,
                nlinks,
                node.created,
                node.modified,
                attrs,
            ));
            stats.records += 1;
        }
    }
    rows.sort();
    for r in rows {
        let _ = writeln!(out, "{}", r);
    }
    stats
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
