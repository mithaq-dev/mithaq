//! One lock plan per catalog, read by both renderers: the IR's claims ([`ir`], whole.miq) and
//! the store's landing (`mithaq_pg::lockplan_sql`). Built in three phases from what the store reads (traces, the catalog's `Index`, the deployment), never from the IR:
//!
//! 1. [`obligations`]: what each traced path owes (a guarded question's selection, a record it
//!    reads by key, a write some holder constrains, a region it relies on);
//! 2. [`synthesize`]: each obligation's locks, with their store form and whether the IR claims
//!    them;
//! 3. [`reconcile`]: duplicates merged, a key held exclusively not also held shared, the canonical
//!    order, and the gate (`S1`: the store takes at least what the IR claims).
//!
//! The Postgres landing (`mithaq_pg::sql::landing`) takes exactly the locks of its path's plan,
//! rendered by `mithaq_pg::lockplan_sql`; the export's claims read it from Stage 3 on
//! (`mithaq-pg/tests/lockplan_shadow.rs` compares it with today's claims).

pub mod ir;
pub mod obligations;
pub mod reconcile;
pub mod synthesize;
pub mod types;

pub use obligations::{none_covered, Neutral, PathIn, StoreView};
pub use types::*;

use mithaq::inspect::{DeedTrace, Outcome};

use crate::{Deployment, Index};

/// One path's plan: Phase 1, 2 and 3. `Err` where the landing cannot be built at all (a kind
/// with no table) or where a lock breaks `S1`; an obligation no lock form discharges is a
/// refusal recorded in the plan.
pub fn path_plan(ix: &Index, dep: &Deployment, store: &dyn StoreView, p: &PathIn) -> Result<PathLockPlan, String> {
    let obligations = obligations::path_obligations(ix, dep, store, p)?;
    let synth = synthesize::Synth { ix, dep, store, p };
    let mut refusals = Vec::new();
    let mut locks = Vec::new();
    let mut regions = Vec::new();
    for o in &obligations {
        if let obligations::Obligation::Region { parent, child, field } = o {
            regions.push((parent.clone(), child.clone(), field.clone()));
        }
        locks.extend(synth.locks(o, &mut refusals));
    }
    // (I17) a writer's key lock on a record the path asks about by that key also keeps the read:
    // it is the path's holder lock on the record
    for l in &mut locks {
        if let (Role::Writer, LockTarget::Record { key }, LockMode::Exclusive) = (l.role, &l.target, l.mode) {
            if asked_mentions_rec(p.asked, &l.kind, key) {
                l.role = Role::Holder;
            }
        }
    }
    let mut locks = reconcile::shadow(reconcile::subsume_narrower(reconcile::merge(locks)));
    // (I18) a deed that writes a kind holds no unshadowed record of it shared: Lean's
    // `hasSharedWriter` (a writer of the kind holding a shared lock on its key that no exclusive
    // lock of the deed shadows) would leave no shared lock on the key — another deed's held read
    // of a joined record (`perRow`) among them — covering its read. Upgraded when this path writes
    // the kind (covering distinct-key read+update like `copy_cap`) or the deed inserts into the
    // kind without updating/deleting by key (covering cross-branch read+insert).
    let writes_here = |k: &str| {
        p.writes.iter().any(|w| {
            dep.arena_of(w.write.kind()) == p.decides_in
                && !matches!(w.step, mithaq::inspect::Step::Outbox { .. } | mithaq::inspect::Step::Before)
                && w.write.kind() == k
        })
    };
    let insert_only_deed = |k: &str| {
        let mine: Vec<&crate::WriteFact> = ix.writes.get(k).into_iter().flatten().filter(|f| f.deed == p.deed).collect();
        !mine.is_empty() && !mine.iter().any(|f| matches!(f.what, crate::WKind::Update { .. } | crate::WKind::Delete))
    };
    let exclusive_keys: Vec<(String, String, LockTarget)> = locks
        .iter()
        .filter(|o| o.mode == LockMode::Exclusive && o.granularity == Granularity::Key && o.exported == Exported::Claim)
        .map(|o| (o.arena.clone(), o.kind.clone(), o.target.clone()))
        .collect();
    for l in &mut locks {
        if (l.role, l.mode, &l.granularity, &l.exported) == (Role::Holder, LockMode::Shared, &Granularity::Key, &Exported::Claim)
            && (writes_here(&l.kind) || insert_only_deed(&l.kind))
            && !exclusive_keys.iter().any(|(a, k, t)| a == &l.arena && k == &l.kind && t == &l.target)
        {
            l.mode = LockMode::Exclusive;
            if let StoreForm::RowLock { strength, .. } = &mut l.store {
                *strength = RowStrength::Update;
            }
        }
    }
    let locks = reconcile::reconcile(locks)?;
    Ok(PathLockPlan { deed: p.deed.into(), path: p.path, locks, regions, refusals })
}

