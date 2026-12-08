//! `mithaq::inspect::KindInfo::key`) is read and locked by key where the deed pins that whole key:
//! 2. A body's lock on the group of the record stored at a key, under that grouping, is the lock on
//!    that key (the record's key columns are its key);
//! 3. (`BodyMap::key`) a writer body's packed key keeps its pack of the parts as the body writes
//!    them (an insert's: the pack of its own key fields).
//!
//! Not for a kind also locked by a grouping of other fields (see `apply`). Only for a kind whose
//! every insert in the design (deeds, cases, outboxes, bodies; an upsert's insert too) is keyed by
//! the pack of its own key-column values and no write or declaration changes a key column: then a
//! record's key and its key columns agree in every state, so the scan and the by-key read select
//! the same record. The store is unchanged (no SQL moves): its locks were already named by the key
//! columns (`key_lock(kind, <values>)`).

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::{
    visit::{walk_atom, walk_claim, walk_claim_mut, walk_write},
    Atom, BinOp, Claim, ClaimOwner, CmpOp, Design, FieldId, GroupingSpec, Kind, KindId,
    OptimisticCheck, Pred, Query, ReadKind, Val, Visit, VisitMut, WhereAction, Write,
};

use crate::export::env::SharedIds;

/// `pack_key_exprs` over wire values: `((k1 pair k2) pair k3)`, one part as itself.
pub fn pack(parts: &[Val]) -> Option<Val> {
    let mut it = parts.iter();
    let mut acc = it.next()?.clone();
    for p in it {
        acc = Val::bin(BinOp::Pair, acc, p.clone());
    }
    Some(acc)
}

/// A call value or a constant.
fn plain(v: &Val) -> bool {
    matches!(v, Val::Const { .. } | Val::Atom { a: Atom::Input { .. } })
}

/// The design's kinds keyed by columns: kind id -> key field ids in key order.
fn keyed_kinds(shared: &SharedIds) -> BTreeMap<KindId, Vec<FieldId>> {
    shared
        .kinds
        .iter()
        .filter_map(|(name, id)| {
            let info = mithaq::inspect::kind_info(name)?;
            if info.key.is_empty() {
                return None;
            }
            let fids: Option<Vec<FieldId>> = info
                .key
                .iter()
                .map(|k| info.fields.iter().position(|(f, _)| f == k).map(|p| p as FieldId))
                .collect();
            Some((*id, fids?))
        })
        .collect()
}

/// `key` is the pack of `fields`' values at `pk`, in key order.
fn keyed_by_fields(key: &Val, fields: &[(FieldId, Val)], pk: &[FieldId]) -> bool {
    let parts: Option<Vec<Val>> = pk
        .iter()
        .map(|f| fields.iter().find(|(x, _)| x == f).map(|(_, v)| v.clone()))
        .collect();
    parts.and_then(|p| pack(&p)).is_some_and(|p| &p == key)
}

fn scan_kind(q: &Query) -> KindId {
    match q {
        Query::Scan { kind, .. } => *kind,
        Query::Limit { inner, .. }
        | Query::Filter { inner, .. }
        | Query::AsWritten { inner, .. } => scan_kind(inner),
    }
}

/// Kinds (of `pk`) some write or declaration of the design breaks the invariant for, with why.
fn broken(design: &Design, pk: &BTreeMap<KindId, Vec<FieldId>>) -> BTreeMap<KindId, String> {
    let mut out = BTreeMap::new();
    for k in &design.kinds {
        let Some(fs) = pk.get(&k.kind) else { continue };
        for (list, vals) in [
            ("raise", &k.raise),
            ("lower", &k.lower),
            ("clear", &k.clear),
            ("fill", &k.fill),
        ] {
            if vals.iter().any(|f| fs.contains(f)) {
                out.insert(k.kind, format!("kind declares a key column in `{list}`"));
            }
        }
    }
    struct WriteChecker<'a> {
        pk: &'a BTreeMap<KindId, Vec<FieldId>>,
        out: &'a mut BTreeMap<KindId, String>,
    }
    impl Visit for WriteChecker<'_> {
        fn visit_write(&mut self, write: &Write) {
            match write {
                Write::Insert { kind, key, fields, .. } => {
                    if let Some(fs) = self.pk.get(kind) {
                        if !keyed_by_fields(key, fields, fs) {
                            self.out
                                .entry(*kind)
                                .or_insert_with(|| format!("an insert keyed otherwise: {key:?}"));
                        }
                    }
                }
                Write::Set { kind, key, field, if_absent, .. } => {
                    if let Some(fs) = self.pk.get(kind) {
                        if fs.contains(field) {
                            self.out
                                .entry(*kind)
                                .or_insert_with(|| "a write of a key column".into());
                        }
                        if let Some(ia) = if_absent {
                            if !keyed_by_fields(key, ia, fs) {
                                self.out
                                    .entry(*kind)
                                    .or_insert_with(|| format!("an upsert keyed otherwise: {key:?}"));
                            }
                        }
                    }
                }
                Write::Unset { kind, field, .. } | Write::Fill { kind, field, .. } => {
                    if let Some(fs) = self.pk.get(kind) {
                        if fs.contains(field) {
                            self.out
                                .entry(*kind)
                                .or_insert_with(|| "a write of a key column".into());
                        }
                    }
                }
                Write::WhereOp { query, action: WhereAction::Set { field, .. } } => {
                    let k = scan_kind(query);
                    if self.pk.get(&k).is_some_and(|fs| fs.contains(field)) {
                        self.out
                            .entry(k)
                            .or_insert_with(|| "a whereOp set of a key column".into());
                    }
                }
                _ => {}
            }
            walk_write(self, write);
        }
    }
    let mut checker = WriteChecker { pk, out: &mut out };
    for d in &design.deeds {
        checker.visit_deed(d);
    }
    for b in &design.others {
        checker.visit_body(b);
    }
    out
}

