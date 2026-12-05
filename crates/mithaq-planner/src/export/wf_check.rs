//! The structural lock rules of the checker the export must never break, mirrored from Lean so the
//! passes share one source of truth and a test (or a debug build) names the pass that broke one.
//!
//! | rule | Lean | refused |
//! |---|---|---|
//! | `lockModesOverlap` | `Check/WellFormedness.lean` | a deed's intent lock beside a non-intent lock of the same `(arena, kind, grouping)`, unless `intent_beside_values` |
//! | `dependentBeforeCallNamed` | `Check/Locking/Rules.lean` | a lock naming a carried input listed before a call-named one |
//! | `groupOfMisplaced` | `Check/WellFormedness.lean` | a `groupOf`/`groupOfTarget` granule naming another kind or grouping than its lock; a deed's `groupOf` on a record none of its sets, unsets, fills or deletes (top level or under `when`) names by `sameKey` (`reader`): an insert is none |
//! | `selectedMisplaced` | `Check/WellFormedness.lean` | a deed's `selected w` lock where no branch's write `w` is a `whereOp` scan of the lock's kind |
//! | `groupOfTargetMisplaced` | `Check/WellFormedness.lean` | a deed's `groupOfTarget` lock where no branch's write `w` is a keyed set, unset, fill or delete of its kind |
//! | `intentMisplaced` | `Check/WellFormedness.lean` | an intent lock not shared, or naming fields (a shared, fieldless intent `perItem` lock is well formed) |
//! | `granularityUnknown` | `Check/WellFormedness.lean` | a lock whose grouping its kind does not declare |
//!
//! Example: a deed holding `lock a0 k0 g1 groupOfTarget(0, 0, 1)` (exclusive) is refused a
//! `lock a0 k0 g1 groupOf(0, in1, 1) shared intent` beside it (`lockModesOverlap`); beside
//! `lock a0 k0 g1 [in0]` (exclusive values) the same intent lock is well formed.

use std::collections::BTreeSet;

use mithaq_ir::{Atom, Claim, ClaimOwner, Deed, Design, FieldId, Query, Val, Write};

/// (Lean `intentBesideValues`) `intent` is on a `groupOf`, `groupOfTarget`, `selected`,
/// `groupOfWhere` or values granule and `other` is exclusive on a granule of values (two values
/// granules are valued from the call in the one sorted pass: a key both name is taken once, exclusive).
pub(crate) fn intent_beside_values(intent: &Claim, other: &Claim) -> bool {
    matches!(intent.owner, ClaimOwner::GroupOf { .. } | ClaimOwner::GroupOfTarget { .. } | ClaimOwner::Selected { .. } | ClaimOwner::GroupOfWhere { .. } | ClaimOwner::Values { .. })
        && !other.shared
        && matches!(other.owner, ClaimOwner::Values { .. })
}

/// The two locks would make Lean's `lockModesOverlap` pair: one intent, the other not, on the same
/// `(arena, kind, grouping)`, and not an intent group or values lock beside an exclusive values lock.
fn overlap(a: &Claim, b: &Claim) -> bool {
    let same = a.arena == b.arena && a.kind == b.kind && a.grouping == b.grouping;
    same && ((a.intent && !b.intent && !intent_beside_values(a, b)) || (b.intent && !a.intent && !intent_beside_values(b, a)))
}

/// Adding `candidate` to `locks` would break `lockModesOverlap`.
pub(crate) fn would_overlap_lock_modes(locks: &[Claim], candidate: &Claim) -> bool {
    locks.iter().any(|l| overlap(candidate, l))
}

/// (Lean `dependentLock`) `l` names one of the deed's carried inputs in a values granule.
pub(crate) fn dependent_lock(carried: &BTreeSet<FieldId>, l: &Claim) -> bool {
    matches!(&l.owner, ClaimOwner::Values { vals } if vals.iter().any(|v| matches!(v, Val::Atom { a: Atom::Input { field } } if carried.contains(field))))
}