/// Structural equality on [`mithaq::inspect::Expr`], ignoring runtime-only `val`/`f` fields.
fn expr_eq_structural(a: &mithaq::inspect::Expr, b: &mithaq::inspect::Expr) -> bool {
    use mithaq::inspect::{Atom, Expr, SelRef, Src};
    fn src_eq(a: &Src, b: &Src) -> bool {
        match (a, b) {
            (Src::Rec { kind: k1, key: ky1 }, Src::Rec { kind: k2, key: ky2 }) => {
                k1 == k2 && key_eq(ky1, ky2)
            }
            (Src::Elem { kind: k1, depth: d1 }, Src::Elem { kind: k2, depth: d2 }) => {
                k1 == k2 && d1 == d2
            }
            (Src::Aggregate { sel: s1, order: o1 }, Src::Aggregate { sel: s2, order: o2 }) => {
                o1 == o2 && sel_eq(s1, s2)
            }
            _ => false,
        }
    }
    fn key_eq(a: &[(String, Expr)], b: &[(String, Expr)]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|((k1, e1), (k2, e2))| k1 == k2 && expr_eq_structural(e1, e2))
    }
    fn atom_eq(a: &Atom, b: &Atom) -> bool {
        match (a, b) {
            (Atom::Cmp { l: l1, op: o1, r: r1 }, Atom::Cmp { l: l2, op: o2, r: r2 }) => {
                o1 == o2 && expr_eq_structural(l1, l2) && expr_eq_structural(r1, r2)
            }
            (Atom::Truth(x), Atom::Truth(y)) | (Atom::Null(x), Atom::Null(y)) => {
                expr_eq_structural(x, y)
            }
            (Atom::Variant { e: e1, of: o1 }, Atom::Variant { e: e2, of: o2 }) => {
                o1 == o2 && expr_eq_structural(e1, e2)
            }
            (Atom::Exists { kind: k1, key: ky1 }, Atom::Exists { kind: k2, key: ky2 }) => {
                k1 == k2 && key_eq(ky1, ky2)
            }
            (Atom::NonEmpty(s1), Atom::NonEmpty(s2)) => sel_eq(s1, s2),
            (Atom::In { e: e1, list: l1 }, Atom::In { e: e2, list: l2 }) => {
                expr_eq_structural(e1, e2) && expr_eq_structural(l1, l2)
            }
            _ => false,
        }
    }
    fn sel_eq(a: &SelRef, b: &SelRef) -> bool {
        a.kind == b.kind
            && a.depth == b.depth
            && a.order == b.order
            && a.site == b.site
            && a.lock_by == b.lock_by
            && match (&a.limit, &b.limit) {
                (Some(x), Some(y)) => expr_eq_structural(x, y),
                (None, None) => true,
                _ => false,
            }
            && a.pred.len() == b.pred.len()
            && a.pred.iter().zip(&b.pred).all(|(c1, c2)| {
                c1.len() == c2.len()
                    && c1.iter().zip(c2).all(|(x, y)| x.answer == y.answer && atom_eq(&x.atom, &y.atom))
            })
            && match (&a.within, &b.within) {
                (Some(x), Some(y)) => sel_eq(x, y),
                (None, None) => true,
                _ => false,
            }
    }
    match (a, b) {
        (Expr::Lit(x), Expr::Lit(y)) => x == y,
        (Expr::Input(x), Expr::Input(y)) => x == y,
        (Expr::Old, Expr::Old) => true,
        (Expr::Field { src: s1, field: f1, .. }, Expr::Field { src: s2, field: f2, .. }) => {
            f1 == f2 && src_eq(s1, s2)
        }
        (Expr::Agg { sel: s1, op: o1, field: f1, .. }, Expr::Agg { sel: s2, op: o2, field: f2, .. }) => {
            o1 == o2 && f1 == f2 && sel_eq(s1, s2)
        }
        (Expr::Bin { op: o1, l: l1, r: r1 }, Expr::Bin { op: o2, l: l2, r: r2 }) => {
            o1 == o2 && expr_eq_structural(l1, l2) && expr_eq_structural(r1, r2)
        }
        (Expr::Call { name: n1, args: a1, .. }, Expr::Call { name: n2, args: a2, .. }) => {
            n1 == n2 && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x, y)| expr_eq_structural(x, y))
        }
        (Expr::If { test: t1, then: a1, els: b1 }, Expr::If { test: t2, then: a2, els: b2 }) => {
            atom_eq(t1, t2) && expr_eq_structural(a1, a2) && expr_eq_structural(b1, b2)
        }
        _ => false,
    }
}

