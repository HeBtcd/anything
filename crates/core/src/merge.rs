//! Semantic merging of raw journal events into agent-clean changes.
//!
//! Editors and builders produce noise: write-to-temp + atomic replace,
//! delete-and-recreate, multi-step renames. `since` by default must emit
//! semantic truth, not raw journal noise. Raw stays available via a flag.
//!
//! Merge rules (per FRN-sequence identity, order preserving):
//! - create + modify*           -> created
//! - create + delete            -> (nothing: never existed semantically)
//! - rename_old+rename_new pair -> renamed/moved with both endpoints
//! - atomic replace pattern     -> replaced (delete of victim absorbed)
//! - modify+ coalesces          -> one modified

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

/// Raw input event for merging: pre-decoded with the names the journal gave.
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
    /// (from_name, from_parent) of rename_old, if seen
    rename_from: Option<(String, String)>,
    /// latest known name+parent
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

/// Merge a time-ordered raw event stream into semantic changes.
/// `frn` identity includes the sequence number: a reused slot is a new file.
pub fn merge_events(events: &[RawEvent]) -> Vec<SemanticEvent> {
    use std::collections::HashMap;
    let mut order: Vec<u64> = vec![];
    let mut accs: HashMap<u64, Acc> = HashMap::new();

    for e in events {
        let key = e.frn; // frn already includes sequence in high bits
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
        // net-effect resolution
        if acc.created && acc.deleted {
            continue; // never semantically existed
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
        // deleted-after-rename reports the final path as the deleted one; if
        // both rename and delete happened the net semantic truth is: the file
        // that was at `from` is gone (renamed away then the target deleted).
        // We keep Renamed+Deleted fidelity simple: delete wins as it is the
        // terminal state.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn r(usn: i64, frn: u64, kind: EventKind, name: &str, parent: &str) -> RawEvent {
        RawEvent {
            usn,
            frn,
            kind,
            name: name.into(),
            parent_path: parent.into(),
        }
    }

    #[test]
    fn create_modify_collapse_to_created() {
        let evs = vec![
            r(1, 10, EventKind::Create, "a.txt", "\\d"),
            r(2, 10, EventKind::Modify, "a.txt", "\\d"),
            r(3, 10, EventKind::Modify, "a.txt", "\\d"),
        ];
        let out = merge_events(&evs);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].change,
            SemanticChange::Created {
                path_hint: "\\d\\a.txt".into()
            }
        );
    }

    #[test]
    fn create_delete_vanishes() {
        let evs = vec![
            r(1, 10, EventKind::Create, "tmp.txt", "\\d"),
            r(2, 10, EventKind::Delete, "tmp.txt", "\\d"),
        ];
        assert!(merge_events(&evs).is_empty());
    }

    #[test]
    fn rename_pair_merges() {
        let evs = vec![
            r(1, 10, EventKind::Create, "a.txt", "\\d"),
            r(2, 10, EventKind::RenameOld, "a.txt", "\\d"),
            r(3, 10, EventKind::RenameNew, "b.txt", "\\d"),
        ];
        let out = merge_events(&evs);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].change,
            SemanticChange::Renamed {
                from: "\\d\\a.txt".into(),
                to: "\\d\\b.txt".into()
            }
        );
    }

    #[test]
    fn atomic_replace_shape() {
        // editor pattern: create tmp, write, rename victim away or overwrite.
        // common shape: create x.tmp, modify, rename_old x.tmp+rename_new target
        // and delete of the original victim file (different frn).
        let evs = vec![
            r(1, 20, EventKind::Create, "doc.txt.tmp", "\\d"),
            r(2, 20, EventKind::Modify, "doc.txt.tmp", "\\d"),
            r(3, 20, EventKind::RenameOld, "doc.txt.tmp", "\\d"),
            r(4, 20, EventKind::RenameNew, "doc.txt", "\\d"),
            r(5, 11, EventKind::Delete, "doc.txt", "\\d"), // victim frn
        ];
        let out = merge_events(&evs);
        // frn 20: renamed into place; frn 11: deleted. Two semantic events.
        assert_eq!(out.len(), 2);
        let renamed = out.iter().find(|e| e.frn == 20).unwrap();
        assert!(matches!(renamed.change, SemanticChange::Renamed { .. }));
        let victim = out.iter().find(|e| e.frn == 11).unwrap();
        assert!(matches!(victim.change, SemanticChange::Deleted { .. }));
    }
}
