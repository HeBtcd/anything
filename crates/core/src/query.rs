use crate::find::{fnmatch_path, FindPredicates, MtimeSpec, SizeSpec};
use crate::index::{Index, Node, NodeFlags};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::Match;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

enum NamePrefilter {
    None,
    Substring(String),
    Extension(String),
}

struct CompiledGlobs {
    matcher: Override,
    positive_count: u64,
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
        matcher,
        prefilter,
    })
}

fn volume_relative_path(path: &str) -> &str {
    path.trim_start_matches(|c| c == '\\' || c == '/')
}

#[derive(Clone)]
struct DirIgnores {
    ignore: Gitignore,
    gitignore: Gitignore,
}

struct RgIgnoreFiles {
    volume: String,
    cache: Mutex<HashMap<PathBuf, DirIgnores>>,
}

impl RgIgnoreFiles {
    fn new(volume: &str) -> Self {
        Self {
            volume: volume.to_string(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn host_path(&self, path: &str) -> PathBuf {
        if path == "\\" || path == "\\." {
            PathBuf::from(format!(r"{}:\", self.volume))
        } else {
            PathBuf::from(format!("{}:{}", self.volume, path))
        }
    }

    fn load_dir(dir: &Path) -> DirIgnores {
        let mut ignore_builder = GitignoreBuilder::new(dir);
        let ignore_path = dir.join(".ignore");
        if ignore_path.is_file() {
            let _ = ignore_builder.add(&ignore_path);
        }
        let ignore = ignore_builder.build().unwrap_or_else(|_| Gitignore::empty());

        let mut gitignore_builder = GitignoreBuilder::new(dir);
        let gitignore_path = dir.join(".gitignore");
        if gitignore_path.is_file()
            && dir.ancestors().any(|ancestor| ancestor.join(".git").exists())
        {
            let _ = gitignore_builder.add(&gitignore_path);
        }
        let gitignore = gitignore_builder
            .build()
            .unwrap_or_else(|_| Gitignore::empty());
        DirIgnores { ignore, gitignore }
    }

    fn dir_ignores(&self, dir: &Path) -> DirIgnores {
        let key = dir.to_path_buf();
        if let Some(found) = self.cache.lock().unwrap().get(&key) {
            return found.clone();
        }
        let loaded = Self::load_dir(dir);
        self.cache.lock().unwrap().insert(key, loaded.clone());
        loaded
    }

    fn ignored(&self, path: &str, is_dir: bool) -> bool {
        let host = self.host_path(path);
        let Some(mut dir) = host.parent().map(|parent| parent.to_path_buf()) else {
            return false;
        };
        loop {
            let rules = self.dir_ignores(&dir);
            for matcher in [&rules.ignore, &rules.gitignore] {
                match matcher.matched(&host, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
            if !dir.pop() {
                return false;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchRoot {
    pub canonical: String,
    pub display: String,
    pub is_dir: bool,
}

pub struct RootMatch {
    pub depth: usize,
    pub presented: String,
    pub relative: String,
}

fn join_display_path(display: &str, relative: &str) -> String {
    if relative.is_empty() {
        display.to_string()
    } else if display.is_empty() {
        relative.to_string()
    } else if display.ends_with('/') {
        format!("{}{}", display, relative)
    } else {
        format!("{}/{}", display, relative)
    }
}

/// FxHash (the rustc hash): a multiply-xor integer hash dramatically
/// cheaper than the default SipHash for small integer keys. Directory
/// memo caches key by slot index and probe once per hit, so hash cost is
/// on the hot path of large enumerations.
use crate::index::FxBuildHasher;

thread_local! {
    /// Last query's (input_ns, scan_ns, materialize_ns, scan_input_len) on
    /// this thread. Written unconditionally: a handful of stores per query
    /// is noise. The daemon embeds them in the stream trailer because its
    /// stderr is unreachable (windows subsystem).
    pub static LAST_PHASES: std::cell::Cell<(u64, u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
}

pub fn take_last_phases() -> (u64, u64, u64, u64) {
    LAST_PHASES.with(|c| c.get())
}

pub fn set_last_materialize(ns: u64) {
    LAST_PHASES.with(|c| {
        let (i, s, _, l) = c.get();
        c.set((i, s, ns, l));
    });
}
type FxDirCache = std::collections::HashMap<usize, Option<std::rc::Rc<str>>, FxBuildHasher>;
type FxDirArenaCache = std::collections::HashMap<usize, Option<(u32, u32)>, FxBuildHasher>;

fn new_dir_cache() -> FxDirCache {
    std::collections::HashMap::with_hasher(FxBuildHasher::default())
}

fn new_dir_arena_cache() -> FxDirArenaCache {
    std::collections::HashMap::with_hasher(FxBuildHasher::default())
}

pub fn match_search_root(path: &str, root: &SearchRoot) -> Option<RootMatch> {
    let canonical = if root.canonical.len() > 1 {
        root.canonical.trim_end_matches('\\')
    } else {
        root.canonical.as_str()
    };
    let relative = if canonical == "\\" {
        if path == "\\" || path == "\\." {
            ""
        } else {
            path.trim_start_matches('\\')
        }
    } else if path == canonical {
        ""
    } else if root.is_dir {
        let prefix = format!("{}\\", canonical);
        path.strip_prefix(&prefix)?
    } else {
        return None;
    };
    let depth = if relative.is_empty() {
        0
    } else {
        relative.split('\\').filter(|part| !part.is_empty()).count()
    };
    let relative = relative.replace('\\', "/");
    Some(RootMatch {
        depth,
        presented: join_display_path(&root.display, &relative),
        relative,
    })
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub name_substring: Option<Vec<u16>>,
    pub exts: Option<Vec<Vec<u16>>>,
    pub path_prefix: Option<Vec<u16>>,
    pub roots: Vec<SearchRoot>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    pub size_match: Option<SizeSpec>,
    pub modified_since: Option<i64>,
    pub mtime_match: Option<MtimeSpec>,
    pub files: bool,
    pub dirs: bool,
    pub rg_filters: bool,
    pub volume: Option<String>,
    /// When set, hits materialize in client presentation form (display
    /// prefixes, mode-specific separators) instead of canonical form —
    /// the transform runs inside parallel materialization rather than
    /// in the single-threaded consumer. Same inputs as the query itself
    /// (roots, volume), so the flag is the only extra plumbing.
    pub present_mode: Option<PresentMode>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PresentMode {
    Find,
    Rg,
}

/// Writes the client-presentation form of a canonical `\`-separated path.
/// Exact port of the CLI's transform: display prefix joined to the
/// root-relative part, separators converted per mode, volume-prefixed
/// fallback for hits outside every root.
pub fn present_hit_into(
    mode: PresentMode,
    volume: &str,
    roots: &[SearchRoot],
    path: &str,
    buf: &mut Vec<u8>,
) {
    fn write_converted(buf: &mut Vec<u8>, s: &str, from: u8, to: u8) {
        let mut rest = s.as_bytes();
        while let Some(pos) = rest.iter().position(|&b| b == from) {
            buf.extend_from_slice(&rest[..pos]);
            buf.push(to);
            rest = &rest[pos + 1..];
        }
        buf.extend_from_slice(rest);
    }
    fn write_relative(buf: &mut Vec<u8>, s: &str, rg: bool) {
        if rg {
            buf.extend_from_slice(s.as_bytes());
        } else {
            write_converted(buf, s, b'\\', b'/');
        }
    }
    fn write_display(buf: &mut Vec<u8>, s: &str, rg: bool) {
        if rg {
            write_converted(buf, s, b'/', b'\\');
        } else {
            buf.extend_from_slice(s.as_bytes());
        }
    }
    let rg = mode == PresentMode::Rg;
    for root in roots {
        let canonical = if root.canonical.len() > 1 {
            root.canonical.trim_end_matches('\\')
        } else {
            root.canonical.as_str()
        };
        let relative: Option<&str> = if canonical == "\\" {
            if path == "\\" || path == "\\." {
                Some("")
            } else {
                Some(path.trim_start_matches('\\'))
            }
        } else if path == canonical {
            Some("")
        } else if root.is_dir {
            let bytes = path.as_bytes();
            if path.starts_with(canonical)
                && bytes.len() > canonical.len()
                && bytes[canonical.len()] == b'\\'
            {
                Some(&path[canonical.len() + 1..])
            } else {
                None
            }
        } else {
            None
        };
        let Some(relative) = relative else { continue };
        let display = root.display.as_str();
        write_display(buf, display, rg);
        if !relative.is_empty() {
            if !display.is_empty() && !display.ends_with('/') {
                buf.push(if rg { b'\\' } else { b'/' });
            }
            write_relative(buf, relative, rg);
        }
        return;
    }
    buf.extend_from_slice(volume.as_bytes());
    buf.push(b':');
    if path == "\\" || path == "\\." {
        buf.push(b'\\');
    } else {
        buf.extend_from_slice(path.as_bytes());
    }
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

fn rg_component_passes(
    compiled: Option<&CompiledGlobs>,
    rg_ignore_files: Option<&RgIgnoreFiles>,
    comp_path: &str,
    basename: &str,
) -> bool {
    let comp_match = compiled
        .map(|compiled| compiled.matcher.matched(Path::new(comp_path), true));
    if comp_match.as_ref().map(|m| m.is_ignore()).unwrap_or(false) {
        return false;
    }
    let whitelisted = comp_match.as_ref().map(|m| m.is_whitelist()).unwrap_or(false);
    if basename.len() > 1 && basename.starts_with('.') && !whitelisted {
        return false;
    }
    if !whitelisted {
        if let Some(ignore_files) = rg_ignore_files {
            let volume_path = format!("\\{}", comp_path);
            if ignore_files.ignored(&volume_path, true) {
                return false;
            }
        }
    }
    true
}

thread_local! {
    // Per-thread visibility memo: the previous shared Mutex serialized every
    // parallel scan thread's chain walk on one lock. Scoped scan workers are
    // spawned fresh per query so their thread-locals start empty; the caller
    // thread (single-threaded scans) is cleared at query start, keeping the
    // memo correct across index mutations.
    static RG_DIR_CACHE: std::cell::RefCell<
        std::collections::HashMap<u32, bool, FxBuildHasher>,
    > = std::cell::RefCell::new(std::collections::HashMap::with_hasher(
        FxBuildHasher::default(),
    ));
}

fn rg_dir_cache_clear() {
    RG_DIR_CACHE.with(|c| c.borrow_mut().clear());
}

fn rg_dir_visible_slot(
    ix: &Index,
    dir_slot: usize,
    root_slots: &[usize],
    compiled: Option<&CompiledGlobs>,
    rg_ignore_files: Option<&RgIgnoreFiles>,
    depth: usize,
) -> bool {
    if root_slots.contains(&dir_slot) {
        return true;
    }
    if let Some(cached) = RG_DIR_CACHE.with(|c| c.borrow().get(&(dir_slot as u32)).copied()) {
        return cached;
    }
    let visible = (|| {
        if depth >= 1024 {
            return false;
        }
        let Some(node) = ix.nodes_slice().get(dir_slot) else {
            return false;
        };
        if !node.flags.contains(NodeFlags::IN_USE) {
            return false;
        }
        let parent = node.parent as usize;
        let parent_visible = if node.parent == crate::index::NO_LINK || parent == dir_slot {
            true
        } else {
            rg_dir_visible_slot(
                ix,
                parent,
                root_slots,
                compiled,
                rg_ignore_files,
                depth + 1,
            )
        };
        if !parent_visible {
            return false;
        }
        let Some(path) = ix.path_of(dir_slot, 0) else {
            return false;
        };
        let comp = volume_relative_path(&path);
        let basename = comp.rsplit('\\').next().unwrap_or(comp);
        rg_component_passes(compiled, rg_ignore_files, comp, basename)
    })();
    RG_DIR_CACHE.with(|c| c.borrow_mut().insert(dir_slot as u32, visible));
    visible
}

fn chain_reaches_root<S: std::hash::BuildHasher>(
    nodes: &[Node],
    start: usize,
    root_slot: usize,
    cache: &mut std::collections::HashMap<(u32, u32), bool, S>,
) -> bool {
    let mut visited: Vec<u32> = Vec::new();
    let mut current = start;
    let result = loop {
        if current == root_slot {
            break true;
        }
        if let Some(&cached) = cache.get(&(current as u32, root_slot as u32)) {
            break cached;
        }
        let Some(node) = nodes.get(current) else {
            break false;
        };
        if !node.flags.contains(NodeFlags::IN_USE) || node.parent == crate::index::NO_LINK {
            break false;
        }
        let parent = node.parent as usize;
        if parent == current || visited.len() >= 1024 {
            break false;
        }
        visited.push(current as u32);
        current = parent;
    };
    for slot in visited {
        cache.insert((slot, root_slot as u32), result);
    }
    result
}

fn metadata_matches(index: &Index, q: &Query, slot: usize) -> bool {
    if q.size_min.is_some() || q.size_max.is_some() || q.size_match.is_some() {
        let size = index.node_size(slot);
        if let Some(min) = q.size_min {
            if size < min {
                return false;
            }
        }
        if let Some(max) = q.size_max {
            if size > max {
                return false;
            }
        }
        if let Some(spec) = q.size_match {
            if !spec.matches(size) {
                return false;
            }
        }
    }
    if let Some(since) = q.modified_since {
        if index.node_modified_filetime(slot) < since {
            return false;
        }
    }
    if let Some(mtime) = q.mtime_match {
        if !mtime.matches(index.node_modified_filetime(slot)) {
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
            if !metadata_matches(self, q, slot) {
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
                                size: self.node_size(slot),
                                modified: self.node_modified_filetime(slot),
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
        self.find_fast_with_path_filter(q, upcase, ascii_fastpath, limit, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn scan_matches(
        &self,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
        path_filter: Option<&(dyn Fn(&str, bool) -> bool + Sync)>,
        root_slots: Option<&[usize]>,
        pre_path_filter: Option<&(dyn Fn(usize, usize) -> bool + Sync)>,
        stream_sink: Option<&mut dyn FnMut(&[u8])>,
        prune: Option<&(dyn Fn(usize) -> bool + Sync)>,
    ) -> (usize, Vec<(usize, usize)>, usize) {
        let phase_timing = std::env::var_os("ANYTHING_PHASE_TIMING").is_some();
        let t0 = std::time::Instant::now();
        let need_names = q.name_substring.is_some() || q.exts.is_some();
        let nodes = self.nodes_slice();
        // Subtree enumeration beats name postings whenever explicit roots
        // constrain the scope: the postings list spans the whole volume,
        // while the in-loop name check is cheap per visited slot.
        let enumerated_roots = root_slots;
        let mut bits: Vec<u64> = Vec::new();
        let build_bits = |bits: &mut Vec<u64>| {
            let ascii_needle_bits = if ascii_fastpath && q.exts.is_none() {
                q.name_substring
                    .as_ref()
                    .and_then(|sub| self.names.match_bitset_ascii_needle(sub))
            } else {
                None
            };
            *bits = if let Some(b) = ascii_needle_bits {
                b
            } else {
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
            };
        };
        // Routing for rooted selective queries, decided by exact counts.
        // The subtree strategy visits every slot beneath the roots: exact
        // cost is the augmented descendant count. The postings strategy
        // verifies the rarest trigram's candidate list — exact length known
        // from the interner — or, when trigrams cannot apply, scans every
        // unique interned name. Both counts are exact runtime values; near
        // the crossover either choice costs the same, so the rule carries
        // no tuned constant. Root membership of postings candidates is
        // filtered per candidate inside the scan loop either way.
        let subtree_size: usize = match enumerated_roots {
            Some(roots) => roots.iter().map(|&r| self.subtree_size(r)).sum(),
            None => 0,
        };
        let postings_cost = if need_names {
            q.name_substring
                .as_ref()
                .and_then(|sub| self.names.rarest_trigram_postings_len(sub))
                .unwrap_or_else(|| self.names.len())
        } else {
            0
        };
        let use_postings =
            need_names && enumerated_roots.is_some() && subtree_size > postings_cost;
        let mut input_root_enumerated = false;
        let scan_input: Vec<usize> = if let Some(roots) = enumerated_roots.filter(|_| !use_postings) {
            input_root_enumerated = true;
            let mut out = Vec::new();
            for &root in roots {
                out.extend(match prune {
                    Some(prune) => self.subtree_slots_pruned(root, prune),
                    None => self.subtree_slots(root),
                });
            }
            if roots.len() > 1 {
                // A single subtree_slots output is ascending and duplicate-free
                // by construction (bitset-ordered); only the multi-root union
                // needs normalization.
                out.sort_unstable();
                out.dedup();
            }
            // Bitset-vs-direct decision by exact arithmetic, no measured
            // constants. Both strategies run the same per-item kernel:
            // an allocation-free ASCII scan when possible, the allocating
            // upcase fallback for non-ASCII names. Because the kernels
            // match, per-item costs scale together on any hardware, and
            // the only question is how many items each strategy visits:
            // the bitset scans every unique interned name on the volume
            // exactly once, direct comparison visits every scan-input
            // candidate. The bitset therefore pays off iff the scan input
            // outnumbers the volume's unique names — both counts exact
            // and known here, so the rule carries no tuned constant.
            if need_names && out.len() > self.names.len() {
                build_bits(&mut bits);
            }
            out
        } else if need_names {
            build_bits(&mut bits);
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
        let name_matches = |nid: u32| -> bool {
            if !need_names {
                return true;
            }
            if !bits.is_empty() {
                return (bits[(nid / 64) as usize] >> (nid % 64)) & 1 == 1;
            }
            let mut raw = Vec::new();
            self.names.write_units(nid, &mut raw);
            let uname = upcase(&raw);
            if let Some(sub) = &q.name_substring {
                if !contains_subslice(&uname, sub) {
                    return false;
                }
            }
            if let Some(exts) = &q.exts {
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
        };
        // Allocation-free per-candidate name check for the small-scan case.
        // `scratch` is reused across candidates within one thread chunk, so
        // the ASCII fastpath performs zero heap allocations — the same kernel
        // shape as `match_bitset`'s scan. Non-ASCII names fall back to the
        // allocating upcase path, mirroring what `match_bitset` itself does
        // for non-compressed names, so both scan strategies pay the same
        // per-item cost for them.
        let direct_name_matches = |nid: u32, scratch: &mut Vec<u16>| -> bool {
            scratch.clear();
            self.names.write_units(nid, scratch);
            let ascii_only = ascii_fastpath && scratch.iter().all(|&c| c < 128);
            if ascii_only {
                let fold = |c: u16| if (97..=122).contains(&c) { c - 32 } else { c };
                if let Some(sub) = &q.name_substring {
                    if scratch.len() < sub.len() {
                        return false;
                    }
                    let hit = scratch
                        .windows(sub.len())
                        .any(|w| w.iter().zip(sub.iter()).all(|(&c, &n)| fold(c) == n));
                    if !hit {
                        return false;
                    }
                }
                if let Some(exts) = &q.exts {
                    let len = scratch.len();
                    let ok = exts.iter().any(|ext| {
                        len > ext.len()
                            && scratch[len - ext.len()..]
                                .iter()
                                .zip(ext.iter())
                                .all(|(&c, &n)| fold(c) == n)
                            && scratch[len - ext.len() - 1] == '.' as u16
                    });
                    if !ok {
                        return false;
                    }
                }
                return true;
            }
            let uname = upcase(scratch);
            if let Some(sub) = &q.name_substring {
                if !contains_subslice(&uname, sub) {
                    return false;
                }
            }
            if let Some(exts) = &q.exts {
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
        };

        // Thread count follows the machine, not a tuned constant: the OS
        // reports its own parallelism, and scan/materialize are chunked
        // memory-bound work with no synchronization in the hot loop, so
        // there is no contention reason to cap below what the OS offers.
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let chunk_len = scan_input.len().div_ceil(nthreads.max(1));
        let scan_slots = |slots: &[usize]| -> (usize, Vec<(usize, usize)>) {
            let mut total = 0usize;
            let mut matched: Vec<(usize, usize)> = Vec::new();
            let mut root_cache: std::collections::HashMap<(u32, u32), bool, FxBuildHasher> =
                std::collections::HashMap::with_hasher(FxBuildHasher::default());
            let mut name_scratch: Vec<u16> = Vec::new();
            for (i, &slot) in slots.iter().enumerate() {
                // Scan input is ascending but sparse over the nodes array:
                // each candidate is a potential cache miss at memory
                // latency, and a latency-bound single thread wastes the
                // machine. Prefetching a few iterations ahead overlaps the
                // misses with the kernel's own work.
                #[cfg(target_arch = "x86_64")]
                if i + 8 < slots.len() {
                    let ahead = slots[i + 8];
                    if ahead < nodes.len() {
                        unsafe {
                            core::arch::x86_64::_mm_prefetch(
                                nodes.as_ptr().add(ahead) as *const i8,
                                core::arch::x86_64::_MM_HINT_T0,
                            );
                        }
                    }
                }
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
                if !metadata_matches(self, q, slot) {
                    continue;
                }
                if node.parent == crate::index::NO_LINK {
                    continue;
                }
                // One hash lookup per candidate, not two or three: the
                // extra-links probe answers link count, per-link access and
                // the membership-guarantee test all at once. Single-link
                // nodes — the overwhelming common case — never touch the map
                // a second time.
                let extra = self.extra_links_of(slot);
                let link_total = if node.parent == crate::index::NO_LINK {
                    0
                } else {
                    1 + extra.map(|links| links.len()).unwrap_or(0)
                };
                for link_idx in 0..link_total {
                    let link = if link_idx == 0 {
                        crate::index::Link {
                            parent: node.parent,
                            name: node.name,
                        }
                    } else {
                        let Some(extra) = extra else { continue };
                        let Some(l) = extra.get(link_idx - 1) else { continue };
                        *l
                    };
                    let name_ok = if !need_names {
                        true
                    } else if bits.is_empty() {
                        direct_name_matches(link.name, &mut name_scratch)
                    } else {
                        name_matches(link.name)
                    };
                    if !name_ok {
                        continue;
                    }
                    // When the scan input itself was enumerated from the
                    // roots' subtrees, membership is guaranteed by
                    // construction for single-link nodes: the enumeration
                    // can only have reached them through their one parent
                    // chain. Multi-link nodes (hardlinks) keep the
                    // per-link check — enumeration may have entered through
                    // a different parent than the link under test.
                    let membership_guaranteed =
                        input_root_enumerated && extra.is_none();
                    if !membership_guaranteed {
                        if let Some(slots) = root_slots {
                        let under = slots.iter().any(|root| {
                            slot == *root
                                || chain_reaches_root(
                                    nodes,
                                    link.parent as usize,
                                    *root,
                                    &mut root_cache,
                                )
                        });
                        if !under {
                            continue;
                        }
                        }
                    }
                    if let Some(pre) = pre_path_filter {
                        if !pre(slot, link_idx) {
                            continue;
                        }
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

        let t1 = std::time::Instant::now();
        let scan_input_len = scan_input.len();
        // Fused scan-materialize pipeline: each worker scans its contiguous
        // input span in sub-chunks and materializes each sub-chunk's matches
        // immediately, while the nodes it just scanned are still cache-warm —
        // the separate scan-then-materialize phases re-touch the same nodes
        // after the scan pass has evicted them. Frames stream to the caller's
        // sink through a coordinator that re-emits in strict scan order, so
        // output bytes are identical to the phased pipeline by construction.
        if let Some(sink) = stream_sink {
            let mat = |chunk: &[(usize, usize)],
                       arena: &mut Vec<u8>,
                       dir_cache: &mut std::collections::HashMap<
                           usize,
                           Option<(u32, u32)>,
                           FxBuildHasher,
                       >,
                       chain_scratch: &mut Vec<usize>,
                       scratch: &mut Vec<u16>|
             -> (Vec<u8>, usize) {
                let mut buf: Vec<u8> = Vec::with_capacity(chunk.len() * 48);
                let mut canon: Vec<u8> = Vec::with_capacity(256);
                let mut dropped = 0usize;
                for &(slot, link_idx) in chunk {
                    let target: &mut Vec<u8> = if q.present_mode.is_some() {
                        canon.clear();
                        &mut canon
                    } else {
                        &mut buf
                    };
                    if self
                        .path_into_buf(slot, link_idx, arena, dir_cache, chain_scratch, scratch, target)
                        .is_some()
                    {
                        if let Some(mode) = q.present_mode {
                            let canon_str = String::from_utf8_lossy(&canon);
                            present_hit_into(
                                mode,
                                q.volume.as_deref().unwrap_or(""),
                                &q.roots,
                                &canon_str,
                                &mut buf,
                            );
                        }
                        buf.push(0);
                    } else {
                        dropped += 1;
                    }
                }
                (buf, dropped)
            };
            // hit count is derivable: kept hits minus drops — computed at
            // call sites cheaply, no byte scanning needed.
            if nthreads <= 1 || scan_input.len() < 16_000 {
                let (total, matched) = scan_slots(&scan_input);
                let mut arena: Vec<u8> = Vec::with_capacity(1 << 20);
                let mut dir_cache = new_dir_arena_cache();
                let mut chain_scratch: Vec<usize> = Vec::with_capacity(32);
                let mut scratch: Vec<u16> = Vec::with_capacity(64);
                let (buf, drops) = mat(
                    &matched,
                    &mut arena,
                    &mut dir_cache,
                    &mut chain_scratch,
                    &mut scratch,
                );
                sink(&buf);
                let scan_ns = t1.elapsed().as_nanos() as u64;
                LAST_PHASES.with(|c| c.set((0, scan_ns, 0, scan_input_len as u64)));
                return (total.saturating_sub(drops), Vec::<(usize, usize)>::new(), scan_input_len);
            }
            const SUBS_PER_WORKER: usize = 4;
            let fused_chunk_len = scan_input.len().div_ceil(nthreads);
            // Dense global frame sequence: worker w's frame count follows
            // deterministically from the span arithmetic, so each frame is
            // tagged with its global position and the coordinator reorders
            // with a plain running counter — no per-worker keying pitfalls.
            let sub_count_of = |t: usize, scan_len: usize| -> usize {
                let start = t * fused_chunk_len;
                if start >= scan_len {
                    return 0;
                }
                let end = (start + fused_chunk_len).min(scan_len);
                let span = end - start;
                let sub_len = span.div_ceil(SUBS_PER_WORKER).max(1);
                span.div_ceil(sub_len)
            };
            let scan_len = scan_input.len();
            let global_base = |t: usize| -> usize {
                (0..t).map(|w| sub_count_of(w, scan_len)).sum()
            };
            let (tx, rx) =
                std::sync::mpsc::channel::<(usize, Vec<u8>, usize, usize, usize)>();
            std::thread::scope(|s| {
                for t in 0..nthreads {
                    let start = t * fused_chunk_len;
                    if start >= scan_input.len() {
                        break;
                    }
                    let end = (start + fused_chunk_len).min(scan_input.len());
                    let scan = &scan_slots;
                    let input = &scan_input;
                    let txw = tx.clone();
                    let matref = &mat;
                    s.spawn(move || {
                        let mut arena: Vec<u8> = Vec::with_capacity(1 << 20);
                        let mut dir_cache = new_dir_arena_cache();
                        let mut chain_scratch: Vec<usize> = Vec::with_capacity(32);
                        let mut scratch: Vec<u16> = Vec::with_capacity(64);
                        let span = &input[start..end];
                        let sub_len = span.len().div_ceil(SUBS_PER_WORKER).max(1);
                        let mut accumulated = 0usize;
                        for (sub, sub_input) in span.chunks(sub_len).enumerate() {
                            let (sub_total, sub_matched) = scan(sub_input);
                            // The match limit is global across scan order:
                            // workers enumerate contiguous spans in order, so
                            // a worker keeps matches only while its own
                            // accumulated count leaves room — same truncation
                            // arithmetic the phased merge performs.
                            let room = limit.saturating_sub(accumulated);
                            let keep = sub_matched.len().min(room);
                            accumulated += sub_matched.len();
                            let (buf, drops) = mat(
                                &sub_matched[..keep],
                                &mut arena,
                                &mut dir_cache,
                                &mut chain_scratch,
                                &mut scratch,
                            );
                            let frame_hits = keep.saturating_sub(drops);
                            let _ = txw.send((
                                global_base(t) + sub,
                                buf,
                                drops,
                                sub_total,
                                frame_hits,
                            ));
                        }
                    });
                }
                drop(tx);
                let mut pending: std::collections::BTreeMap<usize, (Vec<u8>, usize, usize, usize)> =
                    std::collections::BTreeMap::new();
                let mut next = 0usize;
                let mut drops_total = 0usize;
                let mut total = 0usize;
                let mut emitted_hits = 0usize;
                while let Ok((seq, buf, drops, sub_total, frame_hits)) = rx.recv() {
                    pending.insert(seq, (buf, drops, sub_total, frame_hits));
                    while let Some((buf, drops, sub_total, frame_hits)) = pending.remove(&next) {
                        // The match limit is global in scan order; workers
                        // truncate only locally. The coordinator enforces the
                        // global bound, byte-scanning for NULs only in the
                        // one boundary frame where it actually binds.
                        if emitted_hits + frame_hits <= limit {
                            sink(&buf);
                            emitted_hits += frame_hits;
                        } else if emitted_hits < limit {
                            let room = limit - emitted_hits;
                            let mut seen = 0usize;
                            let mut cut = buf.len();
                            for (i, &b) in buf.iter().enumerate() {
                                if b == 0 {
                                    seen += 1;
                                    if seen == room {
                                        cut = i + 1;
                                        break;
                                    }
                                }
                            }
                            sink(&buf[..cut]);
                            emitted_hits += room;
                        }
                        drops_total += drops;
                        total += sub_total;
                        next += 1;
                    }
                }
                let scan_ns = t1.elapsed().as_nanos() as u64;
                LAST_PHASES.with(|c| c.set((0, scan_ns, 0, scan_input_len as u64)));
                return (total.saturating_sub(drops_total), Vec::<(usize, usize)>::new(), scan_input_len);
            });
        }
        let (mut total, matched) = if nthreads <= 1 || scan_input.len() < 16_000 {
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

        let input_ns = (t1 - t0).as_nanos() as u64;
        let scan_ns = (t1.elapsed()).as_nanos() as u64;
        LAST_PHASES.with(|c| c.set((input_ns, scan_ns, 0, scan_input_len as u64)));
        if phase_timing {
            eprintln!(
                "phases: input={:?} scan={:?} scan_input_len={} use_postings={} subtree={} pcost={} bitspop={} nthreads={nthreads}",
                t1 - t0,
                t0.elapsed() - (t1 - t0),
                scan_input_len,
                use_postings,
                subtree_size,
                postings_cost,
                bits.iter().map(|w| w.count_ones()).sum::<u32>()
            );
        }
        (total, matched, scan_input_len)
    }

    fn find_fast_with_path_filter(
        &self,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
        path_filter: Option<&(dyn Fn(&str, bool) -> bool + Sync)>,
        root_slots: Option<&[usize]>,
        pre_path_filter: Option<&(dyn Fn(usize, usize) -> bool + Sync)>,
    ) -> (Vec<Hit>, usize) {
        let phase_timing = std::env::var_os("ANYTHING_PHASE_TIMING").is_some();
        let tm_t0 = std::time::Instant::now();
        let _ = tm_t0;
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let (mut total, matched, _scan_input_len) = self.scan_matches(
            q,
            upcase,
            ascii_fastpath,
            limit,
            path_filter,
            root_slots,
            pre_path_filter,
            None,
            None,
        );
        let t2 = std::time::Instant::now();
        // Hits are emitted in scan order, not sorted by path. Neither GNU
        // find nor rg sort their output - both emit traversal order - and the
        // scan order here is deterministic: subtree enumeration is a fixed
        // DFS, postings expansion is sorted-and-deduped, and the parallel
        // scan concatenates fixed chunks in order. Sorting cost one upcased
        // key allocation per hit plus O(n log n) comparisons over long shared
        // prefixes, and it was the dominant cost of large enumerations.
        // Materialize hits in parallel chunks over `matched`, each thread
        // with its own directory cache. Chunks concatenate in order, so the
        // output order is identical to the single-threaded scan order.
        let materialize = |chunk: &[(usize, usize)], total: &mut usize| -> Vec<Hit> {
            let mut dir_cache = new_dir_cache();
            let mut out = Vec::with_capacity(chunk.len());
            for &(slot, link_idx) in chunk {
                let node = &self.nodes_slice()[slot];
                if let Some(path) = self.path_of_memo(slot, link_idx, &mut dir_cache) {
                    if let Some(prefix) = &q.path_prefix {
                        let upath = upcase(&path.encode_utf16().collect::<Vec<u16>>());
                        if upath.len() < prefix.len() || upath[..prefix.len()] != prefix[..] {
                            *total -= 1;
                            continue;
                        }
                    }
                    out.push(Hit {
                        frn: (slot as u64) | ((node.sequence as u64) << 48),
                        slot,
                        path,
                        size: self.node_size(slot),
                        modified: self.node_modified_filetime(slot),
                        is_dir: node.flags.contains(NodeFlags::IS_DIR),
                        meta_stale: node.flags.contains(NodeFlags::META_STALE),
                    });
                } else {
                    *total -= 1;
                }
            }
            out
        };
        let mut hits: Vec<Hit> = Vec::with_capacity(matched.len().min(limit));
        if nthreads > 1 && matched.len() >= 200_000 {
            let chunk_len = matched.len().div_ceil(nthreads);
            let total_shared = std::sync::Mutex::new(0usize);
            let chunks: Vec<&[(usize, usize)]> = matched.chunks(chunk_len).collect();
            let mut results: Vec<Vec<Hit>> = Vec::with_capacity(chunks.len());
            std::thread::scope(|s| {
                let mut handles = Vec::new();
                for chunk in &chunks {
                    let mat = &materialize;
                    let total_shared = &total_shared;
                    handles.push(s.spawn(move || {
                        // `materialize` decrements the counter once per
                        // failed entry. Seeding with the chunk length keeps
                        // the usize arithmetic wrap-free; the drops are the
                        // seed minus what survives.
                        let seed = chunk.len();
                        let mut counter = seed;
                        let out = mat(chunk, &mut counter);
                        *total_shared.lock().unwrap() += seed - counter;
                        out
                    }));
                }
                for h in handles {
                    results.push(h.join().unwrap());
                }
            });
            total = total.saturating_sub(*total_shared.lock().unwrap());
            for chunk_hits in results {
                hits.extend(chunk_hits);
            }
        } else {
            hits = materialize(&matched, &mut total);
        }
        set_last_materialize(t2.elapsed().as_nanos() as u64);
        if phase_timing {
            eprintln!(
                "phases: materialize={:?} matched={}",
                t2.elapsed(),
                hits.len()
            );
        }
        (hits, total)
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

    /// Append the hit path to `out` with no per-hit allocation: the
    /// directory prefix comes from the memo cache as a shared Rc, and the
    /// leaf name converts UTF-16 to UTF-8 through a reused scratch buffer.
    /// Bytes are identical to what `path_of_memo` would produce because
    /// `push_utf16_lossy` replicates `String::from_utf16_lossy` exactly.
    fn path_into_buf<S: std::hash::BuildHasher>(
        &self,
        slot: usize,
        link_idx: usize,
        arena: &mut Vec<u8>,
        cache: &mut std::collections::HashMap<usize, Option<(u32, u32)>, S>,
        chain: &mut Vec<usize>,
        scratch: &mut Vec<u16>,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        let link = if link_idx == 0 {
            self.first_link(slot)?
        } else {
            let links = self.links_of(slot);
            *links.get(link_idx).or(links.first())?
        };
        let (po, pl) = self.dir_path_arena(link.parent as usize, arena, cache, chain)?;
        if po != u32::MAX {
            let start = po as usize;
            out.extend_from_slice(&arena[start..start + pl as usize]);
        }
        out.push(b'\\');
        let _ = &scratch;
        self.names.write_utf8_lossy(link.name, out);
        Some(())
    }

    /// Materialize matched entries as one contiguous NUL-delimited blob in
    /// scan order - the daemon's wire format - instead of a Vec of owned
    /// Hits. Parallel chunks each build one contiguous buffer, so the merge
    /// is a sequential memcpy rather than scattered small-string reads, and
    /// no per-hit String allocation or drop ever happens.
    fn materialize_blob(
        &self,
        matched: &[(usize, usize)],
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        total: &mut usize,
        out: &mut Vec<u8>,
    ) {
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let work = |chunk: &[(usize, usize)]| -> (Vec<u8>, usize) {
            let mut arena: Vec<u8> = Vec::with_capacity(1 << 20);
            let mut dir_cache = new_dir_arena_cache();
            let mut chain_scratch: Vec<usize> = Vec::with_capacity(32);
            let mut scratch: Vec<u16> = Vec::with_capacity(64);
            let mut buf: Vec<u8> = Vec::with_capacity(chunk.len() * 48);
            let mut dropped = 0usize;
            let mut canon: Vec<u8> = Vec::with_capacity(256);
            for &(slot, link_idx) in chunk {
                let start = buf.len();
                // Presentation mode: canonical bytes are built in a scratch
                // buffer and transformed into the output, so the per-hit
                // display/separator work runs inside parallel materialization
                // instead of the single-threaded consumer.
                let target: &mut Vec<u8> = if q.present_mode.is_some() {
                    canon.clear();
                    &mut canon
                } else {
                    &mut buf
                };
                if self.path_into_buf(slot, link_idx, &mut arena, &mut dir_cache, &mut chain_scratch, &mut scratch, target).is_some() {
                    if let Some(prefix) = &q.path_prefix {
                        let tstart = if q.present_mode.is_some() { 0 } else { start };
                        let path_units: Vec<u16> = target[tstart..]
                            .iter()
                            .map(|&b| b as u16)
                            .collect();
                        let upath = upcase(&path_units);
                        if upath.len() < prefix.len() || upath[..prefix.len()] != prefix[..] {
                            if q.present_mode.is_none() {
                                buf.truncate(start);
                            }
                            dropped += 1;
                            continue;
                        }
                    }
                    if let Some(mode) = q.present_mode {
                        let canon_str = String::from_utf8_lossy(&canon);
                        present_hit_into(
                            mode,
                            q.volume.as_deref().unwrap_or(""),
                            &q.roots,
                            &canon_str,
                            &mut buf,
                        );
                    }
                    buf.push(0);
                } else {
                    dropped += 1;
                }
            }
            (buf, dropped)
        };
        if nthreads > 1 && matched.len() >= 200_000 {
            let chunk_len = matched.len().div_ceil(nthreads);
            let chunks: Vec<&[(usize, usize)]> = matched.chunks(chunk_len).collect();
            let mut results: Vec<(Vec<u8>, usize)> = Vec::with_capacity(chunks.len());
            std::thread::scope(|s| {
                let mut handles = Vec::new();
                for chunk in &chunks {
                    let w = &work;
                    handles.push(s.spawn(move || w(chunk)));
                }
                for h in handles {
                    results.push(h.join().unwrap());
                }
            });
            let total_len: usize = results.iter().map(|(b, _)| b.len()).sum();
            out.reserve(total_len);
            let mut drops = 0usize;
            for (buf, d) in results {
                out.extend_from_slice(&buf);
                drops += d;
            }
            *total = total.saturating_sub(drops);
        } else {
            let (buf, drops) = work(matched);
            out.extend_from_slice(&buf);
            *total = total.saturating_sub(drops);
        }
    }

    /// Streaming sibling of materialize_blob: identical byte output, but
    /// completed chunks are emitted through `write_chunk` in scan order as
    /// they finish, so transmission overlaps materialization instead of
    /// starting after it. Returns (drops-adjusted total delta, bytes written).
    fn materialize_blob_streaming(
        &self,
        matched: &[(usize, usize)],
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        write_chunk: &mut dyn FnMut(&[u8]),
    ) -> (usize, usize) {
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let work = |chunk: &[(usize, usize)],
                    arena: &mut Vec<u8>,
                    dir_cache: &mut std::collections::HashMap<
                        usize,
                        Option<(u32, u32)>,
                        FxBuildHasher,
                    >,
                    chain_scratch: &mut Vec<usize>,
                    scratch: &mut Vec<u16>|
         -> (Vec<u8>, usize) {
            let mut buf: Vec<u8> = Vec::with_capacity(chunk.len() * 48);
            let mut canon: Vec<u8> = Vec::with_capacity(256);
            let mut dropped = 0usize;
            for &(slot, link_idx) in chunk {
                let target: &mut Vec<u8> = if q.present_mode.is_some() {
                    canon.clear();
                    &mut canon
                } else {
                    &mut buf
                };
                if self.path_into_buf(slot, link_idx, arena, dir_cache, chain_scratch, scratch, target).is_some() {
                    if let Some(mode) = q.present_mode {
                        let canon_str = String::from_utf8_lossy(&canon);
                        present_hit_into(
                            mode,
                            q.volume.as_deref().unwrap_or(""),
                            &q.roots,
                            &canon_str,
                            &mut buf,
                        );
                    }
                    buf.push(0);
                } else {
                    dropped += 1;
                }
            }
            (buf, dropped)
        };
        if nthreads <= 1 || matched.len() < 4_000 {
            let mut arena: Vec<u8> = Vec::with_capacity(1 << 20);
            let mut dir_cache = new_dir_arena_cache();
            let mut chain_scratch: Vec<usize> = Vec::with_capacity(32);
            let mut scratch: Vec<u16> = Vec::with_capacity(64);
            let (buf, drops) = work(
                matched,
                &mut arena,
                &mut dir_cache,
                &mut chain_scratch,
                &mut scratch,
            );
            write_chunk(&buf);
            return (drops, buf.len());
        }
        // Fine-grained ordered pipelining: each worker owns a contiguous
        // span (directory-memo locality) split into sub-chunks, streams
        // them as completed, and the coordinator re-emits in global scan
        // order. Sub-chunk granularity ~4 per worker keeps the pipeline
        // busy without drowning it in tiny writes.
        const SUBS_PER_WORKER: usize = 4;
        let nchunks = nthreads * SUBS_PER_WORKER;
        let chunk_len = matched.len().div_ceil(nchunks);
        let chunks: Vec<&[(usize, usize)]> = matched.chunks(chunk_len).collect();
        let (tx, rx) = std::sync::mpsc::channel::<(usize, Vec<u8>, usize)>();
        std::thread::scope(|s| {
            // Contiguous assignment: worker w handles the w-th group of
            // SUBS_PER_WORKER chunks, preserving memo locality.
            for w in 0..nthreads {
                let start_idx = w * SUBS_PER_WORKER;
                if start_idx >= chunks.len() {
                    break;
                }
                let end_idx = (start_idx + SUBS_PER_WORKER).min(chunks.len());
                let group: Vec<&[(usize, usize)]> = chunks[start_idx..end_idx].to_vec();
                let txw = tx.clone();
                let wref = &work;
                s.spawn(move || {
                    // Scratch state is per-worker, not per-sub-chunk: the
                    // directory memo survives sub-chunk boundaries inside
                    // the worker's contiguous span, and the arena allocator
                    // warms once instead of four times.
                    let mut arena: Vec<u8> = Vec::with_capacity(1 << 20);
                    let mut dir_cache = new_dir_arena_cache();
                    let mut chain_scratch: Vec<usize> = Vec::with_capacity(32);
                    let mut scratch: Vec<u16> = Vec::with_capacity(64);
                    for (offset, chunk) in group.into_iter().enumerate() {
                        let (buf, drops) = wref(
                            chunk,
                            &mut arena,
                            &mut dir_cache,
                            &mut chain_scratch,
                            &mut scratch,
                        );
                        let _ = txw.send((start_idx + offset, buf, drops));
                    }
                });
            }
            drop(tx);
            let mut pending: std::collections::BTreeMap<usize, (Vec<u8>, usize)> =
                std::collections::BTreeMap::new();
            let mut next = 0usize;
            let mut drops_total = 0usize;
            let mut bytes_total = 0usize;
            while let Ok((idx, buf, drops)) = rx.recv() {
                pending.insert(idx, (buf, drops));
                while let Some((buf, drops)) = pending.remove(&next) {
                    write_chunk(&buf);
                    bytes_total += buf.len();
                    drops_total += drops;
                    next += 1;
                }
            }
            (drops_total, bytes_total)
        })
    }

    /// Blob-returning sibling of `find_with_predicates`: identical routing,
    /// filtering, and ordering, but hits materialize directly in wire format.
    pub fn find_with_predicates_blob(
        &self,
        globs: &[String],
        iglobs: &[String],
        predicates: &FindPredicates,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
    ) -> Result<(Vec<u8>, usize), String> {
        let mut blob = Vec::new();
        let (_, total) =
            self.find_with_predicates_impl(globs, iglobs, predicates, q, upcase, ascii_fastpath, limit, Some(&mut blob), None)?;
        Ok((blob, total))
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
        self.find_with_predicates_impl(
            globs,
            iglobs,
            predicates,
            q,
            upcase,
            ascii_fastpath,
            limit,
            None,
            None,
        )
    }

    /// Streaming blob sibling: identical wire bytes as the blob variant,
    /// but hits are emitted through the sink in scan order as parallel
    /// materialization completes each chunk, so the daemon can start
    /// transmitting before the engine finishes.
    #[allow(clippy::too_many_arguments)]
    pub fn find_with_predicates_streaming(
        &self,
        globs: &[String],
        iglobs: &[String],
        predicates: &FindPredicates,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
        sink: &mut dyn FnMut(&[u8]),
    ) -> Result<usize, String> {
        let mut blob = Vec::new();
        let (_, total) = self.find_with_predicates_impl(
            globs,
            iglobs,
            predicates,
            q,
            upcase,
            ascii_fastpath,
            limit,
            Some(&mut blob),
            Some(sink),
        )?;
        debug_assert!(blob.is_empty());
        Ok(total)
    }

    #[allow(clippy::too_many_arguments)]
    fn find_with_predicates_impl(
        &self,
        globs: &[String],
        iglobs: &[String],
        predicates: &FindPredicates,
        q: &Query,
        upcase: &(dyn Fn(&[u16]) -> Vec<u16> + Sync),
        ascii_fastpath: bool,
        limit: usize,
        blob_out: Option<&mut Vec<u8>>,
        stream_sink: Option<&mut dyn FnMut(&[u8])>,
    ) -> Result<(Vec<Hit>, usize), String> {
        if globs.is_empty() && iglobs.is_empty() && predicates.is_empty() && q.roots.is_empty() {
            return Err(
                "at least one glob pattern, find predicate, or search root is required".to_string(),
            );
        }
        let compiled = if globs.is_empty() && iglobs.is_empty() {
            None
        } else {
            Some(compile_override(globs, iglobs)?)
        };
        let rg_ignore_files = q
            .volume
            .as_deref()
            .filter(|_| q.rg_filters)
            .map(RgIgnoreFiles::new);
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
        let has_roots = !q.roots.is_empty();
        let volume_rooted = q.roots.iter().any(|root| root.canonical == "\\");
        let root_slots_vec: Vec<usize> = if !has_roots || volume_rooted {
            Vec::new()
        } else {
            q.roots
                .iter()
                .filter_map(|root| self.slot_for_path(&root.canonical))
                .collect()
        };
        let roots_fully_resolved =
            !has_roots || volume_rooted || root_slots_vec.len() == q.roots.len();
        let needs_string_filter =
            needs_glob_filter || needs_find_filter || q.rg_filters || q.path_prefix.is_some();
        let rg_pre_active = needs_glob_filter || q.rg_filters;
        rg_dir_cache_clear();
        let pre_path_filter = |slot: usize, link_idx: usize| -> bool {
            let Some(link) = self.link_of(slot, link_idx) else {
                return false;
            };
            rg_dir_visible_slot(
                self,
                link.parent as usize,
                &root_slots_vec,
                compiled.as_ref(),
                rg_ignore_files.as_ref(),
                0,
            )
        };
        let path_filter = |path: &str, is_dir: bool| {
            if has_roots {
                let mut matched_root = false;
                for root in &q.roots {
                    let Some(root_match) = match_search_root(path, root) else {
                        continue;
                    };
                    if needs_find_filter
                        && !predicates.matches_presented(&root_match.presented, root_match.depth)
                    {
                        continue;
                    }
                    let _ = &root_match;
                    matched_root = true;
                    break;
                }
                if !matched_root {
                    return false;
                }
            } else if needs_find_filter {
                let candidate = fnmatch_path(path);
                if !predicates.matches_path(&candidate) {
                    return false;
                }
            }
            if needs_glob_filter || q.rg_filters {
                // The parent directory chain was already verified by the
                // pre-path slot filter, so only the leaf entry is evaluated here:
                // override globs, hidden name, and ignore-file rules.
                let compiled = if needs_glob_filter {
                    Some(compiled.as_ref().expect("glob filter without matcher"))
                } else {
                    None
                };
                let candidate = volume_relative_path(path);
                let leaf_match =
                    compiled.map(|compiled| compiled.matcher.matched(Path::new(candidate), is_dir));
                if leaf_match.as_ref().map(|m| m.is_ignore()).unwrap_or(false) {
                    return false;
                }
                let whitelisted = leaf_match
                    .as_ref()
                    .map(|m| m.is_whitelist())
                    .unwrap_or(false);
                let basename = candidate
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(candidate);
                if basename.len() > 1 && basename.starts_with('.') && !whitelisted {
                    return false;
                }
                if !whitelisted {
                    if let Some(ignore_files) = &rg_ignore_files {
                        if ignore_files.ignored(path, is_dir) {
                            return false;
                        }
                    }
                }
                if let Some(compiled) = compiled {
                    if compiled.positive_count > 0 && !whitelisted {
                        return false;
                    }
                }
            }
            if let Some(prefix) = &q.path_prefix {
                let upath = upcase(&path.encode_utf16().collect::<Vec<_>>());
                return upath.len() >= prefix.len() && upath[..prefix.len()] == prefix[..];
            }
            true
        };
        let pass_string_filter = needs_string_filter || !roots_fully_resolved;
        let path_filter: Option<&(dyn Fn(&str, bool) -> bool + Sync)> = if pass_string_filter {
            Some(&path_filter)
        } else {
            None
        };
        let pre_path_filter: Option<&(dyn Fn(usize, usize) -> bool + Sync)> = if rg_pre_active {
            Some(&pre_path_filter)
        } else {
            None
        };
        // Directory pruning for the enumeration: exactly the chain-visibility
        // predicate, so anything invisible never enters the scan input at all
        // — mirroring rg's walker, which never descends into ignored
        // directories. Where the scan input is not root-enumerated the
        // predicate is simply unused; the per-candidate chain checks still
        // run regardless, so semantics are unchanged either way.
        let prune_filter = |dir_slot: usize| -> bool {
            !rg_dir_visible_slot(
                self,
                dir_slot,
                &root_slots_vec,
                compiled.as_ref(),
                rg_ignore_files.as_ref(),
                0,
            )
        };
        let prune: Option<&(dyn Fn(usize) -> bool + Sync)> = if rg_pre_active {
            Some(&prune_filter)
        } else {
            None
        };
        let root_slots = if root_slots_vec.is_empty() {
            None
        } else {
            Some(root_slots_vec.as_slice())
        };
        if let Some(buf) = blob_out {
            if let Some(sink) = stream_sink {
                // Fused pipeline: scan_matches streams materialized frames
                // through the sink as scanning progresses and returns the
                // drop-adjusted total directly.
                let tm = std::time::Instant::now();
                let (total, _matched, _len) = self.scan_matches(
                    &effective_q,
                    upcase,
                    ascii_fastpath,
                    limit,
                    path_filter,
                    root_slots,
                    pre_path_filter,
                    Some(&mut *sink),
                    prune,
                );
                set_last_materialize(tm.elapsed().as_nanos() as u64);
                let _ = buf;
                return Ok((Vec::new(), total));
            }
            let (mut total, matched, _len) = self.scan_matches(
                &effective_q,
                upcase,
                ascii_fastpath,
                limit,
                path_filter,
                root_slots,
                pre_path_filter,
                None,
                prune,
            );
            self.materialize_blob(&matched, &effective_q, upcase, &mut total, buf);
            return Ok((Vec::new(), total));
        }
        Ok(self.find_fast_with_path_filter(
            &effective_q,
            upcase,
            ascii_fastpath,
            limit,
            path_filter,
            root_slots,
            pre_path_filter,
        ))
    }
}
