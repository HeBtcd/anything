use crate::intern::Interner;

pub fn frn_slot(frn: u64) -> usize {
    (frn & 0x0000_FFFF_FFFF_FFFF) as usize
}
pub fn frn_seq(frn: u64) -> u16 {
    (frn >> 48) as u16
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Namespace {
    Posix,
    Win32,
    Dos,
    Win32AndDos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub parent: u32,
    pub name: u32,
}

pub const NO_LINK: u32 = u32::MAX;

macro_rules! bitflags_like {
    ($(#[$outer:meta])* pub struct $name:ident: $t:ty { $(const $c:ident = $v:expr;)* }) => {
        $(#[$outer])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
        pub struct $name(pub $t);
        impl $name {
            $(pub const $c: Self = Self($v);)*
            pub fn contains(self, other: Self) -> bool { self.0 & other.0 != 0 }
            pub fn set(&mut self, other: Self, on: bool) {
                if on { self.0 |= other.0 } else { self.0 &= !other.0 }
            }
        }
    };
    () => {};
}

///FxHash-style hasher: trivial multiplicative mixing for small integer keys,
/// where SipHash's cost is pure overhead. Shared by the directory caches in
/// query and the children adjacency here.
pub struct FxHasher {
    hash: u64,
}

impl std::hash::Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.hash
    }
    fn write(&mut self, bytes: &[u8]) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        for &b in bytes {
            self.hash = (self.hash.rotate_left(5) ^ b as u64).wrapping_mul(SEED);
        }
    }
    fn write_usize(&mut self, n: usize) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        self.hash = (self.hash.rotate_left(5) ^ n as u64).wrapping_mul(SEED);
    }
    fn write_u32(&mut self, n: u32) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        self.hash = (self.hash.rotate_left(5) ^ n as u64).wrapping_mul(SEED);
    }
}

impl Default for FxHasher {
    fn default() -> Self {
        FxHasher { hash: 0 }
    }
}

pub type FxBuildHasher = std::hash::BuildHasherDefault<FxHasher>;

bitflags_like! {
    pub struct NodeFlags: u8 {
        const IN_USE = 1;
        const IS_DIR = 2;
        const REPARSE = 4;
        const META_STALE = 8;
        const EXTENSION = 16;
    }
}

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

pub const SIZE_SATURATED: u32 = u32::MAX;
const UNIX_EPOCH_FILETIME_SECS: i64 = 11_644_473_600;

pub fn filetime_to_unix_secs(ft: i64) -> u32 {
    let secs = ft.div_euclid(10_000_000) - UNIX_EPOCH_FILETIME_SECS;
    if secs <= 0 {
        0
    } else {
        secs.min((u32::MAX - 1) as i64) as u32
    }
}

pub fn unix_secs_to_filetime(secs: u32) -> i64 {
    ((secs as i64) + UNIX_EPOCH_FILETIME_SECS) * 10_000_000
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub size32: u32,
    pub modified_secs: u32,
    pub parent: u32,
    pub name: u32,
    pub attrs: u32,
    pub sequence: u16,
    pub flags: NodeFlags,
}