/// (Lean `sameKey`) Two keys written alike: constants, call inputs, and operators and calls over
/// them. Any other value (a read's field, a row's slot) names no key the check can compare.
pub(crate) fn same_key(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Const { n: x }, Val::Const { n: y }) => x == y,
        (Val::Atom { a: Atom::Input { field: f } }, Val::Atom { a: Atom::Input { field: g } }) => f == g,
        (Val::Bin { op: o, l, r }, Val::Bin { op: p, l: l2, r: r2 }) => o == p && same_key(l, l2) && same_key(r, r2),
        (Val::Apply { fn_id: n, args: xs }, Val::Apply { fn_id: m, args: ys }) => n == m && xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same_key(x, y)),
        _ => false,
    }
}

/// (Lean `groupOfWriterLock`, `updatesAt`) Some write of `ws`, at the top or under a `when` (never
/// inside an `each`), updates or deletes the stored record `key` of kind `k`: a `groupOf` lock is
/// valued at the landing, so it protects the deed's own write of a record already there, never a
/// read and never an insert (an inserted record's group is named by its values).
fn updates_record(ws: &[Write], k: mithaq_ir::KindId, key: &Val) -> bool {
    updates_record_by(ws, k, &|x| same_key(x, key))
}

/// [`updates_record`] with the key compared by `same`: before the carry pass, a key a read names
/// (`r0.2`) is compared as written; it becomes a carried input only later.
pub(crate) fn updates_record_by(ws: &[Write], k: mithaq_ir::KindId, same: &dyn Fn(&Val) -> bool) -> bool {
    ws.iter().any(|w| match w {
        Write::Set { kind, key: x, .. } | Write::Delete { kind, key: x, .. } | Write::Unset { kind, key: x, .. } | Write::Fill { kind, key: x, .. } => *kind == k && same(x),
        Write::When { body, .. } => updates_record_by(body, k, same),
        _ => false,
    })
}

/// (Lean `targetKeyOfWrite`) The kind a keyed set, unset, fill or delete writes, through a `when`'s
/// first write.
pub(crate) fn target_kind(w: &Write) -> Option<mithaq_ir::KindId> {
    match w {
        Write::Delete { kind, .. } | Write::Set { kind, .. } | Write::Unset { kind, .. } | Write::Fill { kind, .. } => Some(*kind),
        Write::When { body, .. } => body.first().and_then(target_kind),
        _ => None,
    }
}

/// (Lean `selectedScanOfWrites`) Top-level write `w` of `ws` is a `whereOp` over a bare scan: its kind.
fn selected_scan(ws: &[Write], w: u64) -> Option<mithaq_ir::KindId> {
    match ws.get(w as usize) {
        Some(Write::WhereOp { query: Query::Scan { kind, .. }, .. }) => Some(*kind),
        _ => None,
    }
}

/// (Lean `granularityCount`) The groupings kind `k` declares (1 where it declares none or is unlisted).
fn grouping_count(design: &Design, k: mithaq_ir::KindId) -> u64 {
    design.kinds.iter().find(|x| x.kind == k).map_or(1, |x| x.groupings.len().max(1) as u64)
}

/// The per-lock rules every lock list obeys (`intentMisplaced`, `granularityUnknown`,
/// `groupOfMisplaced`'s kind or grouping).
fn lock_rules(design: &Design, place: &str, x: usize, l: &Claim, out: &mut Vec<String>) {
    let mut refuse = |name: &str, detail: &str| out.push(format!("{place} lock {x}: {name} ({detail})"));
    if l.intent {
        if !l.shared {
            refuse("intentMisplaced", "not shared");
        } else if l.fields.is_some() {
            refuse("intentMisplaced", "fields");
        }
    }
    if l.grouping >= grouping_count(design, l.kind) {
        refuse("granularityUnknown", &format!("{}.{}", l.kind, l.grouping));
    }
    if let ClaimOwner::GroupOf { kind, grouping, .. } | ClaimOwner::GroupOfTarget { kind, grouping, .. } = &l.owner {
        if *kind != l.kind || *grouping != l.grouping {
            refuse("groupOfMisplaced", "kind or grouping");
        }
    }
}

