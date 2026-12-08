use crate::find::{fnmatch_path, FindPredicates, MtimeSpec, SizeSpec};
use crate::index::{Index, Node, NodeFlags};
use ignore::overrides::{Override, OverrideBuilder};
use std::path::Path;

enum NamePrefilter {
    None,
    Substring(String),
    Extension(String),
}

struct CompiledGlobs {
    matcher: Override,
    positive_count: u64,
    negative_count: u64,
    prefilter: NamePrefilter,
}

fn simple_positive_body(pattern: &str) -> Option<&str> {
    // Mirror ignore's add_line: trailing whitespace is trimmed unless escaped;
    // escaped forms contain '' and are rejected below anyway.
    let line = pattern.trim_end();
    if line.is_empty() || line.starts_with('!') || line.starts_with('#') || line.starts_with('\\') {
        return None;
    }
    let mut body = line.strip_prefix('/').unwrap_or(line);
    if let Some(rest) = body.strip_suffix('/') {
        body = rest;
        if body.ends_with('/') {
            return None;
        }
    }
    if body.is_empty() || body.contains('\\') || body.contains('[') {
        None
    } else {
        Some(body)
    }
}

/// Returns the basename component of `body` after the last top-level `/`,
/// or None if a `/` inside brace alternation makes the component structure
/// variable (expansion could add or remove path components).
fn basename_if_fixed_structure(body: &str) -> Option<&str> {
    let mut depth = 0usize;
    let mut last_top_slash = None;
    for (i, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            '/' if depth == 0 => last_top_slash = Some(i),
            '/' => return None,
            _ => {}
        }
    }
    Some(match last_top_slash {
        Some(i) => &body[i + 1..],
        None => body,
    })
}

fn has_glob_meta(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}'))
}

fn longest_required_literal(glob: &str) -> Option<String> {
    let mut best = String::new();
    let mut run = String::new();
    let mut depth = 0usize;
    macro_rules! flush_run {
        () => {
            if run.len() > best.len() {
                std::mem::swap(&mut run, &mut best);
            }
            run.clear();
        };
    }
    for c in glob.chars() {
        match c {
            '[' | '*' | '?' => {
                flush_run!();
            }
            '{' => {
                flush_run!();
                depth += 1;
            }
            '}' => {
                flush_run!();
                depth = depth.saturating_sub(1);
            }
            c if depth == 0 => run.push(c),
            _ => {}
        }
    }
    flush_run!();
    if best.is_empty() || !best.is_ascii() {
        None
    } else {
        Some(best)
    }
}

fn prefilter_for(basename: &str) -> NamePrefilter {
    if let Some(ext) = basename.strip_prefix("*.") {
        if !ext.is_empty() && ext.is_ascii() && !has_glob_meta(ext) {
            return NamePrefilter::Extension(ext.to_string());
        }
    }
    longest_required_literal(basename)
        .map(NamePrefilter::Substring)
        .unwrap_or(NamePrefilter::None)
}

fn compile_override(globs: &[String], iglobs: &[String]) -> Result<CompiledGlobs, String> {
    if globs.is_empty() && iglobs.is_empty() {
        return Err("at least one glob pattern is required".to_string());
    }
    let mut builder = OverrideBuilder::new("");
    builder.case_insensitive(false).map_err(|e| e.to_string())?;
    for pattern in globs {
        builder
            .add(pattern)
            .map_err(|e| format!("invalid glob {pattern:?}: {e}"))?;
    }
    // Like ripgrep: --iglob entries are added after -g entries, so the
    // insensitive group has higher precedence regardless of input order.
    builder.case_insensitive(true).map_err(|e| e.to_string())?;
    for pattern in iglobs {
        builder
            .add(pattern)
            .map_err(|e| format!("invalid glob {pattern:?}: {e}"))?;
    }
    let matcher = builder.build().map_err(|e| e.to_string())?;
    let simple_positive: Vec<&str> = globs
        .iter()
        .chain(iglobs.iter())
        .filter_map(|pattern| simple_positive_body(pattern))
        .collect();
    let prefilter = if matcher.num_whitelists() == 1 && simple_positive.len() == 1 {
        basename_if_fixed_structure(simple_positive[0])
            .filter(|basename| !basename.is_empty())
            .map(prefilter_for)
            .unwrap_or(NamePrefilter::None)
    } else {
        NamePrefilter::None
    };
    Ok(CompiledGlobs {
        positive_count: matcher.num_whitelists(),
        negative_count: matcher.num_ignores(),
        matcher,
        prefilter,
    })
}

fn volume_relative_path(path: &str) -> &str {
    path.trim_start_matches(|c| c == '\\' || c == '/')
}