fn has_slot(v: &Val) -> bool {
    struct HasSlot(bool);
    impl Visit for HasSlot {
        fn visit_atom(&mut self, atom: &Atom) {
            if matches!(atom, Atom::Slot { .. }) {
                self.0 = true;
            }
            walk_atom(self, atom);
        }
    }
    let mut h = HasSlot(false);
    h.visit_val(v);
    h.0
}

/// The `slot0.f = v` conjuncts of a scan's condition (either side, `v` no slot), and how many
/// conjuncts are of another form (a condition not a conjunction counts as one).
fn pins(when: &Pred) -> (Vec<(FieldId, Val)>, usize) {
    let conj: Vec<&Pred> = match when {
        Pred::And { ps } => ps.iter().collect(),
        _ => vec![when],
    };
    let slot = |x: &Val| match x {
        Val::Atom { a: Atom::Slot { depth: 0, field } } => Some(*field),
        _ => None,
    };
    let mut out = (Vec::new(), 0);
    for c in conj {
        if let Pred::Cmp { l, op: CmpOp::Eq, r } = c {
            match (slot(l), slot(r)) {
                (Some(f), None) if !has_slot(r) => {
                    out.0.push((f, (**r).clone()));
                    continue;
                }
                (None, Some(f)) if !has_slot(l) => {
                    out.0.push((f, (**l).clone()));
                    continue;
                }
                _ => {}
            }
        }
        out.1 += 1;
    }
    out
}

/// What the pass did, per design.
#[derive(Default, Debug)]
pub struct Done {
    pub reads: Vec<String>,
    pub locks: Vec<String>,
    pub left: Vec<String>,
}

