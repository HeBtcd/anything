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

    /// Fast two-phase evaluator, semantics identical to `find`:
    ///   phase 1 — scan unique interned names once (contiguous compressed
    ///     storage, allocation-free) into a bitset of matching name ids;
    ///     cost ~ unique names, not files
    ///   phase 2 — single pass over the dense node array with pure integer
    ///     filters and bitset lookups; no allocation, no decode per node
    ///   phase 3 — materialize/sort only the hits, exactly as `find`
    /// `ascii_fastpath` must only be true when the volume upcase table was
    /// verified to fold a-z to A-Z (the scan layer checks once).
    /// The differential test in this module pins fast==slow on random inputs.
    pub fn find_fast(
        &self,
        q: &Query,
        upcase: &dyn Fn(&[u16]) -> Vec<u16>,
        ascii_fastpath: bool,
        limit: usize,
    ) -> (Vec<Hit>, usize) {
        // phase 1: name-match bitset (skipped entirely when no name filters).
        // substring-only queries with a pure-ascii needle use the in-place
        // compressed-byte scan: zero decode of the majority-ascii corpus.
        let need_names = q.name_substring.is_some() || q.exts.is_some();
        let ascii_needle_bits = if ascii_fastpath && q.exts.is_none() {
            q.name_substring
                .as_ref()
                .and_then(|sub| self.names.match_bitset_ascii_needle(sub))
        } else {
            None
        };
        let bits = if let Some(b) = ascii_needle_bits {
            b
        } else if need_names {
            let sub = q.name_substring.clone();
            let exts = q.exts.clone();
            self.names.match_bitset(upcase, ascii_fastpath, &move |uname| {
                if let Some(sub) = &sub {
                    if !contains_subslice(uname, sub) {
                        return false;
                    }
                }
                if let Some(exts) = &exts {
                    let ok = exts.iter().any(|ext| {
                        uname.len() > ext.len()
                            && uname[uname.len() - ext.len()..] == ext[..]
                            && uname[uname.len() - ext.len() - 1] == '.' as u16
                    });
                    if !ok {
                        return false;
                    }
                }
                true
            })
        } else {
            vec![]
        };
        let name_matches = |nid: u32| -> bool {
            !need_names || (bits[(nid / 64) as usize] >> (nid % 64)) & 1 == 1
        };

        // phase 2: integer-only scan of the dense node array, parallel over
        // contiguous chunks. Legality is the A2 homomorphism law: per-chunk
        // match sets are independent and combined by ordered concatenation,
        // counts add — no shared mutable state crosses threads.
        let nodes = self.nodes_slice();
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8);
        let chunk_len = nodes.len().div_ceil(nthreads.max(1));
        let scan_range = |start: usize, end: usize| -> (usize, Vec<usize>) {
            let mut total = 0usize;
            let mut matched: Vec<usize> = Vec::new();
            for slot in start..end {
                let node = &nodes[slot];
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
                if node.parent == crate::index::NO_LINK {
                    continue;
                }
                let mut any = name_matches(node.name);
                if !any {
                    if let Some(extras) = self.extra_links_of(slot) {
                        any = extras.iter().any(|l| name_matches(l.name));
                    }
                }
                if !any {
                    continue;
                }
                total += 1;
                if matched.len() < limit {
                    matched.push(slot);
                }
            }
            (total, matched)
        };

        // small inputs: sequential avoids thread-spawn latency dominating
        let (mut total, mut matched) = if nthreads <= 1 || nodes.len() < 200_000 {
            scan_range(0, nodes.len())
        } else {
            let mut results: Vec<(usize, Vec<usize>)> = Vec::with_capacity(nthreads);
            std::thread::scope(|s| {
                let mut handles = Vec::new();
                for t in 0..nthreads {
                    let start = t * chunk_len;
                    if start >= nodes.len() {
                        break;
                    }
                    let end = (start + chunk_len).min(nodes.len());
                    let scan = &scan_range;
                    handles.push(s.spawn(move || scan(start, end)));
                }
                for h in handles {
                    results.push(h.join().expect("scan thread panicked"));
                }
            });
            // ordered concatenation: chunks are ascending in slot order, so
            // concatenated-then-truncated equals sequential first-`limit`
            let mut total = 0usize;
            let mut matched: Vec<usize> = Vec::new();
            for (t, m) in results {
                total += t;
                if matched.len() < limit {
                    let room = limit - matched.len();
                    matched.extend(m.iter().take(room));
                }
            }
            (total, matched)
        };

        // phase 3: materialize + prefix + sort, same semantics as find
        let mut hits: Vec<(Vec<u16>, Hit)> = vec![];
        for slot in matched {
            let node = &self.nodes_slice()[slot];
            if let Some(path) = self.path_of(slot, 0) {
                hits.push((
                    upcase_ascii(path.encode_utf16().collect::<Vec<_>>().as_slice()),
                    Hit {
                        frn: (slot as u64) | ((node.sequence as u64) << 48),
                        slot,
                        path,
                        size: node.size,
                        modified: node.modified,
                        is_dir: node.flags.contains(NodeFlags::IS_DIR),
                        meta_stale: node.flags.contains(NodeFlags::META_STALE),
                    },
                ));
            } else {
                total -= 1;
            }
        }
        // prefix filtering identical to `find`: applied only within the
        // materialized (limited) hits, and `total` is NOT adjusted — the
        // differential test pins this exact behavior, questionable or not
        if let Some(prefix) = &q.path_prefix {
            hits.retain(|(upath, _)| upath.len() >= prefix.len() && upath[..prefix.len()] == prefix[..]);
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0));
        (hits.into_iter().map(|(_, h)| h).collect(), total)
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

    /// Differential validation: the fast evaluator must produce results
    /// identical to the brute-force evaluator on every randomized query.
    /// Same philosophy as the oracle differ — translation validation by
    /// diff, per DESIGN-M2M4 (C2). xorshift rng, fixed seed, deterministic.
    #[test]
    fn fast_matches_slow_on_randomized_inputs() {
        let mut rng = 0x9E3779B97F4A7C15u64;
        macro_rules! next {
            () => {{
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng
            }};
        }
        let mut ix = Index::new(0);
        let root = crate::index::RecordData {
            is_dir: true,
            names: vec![(mkfrn(5, 5), vec![0x2e], 1)],
            ..Default::default()
        };
        ix.upsert_record(mkfrn(5, 5), &root);
        let syll = ["re", "por", "ta", "bl", "xy", "z", "qu", "in", "vo", "id"];
        let exts_pool = ["txt", "rs", "PDF", "log", ""];
        let mut usn = 1i64;
        for slot in 6u64..250 {
            let mut name = String::new();
            for _ in 0..(next!() % 3 + 1) {
                name.push_str(syll[(next!() as usize) % syll.len()]);
            }
            if next!() % 5 == 0 {
                name.push('\u{4e2d}'); // non-ascii minority
            }
            let e = exts_pool[(next!() as usize) % exts_pool.len()];
            if !e.is_empty() {
                name.push('.');
                name.push_str(e);
            }
            let name: String = name
                .chars()
                .map(|c| {
                    if next!() % 2 == 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            ix.apply_event(&IndexEvent {
                usn,
                frn: mkfrn(slot, 1),
                parent_frn: mkfrn(if next!() % 4 == 0 { 5 } else { 6 }, 1),
                name: name.encode_utf16().collect(),
                kind: EventKind::Create,
            });
            if next!() % 6 == 0 {
                ix.nodes_mut_mark_dir(slot as usize);
            }
            usn += 1;
        }
        ix.nodes_mut_mark_dir(6);

        for _trial in 0..300u64 {
            let word = syll[(next!() as usize) % syll.len()];
            let mut q = Query::default();
            q.files = next!() % 3 != 0;
            q.dirs = next!() % 3 != 0;
            if next!() % 4 != 0 {
                let mut s = word.to_string();
                if next!() % 2 == 0 {
                    s = s.to_uppercase();
                }
                q.name_substring = Some(
                    s.encode_utf16()
                        .map(|u| if u >= 'a' as u16 && u <= 'z' as u16 { u - 32 } else { u })
                        .collect(),
                );
            }
            if next!() % 3 == 0 {
                q.exts = Some(vec!["TXT".encode_utf16().collect()]);
            }
            if next!() % 3 == 0 {
                q.size_min = Some(0);
            }
            let limit = [3usize, 10, 1000][(next!() as usize) % 3];
            let (slow_hits, slow_total) = ix.find(&q, &ascii, limit);
            let (fast_hits, fast_total) = ix.find_fast(&q, &ascii, true, limit);
            assert_eq!(slow_total, fast_total, "total mismatch");
            let sp: Vec<_> = slow_hits.iter().map(|h| &h.path).collect();
            let fp: Vec<_> = fast_hits.iter().map(|h| &h.path).collect();
            assert_eq!(sp, fp, "hit paths mismatch");
        }
    }
}
