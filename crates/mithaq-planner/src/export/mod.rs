//! Public entry points:
//! - `export_whole`: entire catalog with one shared numbering -> `Result<Design, Vec<String>>`
//! - `export_envelope`: `Envelope` with `ArenaOffer`s & `DebugNames`
//! - `write_catalog_text_ir`: writes `mithaq-ir 1.0` `.miq` text IR batch file via
//!   `mithaq_ir::text_ir::write_batch_file`

pub mod env;
pub mod expr;
pub mod protect;
pub mod write;
pub mod written;
pub mod dependent;
pub mod guard;
pub mod sagas;
pub mod pk;
// (Lean) a read used only through one simple aggregate its landing re-checks
pub mod value_reads;
// the whole export's `groupOf` intent locks on fixed-field groupings the store backs
pub mod carry;
// (Lean) the cross-arena candidate reads the deciding keeper re-tests
pub mod proposal;
pub mod join_rows;
pub mod per_item_lookup;
pub mod per_row;
// `ClaimOwner::PerRow` locks for selection-driven `each (top z)` inline scans (Lean)
// the writer locks every deed needs in a whole design
// Phase: (parent version raises), and
pub mod whole_parent_version;
// the whole design's `Kind#row` writer locks and its `selected`/`groupOfWhere` scan locks
// the `groupOf` intent locks a whole design's writers owe on a held grouping
// the writer locks a writer's own group values pin: a move, an insert, a selection's scan
// / whole-design quick wins (full-grouping move values lock + sole top-level when lift)
// General whole-design perRow, groupOfWhere/selected, and groupOfTarget intent locks
// Whole-design Rules 2 + 4 (disjoint groupOf combine + call-valued each-insert values locks)
pub mod parent_region;
pub mod outside_versions;
pub mod wf_check;
mod collapse;
mod lower;
mod lower_finish;
mod plan_claims;
mod postpass;

use lower::export_deed_into;
use postpass::*;

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{Catalog, DeedTrace};
use mithaq_ir::{
    validate_scopes, ArenaId, ArenaOffer, BatchItem, Clause, Design, Envelope, FieldId, KindId,
    PermId, PessimisticPolicy,
};

use crate::export::env::{build_arena_offers, DeedEnv, SharedIds, CLOCK_ARENA, TIME_KIND};
use crate::export::protect::{
    build_arenas, build_kinds_and_others, declare_answers, register_answers,
};
use crate::{Deployment, Index};

/// Traces every deed in `cat` (budget 20,000 paths) and builds the catalog `Index`.
pub fn trace_and_index(cat: &Catalog, dep: &Deployment) -> (Vec<DeedTrace>, Index) {
    mithaq::inspect::quiet_panics();
    let traces: Vec<DeedTrace> = cat.with_registry(|| cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect());
    let _ = std::panic::take_hook();
    let ix = Index::build(&traces, dep);
    (traces, ix)
}

/// The (read, field) atoms of the deed's reads whose field the kind declares `Option`.
pub fn optional_atoms(env: &DeedEnv) -> guard::Optional {
    let mut out = guard::Optional::new();
    for (r, read) in env.reads.iter().enumerate() {
        let Some((name, _)) = env.shared.kinds.iter().find(|(_, k)| **k == read.kind) else { continue };
        let Some(info) = mithaq::inspect::kind_info(name) else { continue };
        for f in info.optional {
            if let Some(fid) = env.shared.field_id(name, f) {
                out.insert((r as mithaq_ir::ReadId, fid));
            }
        }
    }
    out
}

/// The optional field ids of each kind, for the `slot` atoms a read's own scan names.
pub fn optional_kinds(env: &DeedEnv) -> guard::KindOpt {
    let mut out = guard::KindOpt::new();
    for (name, k) in &env.shared.kinds {
        let Some(info) = mithaq::inspect::kind_info(name) else { continue };
        let fs: std::collections::BTreeSet<mithaq_ir::FieldId> = info.optional.iter().filter_map(|f| env.shared.field_id(name, f)).collect();
        out.insert(*k, fs);
    }
    out
}

/// The numbering of the whole design `export_whole` gives for `traces` (cached).
pub fn whole_shared(traces: &[DeedTrace]) -> Option<SharedIds> {
    let (id, tfp) = traces_fingerprint(traces);
    WHOLE.with(|w| w.borrow().as_ref().and_then(|(k, r)| (k.deeds == id && k.traces_fp == tfp).then(|| r.as_ref().ok().map(|x| x.shared.clone())).flatten()))
}

