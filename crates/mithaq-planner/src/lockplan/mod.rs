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
    let asked = serde_json::to_value(p.asked).unwrap_or_default();
    for l in &mut locks {
        if let (Role::Writer, LockTarget::Record { key }, LockMode::Exclusive) = (l.role, &l.target, l.mode) {
            let rec = serde_json::to_value(mithaq::inspect::Src::Rec { kind: l.kind.clone(), key: key.clone() }).unwrap_or_default();
            if contains(&asked, &rec) {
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

/// `j` holds the subtree `x`.
pub(crate) fn contains(j: &serde_json::Value, x: &serde_json::Value) -> bool {
    j == x
        || match j {
            serde_json::Value::Array(a) => a.iter().any(|y| contains(y, x)),
            serde_json::Value::Object(m) => m.values().any(|y| contains(y, x)),
            _ => false,
        }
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
        Self::build_by(traces, ix, dep, &|_| Box::new(store))
    }

    /// [`CatalogLockPlan::build`], each deed's paths seen by the store its deciding keeper names
    /// (`Keeper::view`; a keeper with none: [`Neutral`]): what the export claims.
    pub fn of_deployment(traces: &[DeedTrace], ix: &Index, dep: &Deployment) -> (CatalogLockPlan, Vec<String>) {
        Self::build_by(traces, ix, dep, &|t| dep.keeper(t.decides_in).map_or_else(|| Box::new(Neutral) as Box<dyn StoreView>, |k| k.store_view()))
    }

    fn build_by<'s>(traces: &[DeedTrace], ix: &Index, dep: &Deployment, store_of: &dyn Fn(&DeedTrace) -> Box<dyn StoreView + 's>) -> (CatalogLockPlan, Vec<String>) {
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
