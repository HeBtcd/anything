use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct FoldedOutput {
    pub total_matches: usize,
    pub lines: Vec<String>,
    pub body_bytes: usize,
    pub header_only: bool,
}

fn line_cost(path: &str) -> usize {
    path.len() + 1
}

fn folded_line(dir: &str, n: usize) -> String {
    format!("{}\\ [{} matches, folded]", dir.trim_end_matches('\\'), n)
}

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
        let mut best: Option<(String, usize, usize)> = None;
        let mut counts: std::collections::BTreeMap<String, (usize, usize)> =
            std::collections::BTreeMap::new();
        for e in &entries {
            if let Entry::Path(p) = e {
                let comps: Vec<&str> = p.split('\\').collect();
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
                continue;
            }
            let better = match &best {
                None => true,
                Some((_, bc, bd)) => {
                    *count > *bc
                        || (*count == *bc
                            && (*depth > *bd || (*depth == *bd && dir < &best.as_ref().unwrap().0)))
                }
            };
            if better {
                best = Some((dir.clone(), *count, *depth));
            }
        }
        let Some((dir, _, _)) = best else {
            break;
        };
        let prefix = format!("{}\\", dir.trim_end_matches('\\'));
        let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
        let mut collapsed = 0usize;
        let mut inserted = false;
        for e in std::mem::take(&mut entries) {
            match &e {
                Entry::Path(p) if p.starts_with(&prefix) => {
                    collapsed += 1;
                    if !inserted {
                        out.push(Entry::Group {
                            dir: dir.clone(),
                            count: 0,
                        });
                        inserted = true;
                    }
                }
                _ => out.push(e),
            }
        }
        if collapsed == 0 {
            break;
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