/// Each deed's call inputs and call lists, by name, as the whole design `export_whole` gives for
/// `traces` numbers them (cached): what `lockplan::ir::DesignNames::for_deed` needs.
#[allow(clippy::type_complexity)]
pub fn whole_call_names(traces: &[DeedTrace]) -> Option<Vec<(BTreeMap<String, FieldId>, BTreeMap<String, (mithaq_ir::ListSpec, Vec<String>)>)>> {
    let (id, tfp) = traces_fingerprint(traces);
    WHOLE.with(|w| w.borrow().as_ref().and_then(|(k, r)| (k.deeds == id && k.traces_fp == tfp).then(|| r.as_ref().ok().map(|x| x.calls.clone())).flatten()))
}

/// Each deed's planned locks the IR of the whole design `export_whole` gives for `traces` does not
/// name, with why (cached): the store takes them, the checker never sees them.
pub fn whole_unnamed(traces: &[DeedTrace]) -> Option<Vec<Vec<crate::spans::UnnamedLock>>> {
    let (id, tfp) = traces_fingerprint(traces);
    WHOLE.with(|w| w.borrow().as_ref().and_then(|(k, r)| (k.deeds == id && k.traces_fp == tfp).then(|| r.as_ref().ok().map(|x| x.unnamed.clone())).flatten()))
}

/// Exports an entire catalog (`traces`) into a single shared-numbering `mithaq_ir::Design`, with
/// one `ArenaOffer` per arena of the design (in arena order).
pub fn export_whole(
    ix: &Index,
    dep: &Deployment,
    traces: &[DeedTrace],
) -> Result<(Design, Vec<ArenaOffer>), Vec<String>> {
    let w = whole(ix, dep, traces)?;
    Ok((w.design.clone(), build_arena_offers(dep, &w.shared)))
}

/// The catalog's whole design and its numbering: built once per catalog (`WHOLE`).
pub(crate) struct WholeExport {
    pub design: Design,
    pub shared: SharedIds,
    /// Each deed's call inputs and call lists.
    pub calls: Vec<plan_claims::CallNames>,
    /// Each deed's planned locks the IR does not name, with why.
    pub unnamed: Vec<Vec<crate::spans::UnnamedLock>>,
}

/// The catalog's whole export, from the cache or built.
pub(crate) fn whole(ix: &Index, dep: &Deployment, traces: &[DeedTrace]) -> Result<std::rc::Rc<WholeExport>, Vec<String>> {
    let key = whole_key(ix, dep, traces);
    if let Some(r) = WHOLE.with(|w| w.borrow().as_ref().and_then(|(k, r)| (*k == key).then(|| r.clone()))) {
        return r;
    }
    let r = build_whole(ix, dep, traces).map(std::rc::Rc::new);
    WHOLE.with(|w| *w.borrow_mut() = Some((key, r.clone())));
    r
}