/// Items 1 and 2 on `design` (after `marks::apply`, whose list names the locks
/// as they were).
pub fn apply(design: &mut Design, shared: &SharedIds) -> Done {
    let mut done = Done::default();
    let pk = keyed_kinds(shared);
    let bad = broken(design, &pk);
    let read_kinds: BTreeSet<KindId> = design
        .deeds
        .iter()
        .flat_map(|d| d.reads.iter().map(|r| r.kind))
        .collect();
    for (k, why) in bad.iter().filter(|(k, _)| read_kinds.contains(k)) {
        done.left.push(format!("kind {k} not by key: {why}"));
    }
    // a kind also locked by a grouping of other fields keeps its scans: Lean credits a write at a
    // read's key into that group only where the read's scan pins the group's fields (a by-key read
    // names no field), so its key-column locks stay too
    let mut mixed: BTreeMap<KindId, String> = BTreeMap::new();
    {
        struct OtherGroupings<'a> {
            kinds: &'a [Kind],
            pk: &'a BTreeMap<KindId, Vec<FieldId>>,
            out: &'a mut BTreeMap<KindId, String>,
        }
        impl Visit for OtherGroupings<'_> {
            fn visit_claim(&mut self, c: &Claim) {
                if let (Some(gr), Some(fs)) = (
                    self.kinds
                        .iter()
                        .find(|x| x.kind == c.kind)
                        .and_then(|x| x.groupings.get(c.grouping as usize)),
                    self.pk.get(&c.kind),
                ) {
                    if let GroupingSpec::ByFields { fields, by_fn } = gr {
                        let gfs: BTreeSet<FieldId> = fields.iter().copied().collect();
                        if gfs != fs.iter().copied().collect() || by_fn.is_some() {
                            self.out
                                .entry(c.kind)
                                .or_insert_with(|| format!("also locked by fields {gfs:?}"));
                        }
                    }
                }
                walk_claim(self, c);
            }
        }
        let mut og = OtherGroupings { kinds: &design.kinds, pk: &pk, out: &mut mixed };
        for d in &design.deeds {
            og.visit_deed(d);
        }
        for b in &design.others {
            og.visit_body(b);
        }
    }
    for (k, why) in mixed
        .iter()
        .filter(|(k, _)| read_kinds.contains(k) && !bad.contains_key(k))
    {
        done.left.push(format!("kind {k} not by key: {why}"));
    }
    // a mixed kind's lock on its key columns is still its key lock (one grouping, not two the
    // checker tells apart: a writer at a key holds `byKey`, never the stored `byFields(key)`
    // group), unless a scan of it pins every key column: Lean covers that scan by a lock on
    // those fields only
    let scans_key = |k: KindId, fs: &[FieldId]| {
        design.deeds.iter().flat_map(|d| &d.reads).any(|r| {
            r.kind == k
                && matches!(&r.spec, ReadKind::Select { q: Query::Scan { when: Some(w), .. } } if {
                    let pinned: BTreeSet<FieldId> = pins(w).0.iter().map(|(f, _)| *f).collect();
                    fs.iter().all(|f| pinned.contains(f))
                })
        })
    };
    let pk_locks: BTreeMap<KindId, Vec<FieldId>> = pk
        .iter()
        .filter(|(k, fs)| !bad.contains_key(k) && (!mixed.contains_key(k) || !scans_key(**k, fs)))
        .map(|(k, fs)| (*k, fs.clone()))
        .collect();
    let pk: BTreeMap<KindId, Vec<FieldId>> = pk
        .into_iter()
        .filter(|(k, _)| !bad.contains_key(k) && !mixed.contains_key(k))
        .collect();
    let by_key_of = |kinds: &[Kind], k: KindId| -> Option<u64> {
        let ks = kinds.iter().find(|x| x.kind == k)?;
        ks.groupings
            .iter()
            .position(|g| matches!(g, GroupingSpec::ByKey))
            .map(|p| p as u64)
    };
    let grouping_of = |kinds: &[Kind], k: KindId, g: u64| -> Option<Vec<FieldId>> {
        let ks = kinds.iter().find(|x| x.kind == k)?;
        match ks.groupings.get(g as usize)? {
            GroupingSpec::ByFields { fields, by_fn: None } => Some(fields.clone()),
            _ => None,
        }
    };

    // 1. reads
    for (di, deed) in design.deeds.iter_mut().enumerate() {
        let scan_paths: Vec<String> = deed
            .protections
            .optimistic
            .iter()
            .flat_map(|o| match o {
                OptimisticCheck::ReadsSnapshot { scans } => {
                    scans.iter().map(|s| s.at.clone()).collect::<Vec<_>>()
                }
                _ => Vec::new(),
            })
            .collect();
        for (ri, r) in deed.reads.iter_mut().enumerate() {
            let Some(fs) = pk.get(&r.kind) else { continue };
            let ReadKind::Select { q: Query::Scan { when: Some(w), .. } } = &r.spec else {
                continue;
            };
            let (ps, other) = pins(w);
            let pinned: BTreeSet<FieldId> = ps.iter().map(|(f, _)| *f).collect();
            if !fs.iter().all(|f| pinned.contains(f)) {
                continue;
            }
            let at = format!("deed {di} read {ri} (kind {})", r.kind);
            if other > 0 || ps.len() != fs.len() || pinned.len() != fs.len() {
                done.left
                    .push(format!("{at}: pins every key column and more (left a scan)"));
                continue;
            }
            if !ps.iter().all(|(_, v)| plain(v)) {
                done.left.push(format!(
                    "{at}: a key column pinned to a value of another read (left a scan)"
                ));
                continue;
            }
            let needle = format!("/reads/{ri}/");
            if scan_paths.iter().any(|p| p.contains(&needle)) {
                done.left
                    .push(format!("{at}: named by a set validation's path (left a scan)"));
                continue;
            }
            let parts: Vec<Val> = fs
                .iter()
                .filter_map(|f| ps.iter().find(|(x, _)| x == f).map(|(_, v)| v.clone()))
                .collect();
            if parts.len() == fs.len() {
                if let Some(key) = pack(&parts) {
                    r.spec = ReadKind::ByKey { key };
                    done.reads.push(at);
                }
            }
        }
    }

    // 2. locks, wherever a claim sits (deeds, cases, bodies)
    let kinds_snap = design.kinds.clone();
    struct ClaimConverter<'a> {
        kinds: &'a [Kind],
        pk_locks: &'a BTreeMap<KindId, Vec<FieldId>>,
        by_key_of: &'a dyn Fn(&[Kind], KindId) -> Option<u64>,
        grouping_of: &'a dyn Fn(&[Kind], KindId, u64) -> Option<Vec<FieldId>>,
        locks: Vec<String>,
    }
    impl VisitMut for ClaimConverter<'_> {
        fn visit_claim_mut(&mut self, c: &mut Claim) {
            if let Some(fs) = self.pk_locks.get(&c.kind) {
                if let Some(gfs) = (self.grouping_of)(self.kinds, c.kind, c.grouping) {
                    if gfs.len() == fs.len()
                        && gfs.iter().collect::<BTreeSet<_>>()
                            == fs.iter().collect::<BTreeSet<_>>()
                        && c.fields.is_none()
                    {
                        if let Some(bk) = (self.by_key_of)(self.kinds, c.kind) {
                            let tag_name = match &mut c.owner {
                                ClaimOwner::Values { vals } if vals.len() == gfs.len() => {
                                    let parts: Vec<Val> = fs
                                        .iter()
                                        .map(|f| {
                                            vals[gfs.iter().position(|x| x == f).unwrap_or(0)]
                                                .clone()
                                        })
                                        .collect();
                                    if let Some(key) = pack(&parts) {
                                        *vals = vec![key];
                                        Some("values")
                                    } else {
                                        None
                                    }
                                }
                                ClaimOwner::Selected { .. } => Some("selected"),
                                // the group of the record stored at `key`: that record's key columns, so its key
                                ClaimOwner::GroupOf { key, grouping, .. }
                                    if *grouping == c.grouping =>
                                {
                                    let k = key.clone();
                                    c.owner = ClaimOwner::Values { vals: vec![k] };
                                    Some("values")
                                }
                                _ => None,
                            };
                            if let Some(tag_name) = tag_name {
                                let old_g = c.grouping;
                                c.grouping = bk;
                                self.locks.push(format!(
                                    "kind {} grouping {old_g} -> by key ({tag_name})",
                                    c.kind
                                ));
                            }
                        }
                    }
                }
            }
            walk_claim_mut(self, c);
        }
    }
    let mut conv = ClaimConverter {
        kinds: &kinds_snap,
        pk_locks: &pk_locks,
        by_key_of: &by_key_of,
        grouping_of: &grouping_of,
        locks: Vec::new(),
    };
    for d in &mut design.deeds {
        conv.visit_deed_mut(d);
    }
    for b in &mut design.others {
        conv.visit_body_mut(b);
    }
    done.locks = conv.locks;
    if !done.locks.is_empty() {
        for d in &mut design.deeds {
            let mut seen = BTreeSet::new();
            d.protections.pessimistic.retain(|c| seen.insert(c.clone()));
        }
        for b in &mut design.others {
            let mut seen = BTreeSet::new();
            b.protections.pessimistic.retain(|c| seen.insert(c.clone()));
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_and_pack() {
        let s = |f: FieldId| Val::slot(0, f);
        let i = |f: FieldId| Val::input(f);
        let c = |n: i64| Val::constant(n);
        let eq = |l: Val, r: Val| Pred::cmp(l, CmpOp::Eq, r);
        let w = Pred::and(vec![eq(s(0), i(0)), eq(c(7), s(2)), eq(s(1), c(5))]);
        let (ps, other) = pins(&w);
        assert_eq!(
            (ps.iter().map(|p| p.0).collect::<Vec<_>>(), other),
            (vec![0, 2, 1], 0)
        );
        assert_eq!(
            pins(&Pred::and(vec![
                eq(s(0), i(0)),
                Pred::Not { p: Box::new(eq(s(1), c(1))) }
            ]))
            .1,
            1
        );
        assert_eq!(pack(&[i(0)]), Some(i(0)));
        let k = pack(&[i(0), c(5), c(7)]).unwrap();
        assert!(keyed_by_fields(
            &k,
            &[(2, c(7)), (0, i(0)), (1, c(5)), (3, i(1))],
            &[0, 1, 2]
        ));
        assert!(!keyed_by_fields(
            &i(9),
            &[(0, i(0)), (1, c(5)), (2, c(7))],
            &[0, 1, 2]
        ));
    }
}
