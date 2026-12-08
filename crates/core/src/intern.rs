use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Default)]
pub struct Interner {
    buf: Vec<u8>,
    spans: Vec<(u32, u32)>,
    table: Vec<u32>,
    mask: usize,
    used: usize,
    trigram_postings: std::collections::HashMap<u32, Vec<u32>>,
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
        self.index_trigrams(id, units);
        id
    }

    pub fn intern_str(&mut self, s: &str) -> u32 {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.intern(&units)
    }

    pub fn lookup(&self, units: &[u16]) -> Option<u32> {
        if self.table.is_empty() {
            return None;
        }
        let mut slot = (Self::hash_of(units) as usize) & self.mask;
        loop {
            let id = self.table[slot];
            if id == EMPTY {
                return None;
            }
            if self.stored_eq(id, units) {
                return Some(id);
            }
            slot = (slot + 1) & self.mask;
        }
    }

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

    /// Append the name as UTF-8 directly to `out`, with the same lossy
    /// semantics as `String::from_utf16_lossy`. Compressed ASCII names -
    /// the common case - are already valid UTF-8 bytes, so the conversion
    /// is one memcpy instead of a per-character decode.
    pub fn write_utf8_lossy(&self, id: u32, out: &mut Vec<u8>) {
        let (s, lf) = self.spans[id as usize];
        let len = (lf & !COMPRESSED) as usize;
        let start = s as usize;
        if lf & COMPRESSED != 0 {
            let bytes = &self.buf[start..start + len];
            if bytes.iter().all(|b| b.is_ascii()) {
                out.extend_from_slice(bytes);
                return;
            }
        }
        let mut units: Vec<u16> = Vec::with_capacity(len);
        self.write_units(id, &mut units);
        let mut tmp = [0u8; 4];
        for r in std::char::decode_utf16(units.iter().copied()) {
            let c = r.unwrap_or(char::REPLACEMENT_CHARACTER);
            out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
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
        let posting_bytes: usize = self
            .trigram_postings
            .values()
            .map(|postings| postings.capacity() * 4)
            .sum();
        self.buf.capacity()
            + self.spans.capacity() * 8
            + self.table.capacity() * 4
            + self.trigram_postings.capacity()
                * (std::mem::size_of::<u32>() + std::mem::size_of::<Vec<u32>>())
            + posting_bytes
    }

    pub fn shrink_to_fit(&mut self) {
        self.buf.shrink_to_fit();
        self.spans.shrink_to_fit();
        self.trigram_postings.shrink_to_fit();
        for postings in self.trigram_postings.values_mut() {
            postings.shrink_to_fit();
        }
    }

    fn ascii_search_unit(unit: u16) -> Option<u16> {
        if unit >= 128 {
            return None;
        }
        let byte = unit as u8;
        Some(if byte.is_ascii_lowercase() {
            (byte - 32) as u16
        } else {
            unit
        })
    }

    fn ascii_trigrams(units: &[u16]) -> Vec<u32> {
        if units.len() < 3 {
            return Vec::new();
        }
        let normalized: Vec<u16> = units
            .iter()
            .map(|&unit| Self::ascii_search_unit(unit).unwrap_or(u16::MAX))
            .collect();
        let mut trigrams = Vec::new();
        for window in normalized.windows(3) {
            if window.iter().all(|&unit| unit != u16::MAX) {
                trigrams.push(
                    ((window[0] as u32) << 16) | ((window[1] as u32) << 8) | window[2] as u32,
                );
            }
        }
        trigrams.sort_unstable();
        trigrams.dedup();
        trigrams
    }

    fn index_trigrams(&mut self, id: u32, units: &[u16]) {
        for trigram in Self::ascii_trigrams(units) {
            self.trigram_postings.entry(trigram).or_default().push(id);
        }
    }

    fn id_matches_ascii_needle(&self, id: u32, needle_up: &[u16], scratch: &mut Vec<u16>) -> bool {
        let (s, lf) = self.spans[id as usize];
        let len = (lf & !COMPRESSED) as usize;
        let start = s as usize;
        if lf & COMPRESSED != 0 {
            return Self::contains_ci_ascii(&self.buf[start..start + len], needle_up);
        }
        self.write_units(id, scratch);
        let n = needle_up.len();
        n <= scratch.len()
            && (0..=scratch.len() - n).any(|pos| {
                scratch[pos..pos + n]
                    .iter()
                    .zip(needle_up)
                    .all(|(unit, needle)| {
                        Self::ascii_search_unit(*unit).is_some_and(|up| up == *needle)
                    })
            })
    }

    fn contains_ci_ascii(hay: &[u8], needle_up: &[u16]) -> bool {
        if needle_up.is_empty() {
            return true;
        }
        if needle_up.len() > hay.len() {
            return false;
        }
        if !needle_up.iter().all(|u| *u < 128) {
            return false;
        }
        let nb: Vec<u8> = needle_up.iter().map(|u| *u as u8).collect();
        let a0 = nb[0];
        let a0lo = if a0.is_ascii_uppercase() { a0 + 32 } else { a0 };
        let mut pos = 0usize;
        let end = hay.len() - nb.len();
        while pos <= end {
            let mut found = false;
            while pos <= end {
                let b = hay[pos];
                if b == a0 || b == a0lo {
                    found = true;
                    break;
                }
                pos += 1;
            }
            if !found {
                return false;
            }
            let mut ok = true;
            for (k, &nbv) in nb.iter().enumerate().skip(1) {
                let hb = hay[pos + k];
                let hb_up = if hb.is_ascii_lowercase() { hb - 32 } else { hb };
                if hb_up != nbv {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
            pos += 1;
        }
        false
    }

    /// Exact number of candidates the rarest trigram of this needle would
    /// verify — the dominant cost of the postings scan path. Returns 0 when
    /// any trigram is absent (the query can match nothing). Returns None
    /// when trigram acceleration cannot apply — non-ASCII needle or shorter
    /// than three units — in which case the postings path degenerates to
    /// scanning every unique interned name.
    pub fn rarest_trigram_postings_len(&self, needle_up: &[u16]) -> Option<usize> {
        if !needle_up.iter().all(|u| *u < 128) {
            return None;
        }
        let trigrams = Self::ascii_trigrams(needle_up);
        if trigrams.is_empty() {
            return None;
        }
        let mut best: Option<usize> = None;
        for trigram in trigrams {
            match self.trigram_postings.get(&trigram) {
                None => return Some(0),
                Some(postings) => {
                    best = Some(best.map_or(postings.len(), |b| b.min(postings.len())));
                }
            }
        }
        best
    }

    pub fn match_bitset_ascii_needle(&self, needle_up: &[u16]) -> Option<Vec<u64>> {
        if !needle_up.iter().all(|u| *u < 128) {
            return None;
        }
        let n = self.spans.len() as u32;
        let words = (n as usize + 63) / 64;
        let trigrams = Self::ascii_trigrams(needle_up);
        if !trigrams.is_empty() {
            let mut candidates: Option<&[u32]> = None;
            for trigram in trigrams {
                let Some(postings) = self.trigram_postings.get(&trigram) else {
                    return Some(vec![0u64; words]);
                };
                if candidates.is_none_or(|current| postings.len() < current.len()) {
                    candidates = Some(postings);
                }
            }
            let candidates = candidates.unwrap_or(&[]);
            let mut bits = vec![0u64; words];
            let nthreads = std::thread::available_parallelism()
                .map(|t| t.get())
                .unwrap_or(1)
                .min(8);
            if nthreads > 1 && candidates.len() >= 10_000 {
                let chunk = candidates.len().div_ceil(nthreads);
                let mut partials = Vec::new();
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for chunk_index in 0..nthreads {
                        let start = chunk_index * chunk;
                        if start >= candidates.len() {
                            break;
                        }
                        let end = (start + chunk).min(candidates.len());
                        handles.push(scope.spawn(move || {
                            let mut part = vec![0u64; words];
                            let mut scratch = Vec::with_capacity(64);
                            for &id in &candidates[start..end] {
                                if self.id_matches_ascii_needle(id, needle_up, &mut scratch) {
                                    part[(id / 64) as usize] |= 1u64 << (id % 64);
                                }
                            }
                            part
                        }));
                    }
                    for handle in handles {
                        partials.push(handle.join().unwrap());
                    }
                });
                for part in &partials {
                    for (index, word) in part.iter().enumerate() {
                        bits[index] |= word;
                    }
                }
            } else {
                let mut scratch = Vec::with_capacity(64);
                for &id in candidates {
                    if self.id_matches_ascii_needle(id, needle_up, &mut scratch) {
                        bits[(id / 64) as usize] |= 1u64 << (id % 64);
                    }
                }
            }
            return Some(bits);
        }
        let nthreads = std::thread::available_parallelism()
            .map(|t| t.get())
            .unwrap_or(1)
            .min(8);
        if nthreads <= 1 || n < 100_000 {
            return Some(self.scan_ascii_needle_range(0, n, needle_up, words));
        }
        let chunk = n.div_ceil(nthreads as u32);
        let mut partials: Vec<Vec<u64>> = Vec::new();
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for t in 0..nthreads as u32 {
                let start = t * chunk;
                if start >= n {
                    break;
                }
                let end = (start + chunk).min(n);
                handles.push(
                    s.spawn(move || self.scan_ascii_needle_range(start, end, needle_up, words)),
                );
            }
            for h in handles {
                partials.push(h.join().unwrap());
            }
        });
        let mut bits = vec![0u64; words];
        for p in &partials {
            for (i, w) in p.iter().enumerate() {
                bits[i] |= w;
            }
        }
        Some(bits)
    }

    fn scan_ascii_needle_range(
        &self,
        start_id: u32,
        end_id: u32,
        needle_up: &[u16],
        words: usize,
    ) -> Vec<u64> {
        let mut bits = vec![0u64; words];
        let mut scratch: Vec<u16> = Vec::with_capacity(64);
        for id in start_id..end_id {
            let matched = self.id_matches_ascii_needle(id, needle_up, &mut scratch);
            if matched {
                bits[(id / 64) as usize] |= 1u64 << (id % 64);
            }
        }
        bits
    }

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