fn build_whole(ix: &Index, dep: &Deployment, traces: &[DeedTrace]) -> Result<WholeExport, Vec<String>> {
    // Compute the catalog lock plan up front so `export_deed_into` / `emit_clauses_and_side` can
    // consult planned locks directly without generating dead legacy claims.
    let (mut plan, errors) = crate::lockplan::CatalogLockPlan::of_deployment(traces, ix, dep);
    for e in errors {
        note!("lock plan: {e}");
    }
    let mut shared = SharedIds::default();
    let (mut design, calls, post_data) = export_whole_inner(&mut shared, ix, dep, traces, &plan)?;
    let id = traces.iter().map(|t| t.name).collect::<Vec<_>>().join(",");
    use wf_check::pass;
    // (Phase 3) a write's lock no writer of the kind may go without: where one cannot name its
    // own, none claims one
    let demand = plan.demand();
    let unwritable: BTreeSet<(String, String)> = traces.iter().enumerate().flat_map(|(j, t)| plan_claims::unnamed_writes(&design, j, t, &shared, &calls[j], &plan.deed(t.name).cloned().unwrap_or_default(), &demand)).collect();
    let dropped = plan.without_write_locks_on(&unwritable);
    let demand = plan.demand();
    let mut unnamed = Vec::with_capacity(traces.len());
    for (j, t) in traces.iter().enumerate() {
        let p = plan.deed(t.name).cloned().unwrap_or_default();
        let mut u = plan_claims::render(&mut design, j, t, &shared, &calls[j], &p, &demand);
        u.extend(dropped.iter().filter(|(d, _)| d == t.name).map(|(_, l)| plan_claims::unnamed_lock(l, plan_claims::UNWRITABLE)));
        unnamed.push(u);
    }
    // Replay constant-to-input read repins and `StoreKeys` onto the newly rendered claims.
    pass("apply_lock_repins", &mut design, |design| apply_lock_repins(design, &post_data.lock_repins));
    pass("store_keys_on_claims", &mut design, |design| {
        dependent::store_keys_on_claims(design, &shared);
    });
    // Rewrite selection-driven joined inserts now that `plan_claims::render` has populated locks.
    pass("join_rows", &mut design, |design| join_rows::apply(design, &shared, ix));
    crate::lockplan::ir::canonicalize(&mut design, &shared);
    // (Lean) a declared read used only through one simple aggregate its landing re-checks, wholly
    // in its arena, on every writing path: a `value` entry (runs after `plan_claims::render` +
    // `canonicalize` so `unique_simple_agg_of_read`, `guard_atom_stable`, and `deed_uses_guarded`
    // observe populated pessimistic claims, declared groupings, and sagas).
    pass("value_reads", &mut design, |design| {
        value_reads::apply_design(ix, dep, traces, &shared, &post_data.read_meta, &post_data.writing_conds, design);
    });
    // a deed copying from a kind it finds per item that other deeds only insert: locked, no lock
    pass("insert_only_found", &mut design, |design| per_item_lookup::insert_only(design, &shared, ix));
    // the pins over fields that may be absent the carried values added, guarded
    pass("guard_pins", &mut design, |design| dependent::guard_pins(design));
    // (Lean) a cross-arena candidate read the deciding keeper re-tests
    pass("proposal", &mut design, |design| proposal::apply(&id, design));
    // the records a lock on their owner keeps: declared, written as the owner's, not locked
    pass("parent_region", &mut design, |design| parent_region::apply(design, &shared, ix));
    // a deed deciding in an outside store that replaces, at the version read, the record it read
    pass("outside_versions", &mut design, |design| {
        outside_versions::apply(design, dep, &shared);
    });
    // a step replacing, at the version read, a record a deed read in a version-matching store
    pass("versioned_steps", &mut design, |design| outside_versions::condition_steps(design, dep, &shared));
    let scope_errs = validate_scopes(&design);
    if !scope_errs.is_empty() {
        return Err(scope_errs
            .into_iter()
            .map(|e| format!("whole scope error: {e:?}"))
            .collect());
    }
    wf_check::finished("export_whole", &design);
    Ok(WholeExport { design, shared, calls, unnamed })
}

struct DeedPostData {
    lock_repins: Vec<Vec<(KindId, FieldId, i64, FieldId)>>,
    read_meta: Vec<Vec<crate::export::env::ReadMeta>>,
    writing_conds: Vec<Vec<Vec<mithaq_ir::Pred>>>,
}

