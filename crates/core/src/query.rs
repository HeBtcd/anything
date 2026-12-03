use crate::index::{Index, NodeFlags};

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub name_substring: Option<Vec<u16>>,
    pub exts: Option<Vec<Vec<u16>>>,
    pub path_prefix: Option<Vec<u16>>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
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
            let links = self.links_of(slot);
            if links.is_empty() {
                continue;
            }
            let links: Vec<_> = links
                .into_iter()
                .filter(|l| {
                    let mut raw = Vec::new();
                    self.names.write_units(l.name, &mut raw);
                    let uname = upcase(&raw);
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
                    total -= 1;
                }
            }
        }
        if let Some(prefix) = &q.path_prefix {
            hits.retain(|(upath, _)| {
                upath.len() >= prefix.len() && upath[..prefix.len()] == prefix[..]
            });
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0));
        (hits.into_iter().map(|(_, h)| h).collect(), total)
    }

    fn nodes_iter(&self) -> impl Iterator<Item = (usize, &crate::index::Node)> {
        self.iter_nodes()
    }

    pub fn find_fast(
        &self,
        q: &Query,
        upcase: &dyn Fn(&[u16]) -> Vec<u16>,
        ascii_fastpath: bool,
        limit: usize,
    ) -> (Vec<Hit>, usize) {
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
            self.names
                .match_bitset(upcase, ascii_fastpath, &move |uname| {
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

        let nodes = self.nodes_slice();
        let scan_input: Vec<usize> = if need_names {
            let mut slots = Vec::new();
            for (word_index, word) in bits.iter().enumerate() {
                let mut remaining = *word;
                while remaining != 0 {
                    let bit = remaining.trailing_zeros() as usize;
                    let name = (word_index * 64 + bit) as u32;
                    self.slots_for_name(name, &mut slots);
                    remaining &= remaining - 1;
                }
            }
            slots.sort_unstable();
            slots.dedup();
            slots
        } else {
            (0..nodes.len()).collect()
        };
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8);
        let chunk_len = scan_input.len().div_ceil(nthreads.max(1));
        let scan_slots = |slots: &[usize]| -> (usize, Vec<usize>) {
            let mut total = 0usize;
            let mut matched: Vec<usize> = Vec::new();
            for &slot in slots {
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

        let (mut total, matched) = if nthreads <= 1 || scan_input.len() < 200_000 {
            scan_slots(&scan_input)
        } else {
            let mut results: Vec<(usize, Vec<usize>)> = Vec::with_capacity(nthreads);
            std::thread::scope(|s| {
                let mut handles = Vec::new();
                for t in 0..nthreads {
                    let start = t * chunk_len;
                    if start >= scan_input.len() {
                        break;
                    }
                    let end = (start + chunk_len).min(scan_input.len());
                    let scan = &scan_slots;
                    let input = &scan_input;
                    handles.push(s.spawn(move || scan(&input[start..end])));
                }
                for h in handles {
                    results.push(h.join().expect("scan thread panicked"));
                }
            });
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
        if let Some(prefix) = &q.path_prefix {
            hits.retain(|(upath, _)| {
                upath.len() >= prefix.len() && upath[..prefix.len()] == prefix[..]
            });
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0));
        (hits.into_iter().map(|(_, h)| h).collect(), total)
    }
}
