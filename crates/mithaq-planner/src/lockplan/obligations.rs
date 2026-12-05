//! Phase 1: the obligations of one traced path, read from the trace, the catalog's `Index` and the
//! deployment, as the store's landing reads them. No deed, kind or table name in a rule.
//!
//! Example: a path that asks "is there a booking of room R on day D" (guarded on the selection
//! `Booking where room = R and day = D`) and inserts a `Payment` gives one
//! `SelectionGuard { sel: Booking(room, day) }`; a writer of `Booking` elsewhere in the catalog
//! gives, on its own path, one `WriterOwes { shape: [day, room] }` for its insert.

use std::collections::BTreeSet;

use mithaq::inspect::{kind_info, AggOp, Asked, Atom, Expr, LockRef, Over, SelRef, Src, Step, Write, W};

use crate::{deep_leaves, inserted_kinds, kinds_read, path_questions, sels_of, Deployment, Index, Scope, Verdict};

use super::types::WriteRef;

/// What the store adds to the planner's view of a path: its own guards and its group writes. The
/// Postgres adapter implements it; [`Neutral`] is a store with none of them.
pub trait StoreView {
    /// The write is one write per record of a group (a loop the runtime expanded into arrays).
    fn is_group(&self, w: &Write) -> bool;
    /// The store's refinement of a verdict (a record read by a key a delete-then-insert re-uses
    /// is guarded by its row).
    fn refine(&self, ix: &Index, atom: &Atom, v: Verdict) -> Verdict;
    /// The store's own guard keeps the question (a foreign key the landing's insert is checked by).
    fn kept_by_store(&self, a: &Asked, landed: &[&W]) -> bool;
    /// The store has a table for the kind.
    fn has_table(&self, kind: &str) -> bool;
    /// The store's own conditional write holds this record to the landing (`UPDATE .. WHERE <key>
    /// AND <state>`, zero rows a failed re-check): a row lock on it would only repeat the write's.
    fn held_by_write(&self, kind: &str, key: &[(String, Expr)]) -> bool;
}

impl<T: StoreView + ?Sized> StoreView for &T {
    fn is_group(&self, w: &Write) -> bool {
        (**self).is_group(w)
    }
    fn refine(&self, ix: &Index, atom: &Atom, v: Verdict) -> Verdict {
        (**self).refine(ix, atom, v)
    }
    fn kept_by_store(&self, a: &Asked, landed: &[&W]) -> bool {
        (**self).kept_by_store(a, landed)
    }
    fn has_table(&self, kind: &str) -> bool {
        (**self).has_table(kind)
    }
    fn held_by_write(&self, kind: &str, key: &[(String, Expr)]) -> bool {
        (**self).held_by_write(kind, key)
    }
}

/// A store with no guard of its own and no group writes (for tests and reports).
pub struct Neutral;

impl StoreView for Neutral {
    fn is_group(&self, _: &Write) -> bool {
        false
    }
    fn refine(&self, _: &Index, _: &Atom, v: Verdict) -> Verdict {
        v
    }
    fn kept_by_store(&self, _: &Asked, _: &[&W]) -> bool {
        false
    }
    fn has_table(&self, _: &str) -> bool {
        true
    }
    fn held_by_write(&self, _: &str, _: &[(String, Expr)]) -> bool {
        false
    }
}

/// One traced path, as the plan reads it.
pub struct PathIn<'a> {
    pub deed: &'a str,
    pub path: usize,
    pub decides_in: &'a str,
    pub asked: &'a [Asked],
    pub locks: &'a [LockRef],
    pub writes: &'a [W],
    /// The path's values are known (a landing): a key with no value names no record. On a trace
    /// (`false`) a key names its record whatever its value.
    pub concrete: bool,
    /// The path guards its premises (`world.lock`s and guarded questions owe their locks); `false`:
    /// its writers' locks alone (a writer excludes a holder whatever its own strategy).
    pub guarding: bool,
    /// A question the landing leaves to the locks its reads took (`Narrow`): it owes no lock here.
    pub covered: &'a dyn Fn(&Atom, usize) -> bool,
}

/// No question left to the reads' locks.
pub fn none_covered(_: &Atom, _: usize) -> bool {
    false
}

/// A watched shape of a kind: its fields (a join pin `f>T.tf`, a call key `lower(code)`, or plain
/// fields), with the `@site`s it admits stripped off.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Fields(Vec<String>),
    Call(String),
    Join { col: String, target: String, target_col: String },
}

