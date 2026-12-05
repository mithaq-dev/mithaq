//! `ClaimOwner::PerItem` locks for a record looked up by key per item of a call list (Lean B3,
//! `Check/Trials/Part8.lean`).
//!
//! ```text
//! for item in req.items {
//!     let u = world.require(Upload::key(item.upload), Refuse::NoUpload)?;
//!     world.ensure(u.ready, Refuse::NotReady)?;
//! }
//! ```
//!
//! is exported as `require every(list(L), [], follow k[s0.w] <cond>)`. The store's landing runs the
//! loop item by item and holds each looked-up record by its shared `Kind#row` lock (`mithaq-pg`
//! `landing`, `Scope::Row` `hold`, `SHARE` where the landing writes no record of the kind), and every
//! landing that writes a record of a `row_held` kind takes that record's `Kind#row` exclusively. So
//! the deed holds `lock k g<byKey> perItem(L, [w]) shared`, which Lean's `keyedByItem` credits.
//!
//! The rule:
//! 1. a precondition `every(list(L), [], ..)` whose body (through `all`/`any`/`not`) holds
//!    `follow k[key] ..` keyed by the item's parts: one part (`s0.w`) or a composite key pairing
//!    several (`(s0.0 pair s0.1)`, the lock's `parts` `[0, 1]`);
//! 2. `k` is `row_held` (`Index::row_held`) and has a `byKey` grouping;
//! 3. the deed writes no record of `k` (else the landing row-locks it `FOR NO KEY UPDATE`, not by
//!    `Kind#row`).
//!
//! A presence-only lookup (`follow k[s0.w] all []`) Lean reads as the whole kind; with the lock it is
//! written `all [?s0.-1]` ("the found record has its key", always true), read per item.
//!
//! A kind no guarded question holds (not `row_held`: other deeds only insert it, never change a field
//! read or delete one) needs no lock: a record found at the read stays at its key, the same on its
//! fixed fields. A deed with no claim that copies from such a lookup is exported `locked` with no lock,
//! so Lean's found-lookup route (`lookupWriteAt` / `lookupRouteAt`) keeps it (`insert_only_found`).

use mithaq_ir::{Atom, BinOp, Claim, ClaimOwner, Design, FieldId, GroupingSpec, Items, KindId, ListSpec, Pred, Val};

use crate::export::env::SharedIds;
use crate::Index;

/// A lookup's per-item lookup: its list, its kind and the item parts its key pairs.
type Lookup = (ListSpec, KindId, Vec<FieldId>);

/// The item parts a key pairs, as Lean's `perItemKeyParts 0` reads them: `s0.w` is `[w]`,
/// `(l pair s0.w)` is `l`'s parts then `w`; `None` for any other key.
fn key_parts(key: &Val) -> Option<Vec<FieldId>> {
    match key {
        Val::Atom { a: Atom::Slot { depth: 0, field } } => Some(vec![*field]),
        Val::Bin { op: BinOp::Pair, l, r } => match &**r {
            Val::Atom { a: Atom::Slot { depth: 0, field } } => key_parts(l).map(|mut ps| {
                ps.push(*field);
                ps
            }),
            _ => None,
        },
        _ => None,
    }
}

/// `(list, kind, parts)` of every per-item keyed lookup directly under an `every` of `p`.
fn lookups(p: &Pred, out: &mut Vec<Lookup>) {
    fn body(p: &Pred, l: &ListSpec, out: &mut Vec<Lookup>) {
        match p {
            Pred::And { ps } | Pred::Or { ps } => ps.iter().for_each(|q| body(q, l, out)),
            Pred::Not { p } => body(p, l, out),
            Pred::Follow { kind, key, .. } => {
                if let Some(parts) = key_parts(key) {
                    out.push((l.clone(), *kind, parts));
                }
            }
            _ => {}
        }
    }
    match p {
        Pred::And { ps } | Pred::Or { ps } => ps.iter().for_each(|q| lookups(q, out)),
        Pred::Not { p } => lookups(p, out),
        Pred::Every { items: Items::List { l }, joins, body: b } if joins.is_empty() => body(b, l, out),
        _ => {}
    }
}

