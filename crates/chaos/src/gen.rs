use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Mkdir { dir: String },
    CreateFile { path: String, size: usize },
    Append { path: String, size: usize },
    Rename { from: String, to: String },
    CaseRename { path: String },
    Move { from: String, to_dir: String },
    Hardlink { existing: String, link: String },
    Delete { path: String },
    AtomicReplace { victim: String },
}

pub struct Rng64(u64);

impl Rng64 {
    pub fn new(seed: u64) -> Self {
        Rng64(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

#[derive(Default)]
pub struct ModelFs {
    files: Vec<String>,
    dirs: Vec<String>,
}

impl ModelFs {
    pub fn new() -> Self {
        ModelFs {
            files: vec![],
            dirs: vec![String::new()],
        }
    }
}

const NAMES: &[&str] = &[
    "alpha",
    "Beta",
    "GAMMA",
    "delta_1",
    "εpsilon",
    "file with space",
    "longfilenameproduction",
    "x",
    "README.TXT",
    "ünïcode",
];

pub fn generate(seed: u64, count: usize) -> Vec<Op> {
    let mut rng = Rng64::new(seed);
    let mut model = ModelFs::new();
    let mut ops = Vec::with_capacity(count);
    let mut counter = 0u64;

    let pick_name = |rng: &mut Rng64, counter: &mut u64| -> String {
        *counter += 1;
        if rng.below(3) == 0 {
            NAMES[rng.below(NAMES.len() as u64) as usize].to_string()
        } else {
            format!("f{}", rng.below(40))
        }
    };

    for _ in 0..count {
        let choice = rng.below(100);
        let op = match choice {
            0..=24 => {
                let dir = pick_dir(&mut rng, &model);
                let name = pick_name(&mut rng, &mut counter);
                let path = join(&dir, &format!("{}.dat", name));
                model.files.push(path.clone());
                Op::CreateFile {
                    path,
                    size: (rng.below(4096)) as usize,
                }
            }
            25..=34 => {
                if model.files.is_empty() {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let path = model.files[idx].clone();
                Op::Append {
                    path,
                    size: (rng.below(1024) + 1) as usize,
                }
            }
            35..=49 => {
                if model.files.is_empty() {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let from = model.files[idx].clone();
                let dir = parent_of(&from);
                let name = pick_name(&mut rng, &mut counter);
                let to = join(&dir, &format!("{}.dat", name));
                if to == from {
                    continue;
                }
                model.files.remove(idx);
                model.files.push(to.clone());
                Op::Rename { from, to }
            }
            50..=57 => {
                if model.files.is_empty() {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let path = model.files[idx].clone();
                Op::CaseRename { path }
            }
            58..=67 => {
                if model.files.is_empty() || model.dirs.len() < 2 {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let from = model.files[idx].clone();
                let to_dir = model.dirs[rng.below(model.dirs.len() as u64) as usize].clone();
                if parent_of(&from) == to_dir {
                    continue;
                }
                let fname = from.rsplit('\\').next().unwrap_or(&from).to_string();
                model.files.remove(idx);
                model.files.push(join(&to_dir, &fname));
                Op::Move { from, to_dir }
            }
            68..=74 => {
                if model.files.is_empty() {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let existing = model.files[idx].clone();
                let dir = pick_dir(&mut rng, &model);
                let name = pick_name(&mut rng, &mut counter);
                let link = join(&dir, &format!("{}.dat", name));
                model.files.push(link.clone());
                Op::Hardlink { existing, link }
            }
            75..=89 => {
                if model.files.len() < 4 {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let path = model.files.remove(idx);
                Op::Delete { path }
            }
            90..=96 => {
                if model.files.is_empty() {
                    continue;
                }
                let idx = rng.below(model.files.len() as u64) as usize;
                let victim = model.files[idx].clone();
                Op::AtomicReplace { victim }
            }
            _ => {
                let name = format!("d{}", rng.below(12));
                let parent = pick_dir(&mut rng, &model);
                let dir = join(&parent, &name);
                if !model.dirs.contains(&dir) {
                    model.dirs.push(dir.clone());
                    Op::Mkdir { dir }
                } else {
                    continue;
                }
            }
        };
        ops.push(op);
    }
    ops
}

fn pick_dir(rng: &mut Rng64, model: &ModelFs) -> String {
    model.dirs[rng.below(model.dirs.len() as u64) as usize].clone()
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{}\\{}", dir, name)
    }
}

fn parent_of(path: &str) -> String {
    match path.rfind('\\') {
        Some(i) => path[..i].to_string(),
        None => String::new(),
    }
}
