//! Phase 2: each obligation's locks. A total function: every obligation and every write form has
//! its arm, and an obligation no lock form discharges is a refusal of the path, named.
//!
//! Example: `WriterOwes { w: set Listing.price by key, shape: Fields([venue]) }` gives one
//! `StoredGroup { key: [id], set: [] }` intent lock (the listing's venue group, as stored). Had the
//! set moved `venue`, it would give the stored group and the new one (`set: [(venue, v)]`).

use std::collections::BTreeSet;

use mithaq::inspect::{Expr, SelRef, Src, Value, Write};

use crate::{checks_pinned, eq_fields, expr_key_fields, join_pin, Deployment, Index};

use super::obligations::{kind_key, landed, touched_kinds, Obligation, PathIn, Shape, StoreView};
use super::types::*;

/// One path's synthesis context.
pub struct Synth<'a> {
    pub ix: &'a Index,
    pub dep: &'a Deployment,
    pub store: &'a dyn StoreView,
    pub p: &'a PathIn<'a>,
}

fn given(cols: &[(String, Expr)]) -> Vec<Term> {
    cols.iter().map(|(_, e)| Term::Given(e.clone())).collect()
}

impl Synth<'_> {
    fn known(&self, e: &Expr) -> bool {
        !self.p.concrete || e.val().is_some()
    }

    fn key_known(&self, key: &[(String, Expr)]) -> bool {
        key.iter().all(|(_, e)| self.known(e))
    }

    fn lock(&self, kind: &str, granularity: Granularity, target: LockTarget, mode: LockMode, phase: LockPhase, store: StoreForm, exported: Exported, role: Role, origin: Origin) -> PlannedLock {
        PlannedLock {
            arena: self.dep.arena_of(kind),
            kind: kind.into(),
            granularity,
            target,
            mode,
            phase,
            store,
            exported,
            row_on_found: false,
            branches: BTreeSet::from([self.p.path]),
            role,
            origin,
        }
    }

    fn advisory(&self, kind: &str, g: Granularity, t: LockTarget, mode: LockMode, label: Label, role: Role, origin: Origin) -> PlannedLock {
        self.lock(kind, g, t, mode, LockPhase::Sorted, StoreForm::Advisory { label }, Exported::Claim, role, origin)
    }

    /// The strength the path's own writes need on a record (a set: `NO KEY UPDATE`, a delete:
    /// `UPDATE`), else `Share`: a row is locked once, in its strongest mode (no upgrade).
    fn strength_of(&self, kind: &str, key: &[(String, Expr)]) -> RowStrength {
        let landed = landed(self.dep, self.p.decides_in, self.p.writes);
        let same = |k: &[(String, Expr)]| {
            k.len() == key.len()
                && k.iter().zip(key).all(|((a, x), (b, y))| a == b && if self.p.concrete { x.val().is_some() && x.val() == y.val() } else { x == y })
        };
        let touched: Vec<(&[(String, Expr)], RowStrength, bool)> = landed
            .iter()
            .filter(|w| w.write.kind() == kind)
            .filter_map(|w| match &w.write {
                Write::Set { key, if_absent: None, .. } if self.key_known(key) => Some((key.as_slice(), RowStrength::NoKeyUpdate, self.store.is_group(&w.write))),
                Write::Delete { key, .. } if self.key_known(key) => Some((key.as_slice(), RowStrength::Update, self.store.is_group(&w.write))),
                // an upsert (its row lock is its own statement's), or a set by a key not known
                Write::Set { .. } => None,
                // a delete by a key not known: no record to compare with
                Write::Delete { .. } => None,
                // an insert's record is not there to be held before it
                Write::Insert { .. } => None,
                // a delete of a selection names its records by a condition, not by a key
                Write::DeleteWhere { .. } => None,
                // computed inserts: records that are not there before the write
                Write::InsertAll { .. } | Write::ReplaceAll { .. } => None,
                // a loop names no record itself; its body's writes are landed writes of their own
                Write::Each { .. } => None,
                // a message changes no record
                Write::Message { .. } => None,
                // a take picks its record at the landing: no key before it
                Write::Take { .. } => None,
            })
            .collect();
        touched.iter().find(|(k, _, _)| same(k)).or_else(|| touched.iter().find(|(_, _, g)| *g)).map(|x| x.1).unwrap_or(RowStrength::Share)
    }

    /// The granularity a selection's key lock is on: its equality fields; else a stable join pin;
    /// else the call a unique key is over; else the whole kind (no field).
    fn selection_granularity(&self, sel: &SelRef) -> (Granularity, Label) {
        let base = sel.base();
        let eq = eq_fields(base);
        if eq.is_empty() {
            if let Some(j) = join_pin(base).filter(|j| self.ix.stable_join(&base.kind, j)) {
                let g = Granularity::Join { col: j.field.clone(), target: j.target.clone(), target_col: j.tfield.clone() };
                return (g, Label::Join { col: j.field.clone(), target: j.target.clone(), target_col: j.tfield.clone() });
            }
            if let Some(k) = self.ix.expr_lock_key(base) {
                return (Granularity::Fields { cols: expr_key_fields(&k), call: Some(k.clone()) }, Label::Call(k));
            }
        }
        if eq.is_empty() {
            // no field pinned: the whole kind's key
            return (Granularity::WholeKind, Label::Kind);
        }
        (Granularity::Fields { cols: eq, call: None }, Label::Kind)
    }

    /// Phase 2 over one obligation.
    pub fn locks(&self, o: &Obligation, refusals: &mut Vec<String>) -> Vec<PlannedLock> {
        use Granularity as G;
        use LockMode as M;
        match o {
            Obligation::Explicit { lock: c } => {
                let mode = if c.shared { M::Shared } else { M::Exclusive };
                let origin = Origin::Explicit(c.at.clone());
                if c.key.is_empty() {
                    return vec![self.advisory(&c.kind, G::WholeKind, LockTarget::Values(vec![]), mode, Label::Kind, Role::Holder, origin)];
                }
                if !self.key_known(&c.key) {
                    refusals.push(format!("claim key: {} at {}", c.kind, c.at));
                    return vec![];
                }
                // an explicit group lock (`K::group(..)`) uses the group's advisory granule
                if c.group {
                    let cols: Vec<String> = c.key.iter().map(|(f, _)| f.clone()).collect();
                    return vec![self.advisory(&c.kind, G::Fields { cols, call: None }, LockTarget::Values(given(&c.key)), mode, Label::Kind, Role::Holder, origin)];
                }
                let strength = if c.shared { self.strength_of(&c.kind, &c.key) } else { RowStrength::Update };
                vec![self.lock(&c.kind, G::Key, LockTarget::Record { key: c.key.clone() }, mode, LockPhase::Rows, StoreForm::RowLock { strength, ordered: false }, Exported::Claim, Role::Holder, origin)]
            }
            Obligation::RegionOwner { lock: c } => {
                let vals: Vec<(String, Expr)> = c.key.iter().filter(|(_, e)| self.known(e)).cloned().collect();
                vec![self.lock(&c.kind, G::Key, LockTarget::Record { key: vals }, M::Exclusive, LockPhase::Sorted, StoreForm::Advisory { label: Label::Kind }, Exported::StoreOnly(StoreOnlyWhy::RegionOwnerKey), Role::Holder, Origin::Region)]
            }
            Obligation::SelectionKey { sel, label } => {
                let (g, l) = self.selection_granularity(sel);
                vec![self.advisory(&sel.kind, g, LockTarget::SelectionKey(sel.clone()), M::Exclusive, l, Role::Holder, Origin::Guard(label.clone()))]
            }
            Obligation::FoundRows { sel, label } => {
                let why = StoreOnlyWhy::Unnameable("the records a key over a call found, each held by its key: no claim form names them".into());
                vec![self.lock(&sel.kind, G::Key, LockTarget::SelectionRows { sel: sel.clone(), write: None }, M::Shared, LockPhase::Sorted, StoreForm::Advisory { label: Label::Row }, Exported::StoreOnly(why), Role::Holder, Origin::Guard(label.clone()))]
            }
            Obligation::MemberHolds { sel, label } => {
                let landed = landed(self.dep, self.p.decides_in, self.p.writes);
                let (g, _) = self.selection_granularity(sel);
                let phase = if touched_kinds(&landed).iter().any(|k| *k == sel.kind) { LockPhase::Rows } else { LockPhase::Sorted };
                vec![self.lock(&sel.kind, g, LockTarget::SelectionKey(sel.clone()), M::Exclusive, phase, StoreForm::MemberHolds, Exported::Claim, Role::Holder, Origin::Guard(label.clone()))]
            }
            Obligation::ExistsKey { kind, key, label } => {
                let vals: Vec<(String, Expr)> = key.iter().filter(|(_, e)| self.known(e)).cloned().collect();
                let cols = vals.iter().map(|(c, _)| c.clone()).collect();
                vec![self.advisory(kind, G::Fields { cols, call: None }, LockTarget::Values(given(&vals)), M::Exclusive, Label::Kind, Role::Holder, Origin::Guard(label.clone()))]
            }
            // it protects no read of its own: it makes the whole kind's exclusive holder wait, as a
            // writer's intent lock does
            Obligation::WholeShared { kind, label } => vec![self.advisory(kind, G::WholeKind, LockTarget::Values(vec![]), M::Intent, Label::Kind, Role::Holder, Origin::Guard(label.clone()))],
            Obligation::Followed { kind, label } => vec![self.advisory(kind, G::WholeKind, LockTarget::Values(vec![]), M::Exclusive, Label::Kind, Role::Holder, Origin::Guard(label.clone()))],
            Obligation::HoldRecord { kind, key, label } => {
                if !self.key_known(key) {
                    refusals.push(format!("key: {kind}, held by {label}"));
                    return vec![];
                }
                let strength = self.strength_of(kind, key);
                // in the kind's key order, every key field given: the `K#row` key; else its row
                let ordered: Option<Vec<(String, Expr)>> = kind_key(kind).and_then(|ks| ks.iter().map(|c| key.iter().find(|(f, _)| f == c).cloned()).collect());
                let origin = Origin::Hold(label.clone());
                match (strength, ordered) {
                    (RowStrength::Share, Some(k)) => vec![self.advisory(kind, G::Key, LockTarget::Record { key: k }, M::Shared, Label::Row, Role::Holder, origin)],
                    // the record the store's conditional write holds: that write's own row lock
                    (_, _) if self.store.held_by_write(kind, key) => vec![],
                    (s, _) => vec![self.lock(kind, G::Key, LockTarget::Record { key: key.clone() }, M::Shared, LockPhase::Rows, StoreForm::RowLock { strength: s, ordered: false }, Exported::StoreOnly(StoreOnlyWhy::RecheckHold), Role::Holder, origin)],
                }
            }
            Obligation::WriterWholeKind { write, w } => {
                let mode = if self.ix.whole_shared.contains(w.kind()) { M::Exclusive } else { M::Intent };
                vec![self.advisory(w.kind(), G::WholeKind, LockTarget::Values(vec![]), mode, Label::Kind, Role::Writer, Origin::Write(write.clone()))]
            }
            Obligation::WriterOwes { write, w, shape } => self.writer_owes(write, w, shape, refusals),
            Obligation::WriterTake { write, w } => self.take(write, w),
            Obligation::RowHeld { write, w, group } => self.row_held(write, w, *group),
            Obligation::UnheldBulk { write, w } => {
                let Some(key) = kind_key(w.kind()) else { return vec![] };
                let _ = key;
                let why = Exported::StoreOnly(StoreOnlyWhy::UnheldBulkOrder);
                let origin = Origin::Write(write.clone());
                match w {
                    Write::Set { key, .. } => vec![self.lock(w.kind(), G::Key, LockTarget::PerItem { write: Some(write.clone()), list: None, cols: key.clone() }, M::Exclusive, LockPhase::Rows, StoreForm::RowLock { strength: RowStrength::NoKeyUpdate, ordered: true }, why, Role::Writer, origin)],
                    Write::Delete { key, .. } => vec![self.lock(w.kind(), G::Key, LockTarget::PerItem { write: Some(write.clone()), list: None, cols: key.clone() }, M::Exclusive, LockPhase::Rows, StoreForm::RowLock { strength: RowStrength::Update, ordered: true }, why, Role::Writer, origin)],
                    Write::DeleteWhere { sel } => vec![self.lock(w.kind(), G::Key, LockTarget::SelectionRows { sel: sel.clone(), write: Some(write.clone()) }, M::Exclusive, LockPhase::Rows, StoreForm::RowLock { strength: RowStrength::Update, ordered: true }, why, Role::Writer, origin)],
                    // an insert's row lock is its own statement's: no order to keep before it
                    Write::Insert { .. } => vec![],
                    // computed inserts, each its own statement's row lock
                    Write::InsertAll { .. } | Write::ReplaceAll { .. } => vec![],
                    // a loop's sets and deletes are obligations of their own (the arms above)
                    Write::Each { .. } => vec![],
                    // a message changes no record
                    Write::Message { .. } => vec![],
                    // a take's locks are `Obligation::WriterTake`'s
                    Write::Take { .. } => vec![],
                }
            }
            Obligation::Region { .. } => vec![],
        }
    }

    /// A write of a `row_held` kind takes each record's `K#row` exclusively (a holder holds it
    /// shared): by key, per record of a group, or per record a selection's delete selects.
    fn row_held(&self, write: &WriteRef, w: &Write, group: bool) -> Vec<PlannedLock> {
        let kind = w.kind();
        let origin = Origin::Write(write.clone());
        let ordered = |fs: &[(String, Expr)]| -> Option<Vec<(String, Expr)>> { kind_key(kind)?.iter().map(|c| fs.iter().find(|(f, _)| f == c).filter(|(_, e)| self.known(e)).cloned()).collect() };
        let per_item = |cols: &[(String, Expr)]| vec![self.advisory(kind, Granularity::Key, LockTarget::PerItem { write: Some(write.clone()), list: None, cols: cols.to_vec() }, LockMode::Exclusive, Label::Row, Role::Writer, origin.clone())];
        let by_key = |fs: &[(String, Expr)]| ordered(fs).map(|k| self.advisory(kind, Granularity::Key, LockTarget::Record { key: k }, LockMode::Exclusive, Label::Row, Role::Writer, origin.clone())).into_iter().collect::<Vec<_>>();
        match w {
            Write::Set { key, .. } | Write::Delete { key, .. } if group => per_item(key),
            Write::Set { key, .. } | Write::Delete { key, .. } => by_key(key),
            Write::Insert { fields, .. } if group => per_item(fields),
            Write::Insert { fields, .. } => by_key(fields),
            Write::DeleteWhere { sel } => vec![self.advisory(kind, Granularity::Key, LockTarget::SelectionRows { sel: sel.clone(), write: Some(write.clone()) }, LockMode::Exclusive, Label::Row, Role::Writer, origin)],
            // (a trace) each record a loop over a selection sets or deletes: the landing gets it
            // expanded, one write per record, each taking its record's `K#row`
            Write::Each { sel, branches } if writes_each(sel, branches) => vec![self.advisory(kind, Granularity::Key, LockTarget::SelectionRows { sel: sel.clone(), write: Some(write.clone()) }, LockMode::Exclusive, Label::Row, Role::Writer, origin)],
            // expanded into one write per record before the landing (the runtime's loops)
            Write::InsertAll { .. } | Write::ReplaceAll { .. } | Write::Each { .. } | Write::Message { .. } | Write::Take { .. } => vec![],
        }
    }

    /// A pool's take: for each shape watched on the pool's kind or the taken kind, the key from the
    /// values it gives; where a key field is the picked part's own, each part it may pick.
    fn take(&self, write: &WriteRef, w: &Write) -> Vec<PlannedLock> {
        let Write::Take { kind, among, taken, fields, part, .. } = w else { return vec![] };
        if !among.iter().all(|(_, e)| self.known(e)) {
            return vec![];
        }
        let col = |c: &str| Term::Given(Expr::Field { src: Src::Elem { kind: kind.clone(), depth: 0 }, field: c.into(), val: None });
        let given_of = |vals: &[(String, Expr)], c: &str| vals.iter().find(|(f, _)| f == c).filter(|(_, e)| self.known(e)).map(|(_, e)| Term::Given(e.clone()));
        let mut out = Vec::new();
        for (wk, is_part) in [(kind, true), (taken, false)] {
            for full in self.ix.watched.get(wk.as_str()).into_iter().flatten() {
                let Some(Shape::Fields(shape)) = Shape::admitting(full, &write.at) else { continue };
                let vals: Option<Vec<(Term, bool)>> = shape
                    .iter()
                    .map(|c| match is_part {
                        true => given_of(among, c).map(|v| (v, false)).or_else(|| Some((col(c), true))),
                        false => given_of(fields, c).map(|v| (v, false)).or_else(|| part.iter().find(|(tf, _)| tf == c).map(|(_, pf)| (col(pf), true))),
                    })
                    .collect();
                let Some(vals) = vals else { continue };
                let g = Granularity::Fields { cols: shape.clone(), call: None };
                let origin = Origin::Write(write.clone());
                // the pool's own kind: the parts the take may pick (the IR names them by the
                // take's set, `groupOfTarget`, where the shape's values are the pool's own)
                let target = if is_part || vals.iter().any(|(_, p)| *p) {
                    LockTarget::TakeParts { write: write.clone(), among: among.clone(), vals }
                } else {
                    LockTarget::Values(vals.into_iter().map(|(t, _)| t).collect())
                };
                out.push(self.advisory(wk, g, target, LockMode::Intent, Label::Kind, Role::Writer, origin));
            }
        }
        out
    }

    /// A writer under a watched shape: the group of each record it writes, as the store names it.
    fn writer_owes(&self, write: &WriteRef, w: &Write, shape: &Shape, refusals: &mut Vec<String>) -> Vec<PlannedLock> {
        let kind = w.kind();
        let origin = Origin::Write(write.clone());
        let (g, label) = match shape {
            // a shape of no field: the whole kind's key
            Shape::Fields(cols) if cols.is_empty() => (Granularity::WholeKind, Label::Kind),
            Shape::Fields(cols) => (Granularity::Fields { cols: cols.clone(), call: None }, Label::Kind),
            Shape::Call(k) => (Granularity::Fields { cols: expr_key_fields(k), call: Some(k.clone()) }, Label::Call(k.clone())),
            Shape::Join { col, target, target_col } => (Granularity::Join { col: col.clone(), target: target.clone(), target_col: target_col.clone() }, Label::Join { col: col.clone(), target: target.clone(), target_col: target_col.clone() }),
        };
        let lock = |t: LockTarget| self.advisory(kind, g.clone(), t, LockMode::Intent, label.clone(), Role::Writer, origin.clone());
        let stored = |key: &[(String, Expr)], set: Vec<(String, Expr)>| lock(LockTarget::StoredGroup { write: write.clone(), key: key.to_vec(), set });
        let value_of = |fs: &[(String, Expr)], c: &str| fs.iter().find(|(f, _)| f == c).map(|(_, e)| e.clone()).filter(|e| self.known(e));
        let group = self.store.is_group(w);
        let mut out = Vec::new();
        match (shape, w) {
            // a group (one write per record of a loop): one lock per record
            (Shape::Call(k), _) if group => refusals.push(format!("a group under a key over a call ({k})")),
            (Shape::Join { target, .. }, _) if group && landed(self.dep, self.p.decides_in, self.p.writes).iter().any(|x| matches!(&x.write, Write::Insert { kind: k, .. } if k == target)) => {
                refusals.push(format!("a group under a join pin whose {target} this landing inserts"))
            }
            (Shape::Join { col, .. }, Write::Insert { fields, .. } | Write::Set { if_absent: Some(fields), .. }) if group => {
                if let Some((c, e)) = fields.iter().find(|(f, _)| f == col) {
                    out.push(lock(LockTarget::PerItem { write: Some(write.clone()), list: None, cols: vec![(c.clone(), e.clone())] }));
                }
                if let Write::Set { key, .. } = w {
                    out.push(stored(key, vec![]));
                }
            }
            (Shape::Fields(cols), Write::Insert { fields, .. } | Write::Set { if_absent: Some(fields), .. }) if group => {
                let vals: Option<Vec<(String, Expr)>> = cols.iter().map(|c| fields.iter().find(|(f, _)| f == c).cloned()).collect();
                if let Some(vals) = vals {
                    out.push(lock(LockTarget::PerItem { write: Some(write.clone()), list: None, cols: vals }));
                }
                if let Write::Set { key, sets, .. } = w {
                    if cols.iter().any(|c| sets.iter().any(|(f, _)| f == c)) {
                        refusals.push("a group setting a field its kind is locked on".into());
                    } else {
                        out.push(stored(key, vec![]));
                    }
                }
            }
            (Shape::Fields(cols), Write::Set { key, sets, .. }) if group && cols.iter().any(|c| sets.iter().any(|(f, _)| f == c)) => {
                let _ = key;
                refusals.push("a group setting a field its kind is locked on".into())
            }
            (Shape::Join { .. } | Shape::Fields(_), Write::Set { key, .. } | Write::Delete { key, .. }) if group => out.push(stored(key, vec![])),
            // one record
            (Shape::Join { col, .. }, Write::Insert { fields, .. } | Write::Set { if_absent: Some(fields), .. }) => {
                if let Some(v) = value_of(fields, col) {
                    out.push(lock(LockTarget::Values(vec![Term::Through(v)])));
                }
                if let Write::Set { key, .. } = w {
                    if self.key_known(key) {
                        out.push(stored(key, vec![]));
                    }
                }
            }
            (Shape::Join { col, .. }, Write::Set { key, .. } | Write::Delete { key, .. }) => match value_of(key, col) {
                Some(v) => out.push(lock(LockTarget::Values(vec![Term::Through(v)]))),
                None if self.key_known(key) => out.push(stored(key, vec![])),
                None => {}
            },
            (Shape::Join { col, target, target_col }, Write::DeleteWhere { sel }) => {
                let path = format!("{col}>{target}.{target_col}");
                if let Some(v) = checks_pinned(sel, col).filter(|e| self.known(e)) {
                    out.push(lock(LockTarget::Values(vec![Term::Through(v)])));
                } else if let Some(v) = join_pin(sel).filter(|j| j.path() == path).map(|j| j.value).filter(|e| self.known(e)) {
                    out.push(lock(LockTarget::Values(vec![Term::Given(v)])));
                } else {
                    out.push(lock(LockTarget::SelectionGroups { sel: sel.clone(), write: write.clone() }));
                }
            }
            (Shape::Call(k), Write::Insert { fields, .. } | Write::Set { if_absent: Some(fields), .. }) => {
                let name = k.split_once('(').map(|(n, _)| n.to_string()).unwrap_or_default();
                let args: Option<Vec<Expr>> = expr_key_fields(k).iter().map(|f| value_of(fields, f)).collect();
                if let Some(args) = args {
                    out.push(lock(LockTarget::Values(vec![Term::Call { name, args }])));
                }
                if let Write::Set { key, sets, .. } = w {
                    out.extend(self.call_stored(k, key, sets).map(|set| stored(key, set)));
                }
            }
            (Shape::Call(k), Write::Set { key, sets, .. }) => out.extend(self.call_stored(k, key, sets).map(|set| stored(key, set))),
            (Shape::Call(_), Write::Delete { key, .. }) => {
                if self.key_known(key) {
                    out.push(stored(key, vec![]));
                }
            }
            (Shape::Call(_), Write::DeleteWhere { sel }) => out.push(lock(LockTarget::SelectionGroups { sel: sel.clone(), write: write.clone() })),
            (Shape::Fields(cols), Write::Insert { fields, .. } | Write::Set { if_absent: Some(fields), .. }) => {
                let vals: Option<Vec<Term>> = cols.iter().map(|c| value_of(fields, c).map(Term::Given)).collect();
                if let Some(vals) = vals {
                    out.push(lock(LockTarget::Values(vals)));
                }
                if let Write::Set { key, sets, .. } = w {
                    if self.key_known(key) {
                        out.push(stored(key, self.moved(cols, sets)));
                    }
                }
            }
            (Shape::Fields(cols), Write::Set { key, sets, .. }) => {
                if self.key_known(key) {
                    out.push(stored(key, self.moved(cols, sets)));
                }
            }
            (Shape::Fields(_), Write::Delete { key, .. }) => {
                if self.key_known(key) {
                    out.push(stored(key, vec![]));
                }
            }
            // (a trace) each record a loop over a selection sets or deletes
            // (`sel.for_each(|r| world.delete(r))`): the group the selection is pinned to, as the
            // `DeleteWhere` of the same selection names it (`world.delete(sel)`), where every shape
            // field is pinned by `==` to a known value and no set of the loop moves a record out
            // of that group; its stored group otherwise
            (Shape::Fields(cols), Write::Each { sel, branches }) if !cols.is_empty() && writes_each(sel, branches) => {
                let pinned: Option<Vec<Term>> = cols.iter().map(|c| pinned_in_every_alternative(sel, c).filter(|e| self.known(e)).map(Term::Given)).collect();
                match pinned.filter(|_| !moves_each(sel, branches, cols)) {
                    Some(v) => out.push(lock(LockTarget::Values(v))),
                    None => out.push(lock(LockTarget::SelectionGroups { sel: sel.clone(), write: write.clone() })),
                }
            }
            (Shape::Fields(cols), Write::DeleteWhere { sel }) => {
                let pinned: Option<Vec<Term>> = cols.iter().map(|c| checks_pinned(sel, c).filter(|e| self.known(e)).map(Term::Given)).collect();
                match pinned {
                    Some(v) => out.push(lock(LockTarget::Values(v))),
                    None => out.push(lock(LockTarget::SelectionGroups { sel: sel.clone(), write: write.clone() })),
                }
            }
            // (a trace) a computed insert per record of a selection (`insert_each(sel, ..)`): the
            // group its records land in, where no shape field is the loop record's own (`req.run`,
            // not `t.pos`); a field the record gives names no one group, so no lock
            (Shape::Fields(cols), Write::InsertAll { fields, .. } | Write::ReplaceAll { fields, .. }) if !cols.is_empty() => {
                let vals: Option<Vec<Term>> = cols.iter().map(|c| value_of(fields, c).filter(loop_free).map(Term::Given)).collect();
                if let Some(vals) = vals {
                    out.push(lock(LockTarget::Values(vals)));
                }
            }
            // What is left takes no lock here, each for its own reason. An arm that names no lock
            // for a writer a holder waits on is no pass: the IR then holds no claim of the
            // writer's, and the checker refuses it (`M0301`).
            //
            // a computed insert per record under a shape of no field (the whole kind's lock is
            // `Obligation::WriterWholeKind`'s), a join pin or a call: the group each record lands
            // in is the loop's to compute, and no one value names them
            (Shape::Fields(_) | Shape::Join { .. } | Shape::Call(_), Write::InsertAll { .. }) => {}
            // the same for its inserts; its delete is of the selection the inserts replace, in
            // the group the arm above names where the shape's fields are pinned
            (Shape::Fields(_) | Shape::Join { .. } | Shape::Call(_), Write::ReplaceAll { .. }) => {}
            // a loop whose body sets or deletes no record of its own selection (its body's writes
            // are obligations of their own, a group: one lock per record), or one under a shape of
            // no field, a join pin or a call, where the arm for `Shape::Fields` does not reach
            (Shape::Fields(_) | Shape::Join { .. } | Shape::Call(_), Write::Each { .. }) => {}
            // a message changes no record
            (Shape::Fields(_) | Shape::Join { .. } | Shape::Call(_), Write::Message { .. }) => {}
            // a take's locks are `Obligation::WriterTake`'s (`Synth::take`)
            (Shape::Fields(_) | Shape::Join { .. } | Shape::Call(_), Write::Take { .. }) => {}
        }
        out
    }

    /// A key over a call, for a set or an upsert's update of a stored record: the stored group,
    /// and with the new group too (`set`) where the write sets one of the call's fields to a known
    /// value (an unknown new value: the stored group alone).
    fn call_stored(&self, k: &str, key: &[(String, Expr)], sets: &[(String, Expr)]) -> Option<Vec<(String, Expr)>> {
        if !self.key_known(key) {
            return None;
        }
        Some(self.moved(&expr_key_fields(k), sets))
    }

    /// The fields of `cols` a set moves, at their new values; none where one new value is unknown
    /// (the store then names the stored group alone).
    fn moved(&self, cols: &[String], sets: &[(String, Expr)]) -> Vec<(String, Expr)> {
        let m: Vec<(String, Expr)> = sets.iter().filter(|(f, _)| cols.contains(f)).cloned().collect();
        if m.iter().all(|(_, e)| self.known(e)) {
            m
        } else {
            vec![]
        }
    }
}

