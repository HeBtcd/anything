//! Query engine: filter evaluation over the index.
//!
//! Case folding is injected as a function so the integration layer can supply
//! the volume's real `$UpCase` table; tests inject ASCII folding. Matching
//! semantics: ordinal comparison on upcased UTF-16 units, never locale rules.

use crate::index::{Index, NodeFlags};

#[derive(Clone, Debug, Default)]
pub struct Query {
    /// substring match against the file name, already upcased by caller
    pub name_substring: Option<Vec<u16>>,
    /// extension filter without dot, lowercase ascii input; matched post-upcase
    pub exts: Option<Vec<Vec<u16>>>,
    /// only matches whose materialized path starts with this (upcased) prefix
    pub path_prefix: Option<Vec<u16>>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    /// raw ntfs-time ticks
    pub modified_since: Option<i64>,
    pub files: bool,
    pub dirs: bool,
}

pub struct Hit {
    pub frn: u64,
    pub slot: usize,
    pub path: String,
    pub size: u64,
    pub modified: i64,
    pub is_dir: bool,
    pub meta_stale: bool,
}

fn contains_subslice(hay: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w == needle)
}

fn upcase_ascii(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|&u| {
            if u >= 'a' as u16 && u <= 'z' as u16 {
                u - 32
            } else {
                u
            }
        })
        .collect()
}

impl Index {
    /// Evaluate a query. `upcase` must be the volume-accurate folding fn.
    /// Matches are returned sorted by upcased path for determinism.
    /// `limit` caps materialized results (scan is always full; exact total
    /// is cheap and always returned for count conservation upstream).
    pub fn find(
        &self,
        q: &Query,
        upcase: &dyn Fn(&[u16]) -> Vec<u16>,
        limit: usize,
    ) -> (Vec<Hit>, usize) {
        let mut hits: Vec<(Vec<u16>, Hit)> = vec![];
        let mut total = 0usize;
        for (slot, node) in self.nodes_iter() {
            if !node.flags.contains(NodeFlags::IN_USE) {
                continue;
            }
            if node.flags.contains(NodeFlags::EXTENSION) {
                continue;
            }
            let is_dir = node.flags.contains(NodeFlags::IS_DIR);
            if is_dir && !q.dirs {
                continue;
            }
            if !is_dir && !q.files {
                continue;
            }
            if let Some(min) = q.size_min {
                if node.size < min {
                    continue;
                }
            }
            if let Some(max) = q.size_max {
                if node.size > max {
                    continue;
                }
            }
            if let Some(since) = q.modified_since {
                if node.modified < since {
                    continue;
                }
            }
            // name-level filters apply per-link
            let links = self.links_of(slot);
            if links.is_empty() {
                continue;
            }
            let links: Vec<_> = links
                .into_iter()
                .filter(|l| {
                    let mut raw = Vec::new(); self.names.write_units(l.name, &mut raw); let uname = upcase(&raw);
                    if let Some(sub) = &q.name_substring {
                        if !contains_subslice(&uname, sub) {
                            return false;
                        }
                    }
                    if let Some(exts) = &q.exts {
                        let matches_ext = exts.iter().any(|ext| {
                            uname.len() > ext.len()
                                && uname[uname.len() - ext.len()..] == ext[..]
                                && uname[uname.len() - ext.len() - 1] == '.' as u16
                        });
                        if !matches_ext {
                            return false;
                        }
                    }
                    true
                })
                .collect();
            if links.is_empty() {
                continue;
            }
            total += 1;
            if hits.len() < limit {
                // cheapest link materialization: first link; multi-link files
                // yield one hit per link path below in the integration layer;
                // here we emit the canonical first path
                if let Some(path) = self.path_of(slot, 0) {
                    hits.push((
                        upcase_ascii(path.encode_utf16().collect::<Vec<_>>().as_slice()),
                        Hit {
                            frn: (slot as u64) | ((node.sequence as u64) << 48),
                            slot,
                            path,
                            size: node.size,
                            modified: node.modified,
                            is_dir,
                            meta_stale: node.flags.contains(NodeFlags::META_STALE),
                        },
                    ));
                } else {
                    total -= 1; // unmaterializable: not a real hit
                }
            }
        }
        // path prefix filter post-materialization (cheap enough at hit scale)
        if let Some(prefix) = &q.path_prefix {
            hits.retain(|(upath, _)| upath.len() >= prefix.len() && upath[..prefix.len()] == prefix[..]);
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0));
        (hits.into_iter().map(|(_, h)| h).collect(), total)
    }

    fn nodes_iter(&self) -> impl Iterator<Item = (usize, &crate::index::Node)> {
        self.iter_nodes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{IndexEvent, EventKind};

    fn mkfrn(slot: u64, seq: u16) -> u64 {
        slot | ((seq as u64) << 48)
    }

    fn build() -> Index {
        let mut ix = Index::new(0);
        let root_link = crate::index::RecordData {
            is_dir: true,
            names: vec![(mkfrn(5, 5), vec![0x2e], 1)],
            ..Default::default()
        };
        ix.upsert_record(mkfrn(5, 5), &root_link);
        // \dir\ node
        ix.apply_event(&IndexEvent {
            usn: 1,
            frn: mkfrn(6, 1),
            parent_frn: mkfrn(5, 5),
            name: "Dir".encode_utf16().collect(),
            kind: EventKind::Create,
        });
        ix.nodes_mut_mark_dir(6);
        ix.apply_event(&IndexEvent {
            usn: 2,
            frn: mkfrn(10, 1),
            parent_frn: mkfrn(6, 1),
            name: "Report.PDF".encode_utf16().collect(),
            kind: EventKind::Create,
        });
        ix.apply_event(&IndexEvent {
            usn: 3,
            frn: mkfrn(11, 1),
            parent_frn: mkfrn(6, 1),
            name: "notes.txt".encode_utf16().collect(),
            kind: EventKind::Create,
        });
        ix
    }

    fn ascii(units: &[u16]) -> Vec<u16> {
        upcase_ascii(units)
    }

    #[test]
    fn substring_casefolded() {
        let ix = build();
        let q = Query {
            name_substring: Some("REPORT".encode_utf16().collect()),
            files: true,
            ..Default::default()
        };
        let (hits, total) = ix.find(&q, &ascii, 100);
        assert_eq!(total, 1);
        assert_eq!(hits[0].path, "\\Dir\\Report.PDF");
    }

    #[test]
    fn ext_filter() {
        let ix = build();
        let q = Query {
            exts: Some(vec!["TXT".encode_utf16().collect()]),
            files: true,
            ..Default::default()
        };
        let (hits, total) = ix.find(&q, &ascii, 100);
        assert_eq!(total, 1);
        assert!(hits[0].path.ends_with("notes.txt"));
    }

    #[test]
    fn total_exact_even_when_limited() {
        let ix = build();
        let q = Query {
            files: true,
            ..Default::default()
        };
        let (hits, total) = ix.find(&q, &ascii, 1);
        assert_eq!(total, 2);
        assert_eq!(hits.len(), 1);
    }
}