fn export_whole_inner(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    traces: &[DeedTrace],
    plan: &crate::lockplan::CatalogLockPlan,
) -> Result<(Design, Vec<plan_claims::CallNames>, DeedPostData), Vec<String>> {
    let mut deeds = Vec::with_capacity(traces.len());
    let mut arena_required: BTreeMap<ArenaId, Vec<Clause>> = BTreeMap::new();
    let mut arena_runs: BTreeMap<ArenaId, Vec<Clause>> = BTreeMap::new();
    let mut owed_by_arena: BTreeMap<ArenaId, KindId> = BTreeMap::new();
    let mut written = Vec::new();
    let mut payload = Vec::new();
    let mut references = Vec::new();
    let mut machines = Vec::new();
    let mut windows = Vec::new();
    let mut all_errors = Vec::new();
    let mut any_owed: Option<(KindId, String)> = None;
    let mut inputs_all = Vec::new();
    let mut lists_all = Vec::new();
    let mut lock_repins_all = Vec::new();
    let mut read_meta_all = Vec::new();
    let mut writing_conds_all = Vec::new();
    // Each deed's payload declarations that restate a branch's value: (deed index, the
    // declaration's index in `payload`, the branch's index), for `restate_payload_for`
    let mut payload_of: Vec<(usize, usize, usize)> = Vec::new();

    for (i, t) in traces.iter().enumerate() {
        let perm = i as PermId + 1;
        match export_deed_into(shared, ix, dep, t, perm, plan.deed(t.name)) {
            Ok((mut deed, mut side)) => {
                // a request input of a few-valued type is one of its type's values: the message's
                // own precondition. Only the whole design takes it: its arenas are the ones that
                // carry `parentVersionCas` whose arms the bound partitions.
                whole_parent_version::domain_preconditions(&mut deed, t, &side.inputs, shared);
                deeds.push(deed);
                inputs_all.push(std::mem::take(&mut side.inputs));
                lists_all.push(std::mem::take(&mut side.lists));
                lock_repins_all.push(std::mem::take(&mut side.lock_repins));
                read_meta_all.push(std::mem::take(&mut side.read_meta));
                writing_conds_all.push(std::mem::take(&mut side.writing_conds));
                for (a, cs) in side.arena_required {
                    let dst = arena_required.entry(a).or_default();
                    for c in cs {
                        if !dst.contains(&c) {
                            dst.push(c);
                        }
                    }
                }
                for (a, cs) in side.arena_runs {
                    let dst = arena_runs.entry(a).or_default();
                    for c in cs {
                        if !dst.contains(&c) {
                            dst.push(c);
                        }
                    }
                }
                if let Some(ok) = side.owed_kind {
                    owed_by_arena.insert(shared.arena_id(t.decides_in), ok);
                    any_owed.get_or_insert((ok, t.decides_in.to_string()));
                }
                for w in side.written {
                    if !written.contains(&w) {
                        written.push(w);
                    }
                }
                // The deed-local declaration index `payload_of` names, re-keyed to the
                // whole design's (`payload` keeps the first equal declaration)
                let di = deeds.len() - 1;
                for (li, p) in side.payload.into_iter().enumerate() {
                    let wi = match payload.iter().position(|x| *x == p) {
                        Some(w) => w,
                        None => {
                            payload.push(p);
                            payload.len() - 1
                        }
                    };
                    for &(_, b) in side.payload_of.iter().filter(|(i, _)| *i == li) {
                        payload_of.push((di, wi, b));
                    }
                }
                for r in side.references {
                    if !references.contains(&r) {
                        references.push(r);
                    }
                }
                for m in side.machines {
                    if !machines.contains(&m) {
                        machines.push(m);
                    }
                }
                for win in side.windows {
                    if !windows.contains(&win) {
                        windows.push(win);
                    }
                }
            }
            Err(errs) => {
                for e in errs {
                    all_errors.push(format!("{}: {e}", t.name));
                }
            }
        }
    }

    if !all_errors.is_empty() {
        return Err(all_errors);
    }

    let (owed_kind, owed_arena_name) = match any_owed {
        Some((k, n)) => (Some(k), n),
        None => (None, "Records".to_string()),
    };
    let keyed = deeds.iter().any(|d| d.key.is_some());
    register_answers(shared, keyed);
    let mut kinds = build_kinds_and_others(
        shared,
        ix,
        dep,
        None,
        owed_kind,
        &owed_arena_name,
    );
    // a whole design lists every writer as a deed: no other actor
    let others = Vec::new();
    let mut arenas = build_arenas(shared, dep, &arena_required, &arena_runs, &owed_by_arena);
    declare_answers(shared, &mut kinds, &mut arenas, keyed);

    let mut design = Design { record_bounds: Vec::new(), group_folds: Vec::new(),
        time: TIME_KIND,
        clock: CLOCK_ARENA,
        kinds,
        arenas,
        deeds,
        others,
        pessimistic: PessimisticPolicy::default(),
        written,
        payload,
        references,
        machines,
        ties: Vec::new(),
        deadlines: Vec::new(),
        timed_ties: Vec::new(),
        endings: Vec::new(),
        windows: (!windows.is_empty()).then_some(windows),
        compared: None,
        sagas: Vec::new(),
        tombs: Vec::new(),
        arena_predicates: Vec::new(),
    };

    // (addendum) written values that may be absent, assigns of optional fields
    let present: Vec<_> = inputs_all.iter().zip(traces).map(|(i, t)| guard::present_inputs(i, t.inputs.iter().map(|(n, _)| *n))).collect();
    use wf_check::pass;
    pass("split_absent_writes", &mut design, |design| guard::split_absent_writes(design, &present));
    // a re-test target is judged alone: its own `holds` guards
    pass("target_guards", &mut design, |design| guard::target_guards(design));
    // ′ pins and the presence-test hoist
    pass("design_pass", &mut design, |design| dependent::design_pass(design, shared));
    // Each deed's payload declaration states the branch value the design's passes left
    // (`restate_payload` for deed 0 in `export_deed_v2_named`)
    {
        pass("restate_payload", &mut design, |design| restate_payload_for(design, &payload_of));
    }
    // the sagas, their endings and the design's endings
    let of: Vec<sagas::DeedOf> = traces.iter().zip(&inputs_all).map(|(t, i)| sagas::DeedOf { trace: t, inputs: i }).collect();
    let applied = pass("sagas", &mut design, |design| sagas::apply(design, &of, &sagas::declarations(traces), shared));
    // an outbox entry the pass could not attach to its declaration is an error, never a design
    // checked without its saga
    if !applied.left.is_empty() {
        return Err(applied.left.into_iter().map(|l| format!("saga left out: {l}")).collect());
    }
    // (item 5.3) the tombed kinds, as `export_deed_v2_named` writes them
    {
        for l in pass("tombs", &mut design, |design| sagas::tombs(design, shared)) {
            note!("tombs (whole): {l}");
        }
    }
    // Rewrite presence-only per-item lookups (`follow k[key] all []` -> `all [?s0.-1]`);
    // pessimistic claims are rendered from `CatalogLockPlan` in `build_whole`.
    pass("per_item_lookup", &mut design, |design| per_item_lookup::apply(design, shared, ix));
    let scope_errs = validate_scopes(&design);
    if !scope_errs.is_empty() {
        return Err(scope_errs
            .into_iter()
            .map(|e| format!("whole scope error: {e:?}"))
            .collect());
    }
    Ok((
        design,
        inputs_all.into_iter().zip(lists_all).collect(),
        DeedPostData {
            lock_repins: lock_repins_all,
            read_meta: read_meta_all,
            writing_conds: writing_conds_all,
        },
    ))
}

