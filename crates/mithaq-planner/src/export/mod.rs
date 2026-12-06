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
mod plan_claims;
mod postpass;
use postpass::*;

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use mithaq_ir::{
    canonicalize_pred, validate_scopes, ArenaId, ClaimOwner, FieldId, GroupingSpec, ReadId, ArenaOffer, BatchItem, BeforeMsg, Clause, Deed,
    DeedCase, DeedProtections, OptimisticCheck, PessimisticPolicy,
    Design, Envelope, KindId, PayloadDecl, PermId, Pred, Premise, Query, ReadSource, Val, Write,
    WrittenDecl,
};
use mithaq::inspect::{Catalog, DeedTrace, Outcome, PathModel, ReadRef, Step, Value, W};

use crate::export::env::{build_arena_offers, DeedEnv, SharedIds, CLOCK_ARENA, TIME_KIND};
use crate::export::expr::{
    collect_atom_lists, elem_leaf, free_elem_depths_atom, is_tautology, translate_top_atom,
    translate_top_val, translate_val,
};
use crate::export::protect::{declare_answers, found_key_input_pass, register_answers, 
    build_arenas, build_kinds_and_others, emit_claims, emit_clauses_and_side, DeedSide,
    QuestionRecord,
};
use crate::export::write::{
    are_complementary_preds, collapse_write_set, collect_variant_domains, dnf_to_pred,
    merge_payloads, path_top_picks, simplify_dnf, split_conjuncts, translate_path_writes,
    ListEachRead,
};
use crate::{inserted_kinds, kinds_read, path_questions, split_answers, Deployment, Index, Verdict};

/// Threshold above which combinatorial done paths sharing `(before, owed)` are factored into
/// `Write::When` + `Val::Ite`.
const COLLAPSE_PATH_THRESHOLD: usize = 12;

/// Traces every deed in `cat` (budget 20,000 paths) and builds the catalog `Index`.
pub fn trace_and_index(cat: &Catalog, dep: &Deployment) -> (Vec<DeedTrace>, Index) {
    mithaq::inspect::quiet_panics();
    let traces: Vec<DeedTrace> = cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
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
    let mut shared = SharedIds::default();
    let (mut design, calls) = export_whole_inner(&mut shared, ix, dep, traces)?;
    let id = traces.iter().map(|t| t.name).collect::<Vec<_>>().join(",");
    use wf_check::pass;
    // the claims: the catalog's lock plan, each deed's paths' locks
    let (mut plan, errors) = crate::lockplan::CatalogLockPlan::of_deployment(traces, ix, dep);
    for e in errors {
        note!("lock plan: {e}");
    }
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
    crate::lockplan::ir::canonicalize(&mut design, &shared);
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
    wf_check::finished("export_whole", &design);
    Ok(WholeExport { design, shared, calls, unnamed })
}