fn has_ignored_parent(matcher: &Override, path: &str) -> bool {
    Path::new(path)
        .ancestors()
        .skip(1)
        .any(|parent| !parent.as_os_str().is_empty() && matcher.matched(parent, true).is_ignore())
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub name_substring: Option<Vec<u16>>,
    pub exts: Option<Vec<Vec<u16>>>,
    pub path_prefix: Option<Vec<u16>>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    pub size_match: Option<SizeSpec>,
    pub modified_since: Option<i64>,
    pub mtime_match: Option<MtimeSpec>,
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

fn metadata_matches(q: &Query, node: &Node) -> bool {
    if let Some(min) = q.size_min {
        if node.size < min {
            return false;
        }
    }
    if let Some(max) = q.size_max {
        if node.size > max {
            return false;
        }
    }
    if let Some(size) = q.size_match {
        if !size.matches(node.size) {
            return false;
        }
    }
    if let Some(since) = q.modified_since {
        if node.modified < since {
            return false;
        }
    }
    if let Some(mtime) = q.mtime_match {
        if !mtime.matches(node.modified) {
            return false;
        }
    }
    true
}

impl Index {
    pub fn find(
        &self,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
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
            if !metadata_matches(q, node) {
                continue;
            }
            let links = self.links_of(slot);
            if links.is_empty() {
                continue;
            }
            let links: Vec<usize> = links
                .into_iter()
                .enumerate()
                .filter(|(_, l)| {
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
                .map(|(link_idx, _)| link_idx)
                .collect();
            for link_idx in links {
                total += 1;
                if hits.len() < limit {
                    if let Some(path) = self.path_of(slot, link_idx) {
                        hits.push((
                            upcase(&path.encode_utf16().collect::<Vec<_>>()),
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
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
    ) -> (Vec<Hit>, usize) {
        self.find_fast_with_path_filter(q, upcase, ascii_fastpath, limit, None)
    }

    fn find_fast_with_path_filter(
        &self,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
        path_filter: Option<&(dyn Fn(&str, bool) -> bool + Sync)>,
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
        let scan_slots = |slots: &[usize]| -> (usize, Vec<(usize, usize)>) {
            let mut total = 0usize;
            let mut matched: Vec<(usize, usize)> = Vec::new();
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
                if !metadata_matches(q, node) {
                    continue;
                }
                if node.parent == crate::index::NO_LINK {
                    continue;
                }
                for (link_idx, link) in self.links_of(slot).iter().enumerate() {
                    if !name_matches(link.name) {
                        continue;
                    }
                    if let Some(filter) = path_filter {
                        let Some(path) = self.path_of(slot, link_idx) else {
                            continue;
                        };
                        if !filter(&path, is_dir) {
                            continue;
                        }
                    }
                    total += 1;
                    if matched.len() < limit {
                        matched.push((slot, link_idx));
                    }
                }
            }
            (total, matched)
        };

        let (mut total, matched) = if nthreads <= 1 || scan_input.len() < 200_000 {
            scan_slots(&scan_input)
        } else {
            let mut results: Vec<(usize, Vec<(usize, usize)>)> = Vec::with_capacity(nthreads);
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
                    results.push(h.join().unwrap());
                }
            });
            let mut total = 0usize;
            let mut matched: Vec<(usize, usize)> = Vec::new();
            for (t, m) in results {
                total += t;
                if matched.len() < limit {
                    let room = limit - matched.len();
                    matched.extend(m.iter().copied().take(room));
                }
            }
            (total, matched)
        };

        let mut hits: Vec<(Vec<u16>, Hit)> = vec![];
        for (slot, link_idx) in matched {
            let node = &self.nodes_slice()[slot];
            if let Some(path) = self.path_of(slot, link_idx) {
                hits.push((
                    upcase(&path.encode_utf16().collect::<Vec<_>>()),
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

    pub fn find_glob(
        &self,
        pattern: &str,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
    ) -> Result<(Vec<Hit>, usize), String> {
        let patterns = vec![pattern.to_string()];
        self.find_globs(&patterns, q, upcase, ascii_fastpath, true, limit)
    }

    /// Compatibility wrapper: uniform case mode, like rg invoked with only
    /// `-g` (case_insensitive=false) or only `--iglob` (true).
    pub fn find_globs(
        &self,
        patterns: &[String],
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        case_insensitive: bool,
        limit: usize,
    ) -> Result<(Vec<Hit>, usize), String> {
        let empty: &[String] = &[];
        let (globs, iglobs): (&[String], &[String]) = if case_insensitive {
            (empty, patterns)
        } else {
            (patterns, empty)
        };
        self.find_override(globs, iglobs, q, upcase, ascii_fastpath, limit)
    }

    /// Full ripgrep override semantics: `globs` are case-sensitive like
    /// `rg -g`, `iglobs` are case-insensitive like `rg --iglob`. Within each
    /// group later entries override earlier ones; the iglob group as a whole
    /// has higher precedence, matching ripgrep's implementation.
    pub fn find_override(
        &self,
        globs: &[String],
        iglobs: &[String],
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
    ) -> Result<(Vec<Hit>, usize), String> {
        self.find_with_predicates(
            globs,
            iglobs,
            &FindPredicates::default(),
            q,
            upcase,
            ascii_fastpath,
            limit,
        )
    }

    pub fn find_with_predicates(
        &self,
        globs: &[String],
        iglobs: &[String],
        predicates: &FindPredicates,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
    ) -> Result<(Vec<Hit>, usize), String> {
        if globs.is_empty() && iglobs.is_empty() && predicates.is_empty() {
            return Err("at least one glob pattern or find predicate is required".to_string());
        }
        let compiled = if globs.is_empty() && iglobs.is_empty() {
            None
        } else {
            Some(compile_override(globs, iglobs)?)
        };
        let mut effective_q = q.clone();
        effective_q.path_prefix = None;
        match predicates.file_type {
            Some(crate::find::FindType::File) => effective_q.dirs = false,
            Some(crate::find::FindType::Directory) => effective_q.files = false,
            None => {}
        }
        if let Some(size) = predicates.size {
            effective_q.size_match = Some(size);
        }
        if let Some(mtime) = predicates.mtime {
            effective_q.mtime_match = Some(mtime);
        }
        if let Some(compiled) = &compiled {
            if effective_q.name_substring.is_none() {
                if let NamePrefilter::Substring(literal) = &compiled.prefilter {
                    effective_q.name_substring =
                        Some(upcase(&literal.encode_utf16().collect::<Vec<_>>()));
                }
            }
            if effective_q.exts.is_none() {
                if let NamePrefilter::Extension(ext) = &compiled.prefilter {
                    effective_q.exts = Some(vec![upcase(&ext.encode_utf16().collect::<Vec<_>>())]);
                }
            }
        }
        if effective_q.exts.is_none() {
            if let Some(ext) = predicates
                .names
                .iter()
                .filter_map(|pattern| pattern.ascii_extension_suffix())
                .max_by_key(|ext| ext.len())
            {
                effective_q.exts = Some(vec![upcase(&ext.encode_utf16().collect::<Vec<_>>())]);
            }
        }
        if effective_q.name_substring.is_none() && effective_q.exts.is_none() {
            if let Some(literal) = predicates
                .names
                .iter()
                .filter_map(|pattern| pattern.longest_ascii_literal())
                .max_by_key(|literal| literal.len())
            {
                effective_q.name_substring =
                    Some(upcase(&literal.encode_utf16().collect::<Vec<_>>()));
            }
        }
        let needs_glob_filter = compiled
            .as_ref()
            .map(|compiled| !compiled.matcher.is_empty())
            .unwrap_or(false);
        let needs_find_filter = predicates.needs_path_filter();
        let needs_path_filter = needs_glob_filter || needs_find_filter || q.path_prefix.is_some();
        let path_filter = |path: &str, is_dir: bool| {
            if needs_glob_filter {
                let compiled = compiled.as_ref().expect("glob filter without matcher");
                let candidate = volume_relative_path(path);
                if compiled.negative_count > 0 && has_ignored_parent(&compiled.matcher, candidate) {
                    return false;
                }
                let matched = compiled.matcher.matched(Path::new(candidate), is_dir);
                let included = if matched.is_whitelist() {
                    true
                } else if matched.is_ignore() {
                    false
                } else {
                    compiled.positive_count == 0
                };
                if !included {
                    return false;
                }
            }
            if needs_find_filter {
                let candidate = fnmatch_path(path);
                if !predicates.matches_path(&candidate) {
                    return false;
                }
            }
            if let Some(prefix) = &q.path_prefix {
                let upath = upcase(&path.encode_utf16().collect::<Vec<_>>());
                return upath.len() >= prefix.len() && upath[..prefix.len()] == prefix[..];
            }
            true
        };
        let path_filter: Option<&(dyn Fn(&str, bool) -> bool + Sync)> = if needs_path_filter {
            Some(&path_filter)
        } else {
            None
        };
        Ok(self.find_fast_with_path_filter(
            &effective_q,
            upcase,
            ascii_fastpath,
            limit,
            path_filter,
        ))
    }
}