/// Exports the whole catalog wrapped in a `mithaq_ir::Envelope` with `ArenaOffer`s and
/// `DebugNames`.
pub fn export_envelope(ix: &Index, dep: &Deployment, traces: &[DeedTrace]) -> Result<Envelope, Vec<String>> {
    let w = whole(ix, dep, traces)?;
    let shared = w.shared.clone();
    let design = w.design.clone();
    let deed_names: Vec<(PermId, String)> = traces.iter().enumerate().map(|(i, t)| (i as PermId + 1, t.name.to_string())).collect();
    let scope_errs = validate_scopes(&design);
    if !scope_errs.is_empty() {
        return Err(scope_errs
            .into_iter()
            .map(|e| format!("envelope scope error: {e:?}"))
            .collect());
    }
    let offers = build_arena_offers(dep, &shared);
    let debug_names = shared.build_debug_names(&deed_names);
    let mut env = Envelope::new(design);
    env.offers = offers;
    env.debug_names = Some(debug_names);
    Ok(env)
}

/// Wires `Catalog.arena_predicates` into `Design.arena_predicates`, resolving arena, kind, and
/// optional rejection code IDs through `shared`.
pub fn attach_arena_predicates(
    design: &mut Design,
    shared: &mut SharedIds,
    preds: &[mithaq::inspect::ArenaPredicate],
) {
    for p in preds {
        let arena = shared.arena_id(p.arena);
        let mut kinds = Vec::with_capacity(p.kinds.len());
        for k in p.kinds {
            let kid = shared.kind_id(k.name);
            if !design.kinds.iter().any(|dk| dk.kind == kid) {
                let k_arena = shared.arena_id(k.arena);
                let fields = (0..k.fields.len() as FieldId).collect();
                design.kinds.push(mithaq_ir::Kind::new(kid, k_arena, fields));
            }
            kinds.push(kid);
        }
        let trust = match p.trust {
            mithaq::inspect::PredicateTrust::SmtChecked { solver, digest } => {
                mithaq_ir::PredicateTrust::SmtChecked {
                    solver: solver.to_string(),
                    digest: digest.to_string(),
                }
            }
            mithaq::inspect::PredicateTrust::StoreAssumed { mechanism } => {
                mithaq_ir::PredicateTrust::StoreAssumed {
                    mechanism: mechanism.to_string(),
                }
            }
        };
        let code = p.code.map(|c| shared.text_id(c));
        design.arena_predicates.push(mithaq_ir::ArenaPredicate {
            id: p.id.to_string(),
            arena,
            kinds,
            label: p.label.to_string(),
            trust,
            code,
        });
    }
}