impl Shape {
    /// The shape of a watched entry, or `None` where the entry does not admit the write's site.
    pub fn admitting(full: &[String], at: &str) -> Option<Shape> {
        let shape: Vec<String> = full.iter().filter(|c| !c.starts_with('@')).cloned().collect();
        let sites: Vec<&str> = full.iter().filter_map(|c| c.strip_prefix('@')).collect();
        if !sites.is_empty() && !sites.contains(&at) {
            return None;
        }
        Some(Shape::of(&shape))
    }

    pub fn of(shape: &[String]) -> Shape {
        if let [path] = shape {
            if let Some((col, rest)) = path.split_once('>') {
                if let Some((target, target_col)) = rest.split_once('.') {
                    return Shape::Join { col: col.into(), target: target.into(), target_col: target_col.into() };
                }
            }
            if crate::is_expr_key(path) {
                return Shape::Call(path.clone());
            }
        }
        Shape::Fields(shape.to_vec())
    }
}

/// What a path owes, before any lock form is chosen.
#[derive(Clone, Debug, PartialEq)]
pub enum Obligation {
    /// `world.lock(..)`: the record under its key (or the whole kind), shared or not.
    Explicit { lock: LockRef },
    /// The owner of a region, locked exclusively: its key, held while its record is absent.
    RegionOwner { lock: LockRef },
    /// A guarded selection's own key (`Scope::Set` not decided by a unique key, or a fold's or an
    /// ordered pick's selection inside an opaque question).
    SelectionKey { sel: SelRef, label: String },
    /// A record found by a key over a call: each record it holds, shared, by its key.
    FoundRows { sel: SelRef, label: String },
    /// A selection no writer can change the membership of: its members held.
    MemberHolds { sel: SelRef, label: String },
    /// An asked existence of a record under a key.
    ExistsKey { kind: String, key: Vec<(String, Expr)>, label: String },
    /// Some deed takes the kind whole exclusively: a holder reading it takes it shared.
    WholeShared { kind: String, label: String },
    /// A kind the selection follows a mutable field of (`world.follow(..)`): taken whole.
    Followed { kind: String, label: String },
    /// A record a guarded question reads by its key, held to the landing.
    HoldRecord { kind: String, key: Vec<(String, Expr)>, label: String },
    /// A writer of a kind some deed holds whole: the kind's name, exclusively where a deed holds it
    /// shared (`Index::whole_shared`), else as an intent lock.
    WriterWholeKind { write: WriteRef, w: Write },
    /// A writer of a watched shape admitting its site.
    WriterOwes { write: WriteRef, w: Write, shape: Shape },
    /// A pool's take, under the shapes watched on the pool's kind and the taken kind.
    WriterTake { write: WriteRef, w: Write },
    /// A write of a kind some question holds records of by key (`row_held`).
    RowHeld { write: WriteRef, w: Write, group: bool },
    /// A write of several records of a kind no `K#row` lock serializes.
    UnheldBulk { write: WriteRef, w: Write },
    /// A region the path relies on: (parent, child, field).
    Region { parent: String, child: String, field: String },
}

/// The writes the deciding arena lands (not owed, not sent before).
pub fn landed<'a>(dep: &Deployment, decides_in: &str, writes: &'a [W]) -> Vec<&'a W> {
    writes.iter().filter(|w| dep.arena_of(w.write.kind()) == decides_in && !matches!(w.step, Step::Outbox { .. } | Step::Before)).collect()
}

fn key_named(p: &PathIn, key: &[(String, Expr)]) -> bool {
    !p.concrete || key.iter().all(|(_, e)| e.val().is_some())
}

