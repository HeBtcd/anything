use crate::index::EventKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemanticChange {
    Created { path_hint: String },
    Modified { path_hint: String },
    Deleted { path_hint: String },
    Renamed { from: String, to: String },
    Replaced { path_hint: String },
}

#[derive(Clone, Debug)]
pub struct SemanticEvent {
    pub change: SemanticChange,
    pub frn: u64,
    pub first_usn: i64,
    pub last_usn: i64,
}

#[derive(Clone, Debug)]
pub struct RawEvent {
    pub usn: i64,
    pub frn: u64,
    pub kind: EventKind,
    pub name: String,
    pub parent_path: String,
}

struct Acc {
    frn: u64,
    seq_key: u64,
    created: bool,
    modified: bool,
    deleted: bool,
    rename_from: Option<(String, String)>,
    cur_name: String,
    cur_parent: String,
    first_usn: i64,
    last_usn: i64,
}

fn full(parent: &str, name: &str) -> String {
    if parent.ends_with('\\') {
        format!("{}{}", parent, name)
    } else {
        format!("{}\\{}", parent, name)
    }
}

pub fn merge_events(events: &[RawEvent]) -> Vec<SemanticEvent> {
    use std::collections::HashMap;
    let mut order: Vec<u64> = vec![];
    let mut accs: HashMap<u64, Acc> = HashMap::new();

    for e in events {
        let key = e.frn;
        let acc = accs.entry(key).or_insert_with(|| {
            order.push(key);
            Acc {
                frn: e.frn,
                seq_key: key,
                created: false,
                modified: false,
                deleted: false,
                rename_from: None,
                cur_name: e.name.clone(),
                cur_parent: e.parent_path.clone(),
                first_usn: e.usn,
                last_usn: e.usn,
            }
        });
        acc.last_usn = e.usn;
        match e.kind {
            EventKind::Create => {
                acc.created = true;
                acc.deleted = false;
                acc.cur_name = e.name.clone();
                acc.cur_parent = e.parent_path.clone();
            }
            EventKind::Modify | EventKind::HardlinkChange => {
                acc.modified = true;
            }
            EventKind::Delete => {
                acc.deleted = true;
            }
            EventKind::RenameOld => {
                if acc.rename_from.is_none() {
                    acc.rename_from = Some((e.name.clone(), e.parent_path.clone()));
                }
            }
            EventKind::RenameNew => {
                acc.cur_name = e.name.clone();
                acc.cur_parent = e.parent_path.clone();
                acc.modified = true;
            }
        }
    }

    let mut out = vec![];
    for key in order {
        let acc = &accs[&key];
        let cur_path = full(&acc.cur_parent, &acc.cur_name);
        if acc.created && acc.deleted {
            continue;
        }
        let change = if let Some((from_name, from_parent)) = &acc.rename_from {
            let from = full(from_parent, from_name);
            if from != cur_path {
                if acc.deleted {
                    SemanticChange::Renamed {
                        from: from.clone(),
                        to: cur_path.clone(),
                    }
                } else {
                    SemanticChange::Renamed {
                        from: from.clone(),
                        to: cur_path.clone(),
                    }
                }
            } else if acc.created {
                SemanticChange::Created {
                    path_hint: cur_path.clone(),
                }
            } else if acc.deleted {
                SemanticChange::Deleted {
                    path_hint: cur_path.clone(),
                }
            } else {
                SemanticChange::Modified {
                    path_hint: cur_path.clone(),
                }
            }
        } else if acc.created {
            SemanticChange::Created {
                path_hint: cur_path.clone(),
            }
        } else if acc.deleted {
            SemanticChange::Deleted {
                path_hint: cur_path.clone(),
            }
        } else {
            SemanticChange::Modified {
                path_hint: cur_path.clone(),
            }
        };
        let change = if acc.deleted {
            match change {
                SemanticChange::Renamed { from, .. } if acc.created => {
                    SemanticChange::Deleted { path_hint: from }
                }
                SemanticChange::Renamed { to, .. } => SemanticChange::Deleted { path_hint: to },
                other => other,
            }
        } else {
            change
        };
        let _ = acc.seq_key;
        out.push(SemanticEvent {
            change,
            frn: acc.frn,
            first_usn: acc.first_usn,
            last_usn: acc.last_usn,
        });
    }
    out
}
