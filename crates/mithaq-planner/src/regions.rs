//! The records a lock on their owner's record keeps (a *region*): the planner's half of the
//! checker's `regionLocked` credit (an exclusive lock on a record covers selections and writes of
//! child records pinned to that owner via a fixed reference field).
//!
//! Kind `C` names its owner `P` by a reference field `f` (`#[reference(to = P)]`). Where every
//! deed that writes a record of `C` first locks the record's owner exclusively
//! (`world.lock(P::by_key(&owner).exclusive())`) and writes only records of that owner, the one
//! lock orders every write of the owner's records, so a selection pinned to `f == owner` stands
//! while the lock is held. Example: a holder keeps notes; `add_note`, `replace_note` and
//! `delete_note` each lock the holder first; `add_note`'s "no note of the holder has the title"
//! then needs no lock on a note.
//!
//! A region is found here, from the traced deeds, once for the export and for the store:
//! the export declares it and writes a note *of the owner* (`export/parent_region.rs`), and the
//! store takes no lock on `C` and holds the owner's key even while the owner is absent
//! (`mithaq-pg`).

use mithaq::inspect::{kind_info, Atom, CmpOp, DeedTrace, Expr, Outcome, Src, Write, W};

use crate::checks::pinned;
use crate::{Index, WKind};

/// Kind `child`'s records are kept by an exclusive lock on the `parent` record their `field`
/// names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub parent: String,
    pub child: String,
    pub field: String,
}

fn writes_ok(
    ws: &[W],
    asked: &[mithaq::inspect::Asked],
    child: &str,
    key_field: &str,
    field: &str,
    owners: &[&Expr],
    pinned_read: &mut bool,
) -> bool {
    let held = |v: &Expr| owners.contains(&v);
    for w in ws {
        if let Write::Each { sel, branches } = &w.write {
            if sel.kind == child && pinned(sel, field).is_some_and(|v| held(&v)) {
                let all_sets_on_elem = branches.iter().all(|b| {
                    b.asked.iter().all(|a| a.real)
                        && b.writes.iter().all(|bw| match &bw.write {
                            Write::Set { kind, key, sets, if_absent: None, .. } if kind == child => {
                                let own_key = matches!(
                                    key.as_slice(),
                                    [(kf, Expr::Field { src: Src::Elem { kind: ek, depth }, field: ef, .. })]
                                        if kf == key_field && ek == child && *depth == sel.depth && ef == key_field
                                );
                                own_key && !sets.iter().any(|(f, _)| f == field)
                            }
                            _ => false,
                        })
                });
                if all_sets_on_elem {
                    *pinned_read = true;
                    continue;
                }
            }
            if !branches
                .iter()
                .all(|b| writes_ok(&b.writes, asked, child, key_field, field, owners, pinned_read))
            {
                return false;
            }
            continue;
        }
        if w.write.kind() != child {
            continue;
        }
        let ok = match &w.write {
            Write::Insert { fields, .. } => fields.iter().find(|(f, _)| f == field).is_some_and(|(_, v)| held(v)),
            Write::Set { key, sets, if_absent: None, .. } => !sets.iter().any(|(f, _)| f == field) && owners.iter().any(|v| owner_checked(asked, child, key, field, v)),
            Write::Delete { key, .. } => owners.iter().any(|v| owner_checked(asked, child, key, field, v)),
            Write::DeleteWhere { sel } => pinned(sel, field).is_some_and(|v| held(&v)),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// The question "the record `key` of `child` names `v` by `field`", asked yes on the path.
fn owner_checked(asked: &[mithaq::inspect::Asked], child: &str, key: &[(String, Expr)], field: &str, v: &Expr) -> bool {
    let is_owner = |e: &Expr| matches!(e, Expr::Field { src: Src::Rec { kind, key: k }, field: f, .. } if kind == child && k == key && f == field);
    asked
        .iter()
        .any(|a| a.answer == 0 && matches!(&a.atom, Atom::Cmp { l, op: CmpOp::Eq, r } if (is_owner(l) && r == v) || (is_owner(r) && l == v)))
}

/// Every region of the traced deeds `traces` (see the module).
pub fn regions(traces: &[DeedTrace], ix: &Index) -> Vec<Region> {
    let mut out = Vec::new();
    for child in ix.writes.keys() {
        let Some(info) = kind_info(child) else { continue };
        for (field, parent) in info.refs {
            let one_key = kind_info(parent).is_some_and(|p| p.key.len() == 1 && p.arena == info.arena);
            if !one_key || info.optional.contains(field) || info.key.contains(field) || parent == child {
                continue;
            }
            if covers(traces, ix, parent, child, field) {
                out.push(Region {
                    parent: parent.to_string(),
                    child: child.to_string(),
                    field: field.to_string(),
                });
            }
        }
    }
    out
}

fn covers(traces: &[DeedTrace], ix: &Index, parent: &str, child: &str, field: &str) -> bool {
    // the reference is fixed, and every write of the kind is traced
    let Some(child_info) = kind_info(child) else { return false };
    let Some(&key_field) = child_info.key.first() else { return false };
    let facts = ix.of(child);
    if facts.iter().any(|f| !f.reached || matches!(&f.what, WKind::Any { .. }) || crate::writes_field(&f.what, field)) {
        return false;
    }
    let mut pinned_read = false;
    for t in traces {
        for p in &t.paths {
            // the kind is locked only through its owner: no lock of its own (`#[granule]`, `all_of`)
            if p.locks.iter().any(|c| c.kind == child) {
                return false;
            }
            let owners: Vec<&Expr> = p
                .locks
                .iter()
                .filter(|c| c.kind == parent && !c.shared)
                .filter_map(|c| match c.key.as_slice() {
                    [(_, v)] => Some(v),
                    _ => None,
                })
                .collect();
            let held = |v: &Expr| owners.contains(&v);
            // every question about the kind is asked under the owner's lock: the store takes no
            // lock of the kind's own for any deed
            if owners.is_empty() && p.asked.iter().any(|a| crate::kinds_read(&a.atom).iter().any(|k| k == child)) {
                return false;
            }
            if p.asked
                .iter()
                .any(|a| crate::sels_of(&a.atom).iter().any(|s| s.kind == child && pinned(s, field).is_some_and(|v| held(&v))))
                || p.reads.iter().any(|r| {
                    matches!(r, mithaq::inspect::ReadRef::Sel(s) if s.kind == child && pinned(s, field).is_some_and(|v| held(&v)))
                })
            {
                pinned_read = true;
            }
            let Outcome::Done { writes } = &p.outcome else { continue };
            if !writes_ok(writes, &p.asked, child, key_field, field, &owners, &mut pinned_read) {
                return false;
            }
        }
    }
    pinned_read
}