/// `follow k[key] all []` under `every(list(l), [], ..)` for a locked `(l, k, parts)`: `all [?s0.-1]`.
fn key_presence(p: &mut Pred, locked: &[Lookup], l: Option<&ListSpec>) {
    match p {
        Pred::And { ps } | Pred::Or { ps } => ps.iter_mut().for_each(|q| key_presence(q, locked, l)),
        Pred::Not { p } => key_presence(p, locked, l),
        Pred::Every { items: Items::List { l: ll }, joins, body } if l.is_none() && joins.is_empty() => {
            let ll = ll.clone();
            key_presence(body, locked, Some(&ll))
        }
        Pred::Follow { kind, key, when } => {
            let (Some(l), Some(parts)) = (l, key_parts(key)) else { return };
            if matches!(&**when, Pred::And { ps } if ps.is_empty()) && locked.contains(&(l.clone(), *kind, parts)) {
                **when = Pred::And { ps: vec![Pred::Holds { a: Atom::Slot { depth: 0, field: -1 } }] };
            }
        }
        _ => {}
    }
}

/// Adds each deed's per-item lookup locks (shared, `byKey`); returns `deed i: kind perItem [parts]`
/// per lock added.
pub fn apply(design: &mut Design, shared: &SharedIds, ix: &Index) -> Vec<String> {
    let name = |k: KindId| shared.kinds.iter().find(|(_, x)| **x == k).map(|(n, _)| n.clone());
    let mut done = Vec::new();
    for di in 0..design.deeds.len() {
        let d = &design.deeds[di];
        let mut found = Vec::new();
        d.premises.iter().for_each(|p| lookups(&p.holds, &mut found));
        let (ins, other) = crate::export::per_row::written_kinds(d);
        let mut locked = Vec::new();
        for (l, k, w) in found {
            let Some(kn) = name(k) else { continue };
            if ins.contains(&k) || other.contains(&k) || !ix.row_held.contains(&kn) {
                continue;
            }
            let Some(kind) = design.kinds.iter().find(|x| x.kind == k) else { continue };
            let Some(g) = kind.groupings.iter().position(|g| matches!(g, GroupingSpec::ByKey)) else { continue };
            let c = Claim { arena: kind.arena, kind: k, grouping: g as u64, owner: ClaimOwner::PerItem { list: l.clone(), parts: w.clone() }, shared: true, fields: None, intent: false, row_on_found: false };
            if !design.deeds[di].protections.pessimistic.contains(&c) {
                design.deeds[di].protections.pessimistic.push(c);
                done.push(format!("deed {di}: {kn} perItem {w:?}"));
            }
            locked.push((l, k, w));
        }
        if locked.is_empty() {
            continue;
        }
        let d = &mut design.deeds[di];
        d.claimed = true;
        d.premises.iter_mut().for_each(|p| key_presence(&mut p.holds, &locked, None));
    }
    done
}

