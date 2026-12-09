//! Regression: the CSR trigram layout must answer exactly what the
//! brute-force scan answers. The first CSR build shipped with misaligned
//! run offsets and selective queries returned zero hits while the
//! synthetic bench still passed.

use anything_core::intern::Interner;

fn up16(s: &str) -> Vec<u16> {
    s.to_uppercase().encode_utf16().collect()
}

#[test]
fn csr_postings_match_bruteforce() {
    let mut ix = Interner::default();
    let corpus = [
        "cargo.toml", "Cargo.lock", "CARGO.toml.bak", "kernel32.dll", "KERNEL32.exe",
        "lib.rs", "main.rs", "needle.txt", "aaaa", "aAaA", "xyz", "no_match_here.bin",
        "cargocult", "decargonize",
    ];
    for name in corpus {
        let units: Vec<u16> = name.encode_utf16().collect();
        ix.intern(&units);
    }
    ix.finalize_trigrams();
    for needle in ["cargo", "KERNEL32", "aaa", "zzznope"] {
        let n = up16(needle);
        // brute force: which interned names contain the needle case-insensitively
        let mut expected = 0usize;
        for name in corpus {
            if name.to_uppercase().contains(&needle.to_uppercase()) {
                expected += 1;
            }
        }
        let rarest = ix.rarest_trigram_postings_len(&n).unwrap_or(usize::MAX);
        // rarest candidate count must be >= expected (candidates are a superset)
        assert!(
            rarest >= expected || expected == 0,
            "needle {needle}: rarest {rarest} < expected {expected}"
        );
        if expected == 0 {
            continue;
        }
        // bitset path: every expected name id must be flagged
        let bits = ix.match_bitset_ascii_needle(&n).expect("ascii needle");
        for name in corpus {
            let upper = name.to_uppercase();
            let units: Vec<u16> = name.encode_utf16().collect();
            let id = ix.lookup(&units).expect("interned");
            let flagged = (bits[(id / 64) as usize] >> (id % 64)) & 1 == 1;
            assert_eq!(flagged, upper.contains(&needle.to_uppercase()),
                "needle {needle} name {name}");
        }
    }
}