/// Exports a whole `mithaq::inspect::Catalog` (including `arena_predicates`) to a consolidated
/// `Design` + `ArenaOffer` list.
pub fn export_catalog(
    cat: &Catalog,
    dep: &Deployment,
) -> Result<(Design, Vec<ArenaOffer>), Vec<String>> {
    let traces: Vec<DeedTrace> = cat.with_registry(|| cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect());
    let ix = Index::build(&traces, dep);
    let w = whole(&ix, dep, &traces)?;
    let (mut design, mut shared) = (w.design.clone(), w.shared.clone());
    let offers = build_arena_offers(dep, &shared);
    if !cat.arena_predicates.is_empty() {
        attach_arena_predicates(&mut design, &mut shared, &cat.arena_predicates);
    }
    Ok((design, offers))
}

/// Writes a batch of `BatchItem`s as a `mithaq-ir 1.0` `.miq` text IR file via `mithaq_ir::text_ir::write_batch_file`.
pub fn write_catalog_text_ir(
    path: &std::path::Path,
    items: &[BatchItem],
    flat: bool,
) -> std::io::Result<()> {
    mithaq_ir::text_ir::write_batch_file(path, items, flat)
}


// The whole export's cache key: the catalog's traces, deployment and index, fingerprinted.

#[derive(Clone, PartialEq, Eq)]
struct WholeKey {
    deeds: String,
    dep_fp: u64,
    ix_fp: u64,
    traces_fp: u64,
}

fn fnv1a_bytes(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(0x100000001b3);
}

fn fnv1a_str(h: &mut u64, s: &str) {
    fnv1a_bytes(h, s.as_bytes());
}

fn traces_fingerprint(traces: &[DeedTrace]) -> (String, u64) {
    let deeds = traces.iter().map(|t| t.name).collect::<Vec<_>>().join(",");
    let mut h: u64 = 0xcbf29ce484222325;
    for t in traces {
        fnv1a_str(&mut h, t.name);
        fnv1a_str(&mut h, t.decides_in);
        fnv1a_bytes(&mut h, &t.paths.len().to_le_bytes());
        fnv1a_bytes(&mut h, &t.sites.len().to_le_bytes());
        fnv1a_bytes(&mut h, &t.entered.len().to_le_bytes());
        fnv1a_bytes(&mut h, &t.reached.len().to_le_bytes());
        for s in &t.sites {
            fnv1a_str(&mut h, &s.at());
        }
        for v in t.variants {
            fnv1a_str(&mut h, v);
        }
    }
    (deeds, h)
}

fn whole_key(ix: &Index, dep: &Deployment, traces: &[DeedTrace]) -> WholeKey {
    let (deeds, traces_fp) = traces_fingerprint(traces);
    let mut dep_fp: u64 = 0xcbf29ce484222325;
    for (arena, keeper) in &dep.keepers {
        fnv1a_str(&mut dep_fp, arena);
        fnv1a_str(&mut dep_fp, &format!("{keeper:?}"));
    }
    let mut ix_fp: u64 = 0xcbf29ce484222325;
    for (kind, facts) in &ix.writes {
        fnv1a_str(&mut ix_fp, kind);
        fnv1a_bytes(&mut ix_fp, &facts.len().to_le_bytes());
        if let Some(info) = mithaq::inspect::kind_info(kind) {
            fnv1a_str(&mut ix_fp, info.arena);
            for (fname, fty) in info.fields {
                fnv1a_str(&mut ix_fp, fname);
                fnv1a_str(&mut ix_fp, &format!("{fty:?}"));
            }
        }
    }
    for (kind, shapes) in &ix.watched {
        fnv1a_str(&mut ix_fp, kind);
        for s in shapes {
            for col in s {
                fnv1a_str(&mut ix_fp, col);
            }
        }
    }
    for (kind, keys) in &ix.uniques {
        fnv1a_str(&mut ix_fp, kind);
        for k in keys {
            for col in k {
                fnv1a_str(&mut ix_fp, col);
            }
        }
    }
    for (kind, keys) in &ix.nullable {
        fnv1a_str(&mut ix_fp, kind);
        for k in keys {
            for col in k {
                fnv1a_str(&mut ix_fp, col);
            }
        }
    }
    for k in &ix.row_held {
        fnv1a_str(&mut ix_fp, k);
    }
    ix_fp ^= ix.claim_checks.len() as u64;
    WholeKey { deeds, dep_fp, ix_fp, traces_fp }
}

thread_local! {
    /// The whole export of the catalog the last export read (by its traces, deployment, and index).
    static WHOLE: std::cell::RefCell<Option<(WholeKey, Result<std::rc::Rc<WholeExport>, Vec<String>>)>> = const { std::cell::RefCell::new(None) };
}