/// Exports `locked`, with no lock, each deed with no claim and no optimistic check some write of which
/// reads a kind it finds per item (a precondition `every(list(L), [], follow k[key] ..)`) that no
/// guarded question holds (not `row_held`: other deeds only insert it) and the deed does not write.
/// That is the commit mode of Lean's found-lookup route (`lookupWriteAt` / `lookupRouteAt`), which keeps
/// such a copy with no lock: the record found at the read stays at its key, equal on its fixed fields.
/// A deed with no claim and no check validates nothing in either mode; `locked` only asks more (no
/// payload position tolerated). Runs after the claims are rendered (`plan_claims::render` sets the
/// mode from them). Returns `deed i: kind found per item, no lock` per deed.
pub fn insert_only(design: &mut Design, shared: &SharedIds, ix: &Index) -> Vec<String> {
    let name = |k: KindId| shared.kinds.iter().find(|(_, x)| **x == k).map(|(n, _)| n.clone());
    let mut done = Vec::new();
    for (di, d) in design.deeds.iter_mut().enumerate() {
        if d.claimed || d.protections.all_claims().next().is_some() || !d.protections.optimistic.is_empty() {
            continue;
        }
        let mut found = Vec::new();
        d.premises.iter().for_each(|p| lookups(&p.holds, &mut found));
        let (ins, other) = crate::export::per_row::written_kinds(d);
        let read: std::collections::BTreeSet<KindId> = d.writes.iter().flat_map(mithaq_ir::analyze::kinds_read_in_write).collect();
        let hit = found.iter().find_map(|(_, k, _)| {
            let kn = name(*k)?;
            (read.contains(k) && !ins.contains(k) && !other.contains(k) && !ix.row_held.contains(&kn)).then_some(kn)
        });
        if let Some(kn) = hit {
            d.claimed = true;
            done.push(format!("deed {di}: {kn} found per item, no lock"));
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_presence_lookup_under_its_lock_is_written_with_the_key() {
        let l = ListSpec { count: 1, base: 10000, width: 100 };
        let slot = |d, f| Val::Atom { a: Atom::Slot { depth: d, field: f } };
        let mut p = Pred::Every { items: Items::List { l: l.clone() }, joins: vec![], body: Box::new(Pred::Follow { kind: 0, key: Box::new(slot(0, 0)), when: Box::new(Pred::And { ps: vec![] }) }) };
        let mut found = Vec::new();
        lookups(&p, &mut found);
        assert_eq!(found, vec![(l.clone(), 0, vec![0])]);
        key_presence(&mut p, &found, None);
        let Pred::Every { body, .. } = &p else { unreachable!() };
        assert_eq!(**body, Pred::Follow { kind: 0, key: Box::new(slot(0, 0)), when: Box::new(Pred::And { ps: vec![Pred::Holds { a: Atom::Slot { depth: 0, field: -1 } }] }) });
        // not locked: left as written
        let mut q = p.clone();
        let Pred::Every { body, .. } = &mut q else { unreachable!() };
        **body = Pred::Follow { kind: 1, key: Box::new(slot(0, 0)), when: Box::new(Pred::And { ps: vec![] }) };
        let before = q.clone();
        key_presence(&mut q, &found, None);
        assert_eq!(q, before);
    }

    #[test]
    fn a_composite_key_is_read_as_its_parts() {
        let l = ListSpec { count: 1, base: 10000, width: 100 };
        let slot = |d, f| Val::Atom { a: Atom::Slot { depth: d, field: f } };
        let pair = |a, b| Val::Bin { op: BinOp::Pair, l: Box::new(a), r: Box::new(b) };
        assert_eq!(key_parts(&slot(0, 2)), Some(vec![2]));
        assert_eq!(key_parts(&pair(slot(0, 0), slot(0, 1))), Some(vec![0, 1]));
        assert_eq!(key_parts(&pair(pair(slot(0, 0), slot(0, 1)), slot(0, 3))), Some(vec![0, 1, 3]));
        // another binder's part, or a part paired on the left, is no item key
        assert_eq!(key_parts(&pair(slot(0, 0), slot(1, 1))), None);
        assert_eq!(key_parts(&pair(slot(0, 0), pair(slot(0, 1), slot(0, 2)))), None);
        let follow = |key| Pred::Follow { kind: 3, key: Box::new(key), when: Box::new(Pred::And { ps: vec![] }) };
        let mut p = Pred::Every { items: Items::List { l: l.clone() }, joins: vec![], body: Box::new(follow(pair(slot(0, 0), slot(0, 1)))) };
        let mut found = Vec::new();
        lookups(&p, &mut found);
        assert_eq!(found, vec![(l.clone(), 3, vec![0, 1])]);
        key_presence(&mut p, &found, None);
        let Pred::Every { body, .. } = &p else { unreachable!() };
        let Pred::Follow { when, .. } = &**body else { unreachable!() };
        assert_eq!(**when, Pred::And { ps: vec![Pred::Holds { a: Atom::Slot { depth: 0, field: -1 } }] });
    }
}
