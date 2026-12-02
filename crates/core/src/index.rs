use crate::intern::Interner;

/// Slot = low 48 bits of FRN; the dense MFT slot index.
/// Sequence = high 16 bits; a mismatch means the slot was reused and any
/// stale reference must fail loudly rather than resolve to the new occupant.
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

/// One directory entry linking a file record into a parent directory.
/// Files may have several (hardlinks): the record graph is a DAG, not a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub parent: u32,
    pub name: u32, // interned utf16
}

/// sentinel in Node.parent: no links at all (vacant or pending-delete).
/// Real parent slots cannot reach u32::MAX (that would be a 4-billion-
/// record MFT), so the sentinel is unrepresentable as a real parent.
pub const NO_LINK: u32 = u32::MAX;

// tiny bitflags substitute to avoid the dependency for one byte of flags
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

bitflags_like! {
    pub struct NodeFlags: u8 {
        const IN_USE = 1;
        const IS_DIR = 2;
        const REPARSE = 4;
        const META_STALE = 8; // modify seen via usn; size/times not refreshed
        const EXTENSION = 16; // extension record (base != 0): not a path-bearing node
    }
}

/// Dense node: exactly 40 bytes. The first (usually only) directory link is
/// inlined; the overwhelming majority of files have exactly one link, so the
/// enum-with-Vec representation (~32 bytes of links overhead per node) was
/// the dominant memory waste at million-file scale. Rarely-used data moved
/// to sparse side tables on Index: reparse tags (almost no files are reparse
/// points), usn high-water overrides (almost no records are hot), and extra
/// hardlinks (almost no files are multi-linked).
#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub size: u64,
    pub created: i64,
    pub modified: i64,
    /// first link's parent slot, or NO_LINK when the record has no links
    pub parent: u32,
    /// first link's interned name (meaningless when parent == NO_LINK)
    pub name: u32,
    pub attrs: u32,
    pub sequence: u16, // 0 = slot never occupied / vacant
    pub flags: NodeFlags,
}

impl Default for Node {
    fn default() -> Self {
        Node {
            size: 0,
            created: 0,
            modified: 0,
            parent: NO_LINK,
            name: 0,
            attrs: 0,
            sequence: 0,
            flags: NodeFlags::default(),
        }
    }
}

/// A decoded journal/event input to the index. Construction from raw USN
/// bytes happens in the integration layer; this type is the contract boundary.
#[derive(Clone, Debug)]
pub struct IndexEvent {
    pub usn: i64,
    pub frn: u64,
    pub parent_frn: u64,
    /// file name exactly as carried by the event (the affected name)
    pub name: Vec<u16>,
    pub kind: EventKind,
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

/// Record-shaped data for cold scan upserts.
#[derive(Clone, Debug, Default)]
pub struct RecordData {
    pub is_dir: bool,
    pub attrs: u32,
    pub size: u64,
    pub created: i64,
    pub modified: i64,
    pub reparse_tag: u32,
    /// all (parent_frn, name, namespace) links found in $FILE_NAME attributes
    pub names: Vec<(u64, Vec<u16>, u8)>,
}

pub struct Index {
    nodes: Vec<Node>,
    pub names: Interner,
    /// scan-start usn: initial per-record watermark baseline during cold scan
    pub scan_start_usn: i64,
    /// hardlinks beyond the first, keyed by slot; only multi-linked files
    /// (a small minority on real volumes) cost anything here
    extra_links: std::collections::HashMap<u32, Box<[Link]>>,
    /// reparse tags, keyed by slot; only actual reparse points
    reparse_tags: std::collections::HashMap<u32, u32>,
    /// per-record journal high-water for records touched by post-scan
    /// events; absent = scan_start_usn baseline. Events with usn <= the
    /// effective high-water are stale replays of state already incorporated.
    usn_overrides: std::collections::HashMap<u32, i64>,
}

impl Index {
    pub fn new(scan_start_usn: i64) -> Self {
        Index {
            nodes: Vec::new(),
            names: Interner::default(),
            scan_start_usn,
            extra_links: std::collections::HashMap::new(),
            reparse_tags: std::collections::HashMap::new(),
            usn_overrides: std::collections::HashMap::new(),
        }
    }