fn export_whole_inner(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    traces: &[DeedTrace],
) -> Result<(Design, Vec<plan_claims::CallNames>), Vec<String>> {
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
    // Each deed's payload declarations that restate a branch's value: (deed index, the
    // declaration's index in `payload`, the branch's index), for `restate_payload_for`
    let mut payload_of: Vec<(usize, usize, usize)> = Vec::new();

    for (i, t) in traces.iter().enumerate() {
        let perm = i as PermId + 1;
        match export_deed_into(shared, ix, dep, t, perm) {
            Ok((mut deed, mut side)) => {
                // a request input of a few-valued type is one of its type's values: the message's
                // own precondition. Only the whole design takes it: its arenas are the ones that
                // carry `parentVersionCas` whose arms the bound partitions.
                whole_parent_version::domain_preconditions(&mut deed, t, &side.inputs, shared);
                // the groupings a joined read's lock names, before the kinds are built
                per_row::register(&deed, shared, ix);
                deeds.push(deed);
                inputs_all.push(std::mem::take(&mut side.inputs));
                lists_all.push(std::mem::take(&mut side.lists));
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
    // the `perRow` locks of every deed's selection-driven inline scans
    // every deed's selection-driven inline scans, lookups per item and joined inserts, restated
    pass("per_row", &mut design, |design| per_row::apply(design, shared, ix));
    pass("per_item_lookup", &mut design, |design| per_item_lookup::apply(design, shared, ix));
    pass("join_rows", &mut design, |design| join_rows::apply(design, shared, ix));
    let scope_errs = validate_scopes(&design);
    if !scope_errs.is_empty() {
        return Err(scope_errs
            .into_iter()
            .map(|e| format!("whole scope error: {e:?}"))
            .collect());
    }
    Ok((design, inputs_all.into_iter().zip(lists_all).collect()))
}

/// Exports the whole catalog wrapped in a `mithaq_ir::Envelope` with `ArenaOffer`s and
/// `DebugNames`.
pub fn export_envelope(ix: &Index, dep: &Deployment, traces: &[DeedTrace]) -> Result<Envelope, Vec<String>> {
    let w = whole(ix, dep, traces)?;
    let shared = w.shared.clone();
    let mut design = w.design.clone();
    let deed_names: Vec<(PermId, String)> = traces.iter().enumerate().map(|(i, t)| (i as PermId + 1, t.name.to_string())).collect();
    let scope_errs = validate_scopes(&design);
    if !scope_errs.is_empty() {
        return Err(scope_errs
            .into_iter()
            .map(|e| format!("envelope scope error: {e:?}"))
            .collect());
    }
    // (Lean) a cross-arena candidate read the deciding keeper re-tests; the key is the design's
    // deed list
    let skey = traces.iter().map(|t| t.name).collect::<Vec<_>>().join(",");
    proposal::apply(&skey, &mut design);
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
    let traces: Vec<DeedTrace> = cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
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

// ---------------------------------------------------------------------------
// Core Per-Deed Lowering
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct LoweredPath {
    conds: Vec<Pred>,
    writes: Vec<Write>,
    payload: Vec<Val>,
    payload_labeled: Vec<(String, Val)>,
    /// the answer as stated it (without `PathModel::answered`): what paths group by, so stating
    /// every answer splits no case and changes no plan
    payload_key: Vec<Val>,
    /// `payload_key` by label, as aligned when declared a slot
    payload_key_labeled: Vec<(String, Val)>,
    before: Vec<BeforeMsg>,
    owed: Vec<Rc<Write>>,
    /// The outbox's messages, apart from `owed` while paths are grouped: a message sent on some
    /// paths only does not split a group (it is a `when` in its outbox).
    sent: Vec<Rc<Write>>,
    retest_cond: (bool, bool),
    accepted_conds: Vec<(Pred, bool)>,
}

/// A question about a loop's element or a list item (asked per item, inside `each`).
fn atom_is_per_item(a: &mithaq::inspect::Atom) -> bool {
    let mut ds = BTreeSet::new();
    free_elem_depths_atom(a, &mut ds);
    let mut ls = BTreeSet::new();
    collect_atom_lists(a, &mut ls);
    !ds.is_empty() || !ls.is_empty()
}

fn refusing_label(plain: &[mithaq::inspect::Asked]) -> Option<String> {
    plain.iter().rev().find_map(|a| {
        a.preconditions()
            .flatten()
            .filter(|l| !is_value_label(l) && !l.starts_with(mithaq::inspect::ANSWER))
            .last()
            .map(String::from)
    })
}

fn is_value_label(l: &str) -> bool {
    l.starts_with("value of ") || l.starts_with(mithaq::inspect::SOURCE)
}



fn export_deed_into(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    t: &DeedTrace,
    perm: PermId,
) -> Result<(Deed, DeedSide), Vec<String>> {
    export_deed_inner(shared, ix, dep, t, perm)
}

fn export_deed_inner(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    t: &DeedTrace,
    perm: PermId,
) -> Result<(Deed, DeedSide), Vec<String>> {
    if t.truncated {
        return Err(vec![format!(
            "{}: trace truncated (>20000 paths)",
            t.name
        )]);
    }

    let mut env = DeedEnv::new(shared, t.decides_in, dep, ix);

    // Pre-register request inputs in deterministic order.
    for (name, _) in &t.inputs {
        env.input_id(name);
    }
    // The request's call lists: the inputs the trace iterates as `name[*]`.
    {
        let seen = format!("{:?}", t.paths);
        for (name, ty) in &t.inputs {
            if *ty == mithaq::inspect::Ty::Raw && seen.contains(&format!("Input(\"{name}[*]")) {
                env.call_lists.insert(name.to_string());
            }
        }
    }

    // Collect `ReadRef::Elems` stand-ins (`rows()`).
    for p in &t.paths {
        for r in &p.reads {
            if let ReadRef::Elems(kind, depth, site) = r {
                let sel = p.reads.iter().find_map(|x| match x {
                    ReadRef::Sel(s)
                        if s.kind == *kind
                            && s.depth == *depth
                            && s.site.split('+').next() == Some(site.as_str()) =>
                    {
                        Some(s.clone())
                    }
                    _ => None,
                });
                if let Some(s) = sel {
                    env.stand_ins.entry((kind.clone(), *depth)).or_insert(s);
                }
            }
        }
    }

    let done: Vec<(&PathModel, &Vec<W>)> = t
        .paths
        .iter()
        .filter_map(|p| match &p.outcome {
            Outcome::Done { writes } => Some((p, writes)),
            _ => None,
        })
        .collect();
    if done.is_empty() {
        return Err(vec![format!("{}: no landing path", t.name)]);
    }

    // Recover `Write::Each` branches by write site, recursively into nested `Write::Each`.
    for (p, writes) in &done {
        let picks = path_top_picks(p, writes);
        collect_each_branches_rec(writes, &picks, &mut env.each_branches);
    }

    // Gather planner verdicts for every question on every done path.
    let mut per_path_qs: Vec<Vec<QuestionRecord>> = Vec::with_capacity(done.len());
    let mut answers_of: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    // A copied value the store's landing re-checks: a value question (`value of <Kind>.<field>`,
    // `value_questions` of a write) that copies a field read inline (a lookup inside the write,
    // `nth 0 (scan K..).f`), whose verdict is `Guard` with every kind at the deciding keeper — the
    // store's landing re-runs it (`recheck:value of <Kind>.<field>`, `mithaq-pg/src/sql.rs`
    // `path_questions`). `(seen, guarded)` over the done paths: a pair is credited only where every
    // path that asks it keeps it.
    let retest_on = true;
    let mut copied_values: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    for (p, writes) in &done {
        let inserted = inserted_kinds(writes);
        let (plain, answers) = split_answers(&p.asked);
        let mut qs = path_questions(&plain, writes);
        qs.extend(answers);
        let mut recs = Vec::with_capacity(qs.len());
        for a in qs {
            // the verdict as the store keeps it; whether the planner's own verdict rested on a
            // unique key (the held-claims gate keeps that reading)
            let old_v = ix.verdict_in(&a.atom, a.answer, writes, &inserted);
            let was_unique = matches!(&old_v, Verdict::Guard { scope: crate::Scope::Set { by_constraint: true, .. }, .. });
            let raw_v = ix.verdict_store_for(t.name, &a.atom, a.answer, writes, &inserted);
            let raw_len = match &raw_v {
                Verdict::Guard { breakers, .. } => Some(breakers.len()),
                _ => None,
            };
            let v = ix.gapped(t.name, &a, raw_v);
            let partial_gap = match (raw_len, &v) {
                (Some(n), Verdict::Guard { breakers, .. }) => breakers.len() < n,
                _ => false,
            };
            let across_gap = kinds_read(&a.atom)
                .iter()
                .any(|k| dep.arena_of(k) != t.decides_in)
                && matches!(mithaq::inspect::anomaly_for(t.anomalies, &a), Some((_, k)) if k.is_empty());
            // an accepted gap covers the question and lets go every kind its atom reads: the answer
            // position it names is the design's declared tolerance
            let covers_gap = matches!(mithaq::inspect::anomaly_for(t.anomalies, &a),
                Some((_, ks)) if ks.is_empty() || kinds_read(&a.atom).iter().all(|k| ks.contains(&k.as_str())));
            let label = a.label.clone().unwrap_or_else(|| "(unnamed)".to_string());
            let is_answer = label.starts_with(mithaq::inspect::ANSWER);
            let is_value = is_value_label(&label);
            if a.label.is_some() {
                answers_of
                    .entry(format!("{label}|{:?}", a.atom))
                    .or_default()
                    .insert(a.answer);
            }
            recs.push(QuestionRecord {
                at: a.at,
                label,
                also: a.also,
                atom: a.atom,
                answer: a.answer,
                verdict: v,
                across_gap,
                partial_gap,
                covers_gap,
                is_value,
                is_answer,
                is_premise: false,
                was_unique,
            });
        }
        // The value questions above (`value of <Kind>.<field>`, one per written value and read),
        // counted per path: a pair is credited when every path that asks it keeps it.
        for q in recs.iter().filter(|_| retest_on) {
            if !q.is_value {
                continue;
            }
            let kinds = kinds_read(&q.atom);
            let at_keeper = !kinds.is_empty() && kinds.iter().all(|k| dep.arena_of(k) == t.decides_in);
            let kept = at_keeper && matches!(q.verdict, Verdict::Guard { .. });
            for l in std::iter::once(q.label.as_str()).chain(q.also.iter().filter_map(|x| x.as_deref())) {
                let Some(rest) = l.strip_prefix("value of ") else { continue };
                let Some((kind_field, _site)) = rest.split_once(' ') else { continue };
                let Some((kind, field)) = kind_field.split_once('.') else { continue };
                let e = copied_values.entry((kind.to_string(), field.to_string())).or_insert((0, 0));
                e.0 += 1;
                if kept {
                    e.1 += 1;
                }
            }
        }
        per_path_qs.push(recs);
    }

    // Mark deed-wide premises: labeled, non-value, non-answer, asked on EVERY done path,
    // with one answer. A question asked on some done paths only is part of those paths' case
    // condition, and its refusals are carried by the refusal premises below. A question about a
    // loop's element (or a list item) keeps the per-item rule: one answer on every done path that
    // asks it.
    let mut asked_on: BTreeMap<String, usize> = BTreeMap::new();
    for recs in &per_path_qs {
        let keys: BTreeSet<String> = recs
            .iter()
            .map(|q| format!("{}|{:?}", q.label, q.atom))
            .collect();
        for k in keys {
            *asked_on.entry(k).or_default() += 1;
        }
    }
    for recs in &mut per_path_qs {
        for q in recs.iter_mut() {
            let key = format!("{}|{:?}", q.label, q.atom);
            q.is_premise = q.label != "(unnamed)"
                && !q.is_value
                && !q.is_answer
                && answers_of.get(&key).is_some_and(|s| s.len() == 1)
                && (asked_on.get(&key) == Some(&done.len()) || atom_is_per_item(&q.atom));
        }
    }
    let simple_premises: BTreeMap<String, usize> = per_path_qs
        .iter()
        .flatten()
        .filter(|q| q.is_premise)
        .map(|q| (format!("{}|{:?}", q.label, q.atom), q.answer))
        .collect();

    // Lower premises, cases, writes, payloads, and accepted-gap declarations.
    let mut premises: Vec<Premise> = Vec::new();
    let mut premise_labels: Vec<String> = Vec::new();
    let mut premise_keys: Vec<String> = Vec::new();
    let mut premise_retest_state: Vec<(bool, bool)> = Vec::new();
    let mut per_item_row_retest: BTreeSet<usize> = BTreeSet::new();
    let mut per_record_set_retest: BTreeSet<usize> = BTreeSet::new();
    let mut premise_gaps: BTreeSet<usize> = BTreeSet::new();
    let mut all_questions: Vec<QuestionRecord> = Vec::new();
    // Per question, whether the path that asked it writes: only a writing path runs a landing
    // (`mithaq-pg/src/engine.rs`: `has_writes` false takes no lock), so only its claims are emitted
    // (`protect::path_claims`).
    let mut question_claims: Vec<bool> = Vec::new();
    let writing_claims = true;
    let mut list_each_reads: Vec<ListEachRead> = Vec::new();
    let mut lowered_paths: Vec<LoweredPath> = Vec::with_capacity(done.len());
    let mut payload_slots: Vec<String> = Vec::new();
    // each path's `PathModel::answered`, translated after the loop, with the path's translation
    // context
    #[allow(clippy::type_complexity)]
    #[allow(clippy::type_complexity)]
    let mut deferred_answers: Vec<(
        usize,
        &mithaq::inspect::PathModel,
        BTreeMap<String, mithaq::inspect::Src>,
        Vec<(String, String, String, Value)>,
        BTreeSet<(String, String)>,
        BTreeMap<String, Option<mithaq_ir::Val>>,
    )> = Vec::new();
    let mut declared_written_fields: BTreeSet<(String, String)> = BTreeSet::new();
    let mut declared_payload_slots: BTreeSet<String> = BTreeSet::new();
    let mut side = DeedSide::default();
    let mut owed_pool: HashSet<Rc<Write>> = HashSet::new();

    for ((p, writes), recs) in done.iter().zip(&per_path_qs) {
        let inserted_path = inserted_kinds(writes);
        env.cur_path_picks = path_top_picks(p, writes);
        env.pinned_machine.clear();
        // the variants this path's request questions resolved an input to, outside any loop: a
        // read's literal equal to one is that input's value here (S45D_PIN_INPUT, `note_pin`)
        let each_asked = collect_each_asked_rec(writes);
        env.note_resolved(p.asked.iter().filter(|a| !each_asked.contains(&format!("{:?}", a.atom))));
        for q in recs {
            let pin = match (&q.atom, q.answer) {
                (mithaq::inspect::Atom::Variant { e, of }, ans) => {
                    of.get(ans).map(|s| (e, Value::Text(s.clone())))
                }
                (
                    mithaq::inspect::Atom::Cmp {
                        l,
                        op: mithaq::inspect::CmpOp::Eq,
                        r: mithaq::inspect::Expr::Lit(v),
                    },
                    0,
                ) => Some((l, v.clone())),
                (mithaq::inspect::Atom::Truth(e), ans) => Some((e, Value::Bool(ans == 0))),
                _ => None,
            };
            if let Some((
                mithaq::inspect::Expr::Field {
                    src: mithaq::inspect::Src::Rec { kind, key },
                    field,
                    ..
                },
                val,
            )) = pin
            {
                if env
                    .machines
                    .get(kind.as_str())
                    .is_some_and(|(mf, _)| mf == field)
                {
                    let kc = crate::export::env::canon_key_exprs(key);
                    env.pinned_machine
                        .push((kind.clone(), kc, field.clone(), val));
                }
            }
        }

        // Collect outer vs `each`-local atoms so `each`-local branch questions stay inside `Write::Each`.
        let outer_asked: BTreeSet<String> =
            p.asked.iter().map(|a| format!("{:?}", a.atom)).collect();

        // Identify per-item branch conditions for non-premise per-item questions.
        let mut per_item_conds: BTreeMap<String, Vec<(mithaq::inspect::Atom, usize)>> = BTreeMap::new();
        for q in recs {
            if !q.is_value && !q.is_answer && !q.is_premise {
                let mut ls = BTreeSet::new();
                collect_atom_lists(&q.atom, &mut ls);
                if ls.len() == 1 {
                    let lname = ls.into_iter().next().unwrap();
                    per_item_conds
                        .entry(lname)
                        .or_default()
                        .push((q.atom.clone(), q.answer));
                }
            }
        }

        let mut path_conds: Vec<Pred> = Vec::new();
        let mut path_accepted_conds: Vec<(Pred, bool)> = Vec::new();
        let mut path_retest_all_ok = true;
        let mut path_retest_some = false;
        let mut raw_payload: Vec<(String, Val, bool)> = Vec::new();

        for q in recs {
            let q_sig = format!("{:?}", q.atom);
            if each_asked.contains(&q_sig) && q.atom.exprs().iter().any(|e| elem_leaf(e)) {
                continue;
            }

            all_questions.push(q.clone());
            question_claims.push(protect::path_claims(writes.is_empty(), writing_claims));

            let is_each_only = each_asked.contains(&q_sig) && !outer_asked.contains(&q_sig);
            let mut free_ds = BTreeSet::new();
            free_elem_depths_atom(&q.atom, &mut free_ds);
            let atom_mentions_elem = !free_ds.is_empty()
                && (q.atom.exprs().iter().any(|e| expr_has_unbound_elem(e, &env))
                    || matches!(&q.atom, mithaq::inspect::Atom::NonEmpty(sel) if sel_has_unbound_elem(sel, &env)));

            // Lift it to a top-level `Pred::Every { items: Source(outer), body }` premise (even
            // when `env.stand_ins` has an entry for the `Each` element)!
            if !free_ds.is_empty() && q.is_premise {
                if let Some(outer_sel) = find_enclosing_each_sel(writes, &q.atom) {
                    let src = crate::export::expr::translate_sel_source(&mut env, &outer_sel);
                    env.push_binder(crate::export::env::Binder::Elem {
                        kind: outer_sel.kind.clone(),
                        kit_depth: outer_sel.depth,
                    });
                    let body = crate::export::expr::translate_atom(&mut env, &q.atom, q.answer);
                    env.pop_binder();
                    let holds = canonicalize_pred(Pred::Every {
                        items: mithaq_ir::Items::Source { s: src },
                        joins: Vec::new(),
                        body: Box::new(body),
                    });
                    let code = env.shared.text_id(&q.label);
                    let prem = Premise { holds, code };
                    let idx = match premises.iter().position(|x| *x == prem) {
                        Some(i) => i,
                        None => {
                            let i = premises.len();
                            premises.push(prem);
                            premise_labels.push(q.label.clone());
                            premise_keys.push(format!("{}|{:?}", q.label, q.atom));
                            premise_retest_state.push((true, false));
                            i
                        }
                    };
                    if matches!(q.verdict, Verdict::Accepted { .. }) || q.across_gap || q.partial_gap {
                        premise_gaps.insert(idx);
                    } else {
                        let r = retest_way(ix, t, q, writes, &inserted_path, false);
                        let st = &mut premise_retest_state[idx];
                        // a per-item promise the landing re-checks each time it asks it.
                        // `retest_way` cannot judge it (its atom names the `each`'s element), so
                        // the promise is credited from the question itself: asked per item and
                        // guarded on the path.
                        if atom_is_per_item(&q.atom)
                            && !q.across_gap
                            && !q.partial_gap
                            && matches!(&q.verdict, Verdict::Guard { scope, .. } if !matches!(scope, crate::Scope::Set { by_constraint: true, .. }))
                        {
                            *st = (st.0, true);
                        } else {
                            *st = (st.0 && r.is_some(), st.1 || r == Some(true));
                        }
                        if !q.across_gap
                            && matches!(
                                q.verdict,
                                Verdict::Guard {
                                    scope: crate::Scope::Set {
                                        by_constraint: false,
                                        ..
                                    },
                                    ..
                                }
                            )
                        {
                            per_record_set_retest.insert(idx);
                        }
                    }
                    continue;
                }
            }

            if atom_mentions_elem {
                // Element-scoped branch question handled inside `Write::Each`.
                continue;
            }

            if q.is_value {
                // Record declared written values for an accepted written-value gap.
                if matches!(q.verdict, Verdict::Accepted { .. }) || q.partial_gap {
                    for lbl in std::iter::once(q.label.as_str())
                        .chain(q.also.iter().filter_map(|o| o.as_deref()))
                    {
                        if let Some(rest) = lbl.strip_prefix("value of ") {
                            if let Some((kf, _)) = rest.split_once(' ') {
                                if let Some((k, f)) = kf.split_once('.') {
                                    declared_written_fields.insert((k.to_string(), f.to_string()));
                                }
                            }
                        }
                    }
                }
                continue;
            }

            if q.is_answer {
                let unit = match &q.atom {
                    mithaq::inspect::Atom::Cmp { l, .. } => l.clone(),
                    other => other
                        .exprs()
                        .first()
                        .map(|e| (*e).clone())
                        .unwrap_or(mithaq::inspect::Expr::Lit(Value::Int(0))),
                };
                let val = translate_top_val(&mut env, &unit, &q.label);
                // an answer position an accepted gap covers, letting go every kind its value reads,
                // is the design's declared tolerance: its `PayloadDecl` (as for the deferred
                // answers below), and the read it folds over needs no lock
                let is_gap = matches!(q.verdict, Verdict::Accepted { .. })
                    || q.partial_gap
                    || (q.covers_gap);
                raw_payload.push((q.label.clone(), val, is_gap));
                continue;
            }

            if is_each_only && !q.is_premise {
                continue;
            }

            // Skip per-item non-premise questions already carried as `Write::Each.cond`.
            let mut atom_lists = BTreeSet::new();
            collect_atom_lists(&q.atom, &mut atom_lists);
            let per_item_q = !atom_lists.is_empty();
            if per_item_q && !q.is_premise {
                if matches!(q.verdict, Verdict::Input) && atom_lists.len() == 1 {
                    let lname = atom_lists.into_iter().next().unwrap();
                    let spec = env.list_spec(&lname);
                    env.push_binder(crate::export::env::Binder::ListItem {
                        list: lname.clone(),
                    });
                    let cond = crate::export::expr::translate_atom(&mut env, &q.atom, 0);
                    env.pop_binder();
                    let fold = Val::ListFold { extra: Vec::new(),
                        list: spec,
                        joins: Vec::new(),
                        body: Box::new(Val::Ite {
                            cond: Box::new(cond),
                            t: Box::new(Val::constant(1)),
                            f: Box::new(Val::constant(0)),
                        }),
                        summary: Some(env.shared.fn_id(&format!("filter:{}", q.label))),
                    };
                    let flabel = format!("filter:{}", q.label);
                    raw_payload.push((flabel, fold, false));
                }
                continue;
            }

            let pred = translate_top_atom(&mut env, &q.atom, q.answer);
            if q.is_premise {
                let code = env.shared.text_id(&q.label);
                let prem = Premise { holds: pred, code };
                let idx = match premises.iter().position(|x| *x == prem) {
                    Some(i) => i,
                    None => {
                        let i = premises.len();
                        premises.push(prem);
                        premise_labels.push(q.label.clone());
                        premise_keys.push(format!("{}|{:?}", q.label, q.atom));
                        premise_retest_state.push((true, false));
                        i
                    }
                };
                if matches!(q.verdict, Verdict::Accepted { .. }) || q.across_gap || q.partial_gap {
                    premise_gaps.insert(idx);
                } else {
                    let r = retest_way(ix, t, q, writes, &inserted_path, false);
                    let st = &mut premise_retest_state[idx];
                    *st = (st.0 && r.is_some(), st.1 || r == Some(true));
                    if per_item_q
                        && !q.across_gap
                        && matches!(
                            q.verdict,
                            Verdict::Guard {
                                scope: crate::Scope::Row,
                                ..
                            }
                        )
                    {
                        per_item_row_retest.insert(idx);
                    }
                }
            } else {
                let is_gap = matches!(q.verdict, Verdict::Accepted { .. }) || q.across_gap || q.partial_gap;
                let r = retest_way(ix, t, q, writes, &inserted_path, true);
                path_retest_all_ok &= r.is_some();
                path_retest_some |= r == Some(true);
                if !path_conds.contains(&pred) {
                    path_conds.push(pred.clone());
                    path_accepted_conds.push((pred, is_gap));
                }
            }
        }

        // Deduplicate `path_payload` by label AND (for `mithaq::answer::ANSWER`) by value, then
        // match accepted-gap answer values to their deduplicated payload slot.
        let mut path_payload: Vec<(String, Val)> = Vec::new();
        {
            let mut seen_lbl: BTreeSet<String> = BTreeSet::new();
            let mut seen_val: Vec<Val> = Vec::new();
            for (lbl, val, _) in &raw_payload {
                if !seen_lbl.insert(lbl.clone()) {
                    continue;
                }
                if lbl.starts_with(mithaq::inspect::ANSWER) && !answer_reads_nothing(val) {
                    if seen_val.contains(val) {
                        continue;
                    }
                    seen_val.push(val.clone());
                }
                path_payload.push((lbl.clone(), val.clone()));
            }
            for (_, val, is_gap) in &raw_payload {
                if *is_gap {
                    if let Some((plabel, _)) = path_payload.iter().find(|(_, p)| p == val) {
                        declared_payload_slots.insert(plabel.clone());
                    }
                }
            }
        }

        // Translate this path's writes (deciding, before, owed).
        let split =
            {
                env.written_keys = p
                    .reads
                    .iter()
                    .filter_map(|r| match r {
                        ReadRef::Written { kind, key } => Some((kind.clone(), crate::export::env::canon_key_exprs(key))),
                        _ => None,
                    })
                    .collect();
                translate_path_writes(&mut env, ix, writes, &per_item_conds, &mut list_each_reads)
            };

        // the reads this path uses, and whether its own questions tie each of their pins to one
        // request input (`input f`, the guard's tie): `pins_as_inputs` rewrites only reads every
        // using path ties the same way
        {
            let js = serde_json::to_value((&split.deciding, &split.before, &split.owed, &path_payload)).unwrap_or_default();
            let mut used = BTreeSet::new();
            collect_reads(&js, &mut used);
            for r in used {
                note_pin(&mut env, r);
            }
        }

        for (lbl, _) in &path_payload {
            if !payload_slots.contains(lbl) {
                payload_slots.push(lbl.clone());
            }
        }
        let pay_vals: Vec<Val> = path_payload.iter().map(|(_, v)| v.clone()).collect();
        // the path's answered values come after every path's reads (below): kept to translate
        deferred_answers.push((
            lowered_paths.len(),
            p,
            env.cur_path_picks.clone(),
            env.pinned_machine.clone(),
            env.written_keys.clone(),
            env.resolved.clone(),
        ));

        lowered_paths.push(LoweredPath {
            conds: split_conjuncts(&path_conds),
            writes: split.deciding,
            payload: pay_vals.clone(),
            payload_key: pay_vals,
            payload_key_labeled: path_payload.clone(),
            payload_labeled: path_payload,
            before: split.before,
            owed: split.owed.into_iter().map(|w| intern(&mut owed_pool, w)).collect(),
            sent: Vec::new(),
            retest_cond: (path_retest_all_ok, path_retest_some),
            accepted_conds: path_accepted_conds,
        });
    }

    drop(owed_pool);

    // The refusals no deed-wide premise carries: a refused path none of whose deed-wide
    // premises fails is refused by the questions it asks beyond them (its context: the branch it
    // took; the premise's own questions). For each refusing premise, a premise refusing exactly
    // there: `not (path_1 or path_2...)`, each path the conjunction of its questions beyond the
    // deed-wide premises it passed.
    let mut refusal_terms: Vec<(String, Vec<Vec<Pred>>)> = Vec::new();
    let mut uncovered: Vec<String> = Vec::new();
    let mut domain_seed: Vec<Vec<Pred>> = Vec::new();
    for p in t.paths.iter().filter(|p| matches!(p.outcome, Outcome::Refused { .. })) {
        let (plain, _) = split_answers(&p.asked);
        let key_of = |a: &mithaq::inspect::Asked| {
            format!(
                "{}|{:?}",
                a.label.clone().unwrap_or_else(|| "(unnamed)".to_string()),
                a.atom
            )
        };
        if plain
            .iter()
            .any(|a| simple_premises.get(&key_of(a)).is_some_and(|ans| *ans != a.answer))
        {
            continue; // a deed-wide premise refuses it
        }
        let Some(label) = refusing_label(&plain) else {
            uncovered.push("(unnamed)".to_string());
            continue;
        };
        env.cur_path_picks = path_top_picks(p, &[]);
        env.pinned_machine.clear();
        let mut term = Vec::new();
        let mut ok = true;
        for a in &plain {
            if a.label.as_deref().is_some_and(is_value_label) {
                continue;
            }
            if simple_premises.get(&key_of(a)) == Some(&a.answer) {
                continue;
            }
            if atom_is_per_item(&a.atom) {
                ok = false;
                break;
            }
            if let mithaq::inspect::Atom::Variant { of, .. } = &a.atom {
                for i in 0..of.len() {
                    domain_seed.push(vec![translate_top_atom(&mut env, &a.atom, i)]);
                }
            }
            term.push(translate_top_atom(&mut env, &a.atom, a.answer));
        }
        if !ok || term.is_empty() {
            uncovered.push(label);
            continue;
        }
        let term = split_conjuncts(&term);
        match refusal_terms.iter_mut().find(|(l, _)| *l == label) {
            Some((_, ts)) => {
                if !ts.contains(&term) {
                    ts.push(term)
                }
            }
            None => refusal_terms.push((label, vec![term])),
        }
    }
    // (6) A deed-wide premise from a question that refuses on no path of its own: where its answer
    // differs, every refused path refuses at one other premise, so it refuses with that premise's
    // code, as the Rust does.
    for i in 0..premises.len() {
        let l = premise_labels[i].clone();
        let Some(&ans) = simple_premises.get(&premise_keys[i]) else { continue };
        let mut at: BTreeSet<String> = BTreeSet::new();
        let mut own = false;
        for p in t.paths.iter().filter(|p| matches!(p.outcome, Outcome::Refused { .. })) {
            let (plain, _) = split_answers(&p.asked);
            let r = refusing_label(&plain);
            if r.as_deref() == Some(l.as_str()) {
                own = true;
            }
            let differs = plain.iter().any(|a| format!("{}|{:?}", a.label.clone().unwrap_or_else(|| "(unnamed)".to_string()), a.atom) == premise_keys[i] && a.answer != ans);
            if differs {
                if let Some(r) = r {
                    at.insert(r);
                }
            }
        }
        if own || at.len() != 1 {
            continue;
        }
        let other = at.into_iter().next().unwrap_or_default();
        if other == l || !premise_labels.contains(&other) {
            continue;
        }
        premises[i].code = env.shared.text_id(&other);
        premise_labels[i] = other;
    }
    // an enum's domain: every value seen asked, on refused and done paths alike (a value seen only
    // on refused paths is not the whole domain: `may_enter` refuses onboarding, frozen, blocked)
    let all_terms: Vec<Vec<Pred>> = refusal_terms
        .iter()
        .flat_map(|(_, ts)| ts.iter().cloned())
        .chain(lowered_paths.iter().map(|lp| lp.conds.clone()))
        .chain(domain_seed)
        .collect();
    let domains = collect_variant_domains(&all_terms);
    for (label, terms) in &refusal_terms {
        let refused = dnf_to_pred(&simplify_dnf(terms, &domains));
        let prem = Premise {
            holds: canonicalize_pred(Pred::negate(refused)),
            code: env.shared.text_id(label),
        };
        if premises.contains(&prem) {
            continue;
        }
        // its protection: the done paths' questions asked under it (as a deed-wide premise's)
        let mut st = (true, false);
        let mut gap = false;
        for ((_, writes), recs) in done.iter().zip(&per_path_qs) {
            let inserted_path = inserted_kinds(writes);
            for q in recs.iter().filter(|q| {
                !q.is_premise
                    && !q.is_value
                    && !q.is_answer
                    && !atom_is_per_item(&q.atom)
                    && (q.label == *label || q.also.iter().any(|l| l.as_deref() == Some(label)))
            }) {
                if matches!(q.verdict, Verdict::Accepted { .. }) || q.across_gap || q.partial_gap {
                    gap = true;
                } else {
                    let r = retest_way(ix, t, q, writes, &inserted_path, false);
                    st = (st.0 && r.is_some(), st.1 || r == Some(true));
                }
            }
        }
        // A promise whose questions are asked per item (inside an `each`) is credited where the
        // trace asks it (`export_deed_inner`'s lift branch); a premise here has none.
        let idx = premises.len();
        premises.push(prem);
        premise_labels.push(label.clone());
        premise_keys.push(format!("!refuse|{label}"));
        premise_retest_state.push(st);
        if gap {
            premise_gaps.insert(idx);
        }
    }

    {
        let ident: Vec<String> = premise_keys.clone();
        let mut edges: BTreeSet<(usize, usize)> = BTreeSet::new();
        let ordered_paths = t
            .paths
            .iter()
            .filter(|p| matches!(p.outcome, Outcome::Done { .. }))
            .chain(t.paths.iter().filter(|p| matches!(p.outcome, Outcome::Refused { .. })));
        for p in ordered_paths {
            let (plain, _) = split_answers(&p.asked);
            let mut seq: Vec<usize> = Vec::new();
            for a in &plain {
                let label = a.label.clone().unwrap_or_else(|| "(unnamed)".to_string());
                let mut ks = vec![format!("{label}|{:?}", a.atom)];
                for l in a.preconditions().flatten() {
                    ks.push(format!("!refuse|{l}"));
                }
                for k in ks {
                    if let Some(i) = ident.iter().position(|x| *x == k) {
                        if !seq.contains(&i) {
                            seq.push(i);
                        }
                    }
                }
            }
            for w in seq.windows(2) {
                edges.insert((w[0], w[1]));
            }
        }
        let n = premises.len();
        let mut order: Vec<usize> = Vec::with_capacity(n);
        let mut left: BTreeSet<usize> = (0..n).collect();
        while !left.is_empty() {
            let next = left
                .iter()
                .copied()
                .find(|&i| !edges.iter().any(|&(a, b)| b == i && left.contains(&a) && a != i))
                .unwrap_or_else(|| *left.iter().next().unwrap());
            left.remove(&next);
            order.push(next);
        }
        if order.iter().enumerate().any(|(i, &j)| i != j) {
            let pos: BTreeMap<usize, usize> = order.iter().enumerate().map(|(i, &j)| (j, i)).collect();
            let remap = |s: &BTreeSet<usize>| s.iter().map(|i| pos[i]).collect::<BTreeSet<usize>>();
            premises = order.iter().map(|&i| premises[i].clone()).collect();
            premise_labels = order.iter().map(|&i| premise_labels[i].clone()).collect();
            premise_retest_state = order.iter().map(|&i| premise_retest_state[i]).collect();
            per_item_row_retest = remap(&per_item_row_retest);
            per_record_set_retest = remap(&per_record_set_retest);
            premise_gaps = remap(&premise_gaps);
        }
    }
    let refusals_complete = uncovered.is_empty();

    let premise_retest: BTreeSet<usize> = premise_retest_state
        .iter()
        .enumerate()
        .filter(|(_, &(ok, some))| ok && some)
        .map(|(i, _)| i)
        .collect();

    // the answer's values only the export states (`PathModel::answered`): values of the payload,
    // never questions (no claim, guard or re-check comes of them), in slots after every slot
    // stated, so no declared slot moves
    let slots: Vec<String> = payload_slots.clone();
    let declared_reads = !declared_payload_slots.is_empty();
    for (li, p, picks, pinned, written, resolved) in std::mem::take(&mut deferred_answers) {
        env.cur_path_picks = picks;
        env.pinned_machine = pinned;
        env.written_keys = written;
        env.resolved = resolved;
        let mut vals: Vec<(String, Val, bool)> = Vec::new();
        for a in &p.answered {
            let label = a.label.clone().unwrap_or_default();
            let unit = match &a.atom {
                mithaq::inspect::Atom::Cmp { l, .. } => l.clone(),
                other => other.exprs().first().map(|e| (*e).clone()).unwrap_or(mithaq::inspect::Expr::Lit(Value::Int(0))),
            };
            let val = translate_top_val(&mut env, &unit, &label);
            vals.push((label, val, mithaq::inspect::anomaly_for(t.anomalies, a).is_some()));
        }
        let lp = &mut lowered_paths[li];
        // a list item's field that reads nothing is one value per item, as its siblings' folds:
        // none when the list is empty
        let parent = |l: &str| l.strip_prefix(mithaq::inspect::ANSWER).and_then(|r| r.split(" (").next()).and_then(|n| n.rsplit_once('.')).map(|(p, _)| p.to_string());
        let lists: BTreeMap<String, mithaq_ir::ListSpec> = lp
            .payload_labeled
            .iter()
            .map(|(l, v)| (l.as_str(), v))
            .chain(vals.iter().map(|(l, v, _)| (l.as_str(), v)))
            .filter_map(|(l, v)| match v {
                Val::ListFold { list, .. } => parent(l).map(|p| (p, list.clone())),
                _ => None,
            })
            .collect();
        for (label, val, is_gap) in vals {
            let val = match (parent(&label).and_then(|p| lists.get(&p)), answer_reads_nothing(&val)) {
                (Some(list), true) => Val::ListFold { extra: Vec::new(), list: list.clone(), joins: Vec::new(), body: Box::new(val), summary: Some(env.shared.fn_id(&format!("list_fold:{label}"))) },
                _ => val,
            };
            if lp.payload_labeled.iter().any(|(l, v)| *l == label || (label.starts_with(mithaq::inspect::ANSWER) && !answer_reads_nothing(&val) && *v == val)) {
                continue;
            }
            if is_gap {
                declared_payload_slots.insert(label.clone());
            }
            if !payload_slots.contains(&label) {
                payload_slots.push(label.clone());
            }
            lp.payload.push(val.clone());
            lp.payload_labeled.push((label, val));
        }
    }

    // Align payload slots across paths if any `PayloadDecl` is present.
    if !declared_payload_slots.is_empty() {
        for lp in &mut lowered_paths {
            lp.payload = payload_slots
                .iter()
                .map(|slot| {
                    lp.payload_labeled
                        .iter()
                        .find(|(l, _)| l == slot)
                        .map(|(_, v)| v.clone())
                        // a slot this path does not give: absent, paired with its `holds` after the
                        // collapse (`write::pair_absent_slots`)
                        .unwrap_or_else(|| Val::constant(write::ABSENT_SLOT))
                })
                .collect();
            // the key as aligned it: its slots, its values, only where it declared one
            if declared_reads {
                lp.payload_key = slots
                    .iter()
                    .map(|slot| lp.payload_key_labeled.iter().find(|(l, _)| l == slot).map(|(_, v)| v.clone()).unwrap_or_else(|| Val::constant(write::ABSENT_SLOT)))
                    .collect();
            }
        }
        for (pos, slot) in payload_slots.iter().enumerate() {
            if !declared_payload_slots.contains(slot) {
                continue;
            }
            for lp in &lowered_paths {
                if let Some(val) = lp.payload.get(pos) {
                    // the declaration names the slot's value
                    let pd = PayloadDecl {
                        perm,
                        field: pos as i64,
                        value: write::absent_as_zero(val),
                    };
                    if !side.payload.contains(&pd) {
                        side.payload.push(pd);
                    }
                }
            }
        }
    }

    // Emit `WrittenDecl` for declared accepted-gap written fields.
    if !declared_written_fields.is_empty() {
        for (_, writes) in &done {
            for w in *writes {
                if w.step != Step::Deciding {
                    continue;
                }
                if let mithaq::inspect::Write::Insert { kind, fields, .. }
                | mithaq::inspect::Write::Set {
                    kind, sets: fields, ..
                } = &w.write
                {
                    for (fname, expr) in fields {
                        if !declared_written_fields.contains(&(kind.clone(), fname.clone())) {
                            continue;
                        }
                        // (K3, probe P5) an optional field has no tolerated spelling in IR 1.0: it
                        // is not declared, its copy guarded and validated (`Index::gapped`)
                        if crate::optional_value_label(&format!("value of {kind}.{fname}")) {
                            continue;
                        }
                        if let Some(fid) = env.shared.field_id(kind, fname) {
                            let kid = env.shared.kind_id(kind);
                            let val = translate_val(&mut env, &expr.clone().canon_old());
                            let wd = WrittenDecl {
                                perm,
                                kind: kid,
                                field: fid,
                                value: val,
                            };
                            if !side.written.contains(&wd) {
                                side.written.push(wd);
                            }
                        }
                    }
                }
            }
        }
    }

    // Handle explicit kind-scoped accepted gaps on candidate selection exclusion OR on gap-only
    // payload `Pred::Follow` reads.
    emit_explicit_kind_gap_premises(
        &mut env,
        t,
        &lowered_paths,
        &side.payload,
        &mut premises,
        &mut premise_labels,
        &mut premise_gaps,
    );

    // Capture pre-collapse non-empty deciding write sets per path for faithful exclusive held keyed
    // claim detection.
    let writing_paths: Vec<Vec<Write>> = lowered_paths
        .iter()
        .filter(|lp| !lp.writes.is_empty())
        .map(|lp| lp.writes.clone())
        .collect();
    // (Lean) Each writing path's translated conditions, in the same order: the guard of a `value`
    // entry is one that holds on the paths whose landing re-checks the aggregate and is
    // contradicted on the rest.
    let writing_conds: Vec<Vec<Pred>> = lowered_paths
        .iter()
        .filter(|lp| !lp.writes.is_empty())
        .map(|lp| lp.conds.clone())
        .collect();

    // A request field's variant tag (`by.get` on a `mithaq::Sum`, or a `Few` enum: an
    // `Atom::Variant` on `Expr::Input`) is closed only by the request's decoding, a domain the IR
    // does not state: the last path split on it, when it writes, keeps its condition as a case of
    // its own, and the deed's own branch writes nothing.
    let request_tags: BTreeSet<Val> = done
        .iter()
        .filter(|_| true)
        .flat_map(|(p, _)| p.asked.iter())
        .filter(|a| matches!(&a.atom, mithaq::inspect::Atom::Variant { e: mithaq::inspect::Expr::Input(_), .. }))
        .filter_map(|a| match translate_top_atom(&mut env, &a.atom, 0) {
            Pred::Cmp { l, .. } => Some(*l),
            _ => None,
        })
        .collect();

    // Deduplicate & collapse paths into `Deed.cases` + `Deed.writes`.
    let (deed_writes, mut deed_payload, deed_before, deed_owed, mut cases, case_retest) =
        collapse_or_group_paths(lowered_paths, refusals_complete, &request_tags);
    side.answer_holds = write::pair_absent_slots(&mut deed_payload, &mut cases, &optional_atoms(&env));
    {
        let opt = optional_atoms(&env);
        for pd in side.payload.iter_mut().filter(|pd| side.answer_holds.contains(&(pd.field as usize))) {
            pd.value = write::guarded_value(&pd.value, &opt);
        }
        let n = deed_payload.len().saturating_sub(side.answer_holds.len());
        let mut extra = Vec::new();
        for pd in side.payload.iter().filter(|pd| pd.perm == perm) {
            let Some(rank) = side.answer_holds.iter().position(|s| *s == pd.field as usize) else { continue };
            let slot = n + rank;
            for v in std::iter::once(deed_payload.get(slot)).chain(cases.iter().map(|c| c.payload.get(slot))).flatten() {
                let d = PayloadDecl { perm, field: slot as i64, value: v.clone() };
                if !side.payload.contains(&d) && !extra.contains(&d) {
                    extra.push(d);
                }
            }
        }
        side.payload.extend(extra);
        {
            let fields: BTreeSet<i64> = side.payload.iter().filter(|pd| pd.perm == perm).map(|pd| pd.field).collect();
            let mut more = Vec::new();
            for f in fields {
                for v in std::iter::once(deed_payload.get(f as usize)).chain(cases.iter().map(|c| c.payload.get(f as usize))).flatten() {
                    let d = PayloadDecl { perm, field: f, value: v.clone() };
                    if !side.payload.contains(&d) && !more.contains(&d) {
                        more.push(d);
                    }
                }
            }
            side.payload.extend(more);
        }
    }

    // Emit faithful claims, clauses, versions, marks, machines, and windows.
    let mut claims = Vec::new();
    // a deed whose claims an/ gate husked keeps `locked`
    let mut rests = false;
    let mut uniq = false;
    let mut key_locked_reads = BTreeSet::new();
    let mut claimed_sels = BTreeSet::new();
    let mut fixed_held_sels = BTreeSet::new();
    let mut held_keyed_reads = BTreeSet::new();
    let mut followed_field_claims = BTreeMap::new();

    let has_inline_sel_or_each = premises
        .iter()
        .any(|p| matches!(p.holds, Pred::Every { .. } | Pred::Found { source: ReadSource::Query { .. } }))
        || deed_writes
            .iter()
            .any(|w| matches!(w, Write::Each { .. } | Write::WhereOp { .. }))
        || cases.iter().any(|c| {
            c.writes
                .iter()
                .any(|w| matches!(w, Write::Each { .. } | Write::WhereOp { .. }))
        });

    emit_claims(
        &mut env,
        ix,
        t,
        &done,
        &all_questions,
        &question_claims,
        &list_each_reads,
        &writing_paths,
        &premises,
        &premise_gaps,
        has_inline_sel_or_each,
        &mut claims,
        &mut rests,
        &mut uniq,
        &mut key_locked_reads,
        &mut claimed_sels,
        &mut fixed_held_sels,
        &mut held_keyed_reads,
        &mut followed_field_claims,
    );

    {
        let locks = |a: ArenaId| {
            env.shared.arenas.iter().find(|(_, &id)| id == a).and_then(|(n, _)| dep.keepers.get(n.as_str()))
                .is_some_and(|k| k.offer.realizes.contains_key(&crate::Need::ExclusionByKey))
        };
        claims.retain(|c| locks(c.arena));
    }

    // A locked deed that copies a read into a declared written field (an accepted written-value gap)
    // claims no read-set validation where its by-key locks keep every keyed read it holds. Its
    // landing does not re-check the tolerated read (that question's verdict is `Accepted`), and a
    // read-set validation would say the keeper re-checks every record the deed read. The checker
    // then asks nothing of the declared field alone (Lean `writtenRouteOk`).
    // ponytail: single-value keys only (a composite key keeps the validation, as before); compare
    // the lock's values with the key's parts when a ported deed needs it.
    let rests = rests && !{
        let by_key_lock = |rid: &ReadId| {
            env.reads.get(*rid as usize).is_some_and(|r| match &r.spec {
                mithaq_ir::ReadKind::ByKey { key } => claims.iter().any(|c| {
                    c.kind == r.kind && c.grouping == 0 && !c.intent && c.fields.is_none() && c.owner == mithaq_ir::ClaimOwner::Values { vals: vec![key.clone()] }
                }),
                mithaq_ir::ReadKind::Select { .. } => false,
            })
        };
        let copies = ix.gaps.get(t.name).is_some_and(|g| g.iter().any(|a| a.written().is_some()));
        copies && !uniq && !held_keyed_reads.is_empty() && held_keyed_reads.iter().all(by_key_lock)
    };

    let mut deed = Deed {
        permission: perm,
        claimed: !claims.is_empty(),
        decides_in: env.decides_arena,
        protections: DeedProtections {
            pessimistic: claims,
            optimistic: if rests {
                vec![OptimisticCheck::ReadsSnapshot { scans: vec![] }]
            } else {
                Vec::new()
            },
        },
        reads: env.reads.clone(),
        premises,
        writes: deed_writes,
        payload: deed_payload,
        notes: Vec::new(),
        staged: Vec::new(),
        cases,
        before: deed_before,
        owed: deed_owed,
        marks: Vec::new(), sagas: Vec::new(), ends: None,
        // the call field carrying the client's idempotency key
        key: t.idempotency_key.then(|| env.input_id(mithaq::inspect::IDEMPOTENCY_KEY_FIELD)),
    };

    // (census-5) an upsert at a key the deed read and locks: as its landing decides it. (Lean) On
    // by default again: Lean credits the split's `set at keyOf(r)` half (a set at a read's first
    // key whose scan pins the lock's grouping fields) but not a `set.. ifAbsent` at a packed key.
    // ON CONFLICT (<key>) DO UPDATE`).
    {
        split_upserts(&env, &mut deed);
    }

    // The inline-copied values above whose every path's landing re-checks them, as (written kind,
    // written field) pairs.
    let mut rechecked_copies: BTreeSet<(mithaq_ir::KindId, mithaq_ir::FieldId)> = BTreeSet::new();
    if retest_on {
        for ((kind, field), (seen, kept)) in &copied_values {
            if *seen > 0 && seen == kept {
                if let (Some(&kid), Some(fid)) = (env.shared.kinds.get(kind.as_str()), env.shared.field_id(kind, field)) {
                    rechecked_copies.insert((kid, fid));
                }
            }
        }
    }

    emit_clauses_and_side(
        &mut env,
        ix,
        dep,
        t,
        perm,
        &done,
        &mut deed,
        &premise_labels,
        &premise_retest,
        &per_item_row_retest,
        &per_record_set_retest,
        &premise_gaps,
        &case_retest,
        &key_locked_reads,
        &claimed_sels,
        &fixed_held_sels,
        &rechecked_copies,
        &mut side,
    );

    // Sync any reads registered during `emit_claims` / `emit_clauses_and_side`.
    deed.reads = env.reads.clone();
    // `locked` is the deed's commit mode (`plan_claims::render` sets it again from the plan)
    deed.claimed = deed.protections.all_claims().next().is_some();

    // a fold over selections read as this request's writes leave them
    let mut written_fns = BTreeSet::new();
    for (name, how) in &t.written_folds {
        match (how, env.shared.fns.get(name)) {
            (Some(true), Some(f)) => {
                written_fns.insert(*f);
            }
            (None, _) => side.not_as_written.push(format!("fold `{name}`: folds selections read as written and as read")),
            _ => {}
        }
    }
    let (as_written, not) = written::apply(&mut deed, &written_fns);
    side.as_written = as_written;
    side.not_as_written.extend(not.into_iter().map(|u| format!("{}: {}", u.at, u.why)));

    // a read pinned to a request input's value where its path's guard says `input f == c`
    // (`note_pin`): one read per value, pinned to the input, and the lock that pinned the constant
    {
        pins_as_inputs(&mut deed, &mut env);
        env.reads = deed.reads.clone();
    }

    // (pass 3) reads keyed by an earlier read: `dependent` entries with their pins
    let staging = dependent::apply(&mut deed, &mut env);
    env.reads = deed.reads.clone();
    side.dependent = staging.made;
    side.dependent.extend(staging.locks);
    side.not_dependent = staging.left;
    side.fact_keyed_granules = dependent::fact_keyed_granules(&deed);
    side.inline_carried = staging.inline;
    // (Lean/) a found by-key read keyed by a call value is that value
    found_key_input_pass(&mut deed, &mut side);

    // comparisons of fields that may be absent guarded by `holds`
    let opt = optional_atoms(&env);
    let kindopt = optional_kinds(&env);
    side.fn_pairs = guard::pair_hatch_args(&mut deed, &opt);
    // the deed's own declarations pair the hatch arguments as its deed does
    guard::pair_side(&mut side.payload, &side.fn_pairs);
    guard::pair_side(&mut side.written, &side.fn_pairs);
    guard::pair_side(&mut side.references, &side.fn_pairs);
    guard::pair_side(&mut side.arena_required, &side.fn_pairs);
    guard::pair_side(&mut side.arena_runs, &side.fn_pairs);
    guard::pair_side(&mut side.windows, &side.fn_pairs);
    let mut g = guard::Guard { opt: &opt, kinds: &kindopt, guarded: 0, left: Vec::new() };
    let unguarded: Vec<Vec<Val>> = deed.cases.iter().map(|c| c.payload.clone()).chain([deed.payload.clone()]).collect();
    g.deed(&mut deed);
    side.guarded = g.guarded;
    side.guard_left = g.left;
    // an `expect` read whose record a raising store write targets: `found` on that write's list
    guard::expected_found(&mut deed);

    // a plan every write of which names one read's pick (`nth0(rZ)`) lands only where that read
    // found its record: the Rust reaches those writes only with the record in hand, so they are
    // guarded by `found rZ` where no precondition asks it
    guard_plan_by_its_pick(&mut deed);
    // a raising delete keyed by a pick is executed only where the pick's read found it
    guard::guard_pick_deletes(&mut deed);
    // (5h) a key packed from one pick's key fields is that pick's key
    packed_keys_as_picks(&env, &mut deed);
    // a read's pin written as the call value its preconditions make it equal
    pins_as_equal_inputs(&mut deed);
    // declared reads the landing re-checks as a set derived from the trace rather than a table:
    // each scan a guarded question of the landing compares as a set (`sql.rs` `rows_as_read` /
    // `keys_as_read`) and each bare scan of its kind whose predicate refines it.
    let derived = { derive_set_reads(&env, &done, &per_path_qs, &deed) };
    let set_reads = declared_set_reads(&mut deed, &derived);
    side.set_reads = set_reads;
    // (item 4, Lean diag-next4b) an opaque test in every arm of a scan's condition, as a filter
    // above it
    opaque_tests_as_filters(&mut deed);
    // (item 3, Lean diag-next4b) a top `when c` around `each`es only: `c` on each `each`
    eaches_carry_their_when(&mut deed, &mut side);
    // A deed that rests on its reads only through those entries declares its keeper's read
    // validation, as `emit_clauses_and_side` does for a deed resting from the start, where that
    // keeper runs it (`Notes` in its runs).
    if deed.protections.reads_snapshot() {
        let notes = mithaq_ir::Clause::Optimistic { mech: mithaq_ir::OptimisticClause::Notes { code: crate::export::env::NOTES_CODE } };
        if side.arena_runs.get(&deed.decides_in).is_some_and(|cs| cs.contains(&notes)) {
            let req = side.arena_required.entry(deed.decides_in).or_default();
            if !req.contains(&notes) {
                req.push(notes);
            }
        }
    }

    // (Lean) a declared read used only through one simple aggregate its landing re-checks, wholly
    // in its arena, on every writing path: a `value` entry.
    value_reads::apply(ix, dep, t, &env, &side.arena_required, &writing_conds, &mut deed);

    if !env.errors.is_empty() {
        return Err(env.errors);
    }
    side.inputs = env.inputs.clone();
    side.lists = env.lists.clone();
    // a payload declaration is the value the deed gives, guarded as the deed's is: a declaration of
    // a value the guard rewrote is re-stated from the deed's final value.
    {
        let given: Vec<&Vec<Val>> = deed.cases.iter().map(|c| &c.payload).chain([&deed.payload]).collect();
        for (i, decl) in side.payload.iter().enumerate().filter(|(_, x)| x.perm == deed.permission) {
            let f = decl.field as usize;
            if let Some(b) = unguarded.iter().zip(&given).position(|(b, a)| b.get(f) == Some(&decl.value) && a.get(f) != b.get(f)) {
                side.payload_of.push((i, b));
            }
        }
    }
    Ok((deed, side))
}

fn retest_way(
    ix: &Index,
    t: &DeedTrace,
    q: &QuestionRecord,
    writes: &[W],
    inserted: &BTreeSet<String>,
    allow_claimed_pick: bool,
) -> Option<bool> {
    match &q.verdict {
        _ if q.across_gap => None,
        Verdict::Guard {
            scope: crate::Scope::Set {
                by_constraint: true,
                ..
            },
            ..
        } => {
            let ss = crate::sels_of(&q.atom);
            (!ss.is_empty() && ss.iter().all(|s| inserted.contains(&s.kind))).then_some(true)
        }
        Verdict::Guard { .. } => {
            let has_pick = std::cell::Cell::new(false);
            let has_order_pick = std::cell::Cell::new(false);
            let rt_atom = q.atom.map(&|e| match e {
                mithaq::inspect::Expr::Field {
                    src: mithaq::inspect::Src::Aggregate { sel, order },
                    field,
                    val,
                } => {
                    has_pick.set(true);
                    if order.is_some() {
                        has_order_pick.set(true);
                    }
                    Some(mithaq::inspect::Expr::Field {
                        src: mithaq::inspect::Src::Rec {
                            kind: sel.kind.clone(),
                            key: Vec::new(),
                        },
                        field: field.clone(),
                        val: val.clone(),
                    })
                }
                _ => None,
            });
            if has_order_pick.get() {
                if !allow_claimed_pick {
                    return None;
                }
                let rv = ix.gapped(
                    t.name,
                    &mithaq::inspect::Asked {
                        at: q.at.clone(),
                        label: (q.label != "(unnamed)").then(|| q.label.clone()),
                        also: q.also.clone(),
                        atom: rt_atom.clone(),
                        answer: q.answer,
                        real: false,
                    },
                    ix.verdict_in(&rt_atom, q.answer, writes, inserted),
                );
                return match rv {
                    Verdict::Guard { .. } => Some(true),
                    Verdict::Safe => Some(false),
                    _ => None,
                };
            }
            if has_pick.get() {
                let rv = ix.gapped(
                    t.name,
                    &mithaq::inspect::Asked {
                        at: q.at.clone(),
                        label: (q.label != "(unnamed)").then(|| q.label.clone()),
                        also: q.also.clone(),
                        atom: rt_atom.clone(),
                        answer: q.answer,
                        real: false,
                    },
                    ix.verdict_in(&rt_atom, q.answer, writes, inserted),
                );
                return match rv {
                    Verdict::Guard { .. } => Some(true),
                    Verdict::Safe if allow_claimed_pick => Some(false),
                    _ => None,
                };
            }
            Some(true)
        }
        Verdict::Input | Verdict::Safe => Some(false),
        _ => None,
    }
}

fn collect_exists_query_kinds_pred(p: &Pred, out: &mut BTreeSet<KindId>) {
    match p {
        Pred::Found { source: ReadSource::Query { q } } => {
            out.extend(mithaq_ir::kinds_read_in_query(q));
        }
        Pred::Not { p } => collect_exists_query_kinds_pred(p, out),
        Pred::And { ps } | Pred::Or { ps } => {
            for x in ps {
                collect_exists_query_kinds_pred(x, out);
            }
        }
        Pred::Follow { when, .. } => collect_exists_query_kinds_pred(when, out),
        Pred::Every { body, .. } => collect_exists_query_kinds_pred(body, out),
        _ => {}
    }
}

fn collect_exists_query_kinds_query(q: &Query, out: &mut BTreeSet<KindId>) {
    match q {
        Query::Scan { when, .. } => {
            if let Some(p) = when {
                collect_exists_query_kinds_pred(p, out);
            }
        }
        Query::Limit { inner, .. } | Query::AsWritten { inner, .. } => collect_exists_query_kinds_query(inner, out),
        Query::Filter { inner, when } => {
            collect_exists_query_kinds_query(inner, out);
            collect_exists_query_kinds_pred(when, out);
        }
    }
}

fn emit_explicit_kind_gap_premises(
    env: &mut DeedEnv,
    t: &DeedTrace,
    lowered_paths: &[LoweredPath],
    _payload_decls: &[PayloadDecl],
    premises: &mut Vec<Premise>,
    premise_labels: &mut Vec<String>,
    premise_gaps: &mut BTreeSet<usize>,
) {
    let mut gapped_kinds: BTreeSet<&str> = BTreeSet::new();
    for g in t.anomalies {
        for &k in g.kinds {
            gapped_kinds.insert(k);
        }
    }
    if gapped_kinds.is_empty() {
        return;
    }

    // Collect reads referenced by non-gap premises, case conditions, or writes.
    let mut non_gap_reads: BTreeSet<mithaq_ir::ReadId> = BTreeSet::new();
    for (i, pr) in premises.iter().enumerate() {
        if !premise_gaps.contains(&i) {
            non_gap_reads.extend(mithaq_ir::reads_of_pred(&pr.holds));
        }
    }
    for lp in lowered_paths {
        for (c, is_gap) in &lp.accepted_conds {
            if !is_gap {
                non_gap_reads.extend(mithaq_ir::reads_of_pred(c));
            }
        }
        for w in &lp.writes {
            non_gap_reads.extend(mithaq_ir::reads_of_write(w));
        }
    }

    // Match `gapped_kinds` in: (a) `Pred::ExistsQuery` of any top-level selection read, OR (b)
    // `Pred::Follow` of a top-level selection read used ONLY in declared accepted-gap payloads.
    let mut matched_kinds: BTreeSet<String> = BTreeSet::new();
    for read in env.reads.iter() {
        if let mithaq_ir::ReadKind::Select { q } = &read.spec {
            let mut eq_ks = BTreeSet::new();
            collect_exists_query_kinds_query(q, &mut eq_ks);
            for &gk in &gapped_kinds {
                let gkid = env.shared.kind_id(gk);
                if eq_ks.contains(&gkid) {
                    matched_kinds.insert(gk.to_string());
                }
            }
        }
    }
    if matched_kinds.is_empty() {
        return;
    }
    // Emit one candidate-exclusion / gap-only-follow premise referencing those gapped kinds' scans, resting on `Rest::Gap`.
    let ps: Vec<Pred> = matched_kinds
        .iter()
        .map(|k| {
            let kid = env.shared.kind_id(k);
            let rid = env.register_sel_read(k, Query::scan(kid, None), None, Vec::new());
            Pred::CountAtLeast {
                source: ReadSource::Top { read: rid },
                n: Box::new(Val::constant(0)),
            }
        })
        .collect();
    let label = format!(
        "(candidate exclusion over {})",
        matched_kinds.into_iter().collect::<Vec<_>>().join(", ")
    );
    let code = env.shared.text_id(&label);
    let prem = Premise {
        holds: canonicalize_pred(Pred::and(ps)),
        code,
    };
    let idx = premises.len();
    premises.push(prem);
    premise_labels.push(label);
    premise_gaps.insert(idx);
}

#[allow(clippy::type_complexity)]
fn collapse_or_group_paths(
    mut paths: Vec<LoweredPath>,
    refusals_complete: bool,
    request_tags: &BTreeSet<Val>,
) -> (
    Vec<Write>,
    Vec<Val>,
    Vec<BeforeMsg>,
    Vec<Write>,
    Vec<DeedCase>,
    BTreeSet<usize>,
) {
    // 1. Deduplicate paths with identical `(writes, payload, before, owed)`, combining conditions.
    let all_conds: Vec<Vec<Pred>> = paths.iter().map(|p| p.conds.clone()).collect();
    let domains = collect_variant_domains(&all_conds);

    // the messages apart: paths group as without them
    for p in &mut paths {
        let (rest, sent) = split_sent(std::mem::take(&mut p.owed));
        p.owed = rest;
        p.sent = sent;
    }

    // Drop dead complementary accepted-gap conjuncts across identical-plan pairs.
    merge_complementary_accepted_paths(&mut paths);
    // Drop accepted-gap conjuncts whose negation never appears on any committing path (they only
    // guard accept vs. refuse — already enforced by `preconditions` — and never choose a case).
    if refusals_complete {
        drop_implied_accepted_conds(&mut paths);
    }

    let mut groups: Vec<(Vec<Vec<Pred>>, LoweredPath)> = Vec::new();
    let mut group_sent: Vec<Vec<(Vec<Pred>, Vec<Rc<Write>>)>> = Vec::new();
    // paths group by the answer stated (`payload_key`), as previously: the values only the export
    // states (`PathModel::answered`) split no case; a group whose members' answers differ answers
    // an `ite` on their conditions
    let mut group_pay: Vec<Vec<(Vec<Pred>, Vec<Val>)>> = Vec::new();
    for mut p in paths {
        if let Some(gi) = groups.iter().position(|(_, e)| {
            e.writes == p.writes
                && e.payload_key == p.payload_key
                && e.before == p.before
                && e.owed == p.owed
        }) {
            group_pay[gi].push((p.conds.clone(), p.payload.clone()));
            group_sent[gi].push((p.conds.clone(), std::mem::take(&mut p.sent)));
            let (cond_list, existing) = &mut groups[gi];
            cond_list.push(p.conds);
            existing.retest_cond = (
                existing.retest_cond.0 && p.retest_cond.0,
                existing.retest_cond.1 || p.retest_cond.1,
            );
        } else {
            let c = p.conds.clone();
            // (MEM) taken, not copied: `collapse_sent` below gives the group its messages
            group_sent.push(vec![(c.clone(), std::mem::take(&mut p.sent))]);
            group_pay.push(vec![(c.clone(), p.payload.clone())]);
            groups.push((vec![c], p));
        }
    }
    for (((_, lp), members), pays) in groups.iter_mut().zip(&group_sent).zip(&group_pay) {
        lp.sent = collapse_sent(members, &domains).into_iter().map(Rc::new).collect();
        if pays.iter().any(|(_, q)| *q != lp.payload) {
            lp.payload = merge_payloads(pays, &domains);
        }
    }

    // 2. If combinatorial explosion, partition by `(before, owed)` and factor each partition into
    //    ONE collapsed plan using `Write::When` + `Val::Ite`!
    if groups.len() > COLLAPSE_PATH_THRESHOLD {
        // (MEM) a bucket's cubes name their group's plan by index
        let mut by_sent: Vec<(Vec<BeforeMsg>, Vec<Rc<Write>>, Vec<(Vec<Pred>, usize)>)> = Vec::new();
        let mut plans: Vec<LoweredPath> = Vec::with_capacity(groups.len());
        for (cond_list, lp) in groups {
            let gi = plans.len();
            let simp = simplify_dnf(&cond_list, &domains);
            let cubes: Vec<Vec<Pred>> = if simp.is_empty() {
                vec![Vec::new()]
            } else {
                simp
            };
            if let Some((_, _, bucket)) = by_sent
                .iter_mut()
                .find(|(b, o, _)| *b == lp.before && *o == lp.owed)
            {
                for cube in cubes {
                    bucket.push((cube, gi));
                }
            } else {
                let b = lp.before.clone();
                let o = lp.owed.clone();
                let entries: Vec<(Vec<Pred>, usize)> = cubes.into_iter().map(|c| (c, gi)).collect();
                by_sent.push((b, o, entries));
            }
            plans.push(lp);
        }

        let mut collapsed_cases: Vec<(Pred, Vec<Write>, Vec<Val>, Vec<BeforeMsg>, Vec<Write>, bool)> =
            Vec::new();
        // the paths that send nothing (no write, no outbox, no compensatable) are a case of their
        // own under their own condition, ahead of the writing ones: merged, whether the case sends
        // depends on what it reads.
        let nosend_on = true;
        let by_sent: Vec<_> = by_sent
            .into_iter()
            .flat_map(|(before, owed, bucket)| {
                let quiet = |gi: &usize| plans[*gi].writes.is_empty() && plans[*gi].sent.is_empty();
                let n = bucket.iter().filter(|(_, gi)| quiet(gi)).count();
                if nosend_on && before.is_empty() && owed.is_empty() && n > 0 && n < bucket.len() {
                    let (q, l): (Vec<_>, Vec<_>) = bucket.into_iter().partition(|(_, gi)| quiet(gi));
                    vec![(before.clone(), owed.clone(), q), (before, owed, l)]
                } else {
                    vec![(before, owed, bucket)]
                }
            })
            .collect();
        for (before, owed, bucket) in by_sent {
            let bucket: Vec<(&Vec<Pred>, &LoweredPath)> = bucket.iter().map(|(cs, gi)| (cs, &plans[*gi])).collect();
            let all_bucket_conds: Vec<Vec<Pred>> =
                bucket.iter().map(|(cs, _)| (*cs).clone()).collect();
            let writing: Vec<(Vec<Pred>, &[Write])> = bucket
                .iter()
                .filter(|(_, lp)| !lp.writes.is_empty())
                .map(|(cs, lp)| ((*cs).clone(), &lp.writes[..]))
                .collect();
            let writes = collapse_write_set(&writing, &all_bucket_conds, &domains);
            let pay_inputs: Vec<(Vec<Pred>, Vec<Val>)> = bucket
                .iter()
                .map(|(cs, lp)| ((*cs).clone(), lp.payload.clone()))
                .collect();
            let payload = merge_payloads(&pay_inputs, &domains);
            let simp_group = simplify_dnf(&all_bucket_conds, &domains);
            let when = dnf_to_pred(&simp_group);
            let retest = bucket.iter().any(|(_, lp)| lp.retest_cond.0 && lp.retest_cond.1);
            let sent: Vec<(Vec<Pred>, &[Rc<Write>])> = bucket.iter().map(|(cs, lp)| ((*cs).clone(), &lp.sent[..])).collect();
            let mut owed: Vec<Write> = owed.iter().map(|w| (**w).clone()).collect();
            owed.extend(collapse_sent(&sent, &domains));
            collapsed_cases.push((when, writes, payload, before, owed, retest));
        }

        return finalize_cases(collapsed_cases, refusals_complete, request_tags);
    }

    // 3. Standard (<= 12 distinct cases): simplify each group's condition and emit cleanly.
    let mut built_cases: Vec<(Pred, Vec<Write>, Vec<Val>, Vec<BeforeMsg>, Vec<Write>, bool)> =
        Vec::with_capacity(groups.len());
    // A done path on which a loop took no item (its writes none) under the same
    // condition as the path on which it took one is that loop's items skipped by its own `each`
    // condition, not a case of its own: as a case it shadows the loop.
    let simp_of: Vec<Vec<Vec<Pred>>> = groups.iter().map(|(cl, _)| simplify_dnf(cl, &domains)).collect();
    let skipped: Vec<bool> = (0..groups.len())
        .map(|i| {
            let (_, a) = &groups[i];
            a.writes.is_empty()
                && (0..groups.len()).any(|j| {
                    let (_, b) = &groups[j];
                    j != i
                        && simp_of[j] == simp_of[i]
                        && !b.writes.is_empty()
                        && b.writes.iter().all(|w| matches!(w, Write::Each { .. }))
                        // its answer: the loop's, less the loop's own per-item filter slots
                        && a.payload.iter().all(|v| b.payload.contains(v))
                        && b.before == a.before
                        && b.owed == a.owed
                        && b.sent == a.sent
                })
        })
        .collect();
    for (i, (cond_list, lp)) in groups.into_iter().enumerate() {
        if skipped[i] {
            continue;
        }
        let simp = simplify_dnf(&cond_list, &domains);
        let when = dnf_to_pred(&simp);
        let owed: Vec<Write> = lp.owed.iter().chain(&lp.sent).map(|w| (**w).clone()).collect();
        built_cases.push((
            when,
            lp.writes,
            lp.payload,
            lp.before,
            owed,
            lp.retest_cond.0 && lp.retest_cond.1,
        ));
    }
    finalize_cases(built_cases, refusals_complete, request_tags)
}

/// Whether `p` compares a request field's variant tag with a constant.
fn tests_request_tag(p: &Pred, tags: &BTreeSet<Val>) -> bool {
    match p {
        Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq | mithaq_ir::CmpOp::Ne, r } => tags.contains(l.as_ref()) && matches!(r.as_ref(), Val::Const { .. }),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().any(|q| tests_request_tag(q, tags)),
        Pred::Not { p } => tests_request_tag(p, tags),
        _ => false,
    }
}

#[allow(clippy::type_complexity)]
fn finalize_cases(
    mut all: Vec<(Pred, Vec<Write>, Vec<Val>, Vec<BeforeMsg>, Vec<Write>, bool)>,
    refusals_complete: bool,
    request_tags: &BTreeSet<Val>,
) -> (
    Vec<Write>,
    Vec<Val>,
    Vec<BeforeMsg>,
    Vec<Write>,
    Vec<DeedCase>,
    BTreeSet<usize>,
) {
    if all.is_empty() {
        return (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            BTreeSet::new(),
        );
    }
    // The last group is the deed's own branch, its condition dropped, only when it is
    // the complement of the others: every refusal is carried by a premise, so a call passing them
    // all is on a done path. Otherwise it keeps its condition as a case.
    let last_when = all.last().map(|c| c.0.clone()).unwrap();
    // a group that writes nothing needs no guard: dropping its condition already writes nothing (order_status)
    let on_tag = all.last().is_some_and(|c| !c.1.is_empty() || !c.4.is_empty()) && tests_request_tag(&last_when, request_tags);
    let (own_writes, own_payload, own_before, own_owed) = if (refusals_complete && !on_tag) || is_tautology(&last_when) {
        let (_, w, p, b, o, _) = all.pop().unwrap();
        (w, p, b, o)
    } else {
        let (_, _, _, b, o, _) = all.last().cloned().unwrap();
        (Vec::new(), Vec::new(), b, o)
    };
    let mut cases = Vec::with_capacity(all.len());
    let mut case_retest = BTreeSet::new();
    for (idx, (when, writes, payload, before, owed, retest)) in all.into_iter().enumerate() {
        let case_before = (before != own_before).then_some(before);
        let case_owed = (owed != own_owed).then_some(owed);
        if retest && !is_tautology(&when) {
            case_retest.insert(idx);
        }
        cases.push(DeedCase {
            when,
            writes,
            payload,
            before: case_before,
            owed: case_owed, sagas: Vec::new(), ends: None 
        });
    }
    (
        own_writes,
        own_payload,
        own_before,
        own_owed,
        cases,
        case_retest,
    )
}

/// An outbox's messages (a `message`, or a `when`/`each` of messages only) apart from the rest,
/// each in its order. (MEM) The one shared copy of `w` among the deed's paths' writes.
fn intern(pool: &mut HashSet<Rc<Write>>, w: Write) -> Rc<Write> {
    if let Some(r) = pool.get(&w) {
        return r.clone();
    }
    let r = Rc::new(w);
    pool.insert(r.clone());
    r
}

fn split_sent(owed: Vec<Rc<Write>>) -> (Vec<Rc<Write>>, Vec<Rc<Write>>) {
    fn only_sent(w: &Write) -> bool {
        match w {
            Write::Message { .. } => true,
            Write::When { body, .. } | Write::Each { body, .. } => !body.is_empty() && body.iter().all(only_sent),
            _ => false,
        }
    }
    owed.into_iter().partition(|w| !only_sent(w))
}

/// The messages of paths grouped together: once where every path sends the same, else each under
/// the condition of the paths that send it (`collapse_write_set`).
fn collapse_sent<T: Borrow<Write> + PartialEq, S: std::ops::Deref<Target = [T]>>(
    members: &[(Vec<Pred>, S)],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<Write> {
    if members.iter().all(|(_, s)| **s == *members[0].1) {
        return members[0].1.iter().map(|w| w.borrow().clone()).collect();
    }
    let all: Vec<Vec<Pred>> = members.iter().map(|(c, _)| c.clone()).collect();
    let sending: Vec<(Vec<Pred>, &[T])> = members.iter().filter(|(_, s)| !s.is_empty()).map(|(c, s)| (c.clone(), &**s)).collect();
    collapse_write_set(&sending, &all, domains)
}

fn merge_complementary_accepted_paths(paths: &mut Vec<LoweredPath>) {
    // Paths with the same writes, payload, messages and outbox, as a class id per path. A merge
    // changes only conditions, so the classes hold through the loop: two paths are compared deeply
    // once here, not again on every rescan (a deed of 2^N paths rescans after each of its merges).
    let mut reps: Vec<usize> = Vec::new();
    let mut class: Vec<usize> = Vec::with_capacity(paths.len());
    for i in 0..paths.len() {
        let same = |r: usize| {
            paths[i].writes == paths[r].writes
                && paths[i].payload == paths[r].payload
                && paths[i].before == paths[r].before
                && paths[i].owed == paths[r].owed
                && paths[i].sent == paths[r].sent
        };
        let c = reps.iter().position(|&r| same(r)).unwrap_or_else(|| {
            reps.push(i);
            reps.len() - 1
        });
        class.push(c);
    }
    loop {
        let mut found = None;
        'outer: for i in 0..paths.len() {
            for j in (i + 1)..paths.len() {
                if class[i] != class[j] {
                    continue;
                }
                if paths[i].accepted_conds.len() != paths[j].accepted_conds.len()
                    || paths[i].accepted_conds.is_empty()
                {
                    continue;
                }
                let mut diff = None;
                let mut ok = true;
                for k in 0..paths[i].accepted_conds.len() {
                    if paths[i].accepted_conds[k].0 != paths[j].accepted_conds[k].0 {
                        if diff.is_some()
                            || !paths[i].accepted_conds[k].1
                            || !paths[j].accepted_conds[k].1
                            || !are_complementary_preds(
                                &paths[i].accepted_conds[k].0,
                                &paths[j].accepted_conds[k].0,
                            )
                        {
                            ok = false;
                            break;
                        }
                        diff = Some(k);
                    }
                }
                if ok {
                    if let Some(k) = diff {
                        found = Some((i, j, k));
                        break 'outer;
                    }
                }
            }
        }
        let Some((i, j, k)) = found else { break };
        paths[i].accepted_conds.remove(k);
        paths[i].conds = split_conjuncts(
            &paths[i]
                .accepted_conds
                .iter()
                .map(|(p, _)| p.clone())
                .collect::<Vec<_>>(),
        );
        paths[i].retest_cond = (
            paths[i].retest_cond.0 && paths[j].retest_cond.0,
            paths[i].retest_cond.1 && paths[j].retest_cond.1 && !paths[i].conds.is_empty(),
        );
        paths.remove(j);
        class.remove(j);
    }
}

/// Drops any accepted-gap conjunct (`is_gap == true`) from committing paths when its negation never
/// appears on any committing path (so it only separates accept from refuse — already enforced by
/// `preconditions` — and never chooses between two committing cases). Safe whenever `refusals_complete`.
fn drop_implied_accepted_conds(paths: &mut [LoweredPath]) {
    let all_conds: Vec<Pred> = paths
        .iter()
        .flat_map(|p| p.conds.iter().chain(p.accepted_conds.iter().map(|(c, _)| c)).cloned())
        .collect();
    for p in paths.iter_mut() {
        let mut changed = false;
        p.accepted_conds.retain(|(pred, is_gap)| {
            if !*is_gap {
                return true;
            }
            let splits_cases = all_conds.iter().any(|other| are_complementary_preds(pred, other));
            if !splits_cases {
                changed = true;
                false
            } else {
                true
            }
        });
        if changed {
            p.conds = split_conjuncts(&p.accepted_conds.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>());
        }
    }
}

fn collect_each_branches_rec(
    ws: &[W],
    picks: &BTreeMap<String, mithaq::inspect::Src>,
    out: &mut BTreeMap<String, (BTreeMap<String, mithaq::inspect::Src>, Vec<mithaq::inspect::Branch>)>,
) {
    for w in ws {
        if let mithaq::inspect::Write::Each { branches, .. } = &w.write {
            if !branches.is_empty() {
                out.entry(w.at.clone())
                    .or_insert_with(|| (picks.clone(), branches.clone()));
                for b in branches {
                    collect_each_branches_rec(&b.writes, picks, out);
                }
            }
        }
    }
}

fn collect_each_asked_rec(ws: &[W]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for w in ws {
        if let mithaq::inspect::Write::Each { branches, .. } = &w.write {
            for b in branches {
                for a in &b.asked {
                    out.insert(format!("{:?}", a.atom));
                }
                out.extend(collect_each_asked_rec(&b.writes));
            }
        }
    }
    out
}

fn expr_has_unbound_elem(e: &mithaq::inspect::Expr, env: &DeedEnv) -> bool {
    match e {
        mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Elem { kind, depth },
            ..
        } => {
            env.lookup_elem_depth(kind, *depth).is_none()
                && !env.stand_ins.contains_key(&(kind.clone(), *depth))
        }
        mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Rec { key, .. },
            ..
        } => key.iter().any(|(_, k)| expr_has_unbound_elem(k, env)),
        mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Aggregate { sel, .. },
            ..
        }
        | mithaq::inspect::Expr::Agg { sel, .. } => sel_has_unbound_elem(sel, env),
        mithaq::inspect::Expr::Bin { l, r, .. } => {
            expr_has_unbound_elem(l, env) || expr_has_unbound_elem(r, env)
        }
        mithaq::inspect::Expr::Call { args, .. } => args.iter().any(|a| expr_has_unbound_elem(a, env)),
        mithaq::inspect::Expr::If { test, then, els } => {
            test.exprs().iter().any(|x| expr_has_unbound_elem(x, env))
                || expr_has_unbound_elem(then, env)
                || expr_has_unbound_elem(els, env)
        }
        _ => false,
    }
}

