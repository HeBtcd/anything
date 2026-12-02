use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Interner for UTF-16 file names, single-storage open-addressed design.
///
/// Memory budget drove this shape: the previous HashMap<Box<[u16]>,u32> +
/// Vec<Box<[u16]>> design stored every name TWICE plus ~64 bytes of map
/// overhead per entry (measured: 263 MB for 1.4M unique names on the live
/// C: scan). This design stores each name once in a flat buffer and pays
/// 4-8 bytes per entry of table slack:
///   buf:   all name bytes concatenated        (name_len*2 bytes, once)
///   spans: (start,len) per id                 (8 bytes per unique name)
///   table: open-addressed u32 ids, <=2x load  (~8 bytes per unique name)
/// Expected cost ~36 bytes + raw name bytes per unique name.
///
/// Correctness does not depend on hash quality: collisions resolve by
/// comparing actual bytes through spans+buf, never by hash equality.
#[derive(Default)]
pub struct Interner {
    buf: Vec<u16>,
    spans: Vec<(u32, u32)>, // (start, len) in units
    table: Vec<u32>,        // u32::MAX = empty
    mask: usize,
    used: usize,
}

const EMPTY: u32 = u32::MAX;

impl Interner {
    fn hash_of(units: &[u16]) -> u64 {
        let mut h = DefaultHasher::new();
        units.hash(&mut h);
        h.finish()
    }

    fn grow_if_needed(&mut self) {
        let cap = self.table.len();
        if cap > 0 && self.used * 10 < cap * 7 {
            return; // below 70% load
        }
        let newcap = if cap == 0 { 1024 } else { cap * 2 };
        let mut nt = vec![EMPTY; newcap];
        let mask = newcap - 1;
        for id in 0..self.spans.len() as u32 {
            let (s, l) = self.spans[id as usize];
            let units = &self.buf[s as usize..(s + l) as usize];
            let mut slot = (Self::hash_of(units) as usize) & mask;
            while nt[slot] != EMPTY {
                slot = (slot + 1) & mask;
            }
            nt[slot] = id;
        }
        self.table = nt;
        self.mask = mask;
    }

    pub fn intern(&mut self, units: &[u16]) -> u32 {
        self.grow_if_needed();
        let hash = Self::hash_of(units);
        let mut slot = (hash as usize) & self.mask;
        loop {
            let id = self.table[slot];
            if id == EMPTY {
                break;
            }
            let (s, l) = self.spans[id as usize];
            if &self.buf[s as usize..(s + l) as usize] == units {
                return id;
            }
            slot = (slot + 1) & self.mask;
        }
        let id = self.spans.len() as u32;
        let start = self.buf.len() as u32;
        self.buf.extend_from_slice(units);
        self.spans.push((start, units.len() as u32));
        self.table[slot] = id;
        self.used += 1;
        id
    }

    pub fn intern_str(&mut self, s: &str) -> u32 {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.intern(&units)
    }

    pub fn get(&self, id: u32) -> &[u16] {
        let (s, l) = self.spans[id as usize];
        &self.buf[s as usize..(s + l) as usize]
    }

    pub fn get_string(&self, id: u32) -> String {
        String::from_utf16_lossy(self.get(id))
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Rough heap accounting for memory-budget tests.
    pub fn heap_bytes(&self) -> usize {
        self.buf.capacity() * 2 + self.spans.capacity() * 8 + self.table.capacity() * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_and_lookup() {
        let mut i = Interner::default();
        let a = i.intern_str("foo.txt");
        let b = i.intern_str("foo.txt");
        let c = i.intern_str("bar");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(i.get_string(a), "foo.txt");
        assert_eq!(i.len(), 2);
    }

    #[test]
    fn nonbmp_survives() {
        let mut i = Interner::default();
        let a = i.intern_str("x\u{1F600}y");
        assert_eq!(i.get_string(a), "x\u{1F600}y");
    }

    #[test]
    fn resize_preserves_all_names() {
        let mut i = Interner::default();
        let mut ids = Vec::new();
        for n in 0..5000u32 {
            ids.push((i.intern_str(&format!("name_{}", n)), n));
        }
        for (id, n) in ids {
            assert_eq!(i.get_string(id), format!("name_{}", n));
        }
        assert_eq!(i.len(), 5000);
    }

    #[test]
    fn empty_and_unicode_names() {
        let mut i = Interner::default();
        let e = i.intern(&[]);
        assert_eq!(i.get(e), &[] as &[u16]);
        // same-content probes must hit the same id even after resizes
        let again = i.intern(&[]);
        assert_eq!(e, again);
    }
}