impl Default for Node {
    fn default() -> Self {
        Node {
            size32: 0,
            modified_secs: 0,
            parent: NO_LINK,
            name: 0,
            attrs: 0,
            sequence: 0,
            flags: NodeFlags::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct IndexEvent {
    pub usn: i64,
    pub frn: u64,
    pub parent_frn: u64,
    pub name: Vec<u16>,
    pub kind: EventKind,
    pub attrs: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Create,
    Delete,
    RenameOld,
    RenameNew,
    Modify,
    HardlinkChange,
}

#[derive(Clone, Debug, Default)]
pub struct RecordData {
    pub is_dir: bool,
    pub attrs: u32,
    pub size: u64,
    pub created: i64,
    pub modified: i64,
    pub reparse_tag: u32,
    pub names: Vec<(u64, Vec<u16>, u8)>,
}

pub struct Index {
    nodes: Vec<Node>,
    pub names: Interner,
    pub scan_start_usn: i64,
    extra_links: std::collections::HashMap<u32, Box<[Link]>, FxBuildHasher>,
    reparse_tags: std::collections::HashMap<u32, u32>,
    size_overflow: std::collections::HashMap<u32, u64, FxBuildHasher>,
    usn_overrides: std::collections::HashMap<u32, i64>,
    name_first_slot: Vec<u32>,
    name_extra_slots: std::collections::HashMap<u32, Vec<u32>>,
    children_first2: std::collections::HashMap<u32, [u32; 2], FxBuildHasher>,
    children_extra: std::collections::HashMap<u32, Vec<u32>, FxBuildHasher>,
    /// Dense-slot indirection. `slot_map` is indexed by MFT record number
    /// and holds the dense node index or NONE; `nodes` only ever holds
    /// records that exist, so free MFT records cost 4 bytes here instead
    /// of a full Node. `dense_recno` is the reverse map, needed to
    /// invalidate `slot_map` when a dense slot is recycled. Recycling is
    /// FIFO through `free_dense`/`free_head`, which maximizes the reuse
    /// delay so stale links almost always land on empty slots rather
    /// than unrelated live ones.
    slot_map: Vec<u32>,
    dense_recno: Vec<u32>,
    free_dense: Vec<u32>,
    free_head: usize,
    /// Descendant count per slot, excluding the slot itself; subtree size of
    /// a root is `desc_count[root] + 1`. Maintained incrementally: every link
    /// add/remove propagates the child's current subtree weight along the
    /// ancestor chain, so counts are exact regardless of the order records
    /// arrive in. Multi-parent hard links are counted once per parent, and
    /// counts may drift across torn orphan sequences — both are sound for
    /// the only consumer, which is query routing that never affects result
    /// correctness, just the choice of scan input.
    desc_count: Vec<u32>,
}

impl Index {
    pub fn new(scan_start_usn: i64) -> Self {
        Index {
            nodes: Vec::new(),
            names: Interner::default(),
            scan_start_usn,
            extra_links: std::collections::HashMap::with_hasher(FxBuildHasher::default()),
            reparse_tags: std::collections::HashMap::new(),
            size_overflow: std::collections::HashMap::default(),
            usn_overrides: std::collections::HashMap::new(),
            name_first_slot: Vec::new(),
            name_extra_slots: std::collections::HashMap::new(),
            children_first2: std::collections::HashMap::with_hasher(FxBuildHasher::default()),
            children_extra: std::collections::HashMap::with_hasher(FxBuildHasher::default()),
            slot_map: Vec::new(),
            dense_recno: Vec::new(),
            free_dense: Vec::new(),
            free_head: 0,
            desc_count: Vec::new(),
        }
    }

    /// Pre-size the scan-time structures from the exact $Bitmap in-use
    /// count: slot_map covers every MFT record number, while the dense
    /// node arrays only ever hold in-use records. Exact reservation avoids
    /// both doubling peaks and the over-allocation a heuristic would need.
    pub fn reserve(&mut self, in_use: usize, total_records: usize) {
        self.nodes.reserve_exact(in_use);
        self.dense_recno.reserve_exact(in_use);
        self.desc_count.reserve_exact(in_use);
        self.slot_map.reserve_exact(total_records);
    }

    /// Iterate a directory's child slots. Storage is split: the first two
    /// children sit inline in the entry, the rest overflow into a side vec
    /// — iteration order is therefore not insertion order, which is sound
    /// because every consumer treats the adjacency as a set.
    pub fn children_iter(&self, parent: u32) -> impl Iterator<Item = u32> + '_ {
        let pair = self.children_first2.get(&parent);
        let extra = self.children_extra.get(&parent);
        let first = pair.into_iter().flat_map(|p| {
            let c0 = p[0];
            let c1 = p[1];
            [Some(c0), (c1 != u32::MAX).then_some(c1)]
                .into_iter()
                .flatten()
        });
        first.chain(extra.into_iter().flatten().copied())
    }

    pub fn children_len(&self, parent: u32) -> usize {
        let mut n = 0;
        if let Some(pair) = self.children_first2.get(&parent) {
            n += 1 + (pair[1] != u32::MAX) as usize;
        }
        if let Some(extra) = self.children_extra.get(&parent) {
            n += extra.len();
        }
        n
    }

    fn children_add(&mut self, parent: u32, slot: u32) {
        if parent == slot {
            // The volume root's self-link is not a parent-child edge.
            return;
        }
        if !self.children_first2.contains_key(&parent) {
            self.children_first2.insert(parent, [slot, u32::MAX]);
        } else {
            let pair = self.children_first2.get_mut(&parent).unwrap();
            if pair[0] == slot || pair[1] == slot {
                return;
            }
            if pair[1] == u32::MAX {
                pair[1] = slot;
            } else {
                let extra = self.children_extra.entry(parent).or_default();
                if extra.contains(&slot) {
                    return;
                }
                if extra.len() == extra.capacity() {
                    extra.reserve_exact((extra.len() / 4).max(1));
                }
                extra.push(slot);
            }
        }
        let weight = self.subtree_weight(slot) as i64;
        self.propagate_weight(parent, weight);
    }

    /// Subtree weight of `slot`: itself plus everything currently beneath it.
    fn subtree_weight(&self, slot: u32) -> u32 {
        self.desc_count.get(slot as usize).copied().unwrap_or(0) + 1
    }

    /// Exact subtree size of a root slot, counting the root itself.
    pub fn subtree_size(&self, slot: usize) -> usize {
        self.desc_count.get(slot).copied().unwrap_or(0) as usize + 1
    }

    /// Add `delta` to the descendant count of every ancestor of the parent
    /// chain starting at `cur`, inclusive. Chain walking follows first links
    /// exactly like path resolution does, stops at the root self-link, and is
    /// depth-capped against corruption cycles.
    fn propagate_weight(&mut self, cur: u32, delta: i64) {
        let mut cur = cur as usize;
        for _ in 0..1024 {
            if cur >= self.nodes.len() {
                return;
            }
            let count = &mut self.desc_count[cur];
            *count = count.saturating_add_signed(delta as i32);
            let links = self.links_of(cur);
            match links.first() {
                None => return,
                Some(parent_link) if parent_link.parent as usize == cur => return,
                Some(parent_link) => cur = parent_link.parent as usize,
            }
        }
    }

    fn children_remove(&mut self, parent: u32, slot: u32) {
        if parent == slot {
            return;
        }
        let mut removed = false;
        let mut drop_first = false;
        let mut drop_extra = false;
        if let Some(pair) = self.children_first2.get_mut(&parent) {
            if pair[0] == slot || pair[1] == slot {
                removed = true;
                let promote = self
                    .children_extra
                    .get_mut(&parent)
                    .and_then(|v| v.pop());
                if pair[0] == slot {
                    pair[0] = pair[1];
                }
                match promote {
                    Some(p) => pair[1] = p,
                    None => pair[1] = u32::MAX,
                }
                if pair[0] == u32::MAX {
                    drop_first = true;
                }
            } else if let Some(extra) = self.children_extra.get_mut(&parent) {
                if let Some(pos) = extra.iter().position(|&s| s == slot) {
                    extra.swap_remove(pos);
                    removed = true;
                }
                if extra.is_empty() {
                    drop_extra = true;
                }
            }
        }
        if self
            .children_extra
            .get(&parent)
            .is_some_and(|v| v.is_empty())
        {
            self.children_extra.remove(&parent);
        }
        if drop_extra {
            self.children_extra.remove(&parent);
        }
        if drop_first {
            self.children_first2.remove(&parent);
            self.children_extra.remove(&parent);
        }
        if removed {
            let weight = self.subtree_weight(slot) as i64;
            self.propagate_weight(parent, -weight);
        }
    }

    /// Enumerate root and all descendant slots by following child links.
    /// NTFS does not allow directory hard links, so the only possible cycle
    /// is the volume root self-link; the visited bitset guards regardless.
    pub fn subtree_slots(&self, root: usize) -> Vec<usize> {
        self.subtree_slots_impl(root, None)
    }

    /// Pruned enumeration: `prune` decides whether a directory is invisible
    /// (rg ignore semantics). Invisible directories are neither emitted nor
    /// descended — exactly mirroring how rg's walker never enters an ignored
    /// directory, so a huge excluded subtree (target/, .git/) costs nothing
    /// instead of being scanned candidate by candidate. Correct because
    /// gitignore semantics cannot re-include anything below an excluded
    /// directory, and NTFS directories cannot be hardlinked, so no visible
    /// path into a pruned subtree can exist.
    pub fn subtree_slots_pruned(
        &self,
        root: usize,
        prune: &(dyn Fn(usize) -> bool + Sync),
    ) -> Vec<usize> {
        self.subtree_slots_impl(root, Some(prune))
    }

    fn subtree_slots_impl(
        &self,
        root: usize,
        prune: Option<&(dyn Fn(usize) -> bool + Sync)>,
    ) -> Vec<usize> {
        if root >= self.nodes.len() {
            return Vec::new();
        }
        // Exact capacity from the descendant counter: the DFS visits the
        // root plus everything beneath it, no heuristic involved.
        let cap = self.desc_count.get(root).copied().unwrap_or(0) as usize + 1;
        let words = self.nodes.len() / 64 + 1;
        // Large subtrees are latency-bound serial walks: every children
        // probe is a random access into a volume-scale map. Beyond a
        // clearly worthwhile size, independent first-level branches walk in
        // parallel — the probes overlap and memory latency hides. Bitset
        // merge is idempotent, so hardlink-shared descendants need no
        // coordination. The exact descendant count decides, no tuned
        // constant beyond the spawn-overhead floor.
        let nthreads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        if nthreads > 1 && cap >= 32_768 {
            if self.children_len(root as u32) > 0 {
                // Seed two levels deep when the first is shallow: one giant
                // branch (WinSxS) would otherwise floor the balance no
                // matter how well the seeds are packed.
                let first_level: Vec<u32> = self.children_iter(root as u32).collect();
                let mut seeds: Vec<u32> = Vec::new();
                let mut expanded: Vec<u32> = Vec::new();
                for &c in &first_level {
                    if let Some(prune) = prune {
                        if self.nodes[c as usize].flags.contains(NodeFlags::IS_DIR)
                            && prune(c as usize)
                        {
                            continue;
                        }
                    }
                    if self.children_len(c) >= 2 {
                        // The child itself is nobody's seed once its
                        // subtree is enumerated through the grandchildren
                        // — mark it directly or it would vanish from the
                        // output.
                        expanded.push(c);
                        seeds.extend(self.children_iter(c));
                        continue;
                    }
                    seeds.push(c);
                }
                if seeds.len() < 2 {
                    seeds = first_level.clone();
                    expanded.clear();
                }
                if seeds.len() >= 2 {
                    let mut seen = vec![0u64; words];
                    let root_bit = 1u64 << (root % 64);
                    seen[root / 64] |= root_bit;
                    for &c in &expanded {
                        seen[c as usize / 64] |= 1u64 << (c as usize % 64);
                    }
                    // Balance by exact information: the descendant counter
                    // knows each branch's size, so longest-processing-time
                    // greedy assignment beats positional round-robin — one
                    // giant branch (WinSxS) no longer strands its thread
                    // while the others idle.
                    let mut sized: Vec<(u32, u32)> = seeds
                        .iter()
                        .map(|&c| {
                            (
                                self.desc_count
                                    .get(c as usize)
                                    .copied()
                                    .unwrap_or(0),
                                c,
                            )
                        })
                        .collect();
                    sized.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                    let mut bins: Vec<(u64, Vec<u32>)> =
                        (0..nthreads).map(|_| (0u64, Vec::new())).collect();
                    for &(size, seed) in &sized {
                        let (load, list) = bins
                            .iter_mut()
                            .min_by_key(|(load, _)| *load)
                            .unwrap();
                        *load += size as u64;
                        list.push(seed);
                    }
                    let per_thread: Vec<Vec<u64>> = std::thread::scope(|s| {
                        let mut handles = Vec::new();
                        for (_, seed_list) in bins {
                            let my_seeds = seed_list;
                            if my_seeds.is_empty() {
                                continue;
                            }
                            let index = self;
                            handles.push(s.spawn(move || {
                                let mut seen = vec![0u64; words];
                                let mut stack: Vec<usize> =
                                    my_seeds.iter().map(|&c| c as usize).collect();
                                while let Some(slot) = stack.pop() {
                                    let bit = 1u64 << (slot % 64);
                                    let word = &mut seen[slot / 64];
                                    if *word & bit != 0 {
                                        continue;
                                    }
                                    if let Some(prune) = prune {
                                        if self.nodes[slot]
                                            .flags
                                            .contains(NodeFlags::IS_DIR)
                                            && prune(slot)
                                        {
                                            continue;
                                        }
                                    }
                                    *word |= bit;
                                    for child in index.children_iter(slot as u32) {
                                        stack.push(child as usize);
                                    }
                                }
                                seen
                            }));
                        }
                        handles.into_iter().map(|h| h.join().unwrap()).collect()
                    });
                    for bits in per_thread {
                        for (w, chunk) in seen.iter_mut().zip(bits.iter()) {
                            *w |= chunk;
                        }
                    }
                    let mut out = Vec::with_capacity(cap);
                    for (word_index, &word) in seen.iter().enumerate() {
                        let mut remaining = word;
                        while remaining != 0 {
                            let bit = remaining.trailing_zeros() as usize;
                            out.push(word_index * 64 + bit);
                            remaining &= remaining - 1;
                        }
                    }
                    return out;
                }
            }
        }
        let mut seen = vec![0u64; words];
        let mut stack = vec![root];
        while let Some(slot) = stack.pop() {
            let bit = 1u64 << (slot % 64);
            let word = &mut seen[slot / 64];
            if *word & bit != 0 {
                continue;
            }
            if let Some(prune) = prune {
                if slot != root
                    && self.nodes[slot].flags.contains(NodeFlags::IS_DIR)
                    && prune(slot)
                {
                    continue;
                }
            }
            *word |= bit;
            for child in self.children_iter(slot as u32) {
                stack.push(child as usize);
            }
        }
        // Emit in ascending slot order directly from the bitset: callers
        // previously paid a full sort of the DFS-order output, which at
        // million-node scale cost as much as the enumeration itself.
        let mut out = Vec::with_capacity(cap);
        for (word_index, &word) in seen.iter().enumerate() {
            let mut remaining = word;
            while remaining != 0 {
                let bit = remaining.trailing_zeros() as usize;
                out.push(word_index * 64 + bit);
                remaining &= remaining - 1;
            }
        }
        out
    }

    pub fn reparse_tag_of(&self, slot: usize) -> u32 {
        self.reparse_tags.get(&(slot as u32)).copied().unwrap_or(0)
    }

    fn last_usn_of(&self, slot: usize) -> i64 {
        self.usn_overrides
            .get(&(slot as u32))
            .copied()
            .unwrap_or(self.scan_start_usn)
    }

    fn set_last_usn(&mut self, slot: usize, usn: i64) {
        self.usn_overrides.insert(slot as u32, usn);
    }

    fn dense_alloc(&mut self, recno: usize) -> usize {
        if recno < self.slot_map.len() {
            let existing = self.slot_map[recno];
            if existing != u32::MAX {
                return existing as usize;
            }
        } else {
            if recno + 1 > self.slot_map.capacity() {
                let need = recno + 1 - self.slot_map.len();
                self.slot_map
                    .reserve_exact(need.max(self.slot_map.len() / 8).max(256));
            }
            self.slot_map.resize(recno + 1, u32::MAX);
        }
        let dense = if self.free_head < self.free_dense.len() {
            let d = self.free_dense[self.free_head] as usize;
            self.free_head += 1;
            if self.free_head == self.free_dense.len() {
                self.free_dense.clear();
                self.free_head = 0;
            }
            self.usn_overrides.remove(&(d as u32));
            d
        } else {
            if self.nodes.len() == self.nodes.capacity() {
                let add = (self.nodes.len() / 8).max(256);
                self.nodes.reserve_exact(add);
                self.desc_count.reserve_exact(add);
                self.dense_recno.reserve_exact(add);
            }
            self.nodes.push(Node::default());
            self.desc_count.push(0);
            self.dense_recno.push(0);
            self.nodes.len() - 1
        };
        self.slot_map[recno] = dense as u32;
        self.dense_recno[dense] = recno as u32;
        dense
    }

    /// Read-only frn-to-slot translation for callers outside the index.
    /// Returns None when the record number has no live dense slot.
    pub fn lookup_frn(&self, frn: u64) -> Option<usize> {
        let recno = frn_slot(frn);
        let dense = *self.slot_map.get(recno)?;
        if dense == u32::MAX {
            return None;
        }
        let slot = dense as usize;
        if self.nodes[slot].sequence != frn_seq(frn) {
            return None;
        }
        Some(slot)
    }

    fn index_link_name(&mut self, slot: usize, name: u32) {
        let slot32 = slot as u32;
        let name_index = name as usize;
        if self.name_first_slot.len() <= name_index {
            self.name_first_slot.resize(name_index + 1, NO_LINK);
        }
        let first = self.name_first_slot[name_index];
        if first == NO_LINK {
            self.name_first_slot[name_index] = slot32;
        } else if first != slot32 {
            let slots = self.name_extra_slots.entry(name).or_default();
            if !slots.contains(&slot32) {
                slots.push(slot32);
            }
        }
    }

    fn unindex_link_name(&mut self, slot: usize, name: u32) {
        let slot32 = slot as u32;
        let name_index = name as usize;
        if self.name_first_slot.get(name_index).copied() == Some(slot32) {
            let replacement = self.name_extra_slots.get_mut(&name).and_then(|slots| {
                if slots.is_empty() {
                    None
                } else {
                    Some(slots.remove(0))
                }
            });
            if let Some(replacement) = replacement {
                if self
                    .name_extra_slots
                    .get(&name)
                    .is_some_and(|slots| slots.is_empty())
                {
                    self.name_extra_slots.remove(&name);
                }
                self.name_first_slot[name_index] = replacement;
            } else {
                self.name_extra_slots.remove(&name);
                self.name_first_slot[name_index] = NO_LINK;
            }
            return;
        }
        let mut remove_entry = false;
        if let Some(slots) = self.name_extra_slots.get_mut(&name) {
            slots.retain(|&candidate| candidate != slot32);
            remove_entry = slots.is_empty();
        }
        if remove_entry {
            self.name_extra_slots.remove(&name);
        }
    }

    pub fn slots_for_name(&self, name: u32, out: &mut Vec<usize>) {
        if let Some(&first) = self.name_first_slot.get(name as usize) {
            if first != NO_LINK {
                out.push(first as usize);
                if let Some(slots) = self.name_extra_slots.get(&name) {
                    out.extend(slots.iter().map(|&slot| slot as usize));
                }
            }
        }
    }

    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.desc_count.shrink_to_fit();
        self.slot_map.shrink_to_fit();
        self.dense_recno.shrink_to_fit();
        self.free_dense.shrink_to_fit();
        self.names.shrink_to_fit();
        self.extra_links.shrink_to_fit();
        self.reparse_tags.shrink_to_fit();
        self.usn_overrides.shrink_to_fit();
        self.name_first_slot.shrink_to_fit();
        self.name_extra_slots.shrink_to_fit();
        for slots in self.name_extra_slots.values_mut() {
            slots.shrink_to_fit();
        }
        self.children_first2.shrink_to_fit();
        self.children_extra.shrink_to_fit();
        for list in self.children_extra.values_mut() {
            list.shrink_to_fit();
        }
    }


    /// Per-structure heap accounting, bytes including capacity waste where
    /// measurable. Exists so memory optimization targets by measurement
    /// rather than estimate.
    pub fn memory_breakdown(&self) -> Vec<(&'static str, usize)> {
        let children_data: usize = self
            .children_extra
            .values()
            .map(|v| v.capacity() * 4)
            .sum();
        let children_shell: usize = self.children_first2.len() * (4 + 8 + 8)
            + self.children_extra.len() * (4 + 24 + 8);
        vec![
            ("nodes", self.nodes.capacity() * std::mem::size_of::<Node>()),
            ("interner", self.names.heap_bytes()),
            ("children_data", children_data),
            ("children_shell", children_shell),
            ("desc_count", self.desc_count.capacity() * 4),
            ("slot_map", self.slot_map.capacity() * 4),
            ("dense_recno", self.dense_recno.capacity() * 4),
            ("name_first_slot", self.name_first_slot.capacity() * 4),
            ("name_extra_slots", self.name_extra_slots.len() * 32),
        ]
    }

    pub fn structural_live_bytes(&self) -> usize {
        let extra_link_bytes: usize = self
            .extra_links
            .values()
            .map(|links| links.len() * std::mem::size_of::<Link>())
            .sum();
        let extra_name_slot_bytes: usize = self
            .name_extra_slots
            .values()
            .map(|slots| slots.capacity() * std::mem::size_of::<u32>())
            .sum();
        self.nodes.len() * std::mem::size_of::<Node>()
            + self.names.heap_bytes()
            + extra_link_bytes
            + self.extra_links.len()
                * (std::mem::size_of::<u32>() + std::mem::size_of::<Box<[Link]>>())
            + self.reparse_tags.len() * (std::mem::size_of::<u32>() * 2)
            + self.size_overflow.len() * (std::mem::size_of::<u32>() * 3)
            + self.usn_overrides.len() * (std::mem::size_of::<u32>() + std::mem::size_of::<i64>())
            + self.name_first_slot.capacity() * std::mem::size_of::<u32>()
            + self.name_extra_slots.len()
                * (std::mem::size_of::<u32>() + std::mem::size_of::<Vec<u32>>())
            + extra_name_slot_bytes
    }

    pub fn node_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| n.flags.contains(NodeFlags::IN_USE))
            .count()
    }

    pub fn dense_stats(&self) -> (usize, usize, usize, usize, usize) {
        let live = self
            .nodes
            .iter()
            .filter(|n| n.flags.contains(NodeFlags::IN_USE))
            .count();
        (
            live,
            self.nodes.len(),
            self.nodes.capacity(),
            self.free_dense.len() - self.free_head.min(self.free_dense.len()),
            self.slot_map.len(),
        )
    }

    pub fn iter_nodes(&self) -> impl Iterator<Item = (usize, &Node)> {
        self.nodes.iter().enumerate()
    }

    pub fn slot_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn extra_links_of(&self, slot: usize) -> Option<&[Link]> {
        self.extra_links.get(&(slot as u32)).map(|b| &b[..])
    }

    pub fn nodes_slice(&self) -> &[Node] {
        &self.nodes
    }

    pub fn frn_of_slot(&self, slot: usize) -> u64 {
        match self.nodes.get(slot) {
            Some(n) => (slot as u64) | ((n.sequence as u64) << 48),
            None => slot as u64,
        }
    }

    pub fn node_at(&self, slot: usize) -> Option<&Node> {
        self.nodes.get(slot)
    }

    pub fn valid(&self, frn: u64) -> bool {
        let Some(slot) = self.lookup_frn(frn) else {
            return false;
        };
        self.nodes[slot].flags.contains(NodeFlags::IN_USE)
    }

    pub fn upsert_record(&mut self, frn: u64, data: &RecordData) {
        let slot = self.dense_alloc(frn_slot(frn));
        let old_links = self.links_of(slot);
        for link in old_links {
            self.unindex_link_name(slot, link.name);
            self.children_remove(link.parent, slot as u32);
        }
        let seq = frn_seq(frn);
        let mut links: Vec<Link> = Vec::new();
        let mut win32_parents = std::collections::HashSet::new();
        for (parent, _name, ns) in &data.names {
            if *ns == 1 || *ns == 3 || *ns == 0 {
                win32_parents.insert(frn_slot(*parent));
            }
        }
        // Dense-translate every referenced parent record number up front:
        // links store dense slots, so each parent frn needs a stable dense
        // id whether or not its own record has been ingested yet.
        let mut parent_dense: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        for (parent, _name, _ns) in &data.names {
            let recno = frn_slot(*parent);
            if !parent_dense.contains_key(&recno) {
                let d = self.dense_alloc(recno);
                parent_dense.insert(recno, d);
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (parent, name, ns) in &data.names {
            let precno = frn_slot(*parent);
            let pslot = parent_dense[&precno];
            let is_win32class = *ns == 1 || *ns == 3 || *ns == 0;
            if !is_win32class && win32_parents.contains(&precno) {
                continue;
            }
            let nid = self.names.intern(name);
            if seen.insert((pslot as u32, nid)) {
                links.push(Link {
                    parent: pslot as u32,
                    name: nid,
                });
            }
        }
        self.usn_overrides.remove(&(slot as u32));
        if data.reparse_tag != 0 {
            self.reparse_tags.insert(slot as u32, data.reparse_tag);
        } else {
            self.reparse_tags.remove(&(slot as u32));
        }
        let node = &mut self.nodes[slot];
        node.sequence = seq;
        node.flags = NodeFlags::IN_USE;
        node.flags.set(NodeFlags::IS_DIR, data.is_dir);
        node.flags.set(NodeFlags::REPARSE, data.reparse_tag != 0);
        node.attrs = data.attrs;
        node.size32 = if data.size >= SIZE_SATURATED as u64 {
            SIZE_SATURATED
        } else {
            data.size as u32
        };
        node.modified_secs = filetime_to_unix_secs(data.modified);
        let size_ov_key = if data.size >= SIZE_SATURATED as u64 {
            Some(data.size)
        } else {
            None
        };
        match size_ov_key {
            Some(full) => {
                self.size_overflow.insert(slot as u32, full);
            }
            None => {
                self.size_overflow.remove(&(slot as u32));
            }
        }
        match links.first() {
            None => {
                node.parent = NO_LINK;
                node.name = 0;
                self.extra_links.remove(&(slot as u32));
            }
            Some(first) => {
                node.parent = first.parent;
                node.name = first.name;
                if links.len() > 1 {
                    self.extra_links
                        .insert(slot as u32, links[1..].to_vec().into_boxed_slice());
                } else {
                    self.extra_links.remove(&(slot as u32));
                }
            }
        }
        for link in &links {
            self.index_link_name(slot, link.name);
            self.children_add(link.parent, slot as u32);
        }
    }

    /// Zero-allocation first-link accessor: the hot paths almost always
    /// need only the primary parent link, and `links_of` heap-allocates a
    /// Vec even for single-link nodes.
    pub fn first_link(&self, slot: usize) -> Option<Link> {
        let node = self.nodes.get(slot)?;
        if node.parent == NO_LINK {
            return None;
        }
        Some(Link {
            parent: node.parent,
            name: node.name,
        })
    }

    pub fn links_of(&self, slot: usize) -> Vec<Link> {
        let Some(node) = self.nodes.get(slot) else {
            return vec![];
        };
        if node.parent == NO_LINK {
            return vec![];
        }
        let mut out = vec![Link {
            parent: node.parent,
            name: node.name,
        }];
        if let Some(extra) = self.extra_links.get(&(slot as u32)) {
            out.extend_from_slice(extra);
        }
        out
    }

    pub fn link_count(&self, slot: usize) -> usize {
        let Some(node) = self.nodes.get(slot) else {
            return 0;
        };
        if node.parent == NO_LINK {
            0
        } else {
            1 + self
                .extra_links
                .get(&(slot as u32))
                .map(|links| links.len())
                .unwrap_or(0)
        }
    }

    pub fn link_of(&self, slot: usize, link_idx: usize) -> Option<Link> {
        let node = self.nodes.get(slot)?;
        if node.parent == NO_LINK {
            return None;
        }
        if link_idx == 0 {
            return Some(Link {
                parent: node.parent,
                name: node.name,
            });
        }
        self.extra_links
            .get(&(slot as u32))
            .and_then(|links| links.get(link_idx - 1))
            .copied()
    }

    pub fn root_slot(&self) -> Option<usize> {
        self.nodes.iter().enumerate().find_map(|(slot, node)| {
            if node.flags.contains(NodeFlags::IN_USE)
                && node.flags.contains(NodeFlags::IS_DIR)
                && node.parent as usize == slot
            {
                Some(slot)
            } else {
                None
            }
        })
    }

    pub fn slot_for_path(&self, path: &str) -> Option<usize> {
        let mut current = self.root_slot()?;
        let path = path.trim_start_matches('\\');
        if path.is_empty() {
            return Some(current);
        }
        for component in path.split('\\').filter(|part| !part.is_empty()) {
            let units: Vec<u16> = component.encode_utf16().collect();
            let name = self.names.lookup(&units)?;
            let mut candidates = Vec::new();
            self.slots_for_name(name, &mut candidates);
            current = candidates.into_iter().find(|slot| {
                self.links_of(*slot)
                    .iter()
                    .any(|link| link.parent as usize == current && link.name == name)
            })?;
        }
        Some(current)
    }


    fn clear_slot(&mut self, slot: usize) {
        let old_links = self.links_of(slot);
        for link in old_links {
            self.unindex_link_name(slot, link.name);
            self.children_remove(link.parent, slot as u32);
        }
        self.nodes[slot] = Node::default();
        self.desc_count[slot] = 0;
        self.extra_links.remove(&(slot as u32));
        self.reparse_tags.remove(&(slot as u32));
    }

    fn add_link(&mut self, slot: usize, link: Link) {
        let node = &mut self.nodes[slot];
        if node.parent == NO_LINK {
            node.parent = link.parent;
            node.name = link.name;
            self.index_link_name(slot, link.name);
            self.children_add(link.parent, slot as u32);
            return;
        }
        if node.parent == link.parent && node.name == link.name {
            return;
        }
        if let Some(extra) = self.extra_links.get_mut(&(slot as u32)) {
            if extra.contains(&link) {
                return;
            }
            let mut v = extra.to_vec();
            v.push(link);
            self.extra_links.insert(slot as u32, v.into_boxed_slice());
        } else {
            self.extra_links
                .insert(slot as u32, vec![link].into_boxed_slice());
        }
        self.index_link_name(slot, link.name);
        self.children_add(link.parent, slot as u32);
    }

    fn remove_link(&mut self, slot: usize, parent: u32, name: u32) {
        if self.nodes[slot].parent == NO_LINK {
            return;
        }
        let inline_matches = self.nodes[slot].parent == parent && self.nodes[slot].name == name;
        let extra_matches = self
            .extra_links
            .get(&(slot as u32))
            .is_some_and(|extra| extra.iter().any(|l| l.parent == parent && l.name == name));
        if !inline_matches && !extra_matches {
            return;
        }
        if inline_matches {
            let mut promoted = None;
            if let Some(extra) = self.extra_links.get_mut(&(slot as u32)) {
                if !extra.is_empty() {
                    let mut v = extra.to_vec();
                    promoted = Some(v.remove(0));
                    if v.is_empty() {
                        self.extra_links.remove(&(slot as u32));
                    } else {
                        self.extra_links.insert(slot as u32, v.into_boxed_slice());
                    }
                }
            }
            let node = &mut self.nodes[slot];
            match promoted {
                Some(l) => {
                    node.parent = l.parent;
                    node.name = l.name;
                }
                None => {
                    node.parent = NO_LINK;
                    node.name = 0;
                }
            }
        } else if let Some(extra) = self.extra_links.get_mut(&(slot as u32)) {
            let mut v = extra.to_vec();
            v.retain(|l| !(l.parent == parent && l.name == name));
            if v.is_empty() {
                self.extra_links.remove(&(slot as u32));
            } else {
                self.extra_links.insert(slot as u32, v.into_boxed_slice());
            }
        }
        let remaining = self.links_of(slot);
        if !remaining.iter().any(|link| link.name == name) {
            self.unindex_link_name(slot, name);
        }
        if !remaining.iter().any(|link| link.parent == parent) {
            self.children_remove(parent, slot as u32);
        }
    }

    pub fn hydrate_metadata(
        &mut self,
        frn: u64,
        size: u64,
        created: i64,
        modified: i64,
        attrs: u32,
    ) -> bool {
        let Some(slot) = self.lookup_frn(frn) else {
            return false;
        };
        let node = &mut self.nodes[slot];
        if !node.flags.contains(NodeFlags::IN_USE) || node.sequence != frn_seq(frn) {
            return false;
        }
        let ov = size >= SIZE_SATURATED as u64;
        node.size32 = if ov { SIZE_SATURATED } else { size as u32 };
        node.modified_secs = filetime_to_unix_secs(modified);
        node.attrs = attrs;
        node.flags
            .set(NodeFlags::IS_DIR, attrs & FILE_ATTRIBUTE_DIRECTORY != 0);
        node.flags.set(NodeFlags::META_STALE, false);
        let _ = created;
        let key = slot as u32;
        if ov {
            self.size_overflow.insert(key, size);
        } else {
            self.size_overflow.remove(&key);
        }
        true
    }

    #[inline]
    pub fn node_size(&self, slot: usize) -> u64 {
        let raw = self.nodes[slot].size32;
        if raw == SIZE_SATURATED {
            self.size_overflow
                .get(&(slot as u32))
                .copied()
                .unwrap_or(raw as u64)
        } else {
            raw as u64
        }
    }

    #[inline]
    pub fn node_modified_filetime(&self, slot: usize) -> i64 {
        unix_secs_to_filetime(self.nodes[slot].modified_secs)
    }

    pub fn apply_event(&mut self, ev: &IndexEvent) -> bool {
        let slot = self.dense_alloc(frn_slot(ev.frn));
        let seq = frn_seq(ev.frn);
        if ev.usn <= self.last_usn_of(slot) {
            return false;
        }
        let occupied = self.nodes[slot].flags.contains(NodeFlags::IN_USE);
        let seq_match = self.nodes[slot].sequence == seq;

        match ev.kind {
            EventKind::Create | EventKind::RenameNew | EventKind::HardlinkChange => {
                if occupied && !seq_match {
                    self.clear_slot(slot);
                }
                self.nodes[slot].sequence = seq;
                self.nodes[slot].flags.set(NodeFlags::IN_USE, true);
                self.nodes[slot]
                    .flags
                    .set(NodeFlags::IS_DIR, ev.attrs & FILE_ATTRIBUTE_DIRECTORY != 0);
                self.nodes[slot].attrs = ev.attrs;
                self.nodes[slot].flags.set(NodeFlags::META_STALE, true);
                self.set_last_usn(slot, ev.usn);
                let nid = self.names.intern(&ev.name);
                let parent = self.dense_alloc(frn_slot(ev.parent_frn)) as u32;
                self.add_link(slot, Link { parent, name: nid });
            }
            EventKind::RenameOld => {
                if !occupied || !seq_match {
                    return false;
                }
                let nid = self.names.intern(&ev.name);
                let parent = self.dense_alloc(frn_slot(ev.parent_frn)) as u32;
                self.set_last_usn(slot, ev.usn);
                self.remove_link(slot, parent, nid);
            }
            EventKind::Delete => {
                if !occupied || !seq_match {
                    return false;
                }
                self.clear_slot(slot);
                // Recycle the dense slot: invalidate the record-number
                // mapping and return the slot to the free pool. Later
                // events for this record number allocate a fresh dense
                // slot, which starts empty and rejects stale operations
                // on occupancy checks — no sequence carry-over needed.
                let recno = self.dense_recno[slot] as usize;
                if recno < self.slot_map.len() && self.slot_map[recno] == slot as u32 {
                    self.slot_map[recno] = u32::MAX;
                }
                self.free_dense.push(slot as u32);
            }
            EventKind::Modify => {
                if !occupied || !seq_match {
                    return false;
                }
                self.nodes[slot].flags.set(NodeFlags::META_STALE, true);
                self.set_last_usn(slot, ev.usn);
            }
        }
        true
    }

    pub fn path_of(&self, slot: usize, link_idx: usize) -> Option<String> {
        let links = self.links_of(slot);
        let link = *links.get(link_idx).or(links.first())?;
        let mut components: Vec<u32> = vec![link.name];
        let mut cur = link.parent as usize;
        let mut depth = 0usize;
        loop {
            depth += 1;
            if depth > 1024 {
                return None;
            }
            if cur >= self.nodes.len() {
                return None;
            }
            let node = &self.nodes[cur];
            if !node.flags.contains(NodeFlags::IN_USE) {
                return None;
            }
            let l = self.links_of(cur);
            match l.first() {
                None => break,
                Some(parent_link) => {
                    if parent_link.parent as usize == cur {
                        break;
                    }
                    components.push(l[0].name);
                    cur = parent_link.parent as usize;
                }
            }
        }
        let mut out = String::new();
        for name in components.iter().rev() {
            out.push('\\');
            out.push_str(&self.names.get_string(*name));
        }
        if out.is_empty() {
            out.push('\\');
        }
        Some(out)
    }

    /// Path of the directory `dir` itself, memoized across calls within one
    /// query. Output is identical to the chain `path_of` would build for the
    /// directory's own first link, minus the leaf component: the volume root
    /// and chain-terminal ancestors contribute the empty string, so joining
    /// `dir_path(parent) + '\' + leaf_name` reproduces `path_of` exactly.
    /// Broken chains cache `None`, matching `path_of`'s failure semantics —
    /// failure is invariant along a chain, so caching it is sound.
    pub fn dir_path_memo<S: std::hash::BuildHasher>(
        &self,
        dir: usize,
        cache: &mut std::collections::HashMap<usize, Option<std::rc::Rc<str>>, S>,
    ) -> Option<std::rc::Rc<str>> {
        if let Some(cached) = cache.get(&dir) {
            return cached.clone();
        }
        let mut chain: Vec<usize> = Vec::new();
        let mut cur = dir;
        let mut depth = 0usize;
        let base: Option<std::rc::Rc<str>> = loop {
            if let Some(cached) = cache.get(&cur) {
                break cached.clone();
            }
            depth += 1;
            if depth > 1024 || cur >= self.nodes.len() {
                break None;
            }
            let node = &self.nodes[cur];
            if !node.flags.contains(NodeFlags::IN_USE) {
                break None;
            }
            let links = self.links_of(cur);
            match links.first() {
                None => break Some(std::rc::Rc::from("")),
                Some(parent_link) if parent_link.parent as usize == cur => {
                    break Some(std::rc::Rc::from(""))
                }
                Some(parent_link) => {
                    chain.push(cur);
                    cur = parent_link.parent as usize;
                }
            }
        };
        let mut acc = base;
        for &d in chain.iter().rev() {
            let next = acc.take().and_then(|prefix| {
                let links = self.links_of(d);
                let name = self.names.get_string(links.first()?.name);
                let mut s = String::with_capacity(prefix.len() + 1 + name.len());
                s.push_str(&prefix);
                s.push('\\');
                s.push_str(&name);
                Some(std::rc::Rc::from(s))
            });
            cache.insert(d, next.clone());
            acc = next;
        }
        if chain.is_empty() {
            cache.insert(dir, acc.clone());
        }
        acc
    }

    /// Memoized variant of `path_of`: identical output, but shared directory
    /// prefixes are built once per query instead of once per hit. Hits in the
    /// same directory cost one string join each rather than a full chain walk.
    /// Directory path cache backed by one append-only arena: memo hits are
    /// a slice copy, misses pay memcpy but no per-level allocation. Entries
    /// are contiguous full prefixes so consumers copy exactly one slice.
    pub fn dir_path_arena<S: std::hash::BuildHasher>(
        &self,
        dir: usize,
        buf: &mut Vec<u8>,
        cache: &mut std::collections::HashMap<usize, Option<(u32, u32)>, S>,
        chain: &mut Vec<usize>,
    ) -> Option<(u32, u32)> {
        if let Some(hit) = cache.get(&dir) {
            return *hit;
        }
        chain.clear();
        let mut cur = dir;
        let mut depth = 0usize;
        let base: Option<(u32, u32)> = loop {
            if let Some(hit) = cache.get(&cur) {
                break *hit;
            }
            depth += 1;
            if depth > 1024 || cur >= self.nodes.len() {
                break None;
            }
            let node = &self.nodes[cur];
            if !node.flags.contains(NodeFlags::IN_USE) {
                break None;
            }
            match self.first_link(cur) {
                None => break Some((u32::MAX, 0)),
                Some(parent_link) if parent_link.parent as usize == cur => {
                    break Some((u32::MAX, 0))
                }
                Some(parent_link) => {
                    chain.push(cur);
                    cur = parent_link.parent as usize;
                }
            }
        };
        let mut acc = base;
        for &d in chain.iter().rev() {
            acc = acc.and_then(|prefix| {
                let name = self.first_link(d)?.name;
                let start = buf.len() as u32;
                if prefix.0 != u32::MAX {
                    let (po, pl) = prefix;
                    let end = po as usize + pl as usize;
                    buf.extend_from_within(po as usize..end);
                }
                // The separator is unconditional, matching the Rc-based
                // memo: a direct child of the volume root is `\name`.
                buf.push(b'\\');
                self.names.write_utf8_lossy(name, buf);
                let len = buf.len() as u32 - start;
                let entry = (start, len);
                cache.insert(d, Some(entry));
                Some(entry)
            });
            if acc.is_none() {
                break;
            }
        }
        cache.insert(dir, acc);
        acc
    }

    pub fn path_of_memo<S: std::hash::BuildHasher>(
        &self,
        slot: usize,
        link_idx: usize,
        cache: &mut std::collections::HashMap<usize, Option<std::rc::Rc<str>>, S>,
    ) -> Option<String> {
        let links = self.links_of(slot);
        let link = *links.get(link_idx).or(links.first())?;
        let prefix = self.dir_path_memo(link.parent as usize, cache)?;
        let leaf = self.names.get_string(link.name);
        let mut s = String::with_capacity(prefix.len() + 1 + leaf.len());
        s.push_str(&prefix);
        s.push('\\');
        s.push_str(&leaf);
        Some(s)
    }
}
