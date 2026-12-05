//! The deeds' claims, read from the catalog's lock plan (`lockplan`), each in the whole design's
//! numbering.
//! No rule here decides a lock: the plan did, the renderer (`lockplan::ir`) names it.

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::DeedTrace;
use mithaq_ir::{Design, FieldId, ListSpec};

use crate::export::env::SharedIds;
use crate::lockplan::ir::{to_claims, DesignNames};
use crate::lockplan::{Demand, DeedLockPlan, Origin};

/// A deed's call inputs and call lists, by name.
pub type CallNames = (BTreeMap<String, FieldId>, BTreeMap<String, (ListSpec, Vec<String>)>);

/// The granules (`Demand::key`) of deed `j`'s non-intent write locks the IR cannot name in
/// `design` (a writer's lock owed to a holder, its own record's key lock).
pub fn unnamed_writes(design: &Design, j: usize, t: &DeedTrace, shared: &SharedIds, call: &CallNames, plan: &DeedLockPlan, demand: &Demand) -> BTreeSet<(String, String)> {
    let mut design = design.clone();
    let mut names = DesignNames::for_deed(&design, j, t, shared, &call.0, &call.1);
    names.groupings = design.kinds.iter().map(|k| (k.kind, k.groupings.clone())).collect();
    names.declare(&mut design, plan);
    to_claims(&names, plan, Some(demand))
        .unnamed
        .iter()
        .filter(|(l, _)| matches!(l.origin, Origin::Write(_)) && l.mode != crate::lockplan::LockMode::Intent && demand.demanded(l))
        .map(|(l, _)| Demand::key(&l.kind, &l.granularity))
        .collect()
}

/// Deed `j`'s claims rendered into `design` (its kinds declare the groupings they use), its carried
/// values written into it, its commit mode set; the locks of its plan the IR does not name, each
/// with why (`Rendered::unnamed`).
pub fn render(design: &mut Design, j: usize, t: &DeedTrace, shared: &SharedIds, call: &CallNames, plan: &DeedLockPlan, demand: &Demand) -> Vec<crate::spans::UnnamedLock> {
    let mut names = DesignNames::for_deed(design, j, t, shared, &call.0, &call.1);
    names.groupings = design.kinds.iter().map(|k| (k.kind, k.groupings.clone())).collect();
    names.declare(design, plan);
    let deed = to_claims(&names, plan, Some(demand));
    let d = &mut design.deeds[j];
    d.protections.pessimistic = deed.claims;
    names.carry.borrow().apply(d);
    // its commit mode: locked where it claims a lock
    d.claimed = d.protections.all_claims().next().is_some();
    deed.unnamed.iter().map(|(l, why)| unnamed_lock(l, why)).collect()
}

/// A planned lock the IR leaves out, as `spans.json` records it (`exclusive key lock`, `shared
/// intent (venue) group lock`).
pub fn unnamed_lock(l: &crate::lockplan::PlannedLock, why: &str) -> crate::spans::UnnamedLock {
    use crate::lockplan::{Granularity as G, LockMode as M};
    let mode = match l.mode {
        M::Exclusive => "exclusive",
        M::Shared => "shared",
        M::Intent => "shared intent",
    };
    let on = match &l.granularity {
        G::Key => "key".to_string(),
        G::WholeKind => "whole-kind".to_string(),
        G::Fields { cols, call: None } => format!("({}) group", cols.join(", ")),
        G::Fields { call: Some(k), .. } => format!("{k} group"),
        G::Join { col, target, target_col } => format!("{col} > {target}.{target_col} group"),
    };
    crate::spans::UnnamedLock { kind: l.kind.clone(), what: format!("{mode} {on} lock"), why: why.to_string() }
}

/// Why `CatalogLockPlan::without_write_locks_on` left a write's lock out.
pub const UNWRITABLE: &str = "a write lock some writer of the kind cannot claim on this granule: no writer claims one";