fn sel_has_unbound_elem(sel: &mithaq::inspect::SelRef, env: &DeedEnv) -> bool {
    if let Some(w) = &sel.within {
        if sel_has_unbound_elem(w, env) {
            return true;
        }
    }
    if let Some(lim) = &sel.limit {
        if expr_has_unbound_elem(lim, env) {
            return true;
        }
    }
    for lit in sel.pred.iter().flatten() {
        for e in lit.atom.exprs() {
            if expr_has_unbound_elem_except(e, env, &sel.kind, sel.depth) {
                return true;
            }
        }
    }
    false
}

fn expr_has_unbound_elem_except(
    e: &mithaq::inspect::Expr,
    env: &DeedEnv,
    skip_kind: &str,
    skip_depth: u32,
) -> bool {
    match e {
        mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Elem { kind, depth },
            ..
        } => {
            if kind == skip_kind && *depth == skip_depth {
                false
            } else {
                env.lookup_elem_depth(kind, *depth).is_none()
                    && !env.stand_ins.contains_key(&(kind.clone(), *depth))
            }
        }
        mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Rec { key, .. },
            ..
        } => key
            .iter()
            .any(|(_, k)| expr_has_unbound_elem_except(k, env, skip_kind, skip_depth)),
        mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Aggregate { sel, .. },
            ..
        }
        | mithaq::inspect::Expr::Agg { sel, .. } => sel_has_unbound_elem(sel, env),
        mithaq::inspect::Expr::Bin { l, r, .. } => {
            expr_has_unbound_elem_except(l, env, skip_kind, skip_depth)
                || expr_has_unbound_elem_except(r, env, skip_kind, skip_depth)
        }
        mithaq::inspect::Expr::Call { args, .. } => args
            .iter()
            .any(|a| expr_has_unbound_elem_except(a, env, skip_kind, skip_depth)),
        mithaq::inspect::Expr::If { test, then, els } => {
            test.exprs()
                .iter()
                .any(|x| expr_has_unbound_elem_except(x, env, skip_kind, skip_depth))
                || expr_has_unbound_elem_except(then, env, skip_kind, skip_depth)
                || expr_has_unbound_elem_except(els, env, skip_kind, skip_depth)
        }
        _ => false,
    }
}

fn find_enclosing_each_sel(ws: &[W], atom: &mithaq::inspect::Atom) -> Option<mithaq::inspect::SelRef> {
    for w in ws {
        if let mithaq::inspect::Write::Each { sel, .. } = &w.write {
            if atom.mentions_elem(sel.depth) {
                return Some(sel.clone());
            }
        }
    }
    None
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