/// Phase 1 over one path. `Err` where the landing cannot be built (a kind with no table).
pub fn path_obligations(ix: &Index, dep: &Deployment, store: &dyn StoreView, p: &PathIn) -> Result<Vec<Obligation>, String> {
    let mut out: Vec<Obligation> = Vec::new();
    // a kind a region keeps, where this path holds the owner exclusively: the owner's lock orders
    // every writer of the kind, so the path takes no holder lock of the kind's own
    let region_of = |kind: &str| -> Option<(&crate::regions::Region, &LockRef)> {
        let r = ix.regions.iter().find(|r| r.child == kind)?;
        p.locks.iter().filter(|_| p.guarding).find(|c| c.kind == r.parent && !c.shared).filter(|c| c.key.len() == 1).map(|c| (r, c))
    };
    let kept = |kind: &str| region_of(kind).is_some();
    let landed = landed(dep, p.decides_in, p.writes);
    let held: &[LockRef] = if p.guarding { p.locks } else { &[] };
    for c in held {
        out.push(Obligation::Explicit { lock: c.clone() });
        if !c.key.is_empty() && crate::whole_kind_held(ix.watched.get(&c.kind)) {
            out.push(Obligation::WholeShared { kind: c.kind.clone(), label: c.at.clone() });
        }
        if !c.shared && !c.key.is_empty() && ix.regions.iter().any(|r| r.parent == c.kind) {
            out.push(Obligation::RegionOwner { lock: c.clone() });
        }
    }
    let inserted = inserted_kinds(p.writes);
    let questions = path_questions(p.asked, p.writes);
    let mut used_regions: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut note_kept = |kind: &str| {
        if let Some((r, _)) = region_of(kind) {
            used_regions.insert((r.parent.clone(), r.child.clone(), r.field.clone()));
        }
    };
    for a in questions.iter().filter(|_| p.guarding) {
        let label = a.label.clone().unwrap_or_else(|| format!("q@{}", a.at));
        if kinds_read(&a.atom).iter().any(|k| dep.arena_of(k) != p.decides_in) {
            continue;
        }
        if let Some(k) = kinds_read(&a.atom).into_iter().find(|k| !store.has_table(k)) {
            return Err(format!("no table for {k}, read by the premise {label} ({})", a.at));
        }
        let v = ix.gapped(p.deed, a, store.refine(ix, &a.atom, ix.verdict_store_for(p.deed, &a.atom, a.answer, p.writes, &inserted)));
        let Verdict::Guard { scope, breakers } = v else { continue };
        let let_go: Vec<&str> = ix.gaps.get(p.deed).and_then(|g| mithaq::inspect::anomaly_for(g, a)).map(|(_, k)| k).unwrap_or_default();
        let gone = |l: &Expr| match l {
            Expr::Field { src: Src::Rec { kind, .. }, .. } => let_go.contains(&kind.as_str()),
            Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => let_go.contains(&sel.kind.as_str()),
            _ => false,
        };
        let followed = |sel: &SelRef, out: &mut Vec<Obligation>| {
            let mut kinds: BTreeSet<String> = BTreeSet::new();
            for (fk, tag) in ix.followed_breakers(sel) {
                if breakers.contains(&tag) && !let_go.contains(&fk.as_str()) {
                    kinds.insert(fk);
                }
            }
            out.extend(kinds.into_iter().map(|kind| Obligation::Followed { kind, label: label.clone() }));
        };
        let whole_shared = |kind: &str, non_empty: bool, out: &mut Vec<Obligation>| {
            if non_empty && crate::whole_kind_held(ix.watched.get(kind)) {
                out.push(Obligation::WholeShared { kind: kind.into(), label: label.clone() });
            }
        };
        let selection = |sel: &SelRef, out: &mut Vec<Obligation>| {
            if ix.fixed_membership(sel) {
                out.push(Obligation::MemberHolds { sel: sel.clone(), label: label.clone() });
            } else {
                out.push(Obligation::SelectionKey { sel: sel.clone(), label: label.clone() });
            }
            whole_shared(&sel.kind, !ix.lock_fields(sel).is_empty(), out);
        };
        if store.kept_by_store(a, &landed) || (p.covered)(&a.atom, a.answer) {
            continue;
        }
        let holds = |kind: &str, key: &[(String, Expr)], out: &mut Vec<Obligation>| {
            out.push(Obligation::HoldRecord { kind: kind.into(), key: key.to_vec(), label: label.clone() });
            whole_shared(kind, key.iter().any(|(_, e)| !p.concrete || e.val().is_some()), out);
        };
        match &scope {
            Scope::Set { by_constraint: false, .. } => {
                for sel in sels_of(&a.atom) {
                    if let_go.contains(&sel.kind.as_str()) {
                        continue;
                    }
                    if found_by_expr_key(ix, a, sel) {
                        out.push(Obligation::FoundRows { sel: sel.clone(), label: label.clone() });
                        out.push(Obligation::SelectionKey { sel: sel.clone(), label: label.clone() });
                        whole_shared(&sel.kind, !ix.lock_fields(sel).is_empty(), &mut out);
                        followed(sel, &mut out);
                        continue;
                    }
                    if kept(&sel.kind) {
                        note_kept(&sel.kind);
                    } else {
                        selection(sel, &mut out);
                    }
                    followed(sel, &mut out);
                }
                if let Atom::Exists { kind, key } = &a.atom {
                    if !let_go.contains(&kind.as_str()) {
                        if kept(kind) {
                            note_kept(kind);
                        } else {
                            out.push(Obligation::ExistsKey { kind: kind.clone(), key: key.clone(), label: label.clone() });
                            whole_shared(kind, key.iter().any(|(_, e)| !p.concrete || e.val().is_some()), &mut out);
                        }
                    }
                }
            }
            Scope::Set { by_constraint: true, .. } => {}
            Scope::Row | Scope::Opaque => {
                if let Atom::Exists { kind, key } = &a.atom {
                    if !let_go.contains(&kind.as_str()) {
                        if kept(kind) {
                            note_kept(kind);
                        } else {
                            holds(kind, key, &mut out);
                        }
                    }
                }
                let mut leaves = Vec::new();
                for e in a.atom.exprs() {
                    e.leaves(&mut leaves);
                }
                for l in leaves {
                    if let Expr::Field { src: Src::Rec { kind, key }, .. } = l {
                        if gone(l) {
                            continue;
                        }
                        if key_named(p, key) {
                            if kept(kind) {
                                note_kept(kind);
                            } else {
                                holds(kind, key, &mut out);
                            }
                        }
                    }
                }
            }
        }
        // a read keyed by another read: the key's record held as read, too
        let mut deep = Vec::new();
        let mut outer = Vec::new();
        for e in a.atom.exprs() {
            deep_leaves(e, &mut deep);
            e.leaves(&mut outer);
        }
        for l in deep {
            if outer.iter().any(|o| std::ptr::eq(*o, l)) || gone(l) {
                continue;
            }
            if let Expr::Field { src: Src::Rec { kind, key }, .. } = l {
                if (!p.concrete || l.val().is_some()) && key_named(p, key) {
                    if kept(kind) {
                        note_kept(kind);
                    } else {
                        holds(kind, key, &mut out);
                    }
                }
            }
        }
        if scope == Scope::Opaque {
            let mut leaves = Vec::new();
            for e in a.atom.exprs() {
                e.leaves(&mut leaves);
            }
            for l in leaves {
                if let Expr::Agg { sel, op: AggOp::Records, .. } = l {
                    selection(sel, &mut out);
                    followed(sel, &mut out);
                    continue;
                }
                if gone(l) {
                    continue;
                }
                let opaque_sel = match l {
                    Expr::Agg { sel, .. } => Some(sel),
                    Expr::Field { src: Src::Aggregate { sel, order }, .. } if order.is_some() || sel.is_ordered_or_limited() => Some(sel),
                    _ => None,
                };
                if let Some(sel) = opaque_sel {
                    selection(sel, &mut out);
                    followed(sel, &mut out);
                }
            }
        }
    }
    // the writers' locks: under every strategy (a writer excludes a holder whatever its own
    // strategy)
    for (index, w) in p.writes.iter().enumerate() {
        if dep.arena_of(w.write.kind()) != p.decides_in || matches!(w.step, Step::Outbox { .. } | Step::Before) {
            continue;
        }
        // a loop reaches the landing expanded, one write per record (`StoreView::is_group`): an
        // unexpanded one names no record a lock could hold
        let unexpanded = match &w.write {
            Write::InsertAll { .. } | Write::ReplaceAll { .. } | Write::Each { .. } => true,
            Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. } | Write::DeleteWhere { .. } | Write::Message { .. } | Write::Take { .. } => false,
        };
        if unexpanded && p.concrete {
            return Err(format!("an unexpanded {} of {kind} at the landing ({})", w.write.op(), w.at, kind = w.write.kind()));
        }
        let write = WriteRef { deed: p.deed.into(), at: w.at.clone(), index };
        // a loop over a selection inserting records of another kind (`sel.for_each(|r|
        // world.insert(..))`): each such insert is a computed insert per record of the selection
        // (as `insert_each(sel, ..)` traces), and owes its kind's locks as one
        let mut views = vec![(w.write.clone(), w.at.as_str())];
        if let Write::Each { sel, branches } = &w.write {
            for bw in branches.iter().flat_map(|b| &b.writes) {
                if let Write::Insert { kind, fields, .. } = &bw.write {
                    if *kind != sel.kind && dep.arena_of(kind) == p.decides_in {
                        views.push((Write::InsertAll { kind: kind.clone(), over: Over::Sel(sel.clone()), fields: fields.clone() }, bw.at.as_str()));
                    }
                }
            }
        }
        for (ww, at) in &views {
            // the insert's own site, where the index records it (inside a loop's body)
            let admitting = |full: &[String]| Shape::admitting(full, at);
            let kind = ww.kind();
            // When this path already holds an exclusive whole-kind lock on `kind` (`world.lock(K::all())`)
            // and `whole_kind_held` is active (so every finer holder of `kind` takes `WholeShared` before
            // its finer lock and every other writer takes `WriterWholeKind`), the exclusive whole-kind
            // lock already excludes every holder and writer of `kind` in Postgres and satisfies Lean's
            // `coarseCredit` — no redundant per-group or per-row writer lock on `kind` is needed.
            if !matches!(ww, Write::Take { .. })
                && crate::whole_kind_held(ix.watched.get(kind))
                && held.iter().any(|c| c.kind == kind && c.key.is_empty() && !c.shared)
            {
                continue;
            }
            let group = store.is_group(ww);
            // a kind some deed holds whole, shared: every write of it, a group's too
            if ix.whole_shared.contains(kind) {
                out.push(Obligation::WriterWholeKind { write: write.clone(), w: ww.clone() });
            }
            if group || matches!(ww, Write::Take { .. }) {
                if group {
                    for full in ix.watched.get(kind).into_iter().flatten() {
                        if let Some(shape) = admitting(full) {
                            out.push(Obligation::WriterOwes { write: write.clone(), w: ww.clone(), shape });
                        }
                    }
                } else {
                    out.push(Obligation::WriterTake { write: write.clone(), w: ww.clone() });
                }
            } else {
                if crate::writer_kind(kind, ix.watched.get(kind)) {
                    out.push(Obligation::WriterWholeKind { write: write.clone(), w: ww.clone() });
                }
                for full in ix.watched.get(kind).into_iter().flatten() {
                    if let Some(shape) = admitting(full) {
                        out.push(Obligation::WriterOwes { write: write.clone(), w: ww.clone(), shape });
                    }
                }
            }
            if ix.row_held.contains(kind) {
                out.push(Obligation::RowHeld { write: write.clone(), w: ww.clone(), group });
            } else if (group && matches!(ww, Write::Set { .. } | Write::Delete { .. })) || matches!(ww, Write::DeleteWhere { .. }) {
                out.push(Obligation::UnheldBulk { write: write.clone(), w: ww.clone() });
            }
        }
    }
    for (parent, child, field) in used_regions {
        out.push(Obligation::Region { parent, child, field });
    }
    Ok(out)
}