/// Deed `j`'s refusals: each lock's, its `selected` locks', `lockModesOverlap` and
/// `dependentBeforeCallNamed`.
fn deed_rules(design: &Design, j: usize, d: &Deed, out: &mut Vec<String>) {
    let place = format!("deed {j}");
    let locks = &d.protections.pessimistic;
    for (x, l) in locks.iter().enumerate() {
        lock_rules(design, &place, x, l, out);
        if let ClaimOwner::Selected { write } = l.owner {
            let ks: Vec<_> = std::iter::once(&d.writes).chain(d.cases.iter().map(|c| &c.writes)).filter_map(|ws| selected_scan(ws, write)).collect();
            if !ks.contains(&l.kind) {
                out.push(format!("{place} lock {x}: selectedMisplaced ({})", if ks.is_empty() { "deed" } else { "kind" }));
            }
        }
        if let ClaimOwner::GroupOfTarget { kind, write, .. } = &l.owner {
            if !std::iter::once(&d.writes).chain(d.cases.iter().map(|c| &c.writes)).any(|ws| ws.get(*write as usize).and_then(target_kind) == Some(*kind)) {
                out.push(format!("{place} lock {x}: groupOfTargetMisplaced (write)"));
            }
        }
        if let ClaimOwner::GroupOf { kind, key, .. } = &l.owner {
            if !std::iter::once(&d.writes).chain(d.cases.iter().map(|c| &c.writes)).any(|ws| updates_record(ws, *kind, key)) {
                out.push(format!("{place} lock {x}: groupOfMisplaced (reader)"));
            }
        }
        if l.intent && locks.iter().any(|o| overlap(l, o)) {
            out.push(format!("{place} lock {x}: lockModesOverlap ({})", l.kind));
        }
    }
    let carried: BTreeSet<FieldId> = d.staged.iter().map(|s| s.input).collect();
    if let Some(first) = locks.iter().position(|l| dependent_lock(&carried, l)) {
        if let Some(later) = locks[first..].iter().position(|l| !dependent_lock(&carried, l)) {
            out.push(format!("{place} locks {first},{}: dependentBeforeCallNamed", first + later));
        }
    }
}

/// Every refusal of these rules in `design`, one line each (`deed 1 lock 0: lockModesOverlap (0)`);
/// empty where it is well formed.
pub fn violations(design: &Design) -> Vec<String> {
    let mut out = Vec::new();
    for (j, d) in design.deeds.iter().enumerate() {
        deed_rules(design, j, d, &mut out);
    }
    for (b, o) in design.others.iter().enumerate() {
        for (x, l) in o.protections.pessimistic.iter().enumerate() {
            lock_rules(design, &format!("body {b}"), x, l, &mut out);
        }
    }
    out
}

/// Runs export pass `name` on `design`; in tests and debug builds, panics naming it where it added a
/// refusal of these rules. A pass may leave a dependent lock before a call-named one for a later
/// pass to sort, so `dependentBeforeCallNamed` is checked only on the finished design ([`finished`]).
pub(crate) fn pass<R>(name: &str, design: &mut Design, f: impl FnOnce(&mut Design) -> R) -> R {
    #[cfg(any(test, debug_assertions))]
    {
        let mid = |d: &Design| -> Vec<String> { violations(d).into_iter().filter(|v| !v.ends_with("dependentBeforeCallNamed")).collect() };
        let before = mid(design);
        let r = f(design);
        let new: Vec<String> = mid(design).into_iter().filter(|v| !before.contains(v)).collect();
        assert!(new.is_empty(), "export pass `{name}` broke the checker's well-formedness: {new:?}");
        r
    }
    #[cfg(not(any(test, debug_assertions)))]
    {
        let _ = name;
        f(design)
    }
}

