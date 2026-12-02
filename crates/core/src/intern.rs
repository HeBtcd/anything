use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Interner for UTF-16 file names with ASCII compression, single-storage
/// open-addressed design.
///
/// Storage: one flat byte buffer. Names whose units are all < 128 (the
/// overwhelming majority on real dev volumes: build outputs, git objects,
/// source files) store as ONE byte per unit; other names store as UTF-16LE.
/// Measured on live C:: raw UTF-16 name bytes were the dominant remaining
/// memory cost after dedup (interner heap 172MB for 1.43M unique names);
/// this halves the dominant term.
///
/// spans: (byte_start, len_units | COMPRESSED_FLAG). Correctness never
/// depends on hash equality: probes compare actual decoded content.
#[derive(Default)]
pub struct Interner {
    buf: Vec<u8>,
    spans: Vec<(u32, u32)>,
    table: Vec<u32>, // u32::MAX = empty
    mask: usize,
    used: usize,
}

const EMPTY: u32 = u32::MAX;
const COMPRESSED: u32 = 1 << 31;

impl Interner {
    fn hash_of(units: &[u16]) -> u64 {
        let mut h = DefaultHasher::new();
        units.hash(&mut h);
        h.finish()
    }

    fn stored_eq(&self, id: u32, units: &[u16]) -> bool {
        let (s, lf) = self.spans[id as usize];
        let len = (lf & !COMPRESSED) as usize;
        if len != units.len() {
            return false;
        }
        let start = s as usize;
        if lf & COMPRESSED != 0 {
            // stored as single bytes; equal only if input is all-ascii too
            self.buf[start..start + len]
                .iter()
                .zip(units)
                .all(|(b, u)| *u < 128 && *b == *u as u8)
        } else {
            self.buf[start..start + len * 2]
                .chunks_exact(2)
                .zip(units)
                .all(|(bb, u)| u16::from_le_bytes([bb[0], bb[1]]) == *u)
        }
    }

    fn grow_if_needed(&mut self) {
        let cap = self.table.len();
        if cap > 0 && self.used * 10 < cap * 7 {
            return;
        }
        let newcap = if cap == 0 { 1024 } else { cap * 2 };
        let mut nt = vec![EMPTY; newcap];
        let mask = newcap - 1;
        for id in 0..self.spans.len() as u32 {
            let mut tmp = Vec::new();
            self.write_units(id, &mut tmp);
            let mut slot = (Self::hash_of(&tmp) as usize) & mask;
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
            if self.stored_eq(id, units) {
                return id;
            }
            slot = (slot + 1) & self.mask;
        }
        let id = self.spans.len() as u32;
        let start = self.buf.len() as u32;
        let ascii = units.iter().all(|u| *u < 128);
        let flag = if ascii {
            self.buf.extend(units.iter().map(|u| *u as u8));
            COMPRESSED
        } else {
            for u in units {
                self.buf.extend_from_slice(&u.to_le_bytes());
            }
            0
        };
        self.spans.push((start, units.len() as u32 | flag));
        self.table[slot] = id;
        self.used += 1;
        id
    }

    pub fn intern_str(&mut self, s: &str) -> u32 {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.intern(&units)
    }

    /// decode into caller-provided buffer (hot loops reuse it: zero alloc)
    pub fn write_units(&self, id: u32, out: &mut Vec<u16>) {
        out.clear();
        let (s, lf) = self.spans[id as usize];
        let len = (lf & !COMPRESSED) as usize;
        let start = s as usize;
        if lf & COMPRESSED != 0 {
            out.extend(self.buf[start..start + len].iter().map(|b| *b as u16));
        } else {
            out.extend(
                self.buf[start..start + len * 2]
                    .chunks_exact(2)
                    .map(|bb| u16::from_le_bytes([bb[0], bb[1]])),
            );
        }
    }

    pub fn eq_units(&self, id: u32, units: &[u16]) -> bool {
        self.stored_eq(id, units)
    }

    pub fn get_string(&self, id: u32) -> String {
        let mut tmp = Vec::new();
        self.write_units(id, &mut tmp);
        String::from_utf16_lossy(&tmp)
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn heap_bytes(&self) -> usize {
        self.buf.capacity() + self.spans.capacity() * 8 + self.table.capacity() * 4
    }

    /// Reclaim geometric-growth overcapacity after bulk loading (cold scan).
    pub fn shrink_to_fit(&mut self) {
        self.buf.shrink_to_fit();
        self.spans.shrink_to_fit();
    }

    /// Scan every unique name once, applying `pred` to its upcased form,
    /// returning a bitset (bit i = name id i matched). The scan is over
    /// contiguous compressed storage with a single reused decode buffer —
    /// this is the fast first phase of name queries: cost is proportional
    /// to unique names, not files, and allocation-free apart from the
    /// upcase fn's own behavior on the non-ascii minority.
    ///
    /// `ascii_upcase_identity`: caller guarantees the volume's upcase table
    /// folds a-z exactly to A-Z (verified once at scan time against the
    /// real table), licensing the inline ascii fast path.
    pub fn match_bitset(
        &self,
        upcase: &dyn Fn(&[u16]) -> Vec<u16>,
        ascii_fastpath: bool,
        pred: &dyn Fn(&[u16]) -> bool,
    ) -> Vec<u64> {
        let mut bits = vec![0u64; (self.spans.len() + 63) / 64];
        let mut scratch: Vec<u16> = Vec::with_capacity(64);
        for id in 0..self.spans.len() as u32 {
            let (s, lf) = self.spans[id as usize];
            let len = (lf & !COMPRESSED) as usize;
            let start = s as usize;
            let matched = if lf & COMPRESSED != 0 && ascii_fastpath {
                // ascii fast path: decode + fold bytewise, no table, no alloc
                scratch.clear();
                scratch.extend(
                    self.buf[start..start + len]
                        .iter()
                        .map(|b| (*b as u16).to_ascii_uppercase_u16()),
                );
                pred(&scratch)
            } else {
                self.write_units(id, &mut scratch);
                pred(&upcase(&scratch))
            };
            if matched {
                bits[(id / 64) as usize] |= 1u64 << (id % 64);
            }
        }
        bits
    }
}

trait AsciiUppercaseU16 {
    fn to_ascii_uppercase_u16(self) -> u16;
}
impl AsciiUppercaseU16 for u16 {
    fn to_ascii_uppercase_u16(self) -> u16 {
        if self >= 'a' as u16 && self <= 'z' as u16 {
            self - 32
        } else {
            self
        }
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
        let mut tmp = Vec::new();
        i.write_units(e, &mut tmp);
        assert!(tmp.is_empty());
        let again = i.intern(&[]);
        assert_eq!(e, again);
    }

    #[test]
    fn mixed_ascii_and_unicode_no_crosswire() {
        let mut i = Interner::default();
        // same length, ascii vs non-ascii must never dedupe together
        let a = i.intern_str("abc");
        let u_wide: Vec<u16> = vec![0x61, 0x62, 0x162]; // "ab" + s-cedilla-ish
        let b = i.intern(&u_wide);
        assert_ne!(a, b);
        assert!(i.eq_units(a, &[0x61, 0x62, 0x63]));
        assert!(!i.eq_units(a, &u_wide));
        assert!(i.eq_units(b, &u_wide));
    }
}