/// Whether any asked question in `asked` contains a `Src::Rec { kind, key }` reference.
fn asked_mentions_rec(asked: &[mithaq::inspect::Asked], kind: &str, key: &[(String, mithaq::inspect::Expr)]) -> bool {
    use mithaq::inspect::{Atom, Expr, SelRef, Src};
    fn key_eq(a: &[(String, Expr)], b: &[(String, Expr)]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|((k1, e1), (k2, e2))| k1 == k2 && expr_eq_structural(e1, e2))
    }
    fn in_sel(sel: &SelRef, kind: &str, key: &[(String, Expr)]) -> bool {
        sel.pred.iter().flatten().any(|l| in_atom(&l.atom, kind, key))
            || sel.limit.as_ref().is_some_and(|e| in_expr(e, kind, key))
            || sel.within.as_deref().is_some_and(|w| in_sel(w, kind, key))
    }
    fn in_expr(e: &Expr, kind: &str, key: &[(String, Expr)]) -> bool {
        match e {
            Expr::Field { src, .. } => match src {
                Src::Rec { kind: k, key: ky } => {
                    (k == kind && key_eq(ky, key)) || ky.iter().any(|(_, x)| in_expr(x, kind, key))
                }
                Src::Aggregate { sel, .. } => in_sel(sel, kind, key),
                Src::Elem { .. } => false,
            },
            Expr::Agg { sel, .. } => in_sel(sel, kind, key),
            Expr::Bin { l, r, .. } => in_expr(l, kind, key) || in_expr(r, kind, key),
            Expr::Call { args, .. } => args.iter().any(|x| in_expr(x, kind, key)),
            Expr::If { test, then, els } => {
                in_atom(test, kind, key) || in_expr(then, kind, key) || in_expr(els, kind, key)
            }
            Expr::Lit(_) | Expr::Input(_) | Expr::Old => false,
        }
    }
    fn in_atom(a: &Atom, kind: &str, key: &[(String, Expr)]) -> bool {
        match a {
            Atom::NonEmpty(sel) => in_sel(sel, kind, key),
            other => other.exprs().iter().any(|e| in_expr(e, kind, key)),
        }
    }
    asked.iter().any(|a| in_atom(&a.atom, kind, key))
}

/// The plans of a deed's traced paths that end in writes (on its trace: no values).
pub fn trace_plans(ix: &Index, dep: &Deployment, store: &dyn StoreView, t: &DeedTrace) -> Vec<Result<PathLockPlan, String>> {
    t.paths
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let Outcome::Done { writes } = &p.outcome else { return None };
            let input = PathIn { deed: t.name, path: i, decides_in: t.decides_in, asked: &p.asked, locks: &p.locks, writes, concrete: false, guarding: true, covered: &obligations::none_covered };
            Some(path_plan(ix, dep, store, &input))
        })
        .collect()
}

impl CatalogLockPlan {
    /// Every deed's plan, in trace order: the union of its paths' plans. A path whose plan could
    /// not be built is left out and named in `errors`.
    pub fn build(traces: &[DeedTrace], ix: &Index, dep: &Deployment, store: &dyn StoreView) -> (CatalogLockPlan, Vec<String>) {
        Self::build_by(traces.iter(), ix, dep, &|_| Box::new(store))
    }

    /// [`CatalogLockPlan::build`], each deed's paths seen by the store its deciding keeper names
    /// (`Keeper::view`; a keeper with none: [`Neutral`]): what the export claims.
    pub fn of_deployment(traces: &[DeedTrace], ix: &Index, dep: &Deployment) -> (CatalogLockPlan, Vec<String>) {
        Self::build_by(traces.iter(), ix, dep, &|t| dep.keeper(t.decides_in).map_or_else(|| Box::new(Neutral) as Box<dyn StoreView>, |k| k.store_view()))
    }