/// In tests and debug builds, panics where the finished export `what` breaks one of these rules.
pub(crate) fn finished(what: &str, design: &Design) {
    if cfg!(any(test, debug_assertions)) {
        let v = violations(design);
        assert!(v.is_empty(), "{what}: the export breaks the checker's well-formedness: {v:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(owner: ClaimOwner, shared: bool, intent: bool) -> Claim {
        Claim { arena: 0, kind: 0, grouping: 1, owner, shared, fields: None, intent, row_on_found: false }
    }

    /// An intent `groupOf` stands beside an exclusive values lock only: beside an exclusive
    /// `groupOfTarget`, or a shared values lock, it overlaps.
    #[test]
    fn intent_group_lock_stands_beside_exclusive_values_only() {
        let g = lock(ClaimOwner::GroupOf { kind: 0, key: Val::input(1), grouping: 1, set: vec![] }, true, true);
        let values = lock(ClaimOwner::Values { vals: vec![Val::input(0)] }, false, false);
        let target = lock(ClaimOwner::GroupOfTarget { kind: 0, write: 0, grouping: 1, set: vec![] }, false, false);
        assert!(!would_overlap_lock_modes(std::slice::from_ref(&values), &g));
        assert!(would_overlap_lock_modes(std::slice::from_ref(&target), &g));
        assert!(would_overlap_lock_modes(&[Claim { shared: true, ..values.clone() }], &g));
        // either order: the non-intent candidate beside a held intent lock
        assert!(would_overlap_lock_modes(std::slice::from_ref(&g), &target));
        // another grouping: no pair
        assert!(!would_overlap_lock_modes(&[Claim { grouping: 2, ..target }], &g));
    }

    /// (Lean `an_intent_values_lock_beside_an_exclusive_values_lock_passes`) An intent values lock
    /// stands beside an exclusive values lock of its grouping, in either order; beside a shared one
    /// it overlaps.
    #[test]
    fn intent_values_lock_stands_beside_exclusive_values() {
        let intent = lock(ClaimOwner::Values { vals: vec![Val::input(8)] }, true, true);
        let values = lock(ClaimOwner::Values { vals: vec![Val::input(0)] }, false, false);
        assert!(!would_overlap_lock_modes(std::slice::from_ref(&values), &intent));
        assert!(!would_overlap_lock_modes(std::slice::from_ref(&intent), &values));
        assert!(would_overlap_lock_modes(&[Claim { shared: true, ..values }], &intent));
    }

    /// (Lean `updatesAt`) A `groupOf` lock names a record the deed sets, unsets, fills or deletes
    /// at the top or under a `when`: never one it only inserts (a `Refund` requested once), nor one
    /// written inside an `each`, nor a key Lean's `sameKey` cannot compare (a read's field).
    #[test]
    fn a_group_of_lock_names_an_updated_record_only() {
        let key = Val::input(2);
        let insert = Write::Insert { kind: 0, key: key.clone(), fields: vec![(1, Val::input(0))], on_conflict: mithaq_ir::InsertConflict::Refuse };
        let set = Write::Set { kind: 0, key: key.clone(), field: 2, mode: mithaq_ir::UpdateMode::Fixed { op: mithaq_ir::SetOp::Assign, val: Val::Const { n: 1 } }, if_absent: None };
        assert!(!updates_record(std::slice::from_ref(&insert), 0, &key));
        assert!(updates_record(std::slice::from_ref(&set), 0, &key));
        assert!(!updates_record(&[Write::Each { items: mithaq_ir::Items::Opaque { v: Box::new(Val::Const { n: 0 }) }, joins: vec![], cond: None, body: vec![set.clone()] }], 0, &key));
        let field = Val::Atom { a: Atom::Fact { read: 0, field: 0 } };
        assert!(!same_key(&field, &field));
    }
}
