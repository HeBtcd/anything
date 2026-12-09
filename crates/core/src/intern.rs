use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Default)]
pub struct Interner {
    buf: Vec<u8>,
    spans: Vec<(u32, u32)>,
    table: Vec<u32>,
    mask: usize,
    used: usize,
    /// Trigram postings in three lifecycle stages, because the index is
    /// built in bulk at scan time and then trickles:
    /// - before finalize: (trigram, id) pairs collect flat in `pending`
    /// - finalize sorts them once into CSR layout (`csr_keys` sorted
    ///   unique trigrams, `csr_offsets`/`csr_data` the flat postings)
    /// - post-finalize insertions go to the tiny `overflow` map
    /// The per-trigram Vec-of-Vecs layout this replaces cost ~40 bytes of
    /// overhead per distinct trigram plus doubling waste; CSR is one
    /// contiguous array and binary-searched keys.
    pending_trigrams: Vec<(u32, u32)>,
    csr_keys: Vec<u32>,
    csr_offsets: Vec<u32>,
    /// Delta-varint compressed postings: ids are strictly ascending inside
    /// each run (the finalize sort is by (trigram, id)), so the first entry
    /// is the id itself and every following entry the gap to its
    /// predecessor, 7 bits per byte with the top bit continuing. Trigram
    /// postings are the interner's dominant memory — four bytes per id
    /// uncompressed — while clustered dense slots gap small, so most ids
    /// cost one or two bytes here. Mutation is unaffected by construction:
    /// post-finalize insertions never touch CSR, they go to `overflow`.
    csr_data: Vec<u8>,
    /// Posting count per run: length queries (the scan-strategy cost
    /// estimator) must not pay a decode to learn how long a run is.
    csr_counts: Vec<u32>,
    csr_built: bool,
    overflow: std::collections::HashMap<u32, Vec<u32>>,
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
        if self.buf.len() + units.len() * 2 + 1 > self.buf.capacity() {
            let need = units.len() * 2 + 1;
            self.buf
                .reserve_exact(need.max(self.buf.len() / 8).max(1024));
        }
        if self.spans.len() == self.spans.capacity() {
            self.spans
                .reserve_exact((self.spans.len() / 8).max(256));
        }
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
        let overflow_bytes: usize = self
            .overflow
            .values()
            .map(|postings| postings.capacity() * 4)
            .sum();
        self.buf.capacity()
            + self.spans.capacity() * 8
            + self.table.capacity() * 4
            + self.csr_keys.capacity() * 4
            + self.csr_offsets.capacity() * 4
            + self.csr_data.capacity()
            + self.csr_counts.capacity() * 4
            + self.pending_trigrams.capacity() * 8
            + overflow_bytes
    }

    /// Interner memory decomposition: name bytes, span metadata, hash
    /// table, and the trigram postings index (CSR plus overflow). Exists so
    /// compression targets the real whale rather than the visible total.
    pub fn memory_breakdown(&self) -> Vec<(&'static str, usize)> {
        let overflow_bytes: usize = self
            .overflow
            .values()
            .map(|postings| postings.capacity() * 4)
            .sum();
        vec![
            ("buf", self.buf.capacity()),
            ("spans", self.spans.capacity() * 8),
            ("table", self.table.capacity() * 4),
            ("csr_keys", self.csr_keys.capacity() * 4),
            ("csr_offsets", self.csr_offsets.capacity() * 4),
            ("csr_data", self.csr_data.capacity()),
            ("csr_counts", self.csr_counts.capacity() * 4),
            ("overflow", overflow_bytes),
        ]
    }

    pub fn shrink_to_fit(&mut self) {
        self.buf.shrink_to_fit();
        self.spans.shrink_to_fit();
        self.pending_trigrams.shrink_to_fit();
        self.csr_keys.shrink_to_fit();
        self.csr_offsets.shrink_to_fit();
        self.csr_data.shrink_to_fit();
        self.csr_counts.shrink_to_fit();
        self.overflow.shrink_to_fit();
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
        if self.csr_built {
            for trigram in Self::ascii_trigrams(units) {
                self.overflow.entry(trigram).or_default().push(id);
            }
        } else {
            for trigram in Self::ascii_trigrams(units) {
                self.pending_trigrams.push((trigram, id));
            }
        }
    }

    fn write_varint(out: &mut Vec<u8>, mut v: u32) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    /// Decode one compressed run into ascending ids. Runs are short for the
    /// rare trigrams that steer queries, and the verification walk pays this
    /// once per query — not per candidate — so the decode is not the hot
    /// cost it may appear.
    fn decode_run(bytes: &[u8], count: usize) -> Vec<u32> {
        let mut out = Vec::with_capacity(count);
        let mut pos = 0usize;
        let mut acc = 0u32;
        while out.len() < count && pos < bytes.len() {
            let mut shift = 0u32;
            let mut v = 0u32;
            loop {
                let b = bytes[pos];
                pos += 1;
                v |= ((b & 0x7f) as u32) << shift;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            acc = acc.wrapping_add(v);
            out.push(acc);
        }
        out
    }

    fn encode_run_push(out: &mut Vec<u8>, acc: &mut u32, id: u32) {
        Self::write_varint(out, id.wrapping_sub(*acc));
        *acc = id;
    }

    /// Build the CSR postings layout once, after bulk ingestion. Pairs are
    /// sorted by trigram, so each trigram's postings occupy one contiguous
    /// run of `csr_data`; `csr_offsets` marks run boundaries and `csr_keys`
    /// the sorted unique trigrams. Idempotent and cheap when nothing new
    /// arrived.
    pub fn finalize_trigrams(&mut self) {
        if self.pending_trigrams.is_empty() && self.overflow.is_empty() {
            self.csr_built = true;
            return;
        }
        // First finalize (scan ingestion): everything is in pending, CSR is
        // empty. Sorting in place and extracting ids in one pass avoids the
        // copy-merge path's triple allocation — measured peak cost of the
        // general path at million-name scale is ~2x the postings data in
        // simultaneous allocations.
        if self.csr_data.is_empty() && self.overflow.is_empty() {
            self.pending_trigrams.sort_unstable();
            self.csr_data.reserve(self.pending_trigrams.len());
            self.csr_offsets.push(0);
            let mut last: Option<u32> = None;
            let mut acc = 0u32;
            let mut run_len = 0u32;
            for &(tri, id) in &self.pending_trigrams {
                if last != Some(tri) {
                    if last.is_some() {
                        self.csr_offsets.push(self.csr_data.len() as u32);
                        self.csr_counts.push(run_len);
                    }
                    self.csr_keys.push(tri);
                    last = Some(tri);
                    acc = 0;
                    run_len = 0;
                }
                Self::encode_run_push(&mut self.csr_data, &mut acc, id);
                run_len += 1;
            }
            self.csr_offsets.push(self.csr_data.len() as u32);
            self.csr_counts.push(run_len);
            debug_assert_eq!(self.csr_offsets.len(), self.csr_keys.len() + 1);
            debug_assert_eq!(self.csr_counts.len(), self.csr_keys.len());
            self.pending_trigrams = Vec::new();
            self.csr_built = true;
            return;
        }
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(
            self.csr_data.len()
                + self.pending_trigrams.len()
                + self.overflow.values().map(|v| v.len()).sum::<usize>(),
        );
        for (i, &tri) in self.csr_keys.iter().enumerate() {
            let start = self.csr_offsets[i] as usize;
            let end = self.csr_offsets[i + 1] as usize;
            for id in Self::decode_run(&self.csr_data[start..end], self.csr_counts[i] as usize) {
                pairs.push((tri, id));
            }
        }
        pairs.append(&mut self.pending_trigrams);
        for (&tri, ids) in self.overflow.iter() {
            for &id in ids {
                pairs.push((tri, id));
            }
        }
        self.overflow.clear();
        pairs.sort_unstable();
        self.csr_keys.clear();
        self.csr_offsets.clear();
        self.csr_data.clear();
        self.csr_counts.clear();
        self.csr_keys.reserve(pairs.len() / 4);
        self.csr_offsets.reserve(pairs.len() / 4 + 1);
        self.csr_data.reserve(pairs.len() * 2);
        // offsets has keys.len()+1 entries: run i spans
        // [offsets[i], offsets[i+1]). Push the end offset of each run as
        // its trigram closes, starting from an implicit zero.
        self.csr_offsets.push(0);
        let mut last: Option<u32> = None;
        let mut acc = 0u32;
        let mut run_len = 0u32;
        for (tri, id) in pairs {
            if last != Some(tri) {
                if last.is_some() {
                    self.csr_offsets.push(self.csr_data.len() as u32);
                    self.csr_counts.push(run_len);
                }
                self.csr_keys.push(tri);
                last = Some(tri);
                acc = 0;
                run_len = 0;
            }
            Self::encode_run_push(&mut self.csr_data, &mut acc, id);
            run_len += 1;
        }
        self.csr_offsets.push(self.csr_data.len() as u32);
        self.csr_counts.push(run_len);
        debug_assert_eq!(self.csr_offsets.len(), self.csr_keys.len() + 1);
        debug_assert_eq!(self.csr_counts.len(), self.csr_keys.len());
        self.csr_built = true;
    }

    /// Zero-copy postings access: CSR runs and overflow lists are both
    /// contiguous, so the common cases borrow. Only a trigram present in
    /// both (inserted before AND after finalize) concatenates.
    fn postings_slice(&self, trigram: u32) -> Option<std::borrow::Cow<'_, [u32]>> {
        // Pre-finalize state: pairs sit unsorted in `pending`, so a lookup
        // is a linear scan. Production never queries there (scan_volume
        // finalizes before serving), but correctness must not depend on
        // finalization having run — tests build indexes without scanning.
        if !self.csr_built {
            let mut out: Vec<u32> = self
                .pending_trigrams
                .iter()
                .filter(|&(tri, _)| *tri == trigram)
                .map(|&(_, id)| id)
                .collect();
            if let Some(list) = self.overflow.get(&trigram) {
                out.extend_from_slice(list);
            }
            return if out.is_empty() {
                None
            } else {
                Some(std::borrow::Cow::Owned(out))
            };
        }
        let csr_run = self
            .csr_keys
            .binary_search(&trigram)
            .ok()
            .map(|i| {
                let start = self.csr_offsets[i] as usize;
                let end = self.csr_offsets[i + 1] as usize;
                Self::decode_run(&self.csr_data[start..end], self.csr_counts[i] as usize)
            });
        let ov = self.overflow.get(&trigram);
        match (csr_run, ov) {
            (None, None) => None,
            (Some(run), None) => Some(std::borrow::Cow::Owned(run)),
            (None, Some(list)) => Some(std::borrow::Cow::Borrowed(list.as_slice())),
            (Some(run), Some(list)) => {
                let mut merged = Vec::with_capacity(run.len() + list.len());
                merged.extend_from_slice(&run);
                merged.extend_from_slice(list);
                Some(std::borrow::Cow::Owned(merged))
            }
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
            // Length only: the CSR run answers from its stored count — no
            // decode — and only the overflow tail needs a lookup.
            if self.csr_built {
                let mut len = match self.csr_keys.binary_search(&trigram) {
                    Ok(i) => self.csr_counts[i] as usize,
                    Err(_) => 0,
                };
                if let Some(list) = self.overflow.get(&trigram) {
                    len += list.len();
                }
                if len == 0 {
                    return Some(0);
                }
                best = Some(best.map_or(len, |b| b.min(len)));
                continue;
            }
            match self.postings_slice(trigram) {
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
            let mut candidates: Option<std::borrow::Cow<'_, [u32]>> = None;
            for trigram in trigrams {
                let Some(postings) = self.postings_slice(trigram) else {
                    return Some(vec![0u64; words]);
                };
                if candidates
                    .as_ref()
                    .is_none_or(|current| postings.len() < current.len())
                {
                    candidates = Some(postings);
                }
            }
            let candidates = candidates.unwrap_or(std::borrow::Cow::Borrowed(&[]));
            let candidates: &[u32] = &candidates;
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