/// A placeholder value for a field of the selected record (`d.<col>`) in a `TakeParts` lock.
pub fn part_column(t: &Term) -> Option<&str> {
    match t {
        Term::Given(Expr::Field { src: Src::Elem { .. }, field, val: None }) => Some(field),
        _ => None,
    }
}

/// A value's text in a report (`'a'`, `1`, `in:user`).
pub fn term_text(t: &Term) -> String {
    let e = |x: &Expr| match (x.val(), x) {
        (Some(Value::Text(s)), _) => format!("'{s}'"),
        (Some(v), _) => format!("{v:?}"),
        (None, Expr::Input(n)) => format!("in:{n}"),
        (None, x) => format!("{x:?}"),
    };
    match t {
        Term::Given(x) => e(x),
        Term::Through(x) => format!("through({})", e(x)),
        Term::Call { name, args } => format!("{name}({})", args.iter().map(e).collect::<Vec<_>>().join(", ")),
    }
}

/// A value no loop record gives: its leaves are request values and fields of records read by key
/// (`req.run`, `d.id`), never the looped record's (`t.pos`) or a pick's.
fn loop_free(e: &Expr) -> bool {
    let mut ls = Vec::new();
    crate::deep_leaves(e, &mut ls);
    ls.iter().all(|l| matches!(l, Expr::Field { src: Src::Rec { .. }, .. }))
}