/// Does this question rest on the record its selection found, the selection pinned by a key over a
/// call a unique key is over (`lower(code)`)? Its presence asked yes, or a field of the record it
/// picked read.
pub fn found_by_expr_key(ix: &Index, a: &Asked, sel: &SelRef) -> bool {
    if ix.expr_lock_key(sel).is_none() || sel.limit.is_some() || sel.within.is_some() {
        return false;
    }
    if let Atom::NonEmpty(s) = &a.atom {
        return s == sel && a.answer == 0;
    }
    let mut leaves = Vec::new();
    for e in a.atom.exprs() {
        deep_leaves(e, &mut leaves);
    }
    leaves.iter().any(|l| matches!(l, Expr::Field { src: Src::Aggregate { sel: s, .. }, .. } if **s == *sel))
}

/// The kinds a path updates or deletes records of: a row lock on them is taken in the write's mode.
pub fn touched_kinds(landed: &[&W]) -> Vec<String> {
    landed.iter().filter(|w| matches!(w.write, Write::Set { .. } | Write::Delete { .. } | Write::DeleteWhere { .. })).map(|w| w.write.kind().to_string()).collect()
}

/// The key a kind is ordered and held by, where its fields are known.
pub fn kind_key(kind: &str) -> Option<Vec<String>> {
    kind_info(kind).map(|i| i.key.iter().map(|c| c.to_string()).collect())
}
