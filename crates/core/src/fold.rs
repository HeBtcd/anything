//! Deterministic subtree folding for byte/token-budgeted output.
//!
//! Contract (falsifiable, property-tested below):
//! - count conservation: explicit lines + folded-line counts always sum to
//!   total_matches, unless even the minimal rendering exceeds budget, in
//!   which case only the machine header is emitted (total still exact)
//! - determinism: same input -> same output, no hashmap iteration order
//! - never blind alphabetical truncation: collapsing is density-driven

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct FoldedOutput {
    pub total_matches: usize,
    pub lines: Vec<String>,
    /// exact bytes of the rendered body (lines joined with \n)
    pub body_bytes: usize,
    /// true when nothing but the header fit the budget
    pub header_only: bool,
}

/// A match to render: full path string. Cost approximated as UTF-8 len + 1.
fn line_cost(path: &str) -> usize {
    path.len() + 1
}

/// Folded marker format: `dir\ [N matches, folded]`
fn folded_line(dir: &str, n: usize) -> String {
    format!("{}\\ [{} matches, folded]", dir.trim_end_matches('\\'), n)
}

/// Collapse state: paths are component-split. We iteratively collapse the
/// directory prefix covering the most unfolded matches (ties: deeper first,
/// then lexicographic) until the rendering fits `budget` or nothing more can
/// collapse.
pub fn fold(paths: &[String], budget: usize) -> FoldedOutput {
    let total = paths.len();
    let total_cost: usize = paths.iter().map(|p| line_cost(p)).sum();
    if total_cost <= budget {
        return FoldedOutput {
            total_matches: total,
            lines: paths.to_vec(),
            body_bytes: total_cost,
            header_only: false,
        };
    }

    // working set: each entry is either an explicit path or a collapsed group
    #[derive(Clone)]
    enum Entry {
        Path(String),
        Group { dir: String, count: usize },
    }
    let mut entries: Vec<Entry> = paths.iter().cloned().map(Entry::Path).collect();

    fn render_cost(entries: &[Entry]) -> usize {
        entries
            .iter()
            .map(|e| match e {
                Entry::Path(p) => line_cost(p),
                Entry::Group { dir, count } => folded_line(dir, *count).len() + 1,
            })
            .sum()
    }

    loop {
        if render_cost(&entries) <= budget {
            break;
        }
        // count unfolded explicit matches per directory prefix
        let mut best: Option<(String, usize, usize)> = None; // (dir, count, depth)
        let mut counts: std::collections::BTreeMap<String, (usize, usize)> =
            std::collections::BTreeMap::new();
        for e in &entries {
            if let Entry::Path(p) = e {
                let comps: Vec<&str> = p.split('\\').collect();
                // prefixes: progressively shorter dir paths (at least 2 comps:
                // leading empty + first dir), never the full path itself
                for end in (2..comps.len()).rev() {
                    let dir = comps[..end].join("\\");
                    let depth = end;
                    let ent = counts.entry(dir).or_insert((0, depth));
                    ent.0 += 1;
                }
            }
        }
        for (dir, (count, depth)) in &counts {
            if *count < 2 {
                continue; // collapsing a single match saves nothing
            }
            let better = match &best {
                None => true,
                Some((_, bc, bd)) => {
                    *count > *bc
                        || (*count == *bc && (*depth > *bd || (*depth == *bd && dir < &best.as_ref().unwrap().0)))
                }
            };
            if better {
                best = Some((dir.clone(), *count, *depth));
            }
        }
        let Some((dir, _, _)) = best else {
            break; // nothing collapsible left
        };
        // collapse all explicit paths under dir into one group, preserving order
        let prefix = format!("{}\\", dir.trim_end_matches('\\'));
        let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
        let mut collapsed = 0usize;
        let mut inserted = false;
        for e in std::mem::take(&mut entries) {
            match &e {
                Entry::Path(p) if p.starts_with(&prefix) => {
                    collapsed += 1;
                    if !inserted {
                        // group rendered at first occurrence position
                        out.push(Entry::Group {
                            dir: dir.clone(),
                            count: 0, // fixed below
                        });
                        inserted = true;
                    }
                }
                _ => out.push(e),
            }
        }
        if collapsed == 0 {
            break; // defensive: no progress possible
        }
        for e in out.iter_mut() {
            if let Entry::Group { dir: d, count } = e {
                if *d == dir {
                    *count = collapsed;
                }
            }
        }
        entries = out;
    }

    let cost = render_cost(&entries);
    if cost > budget {
        // even minimal rendering overflows: header-only, counts stay exact
        return FoldedOutput {
            total_matches: total,
            lines: vec![],
            body_bytes: 0,
            header_only: true,
        };
    }
    let lines: Vec<String> = entries
        .iter()
        .map(|e| match e {
            Entry::Path(p) => p.clone(),
            Entry::Group { dir, count } => folded_line(dir, *count),
        })
        .collect();
    FoldedOutput {
        total_matches: total,
        lines,
        body_bytes: cost,
        header_only: false,
    }
}