/// The value every alternative of `sel`'s condition pins `field` to by `==` (`checks_pinned` reads
/// the first alternative): `a.g == v || a.x == 1` selects records of other groups than `v`'s.
fn pinned_in_every_alternative(sel: &mithaq::inspect::SelRef, field: &str) -> Option<Expr> {
    let v = checks_pinned(sel, field)?;
    let base = sel.base();
    let same = |alt: &Vec<mithaq::inspect::Lit>| checks_pinned(&mithaq::inspect::SelRef { pred: vec![alt.clone()], ..base.clone() }, field).is_some_and(|x| format!("{x:?}") == format!("{v:?}"));
    base.pred.iter().all(same).then_some(v)
}

/// A loop over `sel` may move one of the selection's own records to another group of `cols`: a set
/// of one of those fields, or a set that inserts where the record is absent.
fn moves_each(sel: &mithaq::inspect::SelRef, branches: &[mithaq::inspect::Branch], cols: &[String]) -> bool {
    branches.iter().flat_map(|b| &b.writes).any(|w| matches!(&w.write, Write::Set { kind, sets, if_absent, .. } if *kind == sel.kind && (if_absent.is_some() || sets.iter().any(|(f, _)| cols.contains(f)))))
}

/// A loop over `sel` sets or deletes the selection's own records.
fn writes_each(sel: &mithaq::inspect::SelRef, branches: &[mithaq::inspect::Branch]) -> bool {
    branches.iter().any(|b| b.writes.iter().any(|w| w.write.kind() == sel.kind && matches!(w.write, Write::Set { .. } | Write::Delete { .. })))
}