    /// reparse tag for a slot (0 = not a reparse point)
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

    fn ensure_slot(&mut self, slot: usize) {
        if slot >= self.nodes.len() {
            self.nodes.resize(slot + 1, Node::default());
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.iter().filter(|n| n.flags.contains(NodeFlags::IN_USE)).count()
    }

    pub fn iter_nodes(&self) -> impl Iterator<Item = (usize, &Node)> {
        self.nodes.iter().enumerate()
    }

    /// total allocated slots (including vacant) — the density baseline
    pub fn slot_count(&self) -> usize {
        self.nodes.len()
    }

    /// extra hardlinks beyond the inline first, for the query fast path
    pub fn extra_links_of(&self, slot: usize) -> Option<&[Link]> {
        self.extra_links.get(&(slot as u32)).map(|b| &b[..])
    }

    /// read raw node fields for the scan fast path (no copying)
    pub fn nodes_slice(&self) -> &[Node] {
        &self.nodes
    }

    #[cfg(test)]
    pub fn nodes_mut_mark_dir(&mut self, slot: usize) {
        self.nodes[slot].flags.set(NodeFlags::IS_DIR, true);
    }

    /// Full FRN for a slot using its live sequence number; sequence 0 when
    /// the slot is vacant (callers treat that as a defect to surface).
    pub fn frn_of_slot(&self, slot: usize) -> u64 {
        match self.nodes.get(slot) {
            Some(n) => (slot as u64) | ((n.sequence as u64) << 48),
            None => slot as u64,
        }
    }

    /// Read-only node access for snapshot/export layers.
    pub fn node_at(&self, slot: usize) -> Option<&Node> {
        self.nodes.get(slot)
    }

    /// Validate a full frn against current occupancy.
    pub fn valid(&self, frn: u64) -> bool {
        let slot = frn_slot(frn);
        slot < self.nodes.len()
            && self.nodes[slot].sequence == frn_seq(frn)
            && self.nodes[slot].flags.contains(NodeFlags::IN_USE)
    }

    /// Cold scan upsert. Scan state is authoritative-as-of-read-time:
    /// overwrite unconditionally, set the replay baseline.
    pub fn upsert_record(&mut self, frn: u64, data: &RecordData) {
        let slot = frn_slot(frn);
        self.ensure_slot(slot);
        let seq = frn_seq(frn);
        let mut links: Vec<Link> = Vec::new();
        // dedupe namespaces: prefer win32/win32&dos names; keep a dos name
        // only when no win32-class name exists for that same parent
        let mut win32_parents = std::collections::HashSet::new();
        for (parent, _name, ns) in &data.names {
            if *ns == 1 || *ns == 3 || *ns == 0 {
                win32_parents.insert(frn_slot(*parent));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (parent, name, ns) in &data.names {
            let pslot = frn_slot(*parent);
            let is_win32class = *ns == 1 || *ns == 3 || *ns == 0;
            if !is_win32class && win32_parents.contains(&pslot) {
                continue; // shadowed 8.3 alias
            }
            let nid = self.names.intern(name);
            if seen.insert((pslot as u32, nid)) {
                links.push(Link {
                    parent: pslot as u32,
                    name: nid,
                });
            }
        }
        // scan state is authoritative: replace side-table entries wholesale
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
        node.size = data.size;
        node.created = data.created;
        node.modified = data.modified;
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

    /// clear every per-record trace of a slot: node + all side tables.
    /// Sequence number is preserved by callers that need it.
    fn clear_slot(&mut self, slot: usize) {
        self.nodes[slot] = Node::default();
        self.extra_links.remove(&(slot as u32));
        self.reparse_tags.remove(&(slot as u32));
    }

    fn add_link(&mut self, slot: usize, link: Link) {
        let node = &mut self.nodes[slot];
        if node.parent == NO_LINK {
            node.parent = link.parent;
            node.name = link.name;
            return;
        }
        if node.parent == link.parent && node.name == link.name {
            return; // duplicate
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
    }

    fn remove_link(&mut self, slot: usize, parent: u32, name: u32) {
        let node = &mut self.nodes[slot];
        if node.parent == NO_LINK {
            return;
        }
        let inline_matches = node.parent == parent && node.name == name;
        if inline_matches {
            // promote the first extra link into the inline slot, if any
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
            return;
        }
        // not the inline link: search extras
        if let Some(extra) = self.extra_links.get_mut(&(slot as u32)) {
            if extra.iter().any(|l| l.parent == parent && l.name == name) {
                let mut v = extra.to_vec();
                v.retain(|l| !(l.parent == parent && l.name == name));
                if v.is_empty() {
                    self.extra_links.remove(&(slot as u32));
                } else {
                    self.extra_links.insert(slot as u32, v.into_boxed_slice());
                }
            }
        }
    }

    /// Hot-path event application. Idempotent by construction:
    /// - events with usn <= the record's high-water are dropped as stale
    /// - create/rename use set-semantics (converge to event content)
    /// - every mutation validates the event's sequence against occupancy
    /// Returns false when the event was dropped as stale or sequence-invalid.
    pub fn apply_event(&mut self, ev: &IndexEvent) -> bool {
        let slot = frn_slot(ev.frn);
        let seq = frn_seq(ev.frn);
        self.ensure_slot(slot);
        if ev.usn <= self.last_usn_of(slot) {
            return false; // stale replay
        }
        let occupied = self.nodes[slot].flags.contains(NodeFlags::IN_USE);
        let seq_match = self.nodes[slot].sequence == seq;

        match ev.kind {
            EventKind::Create | EventKind::RenameNew | EventKind::HardlinkChange => {
                if occupied && !seq_match {
                    // slot reused: old occupant died without us seeing it
                    // (journal wrap or scan gap). Drop stale state, accept new.
                    self.clear_slot(slot);
                }
                self.nodes[slot].sequence = seq;
                self.nodes[slot].flags.set(NodeFlags::IN_USE, true);
                self.set_last_usn(slot, ev.usn);
                let nid = self.names.intern(&ev.name);
                let parent = frn_slot(ev.parent_frn) as u32;
                self.add_link(slot, Link { parent, name: nid });
            }
            EventKind::RenameOld => {
                if !occupied || !seq_match {
                    return false;
                }
                let nid = self.names.intern(&ev.name);
                let parent = frn_slot(ev.parent_frn) as u32;
                self.set_last_usn(slot, ev.usn);
                self.remove_link(slot, parent, nid);
                // a file with zero links is pending delete; keep the record
                // (delete event or reuse will retire it)
            }
            EventKind::Delete => {
                if !occupied || !seq_match {
                    return false;
                }
                // delete invalidates the record entirely; sequence and the
                // usn high-water survive so stale replays stay inert
                let seq_keep = self.nodes[slot].sequence;
                self.clear_slot(slot);
                self.nodes[slot].sequence = seq_keep;
                self.set_last_usn(slot, ev.usn);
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

    /// Materialize one full path for a link chain. Guards against cycles
    /// (corrupt replay or reparse confusion) with a depth cap; NTFS directory
    /// hardlinks do not exist, so real trees are acyclic.
    pub fn path_of(&self, slot: usize, link_idx: usize) -> Option<String> {
        let links = self.links_of(slot);
        let link = *links.get(link_idx).or(links.first())?;
        let mut components: Vec<u32> = vec![link.name];
        let mut cur = link.parent as usize;
        let mut depth = 0usize;
        loop {
            depth += 1;
            if depth > 1024 {
                return None; // cycle guard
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
                None => break,               // reached root (no parent link)
                Some(parent_link) => {
                    if parent_link.parent as usize == cur {
                        break; // self-parented root: contributes no name component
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(usn: i64, frn: u64, parent: u64, name: &str, kind: EventKind) -> IndexEvent {
        IndexEvent {
            usn,
            frn,
            parent_frn: parent,
            name: name.encode_utf16().collect(),
            kind,
        }
    }

    fn mkfrn(slot: u64, seq: u16) -> u64 {
        slot | ((seq as u64) << 48)
    }

    #[test]
    fn create_rename_delete_lifecycle() {
        let mut ix = Index::new(100);
        // root at slot 5 self-parented, as NTFS does
        let mut root = RecordData::default();
        root.is_dir = true;
        root.names = vec![(mkfrn(5, 5), vec![0x2e], 1)];
        ix.upsert_record(mkfrn(5, 5), &root);

        assert!(ix.apply_event(&ev(101, mkfrn(10, 1), mkfrn(5, 5), "a.txt", EventKind::Create)));
        assert!(ix.valid(mkfrn(10, 1)));
        assert_eq!(ix.path_of(10, 0).as_deref(), Some("\\a.txt"));

        // rename: old out, new in
        assert!(ix.apply_event(&ev(102, mkfrn(10, 1), mkfrn(5, 5), "a.txt", EventKind::RenameOld)));
        assert!(ix.apply_event(&ev(103, mkfrn(10, 1), mkfrn(5, 5), "b.txt", EventKind::RenameNew)));
        assert_eq!(ix.path_of(10, 0).as_deref(), Some("\\b.txt"));

        assert!(ix.apply_event(&ev(104, mkfrn(10, 1), mkfrn(5, 5), "b.txt", EventKind::Delete)));
        assert!(!ix.valid(mkfrn(10, 1)));
    }

    #[test]
    fn stale_replay_is_dropped() {
        let mut ix = Index::new(100);
        assert!(ix.apply_event(&ev(105, mkfrn(10, 1), mkfrn(5, 5), "a.txt", EventKind::Create)));
        // replaying earlier events must not regress state
        assert!(!ix.apply_event(&ev(101, mkfrn(10, 1), mkfrn(5, 5), "zzz.txt", EventKind::Create)));
        assert_eq!(ix.links_of(10).len(), 1);
    }

    #[test]
    fn sequence_reuse_does_not_crosswire() {
        let mut ix = Index::new(100);
        assert!(ix.apply_event(&ev(101, mkfrn(10, 1), mkfrn(5, 5), "old.txt", EventKind::Create)));
        // slot reused by a new file with seq 2, without us seeing seq-1 delete
        assert!(ix.apply_event(&ev(102, mkfrn(10, 2), mkfrn(5, 5), "new.txt", EventKind::Create)));
        // a stale delete for seq 1 must NOT kill the seq-2 occupant
        assert!(!ix.apply_event(&ev(103, mkfrn(10, 1), mkfrn(5, 5), "old.txt", EventKind::Delete)));
        assert!(ix.valid(mkfrn(10, 2)));
        assert!(!ix.valid(mkfrn(10, 1)));
    }

    #[test]
    fn hardlink_multi_parent() {
        let mut ix = Index::new(100);
        assert!(ix.apply_event(&ev(101, mkfrn(10, 1), mkfrn(5, 5), "one.txt", EventKind::Create)));
        assert!(ix.apply_event(&ev(102, mkfrn(10, 1), mkfrn(6, 1), "two.txt", EventKind::HardlinkChange)));
        let links = ix.links_of(10);
        assert_eq!(links.len(), 2);
        // removing one link leaves the other
        assert!(ix.apply_event(&ev(103, mkfrn(10, 1), mkfrn(5, 5), "one.txt", EventKind::RenameOld)));
        assert_eq!(ix.links_of(10).len(), 1);
        assert!(ix.valid(mkfrn(10, 1)));
    }

    #[test]
    fn dos83_alias_shadowed() {
        let mut ix = Index::new(0);
        let mut data = RecordData::default();
        let long: Vec<u16> = "LongFileName.txt".encode_utf16().collect();
        let short: Vec<u16> = "LONGFI~1.TXT".encode_utf16().collect();
        data.names = vec![
            (mkfrn(5, 5), long, 1), // win32
            (mkfrn(5, 5), short, 2), // dos alias of same file
        ];
        ix.upsert_record(mkfrn(10, 1), &data);
        let links = ix.links_of(10);
        assert_eq!(links.len(), 1);
        assert_eq!(ix.names.get_string(links[0].name), "LongFileName.txt");
    }
}