/// exact conservation check used by tests: parse folded markers back out
pub fn conserved_count(out: &FoldedOutput) -> usize {
    let mut n = 0usize;
    for line in &out.lines {
        if let Some(start) = line.rfind('[') {
            if line.ends_with("matches, folded]") {
                let num: usize = line[start + 1..line.len() - " matches, folded]".len()]
                    .trim()
                    .parse()
                    .expect("folded count parses");
                n += num;
                continue;
            }
        }
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn paths(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn under_budget_is_identity() {
        let p = paths(&["\\a\\x.txt", "\\a\\y.txt"]);
        let out = fold(&p, 10_000);
        assert_eq!(out.lines, p);
        assert_eq!(out.total_matches, 2);
        assert!(!out.header_only);
    }

    #[test]
    fn folding_conserves_count() {
        let mut p = vec![];
        for i in 0..50 {
            p.push(format!("\\proj\\src\\file{}.rs", i));
        }
        for i in 0..5 {
            p.push(format!("\\other\\f{}.txt", i));
        }
        let out = fold(&p, 300);
        assert_eq!(conserved_count(&out), 55);
        assert_eq!(out.total_matches, 55);
        assert!(out.body_bytes <= 300 || out.header_only);
    }

    #[test]
    fn deterministic() {
        let p: Vec<String> = (0..100).map(|i| format!("\\d{}\\f{}", i % 7, i)).collect();
        assert_eq!(fold(&p, 200).lines, fold(&p, 200).lines);
    }

    #[test]
    fn tiny_budget_goes_header_only_not_blind_truncation() {
        let p = paths(&["\\very\\long\\path\\alpha.txt", "\\very\\long\\path\\beta.txt"]);
        let out = fold(&p, 5);
        assert!(out.header_only);
        assert_eq!(out.total_matches, 2);
        assert!(out.lines.is_empty());
    }

    proptest! {
        #[test]
        fn conservation_holds_for_random_inputs(
            seed in 0u64..1000,
            budget in 0usize..2000,
        ) {
            // deterministic pseudo-random tree from seed, no external rng dep
            let mut state = seed.wrapping_add(1);
            let mut rng = move || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (state >> 33) as usize
            };
            let n = rng() % 200;
            let mut p = vec![];
            for i in 0..n {
                let depth = 1 + rng() % 4;
                let mut path = String::new();
                for d in 0..depth {
                    path.push('\\');
                    path.push_str(&format!("d{}", (rng() + d) % 5));
                }
                path.push_str(&format!("\\f{}.txt", i));
                p.push(path);
            }
            p.sort();
            let out = fold(&p, budget);
            if !out.header_only {
                prop_assert_eq!(conserved_count(&out), out.total_matches);
                prop_assert!(out.body_bytes <= budget, "body {} > budget {}", out.body_bytes, budget);
            }
            prop_assert_eq!(out.total_matches, n);
        }
    }
}