    /// [`CatalogLockPlan::of_deployment`] over borrowed `&DeedTrace` references (avoids cloning).
    pub fn of_deployment_refs(traces: &[&DeedTrace], ix: &Index, dep: &Deployment) -> (CatalogLockPlan, Vec<String>) {
        Self::build_by(traces.iter().copied(), ix, dep, &|t| dep.keeper(t.decides_in).map_or_else(|| Box::new(Neutral) as Box<dyn StoreView>, |k| k.store_view()))
    }

    fn build_by<'a, 's>(traces: impl IntoIterator<Item = &'a DeedTrace>, ix: &Index, dep: &Deployment, store_of: &dyn Fn(&DeedTrace) -> Box<dyn StoreView + 's>) -> (CatalogLockPlan, Vec<String>) {
        let mut errors = Vec::new();
        let mut deeds = Vec::new();
        for t in traces {
            let store = store_of(t);
            let mut paths = Vec::new();
            for r in trace_plans(ix, dep, &*store, t) {
                match r {
                    Ok(p) => paths.push(p),
                    Err(e) => errors.push(format!("{}: {e}", t.name)),
                }
            }
            deeds.push(reconcile::union(t.name, &paths));
        }
        (CatalogLockPlan { deeds }, errors)
    }

    pub fn deed(&self, name: &str) -> Option<&DeedLockPlan> {
        self.deeds.iter().find(|d| d.deed == name)
    }
}

/// The granules some deed of the catalog claims as a holder: (kind, granularity). A writer's lock
/// is owed to a holder's claim; where no deed claims the granule as a holder, the writer's lock is
/// still taken by the store but not claimed (it would only make the writer a holder of its own
/// write, which Lean then asks every writer of the kind to respect).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Demand(pub std::collections::BTreeSet<(String, String)>);

impl Demand {
    /// A grouping over exactly the kind's key columns is its key (I16, as the IR renders it).
    pub fn key(kind: &str, g: &Granularity) -> (String, String) {
        let key_cols = |cols: &[String]| mithaq::inspect::kind_info(kind).is_some_and(|i| i.key.len() == cols.len() && i.key.iter().all(|k| cols.iter().any(|c| c == k)));
        let g = match g {
            Granularity::Fields { cols, call: None } if key_cols(cols) => &Granularity::Key,
            g => g,
        };
        (kind.to_string(), format!("{g:?}"))
    }

    pub fn demanded(&self, l: &PlannedLock) -> bool {
        l.role == Role::Holder || l.granularity == Granularity::WholeKind || self.0.contains(&Demand::key(&l.kind, &l.granularity))
    }
}

impl CatalogLockPlan {
    /// Every write's lock (a writer's, or its own key's: I17) on the granules `unwritable` names,
    /// left out: some writer of the kind cannot claim its lock there, so no write claims one (a
    /// non-intent write lock binds every writer of its kind to stand with it). The locks left out,
    /// by deed.
    pub fn without_write_locks_on(&mut self, unwritable: &std::collections::BTreeSet<(String, String)>) -> Vec<(String, PlannedLock)> {
        let mut out = Vec::new();
        for d in &mut self.deeds {
            let (gone, kept) = std::mem::take(&mut d.locks).into_iter().partition(|l| matches!(l.origin, Origin::Write(_)) && l.mode != LockMode::Intent && unwritable.contains(&Demand::key(&l.kind, &l.granularity)));
            d.locks = kept;
            out.extend(gone.into_iter().map(|l: PlannedLock| (d.deed.clone(), l)));
        }
        out
    }

    /// The granules the catalog's holders claim.
    pub fn demand(&self) -> Demand {
        Demand(self.deeds.iter().flat_map(|d| d.locks.iter()).filter(|l| l.role == Role::Holder && l.exported == Exported::Claim).map(|l| Demand::key(&l.kind, &l.granularity)).collect())
    }
}

impl DeedLockPlan {
    /// The locks one path takes.
    pub fn branch(&self, path: usize) -> DeedLockPlan {
        DeedLockPlan { deed: self.deed.clone(), locks: self.locks.iter().filter(|l| l.branches.contains(&path)).cloned().collect(), groupings: self.groupings.clone(), regions: self.regions.clone() }
    }

    /// Every path some lock of the plan names.
    pub fn paths(&self) -> std::collections::BTreeSet<usize> {
        self.locks.iter().flat_map(|l| l.branches.iter().copied()).collect()
    }
}
