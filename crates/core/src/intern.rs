use std::collections::HashMap;

/// Interner for UTF-16 file names. NTFS names are UTF-16 code unit sequences;
/// we never go through UTF-8 internally because upcasing must be table-driven
/// and lossy conversion would corrupt comparison. Interning dedupes the heavy
/// repetition in real volumes (dir names, extensions-in-names, build outputs),
/// which is a large fraction of the memory budget at million-file scale.
#[derive(Default)]
pub struct Interner {
    map: HashMap<Box<[u16]>, u32>,
    vec: Vec<Box<[u16]>>,
}

impl Interner {
    pub fn intern(&mut self, units: &[u16]) -> u32 {
        if let Some(id) = self.map.get(units) {
            return *id;
        }
        let id = self.vec.len() as u32;
        let b: Box<[u16]> = units.into();
        self.vec.push(b.clone());
        self.map.insert(b, id);
        id
    }

    pub fn intern_str(&mut self, s: &str) -> u32 {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.intern(&units)
    }

    pub fn get(&self, id: u32) -> &[u16] {
        &self.vec[id as usize]
    }

    pub fn get_string(&self, id: u32) -> String {
        String::from_utf16_lossy(&self.vec[id as usize])
    }

    pub fn len(&self) -> usize {
        self.vec.len()
    }

    /// Rough heap accounting for memory-budget tests.
    pub fn heap_bytes(&self) -> usize {
        self.vec.iter().map(|b| b.len() * 2 + 16).sum::<usize>()
            + self.map.capacity() * 48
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
}
