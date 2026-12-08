//! Measures the per-item cost ratio between building a name bitset and
//! direct per-candidate comparison, to derive the crossover threshold
//! for `find_fast_with_path_filter`'s scan-input decision.
use anything_core::intern::Interner;
use std::time::Instant;

fn upcase(units: &[u16]) -> Vec<u16> {
    units.iter().map(|&u| if u >= 97 && u <= 122 { u - 32 } else { u }).collect()
}
fn contains_subslice(haystack: &[u16], needle: &[u16]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn main() {
    // Realistic filename population: mostly ASCII, lengths 8-30.
    let mut names = Interner::default();
    let n = 300_000usize;
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        let s = format!("some_file_name_{:06}.rs", i);
        ids.push(names.intern_str(&s));
    }
    let needle: Vec<u16> = "FILE".encode_utf16().collect();

    // Bitset path: scratch-reusing scan of every unique name.
    let t = Instant::now();
    let mut reps = 0u64;
    for _ in 0..20 {
        let bits = names.match_bitset(&upcase, true, &mut |uname: &[u16]| {
            contains_subslice(uname, &needle)
        });
        reps += bits.len() as u64;
    }
    let bitset_total = t.elapsed();
    let b_ns = bitset_total.as_nanos() as f64 / (20.0 * n as f64);

    // Direct path: per-candidate fresh write_units + upcase + compare.
    let t = Instant::now();
    let mut hits = 0u64;
    let rounds = 20;
    for _ in 0..rounds {
        for &id in &ids {
            let mut raw = Vec::new();
            names.write_units(id, &mut raw);
            let uname = upcase(&raw);
            if contains_subslice(&uname, &needle) {
                hits += 1;
            }
        }
    }
    let direct_total = t.elapsed();
    let d_ns = direct_total.as_nanos() as f64 / (rounds as f64 * n as f64);

    println!("unique names      : {}", n);
    println!("bitset per name   : {:.1} ns", b_ns);
    println!("direct per cand   : {:.1} ns", d_ns);
    println!("ratio B/D         : {:.3}", b_ns / d_ns);
    println!("sanity            : reps={} hits={}", reps, hits);
}
