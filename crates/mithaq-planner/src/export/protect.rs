//! Faithful protection & side-declaration lowering for `mithaq-ir 1.0`.
//!
//! Zero over-claiming:
//! - Every `Claim` (keyed, tuple, whole-kind, `ClaimOwner::PerItem`, and `fields: Some(...)`
//!   field-scoped claims) matches the exact lock the planner/adapter takes.
//! - Every `Clause` (`Notes`, `Unique`, `Pointer`, `Raises`, `ParentVersion`, `ForeignKey`,
//!   `Retest`) matches an actual keeper guarantee or landing re-check.
//! - Every `Window` (`Rest::AtLanding` / `Rest::Gap`) reflects the deed's accepted gaps faithfully.

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::{
    reads_of_pred, Arena, ArenaId, OptimisticCheck, OptimisticClause, StructuralClause, Claim, ClaimOwner, Clause, Deed, FieldId, GroupingSpec,
    IdSource, KeepKind, Kind, KindId, Machine, MarkRule, PayloadDecl, PermId, Policy, Pred,
    ReadId, ReferenceDecl, Rest, RetestTarget, UniqueFilter, UpdateMode, Val,
    Window, Write, WrittenDecl,
};
use mithaq::inspect::{kind_info, DeedTrace, PathModel, SelRef, Step, Value, W};

use crate::export::env::{
    DeedEnv, SharedIds, CLOCK_ARENA, FK_CODE, MARK_FIELD, NOTES_CODE, OWED_FIELDS, OWED_KIND_NAME,
    PARENT_VERSION_CODE, POINTER_CODE, RAISES_CODE, RETEST_CODE, UNIQUE_CODE,
};
use crate::export::expr::{
    collect_atom_lists, collect_sel_lists, elem_leaf, extract_sel_eqs, free_elem_depths_atom,
    free_elem_depths_sel, register_top_sel, sel_by_key_exprs, translate_key, translate_val,
    whole_sel,
};
use crate::export::write::ListEachRead;
use crate::{Deployment, Index, Need, Scope, Verdict, WKind, TAKE};

fn key_eq_no_site(a: &[(String, mithaq::inspect::Expr)], b: &[(String, mithaq::inspect::Expr)]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|((ca, ea), (cb, eb))| ca == cb && expr_eq_no_site(ea, eb))
}

fn src_eq_no_site(a: &mithaq::inspect::Src, b: &mithaq::inspect::Src) -> bool {
    use mithaq::inspect::Src;
    match (a, b) {
        (Src::Rec { kind: ka, key: kea }, Src::Rec { kind: kb, key: keb }) => ka == kb && key_eq_no_site(kea, keb),
        (Src::Elem { kind: ka, depth: da }, Src::Elem { kind: kb, depth: db }) => ka == kb && da == db,
        (Src::Aggregate { sel: sa, order: oa }, Src::Aggregate { sel: sb, order: ob }) => {
            oa == ob && sel_eq_no_site(sa, sb)
        }
        _ => false,
    }
}

fn expr_eq_no_site(a: &mithaq::inspect::Expr, b: &mithaq::inspect::Expr) -> bool {
    use mithaq::inspect::Expr;
    match (a, b) {
        (Expr::Lit(va), Expr::Lit(vb)) => va == vb,
        (Expr::Input(sa), Expr::Input(sb)) => sa == sb,
        (Expr::Field { src: sa, field: fa, .. }, Expr::Field { src: sb, field: fb, .. }) => {
            fa == fb && src_eq_no_site(sa, sb)
        }
        (Expr::Agg { sel: sa, op: oa, field: fa, .. }, Expr::Agg { sel: sb, op: ob, field: fb, .. }) => {
            oa == ob && fa == fb && sel_eq_no_site(sa, sb)
        }
        (Expr::Bin { op: oa, l: la, r: ra }, Expr::Bin { op: ob, l: lb, r: rb }) => {
            oa == ob && expr_eq_no_site(la, lb) && expr_eq_no_site(ra, rb)
        }
        (Expr::Call { name: na, args: aa, .. }, Expr::Call { name: nb, args: ab, .. }) => {
            na == nb && aa.len() == ab.len() && aa.iter().zip(ab).all(|(x, y)| expr_eq_no_site(x, y))
        }
        (Expr::Old, Expr::Old) => true,
        (Expr::If { test: ta, then: tha, els: ea }, Expr::If { test: tb, then: thb, els: eb }) => {
            atom_eq_no_site(ta, tb) && expr_eq_no_site(tha, thb) && expr_eq_no_site(ea, eb)
        }
        _ => false,
    }
}

fn atom_eq_no_site(a: &mithaq::inspect::Atom, b: &mithaq::inspect::Atom) -> bool {
    use mithaq::inspect::Atom;
    match (a, b) {
        (Atom::Cmp { l: la, op: oa, r: ra }, Atom::Cmp { l: lb, op: ob, r: rb }) => {
            oa == ob && expr_eq_no_site(la, lb) && expr_eq_no_site(ra, rb)
        }
        (Atom::Truth(ea), Atom::Truth(eb)) | (Atom::Null(ea), Atom::Null(eb)) => expr_eq_no_site(ea, eb),
        (Atom::Variant { e: ea, of: oa }, Atom::Variant { e: eb, of: ob }) => {
            oa == ob && expr_eq_no_site(ea, eb)
        }
        (Atom::Exists { kind: ka, key: kea }, Atom::Exists { kind: kb, key: keb }) => {
            ka == kb && key_eq_no_site(kea, keb)
        }
        (Atom::NonEmpty(sa), Atom::NonEmpty(sb)) => sel_eq_no_site(sa, sb),
        (Atom::In { e: ea, list: la }, Atom::In { e: eb, list: lb }) => {
            expr_eq_no_site(ea, eb) && expr_eq_no_site(la, lb)
        }
        _ => false,
    }
}

fn sel_eq_no_site(a: &SelRef, b: &SelRef) -> bool {
    a.kind == b.kind
        && a.depth == b.depth
        && a.order == b.order
        && a.pred.len() == b.pred.len()
        && a.pred.iter().zip(&b.pred).all(|(ca, cb)| {
            ca.len() == cb.len()
                && ca.iter().zip(cb).all(|(la, lb)| la.answer == lb.answer && atom_eq_no_site(&la.atom, &lb.atom))
        })
        && match (&a.limit, &b.limit) {
            (Some(ea), Some(eb)) => expr_eq_no_site(ea, eb),
            (None, None) => true,
            _ => false,
        }
        && match (&a.within, &b.within) {
            (Some(wa), Some(wb)) => sel_eq_no_site(wa, wb),
            (None, None) => true,
            _ => false,
        }
}

#[derive(Clone, Debug)]
pub struct QuestionRecord {
    pub at: String,
    pub label: String,
    pub also: Vec<Option<String>>,
    pub atom: mithaq::inspect::Atom,
    pub answer: usize,
    pub verdict: Verdict,
    pub across_gap: bool,
    pub partial_gap: bool,
    /// An accepted gap covers this question and lets go every kind its atom reads (an
    /// An accepted answer gap declares the answer position stale; the export states it as a
    /// `PayloadDecl`, see `export::proposal`)
    pub covers_gap: bool,
    pub is_value: bool,
    pub is_answer: bool,
    pub is_premise: bool,
    pub was_unique: bool,
}

/// Side outputs produced for one deed (then combined across deeds for `export_whole`).
#[derive(Clone, Debug, Default)]
pub struct DeedSide {
    /// The deed's own numbering: input names and call lists (`DeedEnv::inputs`/`lists`).
    pub inputs: BTreeMap<String, FieldId>,
    pub lists: BTreeMap<String, (mithaq_ir::ListSpec, Vec<String>)>,
    pub arena_required: BTreeMap<ArenaId, Vec<Clause>>,
    pub arena_runs: BTreeMap<ArenaId, Vec<Clause>>,
    pub owed_kind: Option<KindId>,
    pub written: Vec<WrittenDecl>,
    pub payload: Vec<PayloadDecl>,
    pub references: Vec<ReferenceDecl>,
    pub machines: Vec<Machine>,
    pub windows: Vec<Window>,
    /// The folds written as `asWritten` reads, and the ones no `upTo` names (by site).
    pub as_written: Vec<String>,
    pub not_as_written: Vec<String>,
    /// (pass 3) The dependent entries made, the reads still keyed by a read.
    pub dependent: Vec<String>,
    pub not_dependent: Vec<String>,
    pub fact_keyed_granules: usize,
    /// carried values written as their input inside inline queries
    pub inline_carried: usize,
    /// (phase 3) the writer hold locks added (`writer_hold_locks`)
    pub hold_locks: Vec<String>,
    /// the payload positions a branch may leave out: each has a `holds` slot appended after the
    /// branch's own slots (`write::pair_absent_slots`)
    pub answer_holds: Vec<usize>,
    pub guarded: usize,
    pub guard_left: Vec<String>,
    pub fn_pairs: BTreeMap<mithaq_ir::FnId, Vec<usize>>,
    /// Payload declarations that state a branch's given value: (declaration index, branch index: a
    /// case, or `cases.len` for the deed's own plan), re-stated after the design's passes.
    pub payload_of: Vec<(usize, usize)>,
    /// The set reads written (`/reads/<z>/spec/q`), derived from the trace or from the tables:
    /// `(read, class)`, for the build-time check (`mithaq-pg/tests/v2_the_67.rs`).
    pub set_reads: Vec<(u64, String)>,
}

/// Off: every done path's, as previously.
pub(crate) fn path_claims(writes_nothing: bool, writing_claims: bool) -> bool {
    !(writes_nothing && writing_claims)
}

#[allow(clippy::too_many_arguments)]
pub fn emit_claims(
    env: &mut DeedEnv,
    ix: &Index,
    t: &DeedTrace,
    done: &[(&PathModel, &Vec<W>)],
    questions: &[QuestionRecord],
    // Per question: whether its path writes, so whether its landing claims are emitted
    // (`path_claims`). `questions` keeps every question: the reads and `rests` it registers are
    // part of the design (an absence question's read is still a read the landing re-checks).
    question_claims: &[bool],
    list_each_reads: &[ListEachRead],
    writing_paths: &[Vec<Write>],
    premises: &[mithaq_ir::Premise],
    premise_gaps: &BTreeSet<usize>,
    has_inline_sel_or_each: bool,
    claims: &mut Vec<Claim>,
    rests: &mut bool,
    uniq: &mut bool,
    key_locked_reads: &mut BTreeSet<ReadId>,
    claimed_sels: &mut BTreeSet<ReadId>,
    fixed_held_sels: &mut BTreeSet<ReadId>,
    held_keyed_reads: &mut BTreeSet<ReadId>,
    followed_field_claims: &mut BTreeMap<String, BTreeSet<FieldId>>,
) {
    // A zero-write path never lands, so the lock its absence question would claim is not the
    // store's.
    let emits = std::cell::Cell::new(true);
    let push_claim = |_: String, claims: &mut Vec<Claim>, c: Claim| {
        if !emits.get() {
            return;
        }
        if !claims.contains(&c) {
            claims.push(c);
        }
    };
    let same_base_sel = |a: &SelRef, b: &SelRef| -> bool {
        sel_eq_no_site(a, b)
    };
    let mark_matching_sels = |env: &DeedEnv, base: &SelRef, target: &mut BTreeSet<ReadId>| {
        for (idx, m) in env.read_meta.iter().enumerate() {
            if !m.by_key {
                if let Some(s) = &m.sel {
                    if same_base_sel(&whole_sel(s), base) {
                        target.insert(idx as ReadId);
                    }
                }
            }
        }
    };

    // the kinds some done path inserts, once
    let inserted_any: BTreeSet<String> = done.iter().flat_map(|(_, ws)| crate::inserted_kinds(ws)).collect();
    // 1. Claims from planner verdicts on questions (Scope::Row, Scope::Opaque, Scope::Set).
    assert_eq!(questions.len(), question_claims.len(), "one claim flag per question");
    for (q, from_writing) in questions.iter().zip(question_claims) {
        emits.set(*from_writing);
        let mut atom_lists = BTreeSet::new();
        collect_atom_lists(&q.atom, &mut atom_lists);
        let per_item_q = !atom_lists.is_empty();
        match &q.verdict {
            Verdict::Guard {
                scope: Scope::Row, ..
            } => {
                *rests = true;
                if !per_item_q {
                    collect_held_keyed_reads(env, &q.atom, held_keyed_reads);
                }
            }
            Verdict::Guard {
                scope: Scope::Opaque,
                breakers,
            } => {
                *rests = true;
                if !per_item_q {
                    collect_held_keyed_reads(env, &q.atom, held_keyed_reads);
                }
                for sel in crate::opaque_sels(&q.atom) {
                    record_followed_field_claims(env, ix, sel, breakers, followed_field_claims);
                    let mut ls = BTreeSet::new();
                    collect_sel_lists(sel, &mut ls);
                    let mut s_ds = BTreeSet::new();
                    free_elem_depths_sel(sel, &mut s_ds);
                    if !ls.is_empty() || !s_ds.is_empty() || env.sel_mentions_active_binder(sel) {
                        continue;
                    }
                    let base = whole_sel(sel);
                    if sel_by_key_exprs(&base).is_some() {
                        continue;
                    }
                    if let Some(rid) = register_top_sel(env, &base) {
                        if ix.lock_fields(&base).is_empty() && ix.fixed_membership(&base) {
                            fixed_held_sels.insert(rid);
                            mark_matching_sels(env, &base, fixed_held_sels);
                        } else if let Some(c) = build_sel_lock_claim(env, ix, &base, rid, false) {
                            push_claim(format!("sel:{}", ix.lock_fields(&base).join(",")), claims, c);
                            key_locked_reads.insert(rid);
                            claimed_sels.insert(rid);
                            mark_matching_sels(env, &base, key_locked_reads);
                            mark_matching_sels(env, &base, claimed_sels);
                        }
                    }
                }
            }
            Verdict::Guard {
                scope: Scope::Set {
                    by_constraint: true,
                    ..
                },
                ..
            } => {
                *rests = true;
                *uniq = true;
                // Expression unique key (`fold_name(code)`): shared claim on the expression
                // grouping + `Clause::Unique(..., by_fn: Some(fn_id))`.
                for sel in crate::sels_of(&q.atom) {
                    if let Some(expr_k) = ix.expr_lock_key(sel) {
                        let base = whole_sel(sel);
                        let fn_name = expr_k.split('(').next().unwrap_or(&expr_k);
                        let fn_id = env.shared.fn_id(fn_name);
                        let col_names = crate::expr_key_fields(&expr_k);
                        let fids: Vec<FieldId> = col_names
                            .iter()
                            .filter_map(|c| env.shared.field_id(&sel.kind, c))
                            .collect();
                        if !fids.is_empty() {
                            env.used_uniques
                                .insert((sel.kind.clone(), fids, Some(fn_id), false));
                        }
                        if let Some(rid) = register_top_sel(env, &base) {
                            if let Some(c) = build_expr_key_claim(env, &base, &expr_k, rid, true) {
                                push_claim(format!("expr:{expr_k}"), claims, c);
                            }
                        }
                    }
                }
            }
            Verdict::Guard {
                scope: Scope::Set {
                    by_constraint: false,
                    ..
                },
                breakers,
            } => {
                for sel in crate::sels_of(&q.atom) {
                    record_followed_field_claims(env, ix, sel, breakers, followed_field_claims);
                    if q.was_unique {
                        *rests = true;
                        *uniq = true;
                    }
                    // an expression unique key (`fold_name(code)`) locked exclusively
                    // (`Index::verdict_store`) on a deed that inserts the kind: its unique index
                    // still decides that insert, as under the uniqueness verdict
                    if let (Some(expr_k), true) = (ix.expr_lock_key(sel), inserted_any.contains(&sel.kind)) {
                        let fn_name = expr_k.split('(').next().unwrap_or(&expr_k);
                        let fn_id = env.shared.fn_id(fn_name);
                        let fids: Vec<FieldId> = crate::expr_key_fields(&expr_k).iter().filter_map(|c| env.shared.field_id(&sel.kind, c)).collect();
                        if !fids.is_empty() {
                            env.used_uniques.insert((sel.kind.clone(), fids, Some(fn_id), false));
                        }
                    }
                    let mut ls = BTreeSet::new();
                    collect_sel_lists(sel, &mut ls);
                    let mut s_ds = BTreeSet::new();
                    free_elem_depths_sel(sel, &mut s_ds);
                    if !ls.is_empty() || !s_ds.is_empty() || env.sel_mentions_active_binder(sel) {
                        // (B3) a selection per item of a call list whose lock shape is pinned by
                        // call values alone (a `#[group]` read through `world.lock(K::group(v))`,
                        // narrowed per item): the one group lock the landing takes for every
                        // item (`sql::sel_key_lock`, exclusive)
                        if let Some(c) = call_pinned_sel_claim(env, ix, &whole_sel(sel)) {
                            push_claim(format!("sel-per-item:{}", ix.lock_fields(sel).join(",")), claims, c);
                        }
                        continue;
                    }
                    let base = whole_sel(sel);
                    if let Some(key_exprs) = sel_by_key_exprs(&base) {
                        if !key_exprs.iter().any(|(_, e)| elem_leaf(e)) {
                            let kv = translate_key(env, &base.kind, &key_exprs);
                            let rid = env.register_key_read(&base.kind, kv.clone());
                            let kid = env.shared.kind_id(&base.kind);
                            let arena = env
                                .shared
                                .arena_of_kind(&base.kind, &env.decides_arena_name);
                            let grouping = env.shared.grouping_idx(&base.kind, GroupingSpec::ByKey);
                            push_claim(format!("keyed:{}", key_exprs.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>().join(",")), 
                                claims,
                                Claim {
                                    arena,
                                    kind: kid,
                                    grouping,
                                    owner: ClaimOwner::Values { vals: vec![kv] },
                                    shared: false,
                                    fields: None, intent: false, row_on_found: false
                                },
                            );
                            key_locked_reads.insert(rid);
                            mark_matching_sels(env, &base, key_locked_reads);
                            mark_matching_sels(env, &base, claimed_sels);
                        }
                        continue;
                    }
                    if let Some(rid) = register_top_sel(env, &base) {
                        if ix.lock_fields(&base).is_empty() && ix.fixed_membership(&base) {
                            fixed_held_sels.insert(rid);
                            mark_matching_sels(env, &base, fixed_held_sels);
                        } else if let Some(c) = build_sel_lock_claim(env, ix, &base, rid, false) {
                            push_claim(format!("sel:{}", ix.lock_fields(&base).join(",")), claims, c);
                            key_locked_reads.insert(rid);
                            claimed_sels.insert(rid);
                            mark_matching_sels(env, &base, key_locked_reads);
                            mark_matching_sels(env, &base, claimed_sels);
                        }
                    }
                }
                let mut q_ds = BTreeSet::new();
                free_elem_depths_atom(&q.atom, &mut q_ds);
                if !per_item_q && q_ds.is_empty() {
                    if let mithaq::inspect::Atom::Exists { kind, key } = &q.atom {
                        if !key.iter().any(|(_, e)| {
                            let mut ls = BTreeSet::new();
                            crate::export::expr::collect_expr_lists(e, &mut ls);
                            !ls.is_empty() || elem_leaf(e) || env.expr_mentions_active_binder(e)
                        }) {
                            let kv = translate_key(env, kind, key);
                            let rid = env.register_key_read(kind, kv.clone());
                            let kid = env.shared.kind_id(kind);
                            let arena = env.shared.arena_of_kind(kind, &env.decides_arena_name);
                            let grouping = env.shared.grouping_idx(kind, GroupingSpec::ByKey);
                            push_claim(format!("exists:{}", key.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>().join(",")), 
                                claims,
                                Claim {
                                    arena,
                                    kind: kid,
                                    grouping,
                                    owner: ClaimOwner::Values { vals: vec![kv] },
                                    shared: false,
                                    fields: None, intent: false, row_on_found: false
                                },
                            );
                            key_locked_reads.insert(rid);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // 2. Explicit `world.lock(...)` from done paths (only from a path that writes).
    let writing_claims = true;
    for (p, writes) in done {
        emits.set(path_claims(writes.is_empty(), writing_claims));
        for cr in &p.locks {
            let kid = env.shared.kind_id(&cr.kind);
            let arena = env.shared.arena_of_kind(&cr.kind, &env.decides_arena_name);
            // a claim with no key (`mithaq::whole`): the whole kind, no value
            if cr.key.is_empty() {
                let grouping = env.shared.grouping_idx(&cr.kind, GroupingSpec::WholeKind);
                push_claim(format!("claim:whole:{}", if cr.shared { "shared" } else { "exclusive" }), claims, Claim { arena, kind: kid, grouping, owner: ClaimOwner::Values { vals: vec![] }, shared: cr.shared, fields: None, intent: false, row_on_found: false });
                continue;
            }
            let kv = translate_key(env, &cr.kind, &cr.key);
            let grouping = env.shared.grouping_idx(&cr.kind, GroupingSpec::ByKey);
            push_claim(format!("claim:{}", if cr.shared { "shared" } else { "exclusive" }), 
                claims,
                Claim {
                    arena,
                    kind: kid,
                    grouping,
                    owner: ClaimOwner::Values { vals: vec![kv] },
                    shared: cr.shared,
                    fields: None, intent: false, row_on_found: false
                },
            );
        }
    }

    // 3. Per-item list claims.
    emits.set(true);
    for ler in list_each_reads {
        let kid = env.shared.kind_id(&ler.kind_name);
        let arena = env
            .shared
            .arena_of_kind(&ler.kind_name, &env.decides_arena_name);
        let fids: Vec<FieldId> = ler
            .field_parts
            .iter()
            .map(|(fname, _)| env.field_id_or_0(&ler.kind_name, fname))
            .collect();
        let parts: Vec<FieldId> = ler.field_parts.iter().map(|(_, p)| *p).collect();
        let grouping = env.shared.grouping_idx(
            &ler.kind_name,
            GroupingSpec::ByFields {
                fields: fids,
                by_fn: None,
            },
        );
        let spec = env.list_spec(&ler.list_name);
        push_claim("listeach".to_string(), 
            claims,
            Claim {
                arena,
                kind: kid,
                grouping,
                owner: ClaimOwner::PerItem { list: spec, parts },
                shared: false,
                fields: None, intent: false, row_on_found: false
            },
        );
        key_locked_reads.insert(ler.read);
        claimed_sels.insert(ler.read);
    }

    // 4. Whole-kind exclusive claims for guarded followed mutable fields. The landing's
    //    lock for a followed field is the kind's whole name, exclusive and unscoped (`sql.rs`
    //    `lock_followed`, `key_lock(fk, &[])` → `hashtext('User')`), not one limited to the field;
    //    Lean credits the premise that follows `standing` only through the unscoped claim.
    //    `S47B=0`: field-scoped, as previously.
    for (fkind, fids) in followed_field_claims.iter() {
        if fids.is_empty() {
            continue;
        }
        let kid = env.shared.kind_id(fkind);
        let arena = env.shared.arena_of_kind(fkind, &env.decides_arena_name);
        let grouping = env.shared.grouping_idx(fkind, GroupingSpec::WholeKind);
        let fields = { None };
        push_claim("followed".to_string(), 
            claims,
            Claim {
                arena,
                kind: kid,
                grouping,
                owner: ClaimOwner::Values { vals: Vec::new() },
                shared: false,
                fields, intent: false, row_on_found: false
            },
        );
    }

    // 5. Peer writer shared field-scoped claims for `ix.watched` followed-field entries.
    for (wkind, shapes) in &ix.watched {
        for full in shapes {
            if full.iter().any(|s| !s.starts_with('@')) {
                continue;
            }
            let sites: Vec<&str> = full.iter().filter_map(|s| s.strip_prefix('@')).collect();
            if sites.is_empty() {
                continue;
            }
            let matched: Vec<&crate::WriteFact> = ix
                .of(wkind)
                .into_iter()
                .filter(|f| sites.contains(&f.at.as_str()))
                .collect();
            let mut by_site: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
            let mut field_only = !matched.is_empty();
            for f in &matched {
                match &f.what {
                    WKind::Update { field, .. } => {
                        by_site
                            .entry(f.at.as_str())
                            .or_default()
                            .insert(field.clone());
                    }
                    WKind::Any { op, fields }
                        if (op == "set" || op == "upsert" || op == "?")
                            && !fields.is_empty()
                            && fields.iter().all(|c| c != "*") =>
                    {
                        by_site
                            .entry(f.at.as_str())
                            .or_default()
                            .extend(fields.iter().cloned());
                    }
                    _ => {
                        field_only = false;
                        break;
                    }
                }
            }
            if !field_only || by_site.is_empty() {
                continue;
            }
            let mut it = by_site.values();
            let first = it.next().cloned().unwrap_or_default();
            let inter: BTreeSet<String> = it.fold(first, |acc, s| {
                acc.intersection(s).cloned().collect()
            });
            let wfields: BTreeSet<String> = if inter.is_empty() {
                by_site.values().flatten().cloned().collect()
            } else {
                inter
            };
            if wfields.is_empty() {
                continue;
            }
            if !done
                .iter()
                .any(|(_, ws)| writes_field_at_sites(ws, wkind, &sites, &wfields))
            {
                continue;
            }
            let fids: BTreeSet<FieldId> = wfields
                .iter()
                .filter_map(|f| env.shared.field_id(wkind, f))
                .collect();
            if fids.is_empty() {
                continue;
            }
            if followed_field_claims
                .get(wkind)
                .is_some_and(|ex| fids.is_subset(ex))
            {
                continue;
            }
            let kid = env.shared.kind_id(wkind);
            let arena = env.shared.arena_of_kind(wkind, &env.decides_arena_name);
            let grouping = env.shared.grouping_idx(wkind, GroupingSpec::WholeKind);
            // The writer's key lock is the kind's whole name, unscoped (`wholeKind, shared: true,
            // fields: None, intent: true`): the store's writer takes the name shared at these sites
            // (`mithaq-pg/src/sql.rs` `writer_locks`), which conflicts with the reader's exclusive
            // lock and with no other writer. A field-scoped shared claim instead would owe every
            // writer a lock no writer takes (`writerNotLocked`). Under the deed's own exclusive lock of the name the
            // intent lock adds nothing, and the two may not stand together (`lockModesOverlap`).
            if claims.iter().any(|c| c.arena == arena && c.kind == kid && c.grouping == grouping && !c.intent) {
                continue;
            }
            push_claim("writerfield".to_string(), 
                claims,
                Claim {
                    arena,
                    kind: kid,
                    grouping,
                    owner: ClaimOwner::Values { vals: Vec::new() },
                    shared: true,
                    fields: None, intent: true, row_on_found: false
                },
            );
        }
    }

    let has_selection = env.read_meta.iter().any(|m| !m.by_key) || has_inline_sel_or_each;
    let windowed = !premise_gaps.is_empty();
    let gap_reads: BTreeSet<ReadId> = premise_gaps
        .iter()
        .filter_map(|&i| premises.get(i))
        .flat_map(|p| reads_of_pred(&p.holds))
        .collect();
    let mixed_recheck = windowed
        && env
            .read_meta
            .iter()
            .enumerate()
            .all(|(z, m)| m.by_key || gap_reads.contains(&(z as ReadId)));
    let should_push_held = *rests
        && has_selection
        && !held_keyed_reads.is_empty()
        && (mixed_recheck || !*uniq);
    if should_push_held {
        let deciding_written_kinds: BTreeSet<String> = done
            .iter()
            .flat_map(|(_, ws)| {
                ws.iter()
                    .filter(|w| w.step == Step::Deciding)
                    .map(|w| w.write.kind().to_string())
            })
            .collect();
        let _ = t;
        for &rid in held_keyed_reads.iter() {
            let meta = env.read_meta[rid as usize].clone();
            if !meta.by_key {
                continue;
            }
            let Some(kv) = meta.key_val else { continue };
            let kid = env.shared.kind_id(&meta.kind);
            let arena = env.shared.arena_id(&meta.arena);
            let grouping = env.shared.grouping_idx(&meta.kind, GroupingSpec::ByKey);
            let ex = Claim {
                arena,
                kind: kid,
                grouping,
                owner: ClaimOwner::Values {
                    vals: vec![kv.clone()],
                },
                shared: false,
                fields: None, intent: false, row_on_found: false
            };
            if claims.contains(&ex) {
                continue;
            }
            if !deciding_written_kinds.contains(&meta.kind) {
                push_claim("held".to_string(), 
                    claims,
                    Claim {
                        shared: true,
                        ..ex
                    },
                );
            } else if !writing_paths.is_empty()
                && writing_paths
                    .iter()
                    .all(|ws| writes_row_exact(ws, kid, &kv))
            {
                push_claim("heldwritten".to_string(), claims, ex);
            }
        }
    }
}

fn writes_row_exact(ws: &[Write], kid: KindId, kv: &Val) -> bool {
    ws.iter().any(|w| match w {
        Write::Set { kind, key, .. }
        | Write::Fill { kind, key, .. }
        | Write::Unset { kind, key, .. }
        | Write::Delete { kind, key, .. } => *kind == kid && key == kv,
        _ => false,
    })
}

fn writes_field_at_sites(
    ws: &[W],
    wkind: &str,
    sites: &[&str],
    wfields: &BTreeSet<String>,
) -> bool {
    for w in ws {
        if w.step != Step::Deciding {
            continue;
        }
        match &w.write {
            mithaq::inspect::Write::Set { kind, sets, .. }
                if kind == wkind && sites.contains(&w.at.as_str()) =>
            {
                if sets.iter().any(|(f, _)| wfields.contains(f)) {
                    return true;
                }
            }
            mithaq::inspect::Write::Each { branches, .. } => {
                if branches
                    .iter()
                    .any(|b| writes_field_at_sites(&b.writes, wkind, sites, wfields))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn record_followed_field_claims(
    env: &DeedEnv,
    ix: &Index,
    sel: &SelRef,
    breakers: &BTreeSet<String>,
    out: &mut BTreeMap<String, BTreeSet<FieldId>>,
) {
    for (fkind, ffield) in crate::followed_pred_fields(sel) {
        let broken = ix.of(&fkind).iter().any(|f| {
            let modifies = match &f.what {
                WKind::Update { field, .. } => field == &ffield,
                WKind::Any { op, fields } => {
                    (op == "set" || op == "upsert" || op == "?")
                        && fields.iter().any(|c| c == &ffield || c == "*")
                }
                _ => false,
            };
            modifies && breakers.contains(&format!("{}@{}", f.deed, f.at))
        });
        if broken {
            if let Some(fid) = env.shared.field_id(&fkind, &ffield) {
                out.entry(fkind).or_default().insert(fid);
            }
        }
    }
}

fn collect_held_keyed_reads(env: &mut DeedEnv, atom: &mithaq::inspect::Atom, held: &mut BTreeSet<ReadId>) {
    if let mithaq::inspect::Atom::Exists { kind, key } = atom {
        if !key.iter().any(|(_, e)| {
            let mut ls = BTreeSet::new();
            crate::export::expr::collect_expr_lists(e, &mut ls);
            !ls.is_empty() || elem_leaf(e) || env.expr_mentions_active_binder(e)
        }) {
            let kv = translate_key(env, kind, key);
            held.insert(env.register_key_read(kind, kv));
        }
    }
    let mut leaves = Vec::new();
    for e in atom.exprs() {
        crate::deep_leaves(e, &mut leaves);
    }
    for l in leaves {
        if let mithaq::inspect::Expr::Field {
            src: mithaq::inspect::Src::Rec { kind, key },
            ..
        } = l
        {
            if !key.iter().any(|(_, e)| {
                let mut ls = BTreeSet::new();
                crate::export::expr::collect_expr_lists(e, &mut ls);
                !ls.is_empty() || elem_leaf(e) || env.expr_mentions_active_binder(e)
            }) {
                let kv = translate_key(env, kind, key);
                held.insert(env.register_key_read(kind, kv));
            }
        }
    }
}

fn build_sel_lock_claim(
    env: &mut DeedEnv,
    ix: &Index,
    sel: &SelRef,
    rid: ReadId,
    shared: bool,
) -> Option<Claim> {
    let shape = ix.lock_fields(sel);
    let kind = &sel.kind;
    let kid = env.shared.kind_id(kind);
    let arena = env.shared.arena_of_kind(kind, &env.decides_arena_name);

    // Fixed-membership selections are held by row locks, NEVER a whole-kind claim (!).
    if shape.is_empty() && ix.fixed_membership(sel) {
        return None;
    }

    // Whole-kind lock only when `Index::lock_fields` is genuinely empty and membership is not fixed.
    if shape.is_empty() {
        let grouping = env.shared.grouping_idx(kind, GroupingSpec::WholeKind);
        return Some(Claim {
            arena,
            kind: kid,
            grouping,
            owner: ClaimOwner::Values { vals: Vec::new() },
            shared,
            fields: None, intent: false, row_on_found: false
        });
    }

    // Expression lock key (e.g. `fold_name(code)`).
    if shape.len() == 1 && crate::is_expr_key(&shape[0]) {
        return build_expr_key_claim(env, sel, &shape[0], rid, shared);
    }

    // Join-pin lock: claim on the pinned target record's key.
    if shape.len() == 1 && shape[0].contains('>') {
        if let Some(j) = crate::join_pin(sel) {
            let t_kid = env.shared.kind_id(&j.target);
            let t_arena = env.shared.arena_of_kind(&j.target, &env.decides_arena_name);
            let t_grouping = env.shared.grouping_idx(&j.target, GroupingSpec::ByKey);
            let val = translate_val(env, &j.value);
            return Some(Claim {
                arena: t_arena,
                kind: t_kid,
                grouping: t_grouping,
                owner: ClaimOwner::Values { vals: vec![val] },
                shared,
                fields: None, intent: false, row_on_found: false
            });
        }
        return None;
    }

    // Plain field(s) lock: single-field or tuple `GroupingSpec::ByFields`.
    let eqs = if !env.read_meta[rid as usize].sel_eqs.is_empty() {
        env.read_meta[rid as usize].sel_eqs.clone()
    } else {
        extract_sel_eqs(env, sel)
    };
    let mut vals = Vec::with_capacity(shape.len());
    let mut fids = Vec::with_capacity(shape.len());
    for f in &shape {
        let fid = env.shared.field_id(kind, f)?;
        let (_, v) = eqs.iter().find(|(ef, _)| ef == f)?;
        fids.push(fid);
        vals.push(v.clone());
    }
    // Plain field(s) lock: if `shape` is the kind's single primary key column, use `ByKey` so it
    // deduplicates cleanly with held keyed claims.
    let is_single_pk = shape.len() == 1
        && kind_info(kind).is_some_and(|i| i.key == [shape[0].as_str()]);
    let grouping = if is_single_pk {
        env.shared.grouping_idx(kind, GroupingSpec::ByKey)
    } else {
        env.shared.grouping_idx(
            kind,
            GroupingSpec::ByFields {
                fields: fids,
                by_fn: None,
            },
        )
    };
    let c = Claim {
        arena,
        kind: kid,
        grouping,
        owner: ClaimOwner::Values { vals },
        shared,
        fields: None, intent: false, row_on_found: false
    };
    Some(c)
}

/// The `byFields` lock of a selection's lock shape where every field of it is pinned by `==` to a
/// value of the call alone (no item of a list, no read): `None` for any other shape.
fn call_pinned_sel_claim(env: &mut DeedEnv, ix: &Index, sel: &SelRef) -> Option<Claim> {
    let shape = ix.lock_fields(sel);
    if shape.is_empty() || shape.iter().any(|c| c.contains('>') || crate::is_expr_key(c)) {
        return None;
    }
    if kind_info(&sel.kind).is_some_and(|i| i.key.len() == shape.len() && i.key.iter().all(|k| shape.iter().any(|c| c == k))) {
        return None;
    }
    let eqs = extract_sel_eqs(env, sel);
    let mut fids = Vec::new();
    let mut vals = Vec::new();
    for f in &shape {
        let (_, v) = eqs.iter().find(|(ef, _)| ef == f)?;
        if !val_is_call_only(v) {
            return None;
        }
        fids.push(env.shared.field_id(&sel.kind, f)?);
        vals.push(v.clone());
    }
    let grouping = env.shared.grouping_idx(&sel.kind, GroupingSpec::ByFields { fields: fids, by_fn: None });
    Some(Claim { arena: env.shared.arena_of_kind(&sel.kind, &env.decides_arena_name), kind: env.shared.kind_id(&sel.kind), grouping, owner: ClaimOwner::Values { vals }, shared: false, fields: None, intent: false, row_on_found: false })
}

fn build_expr_key_claim(
    env: &mut DeedEnv,
    sel: &SelRef,
    expr_key: &str,
    _rid: ReadId,
    shared: bool,
) -> Option<Claim> {
    let kind = &sel.kind;
    let fn_name = expr_key.split('(').next().unwrap_or(expr_key);
    let fn_id = env.shared.fn_id(fn_name);
    let col_names = crate::expr_key_fields(expr_key);
    let fids: Vec<FieldId> = col_names
        .iter()
        .filter_map(|c| env.shared.field_id(kind, c))
        .collect();
    if fids.is_empty() {
        return None;
    }
    // Extract the compared outer expression from `sel.base().pred[0]`.
    let base = sel.base();
    let owner_expr = base.pred.first()?.iter().find_map(|lit| {
        if let (mithaq::inspect::Atom::Cmp { l, op: mithaq::inspect::CmpOp::Eq, r }, 0) = (&lit.atom, lit.answer) {
            for (f, o) in [(l, r), (r, l)] {
                if crate::call_of_fields(f, base.depth).as_deref() == Some(expr_key)
                    && !o.mentions_elem(base.depth)
                {
                    return Some(o.clone());
                }
            }
        }
        None
    })?;
    let owner_val = translate_val(env, &owner_expr);
    let kid = env.shared.kind_id(kind);
    let arena = env.shared.arena_of_kind(kind, &env.decides_arena_name);
    let grouping = env.shared.grouping_idx(
        kind,
        GroupingSpec::ByFields {
            fields: fids,
            by_fn: Some(fn_id),
        },
    );
    Some(Claim {
        arena,
        kind: kid,
        grouping,
        owner: ClaimOwner::Values {
            vals: vec![owner_val],
        },
        shared,
        fields: None, intent: false, row_on_found: false
    })
}

/// The foreign keys exported beyond the frozen form's (no exclusive claim on the source).
pub static W3P_FKS: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
fn log_fk(deed: &str, src: &str, f: &str, dst: &str, followed: bool) {
    if let Ok(mut v) = W3P_FKS.lock() {
        v.insert(format!("{deed}\t{src}.{f} -> {dst}\t{}", if followed { "followed" } else { "deleted target" }));
    }
}

/// The `(written kind, written field)` values a write copies out of a field read inline: a lookup
/// inside the write (`nth 0 (scan K..).f`, the store's `recheck:value of <Kind>.<field>`).
/// `Each`/`When` bodies recurse: their writes' values are the outer write's (the target).
fn inline_copied_values(w: &Write, out: &mut Vec<(KindId, FieldId)>) {
    /// Does this value copy a field read inline (a lookup inside the write)?
    fn inline(v: &Val) -> bool {
        match v {
            Val::OrderStatistic { source: mithaq_ir::ReadSource::Query { .. }, op: mithaq_ir::OrderStatisticOp::Nth { index }, field: Some(_) } => {
                matches!(**index, Val::Const { n: 0 })
            }
            Val::Bin { l, r, .. } => inline(l) || inline(r),
            Val::Ite { t, f, .. } => inline(t) || inline(f),
            Val::Apply { args, .. } => args.iter().any(inline),
            Val::InList { v, .. } => inline(v),
            Val::ListFold { body, .. } => inline(body),
            Val::Among { v, .. } => inline(v),
            _ => false,
        }
    }
    fn one(kind: KindId, vals: &[(FieldId, Val)], out: &mut Vec<(KindId, FieldId)>) {
        out.extend(vals.iter().filter(|(_, v)| inline(v)).map(|(f, _)| (kind, *f)));
    }
    match w {
        Write::Insert { kind, fields, .. } => one(*kind, fields, out),
        Write::Set { kind, field, mode, if_absent, .. } => {
            let mut vals: Vec<(FieldId, Val)> = Vec::new();
            match mode {
                UpdateMode::Fixed { val, .. } => vals.push((*field, val.clone())),
                UpdateMode::Live { val } => vals.push((*field, val.clone())),
                UpdateMode::ValueCas { val, .. } => vals.push((*field, val.clone())),
            }
            if let Some(fa) = if_absent {
                vals.extend(fa.iter().cloned());
            }
            one(*kind, &vals, out);
        }
        Write::Fill { kind, field, val, .. } => one(*kind, &[(*field, val.clone())], out),
        Write::When { body, .. } | Write::Each { body, .. } => {
            for b in body {
                inline_copied_values(b, out);
            }
        }
        _ => {}
    }
}

/// Mirrors Lean `retestWriteShape` (`Isolation.lean`): flat writes, `When`, join-free `Each`, or
/// local `WhereOp` scan.
fn retest_outbox_shape(w: &Write) -> bool {
    match w {
        Write::Each { joins, body, .. } => joins.is_empty() && body.iter().all(retest_outbox_shape),
        Write::When { body, .. } => body.iter().all(retest_outbox_shape),
        Write::WhereOp { query: mithaq_ir::Query::Scan { .. }, .. } => true,
        Write::Insert { .. }
        | Write::Set { .. }
        | Write::Fill { .. }
        | Write::Unset { .. }
        | Write::Delete { .. }
        | Write::Message { .. } => true,
        _ => false,
    }
}

/// Whether outbox write `w` is eligible for `RetestTarget::Outbox` at `decides` (`outboxRetestedAt`).
fn outbox_retest_eligible(w: &Write, env: &DeedEnv, dep: &Deployment, decides: ArenaId) -> bool {
    if !retest_outbox_shape(w) {
        return false;
    }
    let ks = mithaq_ir::kinds_read_in_write(w);
    if ks.is_empty() {
        return false;
    }
    let kinds_ok = ks.iter().all(|&k| {
        env.shared.kinds.iter().find(|(_, &id)| id == k).is_some_and(|(kn, _)| {
            let an = dep.arena_of(kn);
            env.shared.arenas.get(&an) == Some(&decides)
        })
    });
    if !kinds_ok {
        return false;
    }
    mithaq_ir::reads_of_write(w).iter().all(|&r| {
        (r as usize) < env.read_meta.len() && {
            let an = &env.read_meta[r as usize].arena;
            env.shared.arenas.get(an.as_str()) == Some(&decides)
        }
    })
}

/// Emits faithful `Clause`s (`Notes`, `Unique`, `Pointer`, `ForeignKey`, `Raises`, `ParentVersion`,
/// `Retest`), `VersionNote`s, `ReferenceDecl`s, `MarkRule`s, `Machine`s, and `Window`s.
#[allow(clippy::too_many_arguments)]
pub fn emit_clauses_and_side(
    env: &mut DeedEnv,
    ix: &Index,
    dep: &Deployment,
    t: &DeedTrace,
    perm: PermId,
    done: &[(&PathModel, &Vec<W>)],
    deed: &mut Deed,
    premise_labels: &[String],
    premise_retest: &BTreeSet<usize>,
    per_item_row_retest: &BTreeSet<usize>,
    per_record_set_retest: &BTreeSet<usize>,
    premise_gaps: &BTreeSet<usize>,
    case_retest: &BTreeSet<usize>,
    key_locked_reads: &BTreeSet<ReadId>,
    claimed_sels: &BTreeSet<ReadId>,
    fixed_held_sels: &BTreeSet<ReadId>,
    rechecked_copies: &BTreeSet<(KindId, FieldId)>,
    side: &mut DeedSide,
) {
    let decides = env.decides_arena;
    let push_clause = |map: &mut BTreeMap<ArenaId, Vec<Clause>>, a: ArenaId, c: Clause| {
        let v = map.entry(a).or_default();
        if !v.contains(&c) {
            v.push(c);
        }
    };

    // 1. Arena `Notes` capability.
    for (aname, keeper) in &dep.keepers {
        if keeper.offer.realizes.contains_key(&Need::ConditionalLanding) || super::outside_versions::versions_only(&keeper.offer) {
            let aid = env.shared.arena_id(aname);
            push_clause(&mut side.arena_runs, aid, Clause::Optimistic { mech: OptimisticClause::Notes { code: NOTES_CODE } });
        }
    }
    if deed.protections.reads_snapshot() {
        push_clause(
            &mut side.arena_required,
            decides,
            Clause::Optimistic { mech: OptimisticClause::Notes { code: NOTES_CODE } },
        );
    }

    // 2. `Clause::Unique` from `InsertConflict::Nothing`, `InsertConflict::Same`,
    //    and expression-unique absences (`fold_name(code)`).
    for (kind, fids, by_fn, is_nullable) in env.used_uniques.clone() {
        let kid = env.shared.kind_id(&kind);
        let aid = env.shared.arena_of_kind(&kind, &env.decides_arena_name);
        let filter = if is_nullable {
            UniqueFilter::WhereHeld
        } else {
            UniqueFilter::All
        };
        let cl = Clause::Structural { mech: StructuralClause::Unique {
            kind: kid,
            fields: fids,
            code: UNIQUE_CODE,
            by_fn,
            filter,
        } };
        push_clause(&mut side.arena_required, aid, cl.clone());
        push_clause(&mut side.arena_runs, aid, cl);
    }

    // 3. `Clause::ForeignKey` ONLY for genuine single-column Postgres foreign keys exercised by
    //    `Pred::Follow` from an exclusively claimed source kind in the same readable arena. (5 /)
    //    also a store foreign key the deed leans on without an exclusive claim on `src`:
    // - a deed deleting a `dst` record by key while reading `src`.
    let deletes_of: BTreeSet<String> = done
        .iter()
        .flat_map(|(_, ws)| ws.iter())
        .filter_map(|w| match &w.write {
            mithaq::inspect::Write::Delete { kind, .. } => Some(kind.to_string()),
            _ => None,
        })
        .collect();
    // the guard's shape: a precondition `not found rZ`, `rZ` a selection of `src` by the key field
    let not_found: BTreeSet<ReadId> = deed
        .premises
        .iter()
        .filter_map(|p| match &p.holds {
            Pred::Not { p } => match &**p {
                Pred::Found { source: mithaq_ir::ReadSource::Top { read } } => Some(*read),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let mut leaned_fks: BTreeSet<(String, String, String)> = BTreeSet::new();
    for dst in &deletes_of {
        for (rz, m) in env.read_meta.iter().enumerate() {
            if !not_found.contains(&(rz as ReadId)) {
                continue;
            }
            let src = &m.kind;
            let Some(src_info) = kind_info(src) else { continue };
            if let Some(k) = dep.keeper(src_info.arena) {
                for (k2, fs, t2, _, _) in &k.offer.foreign_keys {
                    if *k2 == src.as_str() && *t2 == dst.as_str() && fs.len() == 1 && m.sel_eqs.iter().any(|(f, _)| f == fs[0]) {
                        leaned_fks.insert((src.clone(), fs[0].to_string(), dst.clone()));
                    }
                }
            }
        }
    }
    let followed = env.followed_fks.clone();
    leaned_fks.extend(followed.iter().cloned());
    for (src_kind, fk_field, dst_kind) in leaned_fks {
        let (Some(src_info), Some(dst_info)) = (kind_info(&src_kind), kind_info(&dst_kind)) else {
            continue;
        };
        if src_info.arena != dst_info.arena {
            continue;
        }
        let aid = env.shared.arena_id(src_info.arena);
        if aid == CLOCK_ARENA
            || !dep
                .keeper(src_info.arena)
                .map(|k| k.offer.readable)
                .unwrap_or(true)
        {
            continue;
        }
        let all_reads_here = env
            .read_meta
            .iter()
            .all(|m| env.shared.arena_id(&m.arena) == aid);
        if !all_reads_here {
            continue;
        }
        let has_fk = dep.keeper(src_info.arena).is_some_and(|k| {
            k.offer
                .foreign_keys
                .iter()
                .any(|(k2, fs, t2, _, _)| *k2 == src_kind && *fs == [fk_field.as_str()] && *t2 == dst_kind)
        });
        if !has_fk {
            continue;
        }
        let Some(fk_fid) = env.shared.field_id(&src_kind, &fk_field) else {
            continue;
        };
        let src_kid = env.shared.kind_id(&src_kind);
        let has_exclusive_claim = deed
            .protections
            .pessimistic
            .iter()
            .any(|c| c.kind == src_kid && !c.shared);
        // without an exclusive claim: a deleted target's foreign key, or a followed one where the
        // deed locks the source kind in some mode (its selection's records are its own)
        let is_followed = followed.contains(&(src_kind.clone(), fk_field.clone(), dst_kind.clone()));
        let any_claim = deed.protections.pessimistic.iter().any(|c| c.kind == src_kid);
        let refs_on = (!is_followed && deletes_of.contains(&dst_kind)) || (is_followed && any_claim);
        if !has_exclusive_claim && refs_on {
            log_fk(t.name, &src_kind, &fk_field, &dst_kind, is_followed);
        } else if !has_exclusive_claim {
            continue;
        }
        let dst_kid = env.shared.kind_id(&dst_kind);
        let cl = Clause::Structural { mech: StructuralClause::ForeignKey {
            kind: src_kid,
            field: fk_fid,
            target: dst_kid,
            code: FK_CODE,
        } };
        push_clause(&mut side.arena_required, aid, cl.clone());
        push_clause(&mut side.arena_runs, aid, cl);
    }

    let read_found_in_premises = |premises: &[mithaq_ir::Premise], r: ReadId| -> bool {
        premises.iter().any(|p| {
            matches!(
                &p.holds,
                Pred::Found {
                    source: mithaq_ir::ReadSource::Top { read }
                } if *read == r
            )
        })
    };
    for (_, writes) in done {
        for w in *writes {
            let mithaq::inspect::Write::Insert {
                kind,
                fields,
                same: false,
                ..
            } = &w.write
            else {
                continue;
            };
            if w.step != Step::Deciding {
                continue;
            }
            let Some(info) = kind_info(kind) else {
                continue;
            };
            for (rf, target) in info.refs {
                let Some((_, expr)) = fields.iter().find(|(c, _)| c == rf) else {
                    continue;
                };
                let Some(fid) = env.shared.field_id(kind, rf) else {
                    continue;
                };
                let mut val = translate_val(env, expr);
                if val_contains_input(&val) || !val_contains_fact_or_keyof(&val) {
                    continue;
                }
                let fk = dep.keeper(info.arena).is_some_and(|k| {
                    k.offer
                        .foreign_keys
                        .iter()
                        .any(|(k2, fs, t2, _, _)| *k2 == kind && *fs == [*rf] && *t2 == *target)
                });
                let kid = env.shared.kind_id(kind);
                let tkid = env.shared.kind_id(target);
                let aid = env.shared.arena_id(info.arena);

                // `found_key`: if `val` is `Fact(z, f)` and there is a `ByKey` read `tr` of
                // `target` keyed by `val` with `Found(tr)` in premises, rewrite to `KeyOf(tr)` in
                // both `ReferenceDecl` and the corresponding `Write::Insert` field!
                if matches!(val, Val::Atom { a: mithaq_ir::Atom::Fact { .. } }) {
                    let target_read = env.read_meta.iter().enumerate().find_map(|(idx, m)| {
                        let rid = idx as ReadId;
                        (m.by_key
                            && m.kind == *target
                            && m.key_val.as_ref() == Some(&val)
                            && read_found_in_premises(&deed.premises, rid))
                        .then_some(rid)
                    });
                    if let Some(tr) = target_read {
                        let old_val = val;
                        let new_val = Val::key_of(tr);
                        rewrite_insert_field_val(&mut deed.writes, kid, fid, &old_val, &new_val);
                        for c in &mut deed.cases {
                            rewrite_insert_field_val(&mut c.writes, kid, fid, &old_val, &new_val);
                        }
                        val = new_val;
                    }
                }

                if fk {
                    let cl = Clause::Structural { mech: StructuralClause::Pointer {
                        kind: kid,
                        field: fid,
                        target: tkid,
                        code: POINTER_CODE,
                    } };
                    push_clause(&mut side.arena_required, aid, cl.clone());
                    push_clause(&mut side.arena_runs, aid, cl);
                }

                let is_found_key = matches!(
                    &val,
                    Val::Atom {
                        a: mithaq_ir::Atom::KeyOf { read }
                    } if read_found_in_premises(&deed.premises, *read)
                );
                if fk && !is_found_key {
                    continue;
                }

                let rd = ReferenceDecl {
                    perm,
                    kind: kid,
                    field: fid,
                    value: val,
                    target: tkid,
                    keep: if fk {
                        KeepKind::KeeperRule { code: POINTER_CODE }
                    } else {
                        KeepKind::MayBeGone
                    },
                };
                if !side.references.contains(&rd) {
                    side.references.push(rd);
                }
            }
        }
    }

    // 5. `Clause::Retest`.
    let runs_here = side
        .arena_runs
        .get(&decides)
        .is_some_and(|cs| cs.iter().any(|c| matches!(c, Clause::Optimistic { mech: OptimisticClause::Notes { .. } })));
    if runs_here {
        let is_top_sel = |r: ReadId, meta: &[crate::export::env::ReadMeta]| -> bool {
            (r as usize) < meta.len() && !meta[r as usize].by_key
        };
        let at_keeper = |rs: &BTreeSet<ReadId>, env: &mut DeedEnv| -> bool {
            rs.iter().any(|&r| is_top_sel(r, &env.read_meta))
                && rs.iter().all(|&r| {
                    if (r as usize) >= env.read_meta.len() {
                        return false;
                    }
                    let m = &env.read_meta[r as usize];
                    let ok_read = m.by_key
                        || key_locked_reads.contains(&r)
                        || claimed_sels.contains(&r)
                        || fixed_held_sels.contains(&r);
                    let arena_name = m.arena.clone();
                    ok_read && env.shared.arena_id(&arena_name) == decides
                })
        };

        for &idx in premise_retest {
            if idx >= deed.premises.len() || premise_gaps.contains(&idx) {
                continue;
            }
            if premise_labels
                .get(idx)
                .is_some_and(|l| l.starts_with('('))
            {
                continue;
            }
            // A pure `Found(Top(claimed_sel))` premise is already covered by the exclusive claim on
            // `read` (zero `Retested::Premise` on `Cond::Found` in frozen `f9i`).
            if matches!(
                &deed.premises[idx].holds,
                Pred::Found {
                    source: mithaq_ir::ReadSource::Top { read }
                } if claimed_sels.contains(read)
            ) {
                continue;
            }
            let rs = reads_of_pred(&deed.premises[idx].holds);
            let all_at_decides = !rs.is_empty()
                && rs.iter().all(|&r| {
                    (r as usize) < env.read_meta.len() && {
                        let an = env.read_meta[r as usize].arena.clone();
                        env.shared.arena_id(&an) == decides
                    }
                });
            let at_k = deed.protections.reads_snapshot() && at_keeper(&rs, env);
            let per_item_ok = deed.protections.reads_snapshot()
                && per_item_row_retest.contains(&idx)
                && (all_at_decides || pred_has_inline_query(&deed.premises[idx].holds));
            let per_rec_ok = deed.protections.reads_snapshot()
                && per_record_set_retest.contains(&idx)
                && all_at_decides;
            let foreign_claimed_kinds: BTreeSet<KindId> = deed
                .protections
                .pessimistic
                .iter()
                .filter(|c| c.arena != decides && !c.shared)
                .map(|c| c.kind)
                .collect();
            let cross_arena_embedded = per_record_set_retest.contains(&idx)
                && all_at_decides
                && !foreign_claimed_kinds.is_empty()
                && rs.iter().any(|&r| {
                    matches!(
                        deed.reads.get(r as usize).map(|rd| &rd.spec),
                        Some(mithaq_ir::ReadKind::Select { q })
                            if mithaq_ir::kinds_read_in_query(q)
                                .iter()
                                .any(|k| foreign_claimed_kinds.contains(k))
                    )
                });
            let cross_arena_ok = cross_arena_embedded
                || (!rs.is_empty()
                    && rs.iter().any(|&r| {
                        (r as usize) < env.read_meta.len() && {
                            let an = env.read_meta[r as usize].arena.clone();
                            env.shared.arena_id(&an) != decides && claimed_sels.contains(&r)
                        }
                    })
                    && rs.iter().all(|&r| {
                        if (r as usize) >= env.read_meta.len() {
                            return false;
                        }
                        let an = env.read_meta[r as usize].arena.clone();
                        if env.shared.arena_id(&an) == decides {
                            env.read_meta[r as usize].by_key
                                || key_locked_reads.contains(&r)
                                || per_record_set_retest.contains(&idx)
                        } else {
                            claimed_sels.contains(&r)
                        }
                    }));
            if at_k || per_item_ok || per_rec_ok || cross_arena_ok {
                let cl = Clause::Optimistic { mech: OptimisticClause::PredicateCas {
                    perm,
                    target: RetestTarget::Premise { idx: idx as u64 },
                    code: RETEST_CODE,
                } };
                push_clause(&mut side.arena_required, decides, cl.clone());
                push_clause(&mut side.arena_runs, decides, cl);
            }
        }
        if deed.protections.reads_snapshot() {
            for &idx in case_retest {
                if idx < deed.cases.len() {
                    let rs = reads_of_pred(&deed.cases[idx].when);
                    if at_keeper(&rs, env) {
                        let cl = Clause::Optimistic { mech: OptimisticClause::PredicateCas {
                            perm,
                            target: RetestTarget::Kase { idx: idx as u64 },
                            code: RETEST_CODE,
                        } };
                        push_clause(&mut side.arena_required, decides, cl.clone());
                        push_clause(&mut side.arena_runs, decides, cl);
                    }
                }
            }
            // Target top-level `Write::When` nodes that genuinely test guarded selection reads at
            // landing.
            for (w_idx, w) in deed.writes.iter().enumerate() {
                if let Write::When { cond, .. } = w {
                    let rs = reads_of_pred(cond);
                    if at_keeper(&rs, env) {
                        let cl = Clause::Optimistic { mech: OptimisticClause::PredicateCas {
                            perm,
                            target: RetestTarget::Write {
                                kase: None,
                                write_path: vec![w_idx as u64],
                            },
                            code: RETEST_CODE,
                        } };
                        push_clause(&mut side.arena_required, decides, cl.clone());
                        push_clause(&mut side.arena_runs, decides, cl);
                    }
                }
            }
            // A write whose value copies a field read inline (a lookup inside the write: `nth 0
            // (scan K..).f`) whose copied value the store's landing re-checks (the value question
            // `value of <Kind>.<field>` is `Guard` at the deciding keeper, so the landing re-runs
            // it: `recheck:value of <Kind>.<field>`) is re-tested at the landing (Lean,
            // `Isolation/WriteRetest.lean`).
            {
                let mut targets: Vec<(Option<u64>, u64)> = Vec::new();
                let credit = |kase: Option<u64>, ws: &[Write], targets: &mut Vec<(Option<u64>, u64)>| {
                    for (i, w) in ws.iter().enumerate() {
                        let mut copies: Vec<(KindId, FieldId)> = Vec::new();
                        inline_copied_values(w, &mut copies);
                        if !copies.is_empty() && copies.iter().all(|c| rechecked_copies.contains(c)) {
                            targets.push((kase, i as u64));
                        }
                    }
                };
                credit(None, &deed.writes, &mut targets);
                for (c, dc) in deed.cases.iter().enumerate() {
                    credit(Some(c as u64), &dc.writes, &mut targets);
                }
                for (kase, i) in targets {
                    let cl = Clause::Optimistic { mech: OptimisticClause::PredicateCas {
                        perm,
                        target: RetestTarget::Write { kase, write_path: vec![i] },
                        code: RETEST_CODE,
                    } };
                    push_clause(&mut side.arena_required, decides, cl.clone());
                    push_clause(&mut side.arena_runs, decides, cl);
                }
            }
            // Outbox validation emission (`RetestTarget::Outbox`, Lean): emit `PredicateCas`
            // targeting `Outbox { kase, write_path: [i] }` for every outbox entry (including
            // inherited `deed.owed` on cases with `case.owed == None`) whose inline kinds and reads
            // sit at the deciding arena and whose shape satisfies `retestWriteShape`.
            if premise_gaps.is_empty() {
                let mut outbox_targets: Vec<(Option<u64>, u64)> = Vec::new();
                let mut collect_outbox = |kase: Option<u64>, ws: &[Write]| {
                    for (i, w) in ws.iter().enumerate() {
                        if outbox_retest_eligible(w, env, dep, decides) {
                            outbox_targets.push((kase, i as u64));
                        }
                    }
                };
                collect_outbox(None, &deed.owed);
                for (c, dc) in deed.cases.iter().enumerate() {
                    let branch_owed = dc.owed.as_deref().unwrap_or(&deed.owed);
                    collect_outbox(Some(c as u64), branch_owed);
                }
                for (kase, i) in outbox_targets {
                    let cl = Clause::Optimistic {
                        mech: OptimisticClause::PredicateCas {
                            perm,
                            target: RetestTarget::Outbox {
                                kase,
                                write_path: vec![i],
                            },
                            code: RETEST_CODE,
                        },
                    };
                    push_clause(&mut side.arena_required, decides, cl.clone());
                    push_clause(&mut side.arena_runs, decides, cl);
                }
            }
        }
    }

    // 6. `VersionNote` + `Clause::Raises` + `Clause::ParentVersion` (Form C).
    if deed.protections.reads_snapshot() && premise_gaps.is_empty() && runs_here {
        emit_parent_versions(env, ix, deed, key_locked_reads, side);
    }

    // 7. `MarkRule`s from `t.policies`.
    emit_mark_rules(env, t, deed, premise_labels);

    // 8. `Window`s from `premise_gaps` (if any premise rests on a gap), or where the deed declares
    //    answer positions (`PayloadDecl`: the design declares its windows, the checker's condition (1),
    //    with no premise resting on a gap)
    if !premise_gaps.is_empty() || side.payload.iter().any(|p| p.perm == perm) {
        let rests: Vec<Rest> = (0..deed.premises.len())
            .map(|i| {
                if premise_gaps.contains(&i) {
                    Rest::Gap
                } else {
                    Rest::AtLanding
                }
            })
            .collect();
        side.windows.push(Window {
            perm,
            sealed: 0,
            rests,
        });
    }

    // 9. `Machine`s in the form for kinds written by this deed.
    let written_kinds: BTreeSet<String> = done
        .iter()
        .flat_map(|(_, ws)| {
            ws.iter()
                .filter(|w| !matches!(w.step, Step::Outbox { .. }))
                .map(|w| w.write.kind().to_string())
        })
        .collect();
    let (in_form, _) = crate::canon::machines_in_form();
    for m in &in_form {
        if written_kinds.contains(m.kind) {
            if let Some((f, vals)) = env.machines.get(m.kind).cloned() {
                let kid = env.shared.kind_id(m.kind);
                let fid = env.shared.field_id(m.kind, &f);
                let val_of = |name: &str| {
                    if name == m.absent_name() {
                        Some(0)
                    } else {
                        vals.iter().find(|(s, _)| *s == name).map(|(_, v)| *v)
                    }
                };
                let steps: Vec<(i64, i64)> = m
                    .edges
                    .iter()
                    .filter_map(|(a, b)| Some((val_of(a)?, val_of(b)?)))
                    .collect();
                side.machines.push(Machine { field_absent: None, record_absent: None,
                    kind: kid,
                    field: fid,
                    steps,
                });
            }
        }
    }

    // 10. Owed kind on deciding arena if keeper supports owed records.
    if dep
        .keeper(&env.decides_arena_name)
        .is_some_and(|k| k.offer.owed.is_some())
    {
        side.owed_kind = Some(env.shared.kind_id(OWED_KIND_NAME));
    }
}

fn emit_parent_versions(
    env: &mut DeedEnv,
    ix: &Index,
    deed: &mut Deed,
    key_locked_reads: &BTreeSet<ReadId>,
    side: &mut DeedSide,
) {
    let decides = env.decides_arena;
    let is_raising_version = |p: &str, vf: &str| -> bool {
        let Some(ws) = ix.writes.get(p) else {
            return false;
        };
        let mut has_raise = false;
        for wf in ws {
            match &wf.what {
                WKind::Delete | WKind::DeleteWhere { .. } => return false,
                WKind::Any { op, fields } => {
                    if op.contains("delete")
                        || op.contains("replace")
                        || fields.iter().any(|f| f == "*" || f == vf)
                    {
                        return false;
                    }
                }
                WKind::Update { field, add, value } if field == vf => {
                    let ok = match (add, value) {
                        (true, mithaq::inspect::Expr::Lit(Value::Int(n))) if *n > 0 => true,
                        (
                            false,
                            mithaq::inspect::Expr::Bin {
                                op: mithaq::inspect::BinOp::Add,
                                l,
                                r,
                            },
                        ) => matches!(
                            (&**l, &**r),
                            (
                                mithaq::inspect::Expr::Field {
                                    src: mithaq::inspect::Src::Rec { kind, .. },
                                    field: f,
                                    ..
                                },
                                mithaq::inspect::Expr::Lit(Value::Int(n))
                            ) if kind == p && f == vf && *n > 0
                        ),
                        _ => false,
                    };
                    if !ok {
                        return false;
                    }
                    has_raise = true;
                }
                _ => {}
            }
        }
        has_raise
    };
    let deed_raises_or_inserts = |deed_name: &str, p: &str, vf: &str| -> bool {
        ix.writes.get(p).is_some_and(|ws| {
            ws.iter().any(|wf| {
                wf.deed == deed_name
                    && match &wf.what {
                        WKind::Insert { .. } => true,
                        WKind::Update { field, .. } if field == vf => true,
                        _ => false,
                    }
            })
        })
    };

    for z in 0..env.read_meta.len() {
        let zid = z as ReadId;
        if env.read_meta[z].by_key || key_locked_reads.contains(&zid) {
            continue;
        }
        let c_kind = env.read_meta[z].kind.clone();
        let Some(c_info) = kind_info(&c_kind) else {
            continue;
        };
        if env.shared.arena_id(c_info.arena) != decides {
            continue;
        }
        let eqs = env.read_meta[z].sel_eqs.clone();
        for (pf_name, z_key_val) in eqs {
            let Some(pf_id) = env.shared.field_id(&c_kind, &pf_name) else {
                continue;
            };
            let Some((_, p_kind)) = c_info.refs.iter().find(|(f, _)| *f == pf_name.as_str()) else {
                continue;
            };
            let Some(p_info) = kind_info(p_kind) else {
                continue;
            };
            if env.shared.arena_id(p_info.arena) != decides {
                continue;
            }
            let zp = (0..env.read_meta.len()).find(|&idx| {
                env.read_meta[idx].by_key
                    && env.read_meta[idx].kind == *p_kind
                    && env.read_meta[idx].key_val.as_ref() == Some(&z_key_val)
                    && deed.premises.iter().any(|pd| {
                        matches!(
                            &pd.holds,
                            Pred::Found {
                                source: mithaq_ir::ReadSource::Top { read }
                            } if *read == idx as ReadId
                        )
                    })
            });
            let Some(zp) = zp else { continue };
            let zp_id = zp as ReadId;
            let c_writers: BTreeSet<&str> = ix
                .writes
                .get(&c_kind)
                .into_iter()
                .flatten()
                .map(|wf| wf.deed.as_str())
                .collect();
            if c_writers.is_empty() {
                continue;
            }
            for (vf_idx, (vf_name, _)) in p_info.fields.iter().enumerate() {
                let vf_id = vf_idx as FieldId;
                let read_in_premise = deed.premises.iter().any(|pd| {
                    pred_reads_fact(&pd.holds, zp_id, vf_id)
                });
                if !read_in_premise || !is_raising_version(p_kind, vf_name) {
                    continue;
                }
                if !c_writers
                    .iter()
                    .all(|d| deed_raises_or_inserts(d, p_kind, vf_name))
                {
                    continue;
                }
                let vn = OptimisticCheck::RowCas {
                    read: zp_id,
                    field: vf_id,
                };
                let opt = &mut deed.protections.optimistic;
                if !opt.contains(&vn) {
                    // `rowCas` sits before `readsSnapshot`.
                    let at = opt
                        .iter()
                        .position(|c| matches!(c, OptimisticCheck::ReadsSnapshot { .. }))
                        .unwrap_or(opt.len());
                    opt.insert(at, vn);
                }
                let p_kid = env.shared.kind_id(p_kind);
                let c_kid = env.shared.kind_id(&c_kind);
                // (Lean) the store's `items_version` only rises, so the guarantee the writers
                // give is `rises`, not an exact `raises`.
                let version = {
                    StructuralClause::Rises { kind: p_kid, field: vf_id, code: RAISES_CODE }
                };
                for cl in [
                    Clause::Structural { mech: version },
                    Clause::Optimistic { mech: OptimisticClause::ParentVersionCas {
                        child_kind: c_kid,
                        parent_key_field: pf_id,
                        parent_kind: p_kid,
                        version_field: vf_id,
                        code: PARENT_VERSION_CODE,
                    } },
                ] {
                    let req = side.arena_required.entry(decides).or_default();
                    if !req.contains(&cl) {
                        req.push(cl.clone());
                    }
                    let runs = side.arena_runs.entry(decides).or_default();
                    if !runs.contains(&cl) {
                        runs.push(cl);
                    }
                }
            }
        }
    }
}

fn emit_mark_rules(
    env: &mut DeedEnv,
    t: &DeedTrace,
    deed: &mut Deed,
    premise_labels: &[String],
) {
    let mut matched_policies: BTreeSet<&str> = BTreeSet::new();
    for (i, label) in premise_labels.iter().enumerate() {
        let Some(p) = t.policies.iter().find(|mp| mp.precondition == label.as_str()) else {
            continue;
        };
        matched_policies.insert(p.precondition);
        let scope: Vec<ReadId> = env
            .read_meta
            .iter()
            .enumerate()
            .filter(|(_, m)| !mithaq::inspect::is_marked(&m.kind) || p.reads.contains(&m.kind.as_str()))
            .map(|(z, _)| z as ReadId)
            .collect();
        let policy = match &p.on {
            mithaq::inspect::OnMark::Proceed => Policy::Proceed,
            mithaq::inspect::OnMark::Refuse(_) => Policy::Refuse,
            mithaq::inspect::OnMark::Wait { within_us, .. } => Policy::Wait {
                bound: Some(*within_us),
            },
        };
        if !matches!(policy, Policy::Proceed) && !scope.is_empty() {
            let mut ps = vec![deed.premises[i].holds.clone()];
            for &r in &scope {
                ps.push(Pred::Unmarked { read: r });
            }
            deed.premises[i].holds = mithaq_ir::canonicalize_pred(Pred::and(ps));
        }
        deed.marks.push(MarkRule {
            premise: i as u64,
            policy,
            scope,
        });
    }
    // Preserve refusing/waiting mark policies declared on case-level questions.
    let reads_marked = env.read_meta.iter().any(|m| mithaq::inspect::is_marked(&m.kind));
    if reads_marked {
        for p in &t.policies {
            if p.precondition == "cases"
                || matched_policies.contains(p.precondition)
                || matches!(p.on, mithaq::inspect::OnMark::Proceed)
            {
                continue;
            }
            let scope: Vec<ReadId> = env
                .read_meta
                .iter()
                .enumerate()
                .filter(|(_, m)| !mithaq::inspect::is_marked(&m.kind) || p.reads.contains(&m.kind.as_str()))
                .map(|(z, _)| z as ReadId)
                .collect();
            let policy = match &p.on {
                mithaq::inspect::OnMark::Proceed => Policy::Proceed,
                mithaq::inspect::OnMark::Refuse(_) => Policy::Refuse,
                mithaq::inspect::OnMark::Wait { within_us, .. } => Policy::Wait {
                    bound: Some(*within_us),
                },
            };
            let ps: Vec<Pred> = scope.iter().map(|&r| Pred::Unmarked { read: r }).collect();
            let holds = mithaq_ir::canonicalize_pred(Pred::and(ps));
            let code = env.shared.text_id(p.precondition);
            let idx = deed.premises.len();
            deed.premises.push(mithaq_ir::Premise { holds, code });
            deed.marks.push(MarkRule {
                premise: idx as u64,
                policy,
                scope,
            });
        }
    }
}

/// Builds `Kind` descriptors and other-actor `Body` entries for all kinds referenced in `shared`
/// and written in `ix`.
pub fn build_kinds_and_others(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    exclude_deed: Option<&str>,
    owed_kind: Option<KindId>,
    decides_arena_name: &str,
) -> Vec<Kind> {
    let _ = (exclude_deed, decides_arena_name);
    // Ensure every kind in `ix.writes` (non-message) is registered.
    for k in ix.writes.keys() {
        if kind_info(k).is_some_and(|i| !i.message) {
            let _ = shared.kind_id(k);
        }
    }

    let (in_form, _) = crate::canon::machines_in_form();
    let mut machine_map: BTreeMap<String, (String, Vec<(&'static str, i64)>)> = BTreeMap::new();
    // This catalog's machines only (see `DeedEnv::new`)
    for m in in_form.iter().filter(|m| ix.writes.contains_key(m.kind)) {
        let f = m.fields[0].0.to_string();
        let vals = m
            .states
            .iter()
            .map(|st| {
                let mithaq::inspect::Is::Eq(v) = st.when[0].1 else {
                    unreachable!()
                };
                let n = match v {
                    mithaq::inspect::V::Text(s) => shared.text_id(s),
                    mithaq::inspect::V::Bool(b) => i64::from(b),
                    mithaq::inspect::V::Int(i) => i,
                    mithaq::inspect::V::Null | mithaq::inspect::V::Some => 0,
                };
                (st.name, n)
            })
            .collect();
        machine_map.insert(m.kind.to_string(), (f, vals));
    }

    #[derive(Default)]
    struct Changes {
        arrive: bool,
        leave: bool,
        raise: BTreeSet<FieldId>,
        lower: BTreeSet<FieldId>,
        clear: BTreeSet<FieldId>,
        fill: BTreeSet<FieldId>,
    }

    let mut changes: BTreeMap<String, Changes> = BTreeMap::new();

    for (k, facts) in &ix.writes {
        let Some(info) = kind_info(k) else { continue };
        if info.message {
            continue;
        }
        let _ = shared.kind_id(k);
        let all_fields: Vec<FieldId> = (0..info.fields.len() as FieldId).collect();
        let e = changes.entry(k.clone()).or_default();
        for f in facts {
            let fid = |name: &str| info.fields.iter().position(|c| c.0 == name).map(|p| p as FieldId);
            match &f.what {
                WKind::Insert { .. } => e.arrive = true,
                WKind::Delete | WKind::DeleteWhere { .. } => e.leave = true,
                WKind::Update { field, add: plus, value } => {
                    let Some(fl) = fid(field) else { continue };
                    let is_opt = info.optional.contains(&field.as_str());
                    match (plus, value) {
                        (true, mithaq::inspect::Expr::Lit(Value::Int(n))) if *n >= 0 => {
                            e.raise.insert(fl);
                        }
                        (true, mithaq::inspect::Expr::Lit(Value::Int(_))) => {
                            e.lower.insert(fl);
                        }
                        (true, mithaq::inspect::Expr::Input(t)) if t == TAKE => {
                            e.raise.insert(fl);
                        }
                        _ => {
                            e.raise.insert(fl);
                            e.lower.insert(fl);
                            if is_opt && !*plus {
                                if matches!(value, mithaq::inspect::Expr::Lit(Value::Null)) {
                                    e.clear.insert(fl);
                                } else if crate::never_null(value) {
                                    e.fill.insert(fl);
                                } else {
                                    e.clear.insert(fl);
                                    e.fill.insert(fl);
                                }
                            }
                        }
                    }
                }
                WKind::Any { op, fields } => {
                    if op.contains("insert") || op.contains("upsert") || op.contains("replace") || op == "take" {
                        e.arrive = true;
                    }
                    if op.contains("delete") || op.contains("replace") {
                        e.leave = true;
                    }
                    let fls: Vec<FieldId> = if fields.iter().any(|c| c == "*") { all_fields.clone() } else { fields.iter().filter_map(|c| fid(c)).collect() };
                    if !op.contains("insert") && !op.contains("delete") {
                        for fl in fls {
                            e.raise.insert(fl);
                            e.lower.insert(fl);
                            if info.optional.contains(&info.fields[fl as usize].0) {
                                e.clear.insert(fl);
                                e.fill.insert(fl);
                            }
                        }
                    }
                }
            }
        }
    }

    if owed_kind.is_some() {
        changes.entry(OWED_KIND_NAME.to_string()).or_default().arrive = true;
    }

    let mut kind_entries: Vec<(KindId, String)> = shared
        .kinds
        .iter()
        .map(|(name, &id)| (id, name.clone()))
        .collect();
    kind_entries.sort_by_key(|(id, _)| *id);

    let mut kinds = Vec::with_capacity(kind_entries.len());
    for (kid, kname) in kind_entries {
        if Some(kid) == owed_kind && kname == OWED_KIND_NAME {
            let aid = shared.arena_id(decides_arena_name);
            let ch = changes.get(&kname);
            let groupings = shared
                .kind_groupings
                .get(&kname)
                .cloned()
                .unwrap_or_else(|| vec![GroupingSpec::ByKey]);
            kinds.push(Kind {
                kind: kid,
                arena: aid,
                fields: (0..OWED_FIELDS as FieldId).collect(),
                arrive: ch.is_some_and(|c| c.arrive),
                leave: ch.is_some_and(|c| c.leave),
                raise: Vec::new(),
                lower: Vec::new(),
                optional: Vec::new(),
                clear: Vec::new(),
                fill: Vec::new(),
                groupings,
                message: false,
                ids: None,
                uniques: Vec::new(),
            });
            continue;
        }
        let Some(info) = kind_info(&kname) else {
            continue;
        };
        let aid = shared.arena_id(info.arena);
        let mut fields: Vec<FieldId> = (0..info.fields.len() as FieldId).collect();
        if mithaq::inspect::is_marked(&kname) {
            fields.push(MARK_FIELD);
        }
        let optional: Vec<FieldId> = info
            .fields
            .iter()
            .enumerate()
            .filter(|(_, (f, _))| info.optional.contains(f))
            .map(|(i, _)| i as FieldId)
            .collect();
        let ch = changes.get(&kname);
        let groupings = shared
            .kind_groupings
            .get(&kname)
            .cloned()
            .unwrap_or_else(|| vec![GroupingSpec::ByKey]);
        // a kind some write inserts or deletes declares where its ids come from
        let ids = ch.filter(|c| c.arrive || c.leave).map(|_| id_source(ix, &kname, &shared.kinds));
        if let (Some((declared, inferred, sites)), true) = (&ids, false) {
            note!("IDS {kname}\t{declared:?}\t{inferred:?}\t{}", sites.join("; "));
        }
        let ids = ids.map(|x| x.0);
        kinds.push(Kind {
            ids,
            kind: kid,
            arena: aid,
            fields,
            arrive: ch.is_some_and(|c| c.arrive),
            leave: ch.is_some_and(|c| c.leave),
            raise: ch.map(|c| c.raise.iter().copied().collect()).unwrap_or_default(),
            lower: ch.map(|c| c.lower.iter().copied().collect()).unwrap_or_default(),
            optional,
            clear: ch.map(|c| c.clear.iter().copied().collect()).unwrap_or_default(),
            fill: ch.map(|c| c.fill.iter().copied().collect()).unwrap_or_default(),
            groupings,
            message: false,
            uniques: unique_keys(ix, &kname, shared),
        });
    }
    // the message kinds the outbox sends: no key, their fields the payload, numbered after every
    // stored kind (`SharedIds::message_kind_id`)
    for name in shared.message_kinds.clone().iter() {
        let Some(info) = kind_info(name) else { continue };
        let aid = shared.arena_id(info.arena);
        kinds.push(Kind {
            kind: shared.message_kind_id(name),
            arena: aid,
            fields: (0..info.fields.len() as FieldId).collect(),
            arrive: false,
            leave: false,
            raise: Vec::new(),
            lower: Vec::new(),
            optional: Vec::new(),
            clear: Vec::new(),
            fill: Vec::new(),
            groupings: Vec::new(),
            message: true,
            ids: None,
            uniques: Vec::new(),
        });
    }

    let _ = dep;
    kinds
}

/// A kind's declared composite uniques as field ids (`table!`'s `uniques`, through the index), in
/// declaration order. Inert in the kernel (enforcement parked). A unique that is partial
/// (`where...`) or an expression key holds only for some records or on a computed value, so it is
/// not a plain field-set unique and is left out.
fn unique_keys(ix: &Index, kname: &str, shared: &SharedIds) -> Vec<Vec<FieldId>> {
    let mut out = Vec::new();
    for u in ix.uniques.get(kname).into_iter().flatten() {
        if u.iter().any(|c| c.starts_with("where ") || crate::is_expr_key(c)) {
            continue;
        }
        let ids: Option<Vec<FieldId>> = u.iter().map(|c| shared.field_id(kname, c)).collect();
        match ids {
            Some(v) if !v.is_empty() => out.push(v),
            _ => {}
        }
    }
    out
}

/// (IR) Where `kind`'s record ids come from: what the kind declares (`#[kind(.., ids =..)]`),
/// checked against every insert of it in the catalog (`Index::writes`). A kind some deed inserts
/// must declare one; a kind declaring `caller_supplied` or `generated` must take every key field of
/// every insert from the call, never computed or copied (`apply`, an opaque call, a value read).
/// Either is an export error naming the kind and the insert. A kind no deed inserts and declaring
/// none is `derived` (Lean credits no fresh id for it).
pub fn id_source(ix: &Index, kind: &str, kinds: &BTreeMap<String, KindId>) -> (IdSource, IdSource, Vec<String>) {
    let key: Vec<&str> = kind_info(kind).map(|i| i.key.to_vec()).unwrap_or_default();
    let mut sites = Vec::new();
    let mut computed = Vec::new();
    for f in ix.writes.get(kind).into_iter().flatten() {
        let site = format!("{}@{}", f.deed, f.at);
        match &f.what {
            WKind::Insert { sets } => {
                let from_call = |k: &str| {
                    matches!(
                        sets.iter().find(|(c, _)| c == k).map(|(_, e)| e),
                        Some(mithaq::inspect::Expr::Input(_) | mithaq::inspect::Expr::Field { src: mithaq::inspect::Src::Elem { .. }, .. })
                    )
                };
                let call = !key.is_empty() && key.iter().all(|k| from_call(k));
                if !call {
                    computed.push(site.clone());
                }
                sites.push(format!("{site} {}", if call { "call" } else { "computed" }));
            }
            WKind::Any { op, .. } if op.contains("insert") || op.contains("upsert") || op.contains("replace") => {
                computed.push(site.clone());
                sites.push(format!("{site} unreached {op}"));
            }
            _ => {}
        }
    }
    let inferred = if key == ["id"] && !sites.is_empty() && computed.is_empty() { IdSource::CallerSupplied } else { IdSource::Derived };
    let declared = match mithaq::inspect::declared_ids(kind) {
        Some(mithaq::inspect::Ids::CallerSupplied) => IdSource::CallerSupplied,
        Some(mithaq::inspect::Ids::Generated) => IdSource::Generated,
        Some(mithaq::inspect::Ids::Derived) => IdSource::Derived,
        Some(mithaq::inspect::Ids::Counter { kind: ck, field: cf }) => {
            let (k, f) = counter_ids(ix, kind, ck, cf, kinds);
            IdSource::Counter { kind: k, field: f }
        }
        None if sites.is_empty() => IdSource::Derived,
        None => panic!("export: kind {kind} is inserted ({}) but declares no id source: add `ids = caller_supplied | generated | derived | counter(Kind, field)` to its #[kind(..)]", sites.join("; ")),
    };
    if declared != IdSource::Derived && !matches!(declared, IdSource::Counter { .. }) {
        if let Some(bad) = computed.first() {
            panic!("export: kind {kind} declares ids = {declared:?}, but its insert {bad} computes or copies its key {key:?} instead of taking a fresh value from the call");
        }
    }
    (declared, inferred, sites)
}

/// `counter(ck, cf)` is honest only where every insert of `kind` is in a deed that also raises
/// `ck.cf` by a positive constant, and the inserted record takes one of its key fields from the
/// value the deed read at `ck.cf` (the design's promise: the number rises, so the key never comes
/// back). Otherwise an export error naming the kind and the insert; returns the design's own kind
/// and field numbers for the wire.
fn counter_ids(ix: &Index, kind: &str, ck: &str, cf: &str, kinds: &BTreeMap<String, KindId>) -> (KindId, FieldId) {
    let Some(&kid) = kinds.get(ck) else {
        panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but {ck} is not a listed kind of the design");
    };
    let info = kind_info(ck).unwrap_or_else(|| panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but mithaq knows no kind {ck}"));
    let Some(fid) = info.fields.iter().position(|(f, _)| *f == cf) else {
        panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but {ck} has no field {cf}");
    };
    let key = kind_info(kind).map(|i| i.key).unwrap_or(&[]);
    for f in ix.writes.get(kind).into_iter().flatten() {
        let site = format!("{}@{}", f.deed, f.at);
        match &f.what {
            WKind::Insert { sets } => {
                let read = sets.iter().find_map(|(fname, e)| match e {
                    mithaq::inspect::Expr::Field { src: mithaq::inspect::Src::Rec { kind: k, .. }, field: f, .. } if k.as_str() == ck && f.as_str() == cf => Some(fname),
                    _ => None,
                });
                let Some(field) = read else {
                    panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} does not take a key field from {ck}.{cf}");
                };
                if !key.contains(&field.as_str()) {
                    panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} puts {ck}.{cf} in {field:?}, not a key field {key:?}");
                }
                let raised = ix.writes.get(ck).into_iter().flatten().any(|b| {
                    b.deed == f.deed
                        && matches!(&b.what, WKind::Update { field, add: true, value } if field.as_str() == cf
                            && value.val().and_then(|v| v.as_int()).is_some_and(|n| n > 0))
                });
                if !raised {
                    panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} is not in a deed that raises {ck}.{cf} by a positive constant");
                }
            }
            WKind::Any { op, .. } if op.contains("insert") || op.contains("upsert") || op.contains("replace") => {
                panic!("export: kind {kind} declares ids = counter({ck}, {cf}), but its insert {site} (unreached {op}) cannot be checked");
            }
            _ => {}
        }
    }
    (kid, fid as FieldId)
}


/// Where some deed of the design is keyed: the answers kind listed (registered before the kinds are
/// built).
pub fn register_answers(shared: &mut SharedIds, keyed: bool) {
    if keyed {
        shared.kind_id(mithaq::inspect::ANSWERS_KIND);
    }
}

/// Where some deed of the design is keyed: its keeper's answers store declared (`Arena.answers
/// {kind, lifetime}`), and the kind arriving.
pub fn declare_answers(shared: &SharedIds, kinds: &mut [Kind], arenas: &mut [Arena], keyed: bool) {
    let Some(&kid) = shared.kinds.get(mithaq::inspect::ANSWERS_KIND).filter(|_| keyed) else { return };
    let Some(k) = kinds.iter_mut().find(|k| k.kind == kid) else { return };
    k.arrive = true;
    let aid = k.arena;
    if let Some(a) = arenas.iter_mut().find(|a| a.arena == aid) {
        a.answers = Some(mithaq_ir::Answers { kind: kid, lifetime: mithaq::inspect::ANSWERS_LIFETIME_SECONDS });
    }
}

/// Builds deterministic `Arena` descriptors from `shared` and collected clauses.
pub fn build_arenas(
    shared: &SharedIds,
    dep: &Deployment,
    required: &BTreeMap<ArenaId, Vec<Clause>>,
    runs: &BTreeMap<ArenaId, Vec<Clause>>,
    owed_by_arena: &BTreeMap<ArenaId, KindId>,
) -> Vec<Arena> {
    let mut entries: Vec<(ArenaId, &String)> = shared.arenas.iter().map(|(n, &id)| (id, n)).collect();
    entries.sort_by_key(|(id, _)| *id);
    entries
        .into_iter()
        .map(|(aid, name)| {
            let readable = dep
                .keeper(name.as_str())
                .map(|k| k.offer.readable)
                .unwrap_or(true);
            let mut req = required.get(&aid).cloned().unwrap_or_default();
            req.sort();
            req.dedup();
            let mut run = runs.get(&aid).cloned().unwrap_or_default();
            run.sort();
            run.dedup();
            Arena {
                arena: aid,
                readable,
                required: req,
                runs: run,
                owed: owed_by_arena.get(&aid).copied(),
                answers: None,
            }
        })
        .collect()
}

fn pred_has_inline_query(p: &Pred) -> bool {
    match p {
        Pred::Follow { .. } => true,
        Pred::Found { source } => {
            matches!(source, mithaq_ir::ReadSource::Query { .. })
        }
        Pred::CountAtLeast { source, .. } => {
            matches!(source, mithaq_ir::ReadSource::Query { .. })
        }
        Pred::Not { p } => pred_has_inline_query(p),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().any(pred_has_inline_query),
        Pred::Every { body, .. } => pred_has_inline_query(body),
        Pred::Cmp { l, r, .. } => val_has_inline_query(l) || val_has_inline_query(r),
        _ => false,
    }
}

fn val_has_inline_query(v: &Val) -> bool {
    match v {
        Val::OrderStatistic { source, .. } | Val::Aggregate { source, .. } | Val::Among { source, .. } => {
            matches!(source, mithaq_ir::ReadSource::Query { .. })
        }
        Val::OpaqueFold { sources, args, .. } => {
            sources
                .iter()
                .any(|s| matches!(s, mithaq_ir::ReadSource::Query { .. }))
                || args.iter().any(val_has_inline_query)
        }
        Val::Bin { l, r, .. } => val_has_inline_query(l) || val_has_inline_query(r),
        Val::Ite { cond, t, f } => {
            pred_has_inline_query(cond) || val_has_inline_query(t) || val_has_inline_query(f)
        }
        Val::Apply { args, .. } => args.iter().any(val_has_inline_query),
        _ => false,
    }
}

fn pred_reads_fact(p: &Pred, read: ReadId, field: FieldId) -> bool {
    match p {
        Pred::Cmp { l, r, .. } => {
            val_reads_fact(l, read, field) || val_reads_fact(r, read, field)
        }
        Pred::Holds {
            a: mithaq_ir::Atom::Fact { read: r, field: f },
        } => *r == read && *f == field,
        Pred::Not { p } => pred_reads_fact(p, read, field),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().any(|x| pred_reads_fact(x, read, field)),
        Pred::Diffs { read: r, terms, .. } => {
            *r == read
                && terms
                    .iter()
                    .any(|t| matches!(t, mithaq_ir::DiffTerm::Field { f } if *f == field))
        }
        _ => false,
    }
}

fn val_contains_input(v: &Val) -> bool {
    match v {
        Val::Atom {
            a: mithaq_ir::Atom::Input { .. },
        }
        | Val::Holds {
            a: mithaq_ir::Atom::Input { .. },
        } => true,
        Val::Bin { l, r, .. } => val_contains_input(l) || val_contains_input(r),
        Val::Ite { t, f, .. } => val_contains_input(t) || val_contains_input(f),
        Val::Apply { args, .. } | Val::OpaqueFold { args, .. } => {
            args.iter().any(val_contains_input)
        }
        Val::InList { v, .. } | Val::Among { v, .. } => val_contains_input(v),
        _ => false,
    }
}

fn val_contains_fact_or_keyof(v: &Val) -> bool {
    match v {
        Val::Atom {
            a: mithaq_ir::Atom::Fact { .. } | mithaq_ir::Atom::KeyOf { .. },
        }
        | Val::Holds {
            a: mithaq_ir::Atom::Fact { .. } | mithaq_ir::Atom::KeyOf { .. },
        } => true,
        Val::Bin { l, r, .. } => val_contains_fact_or_keyof(l) || val_contains_fact_or_keyof(r),
        Val::Ite { t, f, .. } => val_contains_fact_or_keyof(t) || val_contains_fact_or_keyof(f),
        Val::Apply { args, .. } | Val::OpaqueFold { args, .. } => {
            args.iter().any(val_contains_fact_or_keyof)
        }
        _ => false,
    }
}

fn rewrite_insert_field_val(
    ws: &mut [Write],
    kid: KindId,
    fid: FieldId,
    old_val: &Val,
    new_val: &Val,
) {
    for w in ws {
        match w {
            Write::Insert { kind, fields, .. } if *kind == kid => {
                for (f, v) in fields.iter_mut() {
                    if *f == fid && v == old_val {
                        *v = new_val.clone();
                    }
                }
            }
            Write::When { body, .. } | Write::Each { body, .. } => {
                rewrite_insert_field_val(body, kid, fid, old_val, new_val);
            }
            _ => {}
        }
    }
}


/// (Lean/) A `keyOf r` of a found by-key read whose key is call-only is that key: read `r` is
/// `byKey(K)` with `found(r)` in the premises, so `K` holds on every accepted plan and the store
/// writes the request's own value. Runs once the reads' keys are final, over the deed's writes, its
/// cases and the design's references. Returns the number of `keyOf` uses replaced.
pub fn found_key_input_pass(deed: &mut Deed, side: &mut DeedSide) -> usize {
    let pairs: Vec<(ReadId, Val)> = deed
        .reads
        .iter()
        .enumerate()
        .filter_map(|(idx, rd)| {
            let mithaq_ir::ReadKind::ByKey { key } = &rd.spec else {
                return None;
            };
            let found = deed.premises.iter().any(|p| {
                matches!(
                    &p.holds,
                    Pred::Found {
                        source: mithaq_ir::ReadSource::Top { read }
                    } if *read as usize == idx
                )
            });
            (found && val_is_call_only(key)).then(|| (idx as ReadId, key.clone()))
        })
        .collect();
    if pairs.is_empty() {
        return 0;
    }
    let refs: BTreeSet<(KindId, FieldId)> = side.references.iter().map(|r| (r.kind, r.field)).collect();
    let mut n = 0;
    for w in deed.writes.iter_mut() {
        rewrite_key_of_write(w, &refs, &pairs, &mut n);
    }
    for c in deed.cases.iter_mut() {
        for w in c.writes.iter_mut() {
            rewrite_key_of_write(w, &refs, &pairs, &mut n);
        }
    }
    for r in side.references.iter_mut() {
        rewrite_key_of_val(&mut r.value, &pairs, &mut n);
    }
    n
}

/// A call-only value: built from the request's `input`s and `const`s alone (never state).
fn val_is_call_only(v: &Val) -> bool {
    match v {
        Val::Const { .. }
        | Val::Atom {
            a: mithaq_ir::Atom::Input { .. },
        } => true,
        Val::Bin { l, r, .. } => val_is_call_only(l) && val_is_call_only(r),
        Val::Apply { args, .. } => args.iter().all(val_is_call_only),
        _ => false,
    }
}

fn rewrite_key_of_val(v: &mut Val, pairs: &[(ReadId, Val)], n: &mut usize) {
    match v {
        Val::Atom {
            a: mithaq_ir::Atom::KeyOf { read },
        } => {
            if let Some((_, k)) = pairs.iter().find(|(r, _)| r == read) {
                *v = k.clone();
                *n += 1;
            }
        }
        Val::Bin { l, r, .. } => {
            rewrite_key_of_val(l, pairs, n);
            rewrite_key_of_val(r, pairs, n);
        }
        Val::Ite { cond, t, f } => {
            rewrite_key_of_pred(cond, pairs, n);
            rewrite_key_of_val(t, pairs, n);
            rewrite_key_of_val(f, pairs, n);
        }
        Val::Apply { args, .. } | Val::OpaqueFold { args, .. } => {
            for a in args {
                rewrite_key_of_val(a, pairs, n);
            }
        }
        Val::InList { v, .. } | Val::Among { v, .. } => rewrite_key_of_val(v, pairs, n),
        Val::ListFold { body, .. } => rewrite_key_of_val(body, pairs, n),
        Val::OrderStatistic { source, .. } | Val::Aggregate { source, .. } => {
            rewrite_key_of_source(source, pairs, n)
        }
        _ => {}
    }
}

fn rewrite_key_of_source(s: &mut mithaq_ir::ReadSource, pairs: &[(ReadId, Val)], n: &mut usize) {
    if let mithaq_ir::ReadSource::Query { q } = s {
        rewrite_key_of_query(q, pairs, n);
    }
}

fn rewrite_key_of_query(q: &mut mithaq_ir::Query, pairs: &[(ReadId, Val)], n: &mut usize) {
    match q {
        mithaq_ir::Query::Scan { when, .. } => {
            if let Some(w) = when {
                rewrite_key_of_pred(w, pairs, n);
            }
        }
        mithaq_ir::Query::Limit { inner, n: count, .. } => {
            rewrite_key_of_query(inner, pairs, n);
            rewrite_key_of_val(count, pairs, n);
        }
        mithaq_ir::Query::Filter { inner, when } => {
            rewrite_key_of_query(inner, pairs, n);
            rewrite_key_of_pred(when, pairs, n);
        }
        mithaq_ir::Query::AsWritten { inner, .. } => rewrite_key_of_query(inner, pairs, n),
    }
}

fn rewrite_key_of_items(items: &mut mithaq_ir::Items, pairs: &[(ReadId, Val)], n: &mut usize) {
    match items {
        mithaq_ir::Items::Source { s } => rewrite_key_of_source(s, pairs, n),
        mithaq_ir::Items::Opaque { v } => rewrite_key_of_val(v, pairs, n),
        mithaq_ir::Items::List { .. } => {}
    }
}

fn rewrite_key_of_pred(p: &mut Pred, pairs: &[(ReadId, Val)], n: &mut usize) {
    match p {
        Pred::Cmp { l, r, .. } => {
            rewrite_key_of_val(l, pairs, n);
            rewrite_key_of_val(r, pairs, n);
        }
        Pred::Holds { .. } | Pred::Unmarked { .. } => {}
        Pred::InList { v, .. } => rewrite_key_of_val(v, pairs, n),
        Pred::InTuple { pairs: ps, .. } => {
            for (v, _) in ps {
                rewrite_key_of_val(v, pairs, n);
            }
        }
        Pred::Not { p } => rewrite_key_of_pred(p, pairs, n),
        Pred::And { ps } | Pred::Or { ps } => {
            for sub in ps {
                rewrite_key_of_pred(sub, pairs, n);
            }
        }
        Pred::Found { source } => rewrite_key_of_source(source, pairs, n),
        Pred::CountAtLeast { source, n: count } => {
            rewrite_key_of_source(source, pairs, n);
            rewrite_key_of_val(count, pairs, n);
        }
        Pred::Follow { key, when, .. } => {
            rewrite_key_of_val(key, pairs, n);
            rewrite_key_of_pred(when, pairs, n);
        }
        Pred::Diffs { key, terms, .. } => {
            rewrite_key_of_val(key, pairs, n);
            for t in terms {
                if let mithaq_ir::DiffTerm::Val { v } = t {
                    rewrite_key_of_val(v, pairs, n);
                }
            }
        }
        Pred::Every { items, joins, body } => {
            rewrite_key_of_items(items, pairs, n);
            for j in joins {
                rewrite_key_of_source(&mut j.source, pairs, n);
                for (_, v) in j.on.iter_mut() {
                    rewrite_key_of_val(v, pairs, n);
                }
            }
            rewrite_key_of_pred(body, pairs, n);
        }
    }
}

/// Rewrites the value an insert stores in a field a `ReferenceDecl` names, and nothing else: a
/// `keyOf` used as a write's own key or inside a condition stays (Lean credits those through the
/// read, `dependentLock`).
fn rewrite_key_of_write(
    w: &mut Write,
    refs: &BTreeSet<(KindId, FieldId)>,
    pairs: &[(ReadId, Val)],
    n: &mut usize,
) {
    match w {
        Write::Insert { kind, fields, .. } => {
            for (f, v) in fields {
                if refs.contains(&(*kind, *f)) {
                    rewrite_key_of_val(v, pairs, n);
                }
            }
        }
        Write::When { body, .. } | Write::Each { body, .. } => {
            for x in body {
                rewrite_key_of_write(x, refs, pairs, n);
            }
        }
        _ => {}
    }
}

fn val_reads_fact(v: &Val, read: ReadId, field: FieldId) -> bool {
    match v {
        Val::Atom {
            a: mithaq_ir::Atom::Fact { read: r, field: f },
        }
        | Val::Holds {
            a: mithaq_ir::Atom::Fact { read: r, field: f },
        } => *r == read && *f == field,
        Val::Bin { l, r, .. } => val_reads_fact(l, read, field) || val_reads_fact(r, read, field),
        Val::Ite { cond, t, f } => {
            pred_reads_fact(cond, read, field)
                || val_reads_fact(t, read, field)
                || val_reads_fact(f, read, field)
        }
        Val::Apply { args, .. } => args.iter().any(|a| val_reads_fact(a, read, field)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[mithaq::store(keeper = postgres, arena = "Arena")]
    pub struct TicketArena;

    #[derive(mithaq::Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct TicketId(pub String);

    #[mithaq::kind(in = TicketArena, ids = fresh)]
    pub struct Ticket {
        #[key]
        pub id: TicketId,
        pub n: i64,
    }
    #[mithaq::kind(in = TicketArena)]
    pub struct Loose {
        #[key]
        pub id: String,
    }

    #[mithaq::kind(in = TicketArena)]
    pub struct District {
        #[key]
        pub w: i64,
        pub next: i64,
    }
    #[mithaq::kind(in = TicketArena, ids = counter(District::next))]
    pub struct TicketOrder {
        #[key]
        pub w: i64,
        #[key]
        pub no: i64,
        pub other: i64,
    }

    fn fact(kind: &str, deed: &str, at: &str, what: WKind) -> crate::WriteFact {
        crate::WriteFact { deed: deed.into(), kind: kind.into(), arena: "Arena".into(), what, site: None, at: at.into(), step: Step::Deciding, reached: true }
    }

    fn read_next() -> mithaq::inspect::Expr {
        mithaq::inspect::Expr::Field { src: mithaq::inspect::Src::Rec { kind: "District".into(), key: vec![] }, field: "next".into(), val: None }
    }

    fn insert(kind: &str, at: &str, id: mithaq::inspect::Expr) -> crate::WriteFact {
        crate::WriteFact { deed: "d".into(), kind: kind.into(), arena: "Arena".into(), what: WKind::Insert { sets: vec![("id".into(), id)] }, site: None, at: at.into(), step: Step::Deciding, reached: true }
    }

    fn panics(f: impl FnOnce()) -> String {
        let e = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).expect_err("an export error");
        e.downcast_ref::<String>().cloned().unwrap_or_default()
    }

    /// Only a field a `ReferenceDecl` names is rewritten; a write's key and other fields keep
    /// `keyOf`, whose lock Lean credits through the read.
    #[test]
    fn a_found_call_keyed_read_is_its_input_in_a_reference_field() {
        let key_of = Val::Atom {
            a: mithaq_ir::Atom::KeyOf { read: 1 },
        };
        let input = Val::Atom {
            a: mithaq_ir::Atom::Input { field: 16 },
        };
        let mut w = Write::Insert {
            kind: 3,
            key: key_of.clone(),
            fields: vec![(3, key_of.clone()), (5, key_of.clone())],
            on_conflict: mithaq_ir::InsertConflict::Refuse,
        };
        let refs: BTreeSet<(KindId, FieldId)> = [(3, 3)].into_iter().collect();
        let pairs = vec![(1, input.clone())];
        let mut n = 0;
        rewrite_key_of_write(&mut w, &refs, &pairs, &mut n);
        assert_eq!(n, 1, "one field");
        let Write::Insert { key, fields, .. } = &w else {
            unreachable!("an insert")
        };
        assert_eq!(key, &key_of, "the write's key is left as the read's");
        assert_eq!(fields[0].1, input);
        assert_eq!(fields[1].1, key_of);
        // a key the premises do not pin to a call value is no candidate
        assert!(!val_is_call_only(&Val::Atom {
            a: mithaq_ir::Atom::Fact { read: 0, field: 3 }
        }));
        assert!(val_is_call_only(&input));
    }

    #[test]
    fn declared_ids_are_checked_against_the_inserts() {
        mithaq::inspect::register(<Ticket as mithaq::Kind>::INFO);
        mithaq::inspect::register(<Loose as mithaq::Kind>::INFO);
        mithaq::inspect::declare_ids::<Ticket>();
        mithaq::inspect::declare_ids::<Loose>();
        let kinds = BTreeMap::new();
        let mut ix = Index::default();
        ix.writes.insert("Ticket".into(), vec![insert("Ticket", "a/1", mithaq::inspect::Expr::Input("ticket".into()))]);
        assert_eq!(id_source(&ix, "Ticket", &kinds).0, IdSource::CallerSupplied);
        // the same kind, one insert computing its key: refused, naming the insert
        ix.writes.get_mut("Ticket").unwrap().push(insert("Ticket", "b/2", mithaq::inspect::Expr::Lit(mithaq::inspect::Value::Text("k".into()))));
        assert!(panics(|| drop(id_source(&ix, "Ticket", &kinds))).contains("its insert d@b/2 computes or copies its key"));
        // an inserted kind declaring nothing: refused; never inserted: derived
        let mut ix = Index::default();
        assert_eq!(id_source(&ix, "Loose", &kinds).0, IdSource::Derived);
        ix.writes.insert("Loose".into(), vec![insert("Loose", "c/3", mithaq::inspect::Expr::Input("x".into()))]);
        assert!(panics(|| drop(id_source(&ix, "Loose", &kinds))).contains("kind Loose is inserted (d@c/3 call) but declares no id source"));
    }

    /// `counter(District, next)`: the insert takes `no` from the value read at
    /// `District.next`, and the same deed raises it by a positive constant. Each by itself is
    /// refused, naming the insert.
    #[test]
    fn counter_ids_are_checked_against_the_inserts() {
        mithaq::inspect::register(<District as mithaq::Kind>::INFO);
        mithaq::inspect::register(<TicketOrder as mithaq::Kind>::INFO);
        mithaq::inspect::declare_ids::<TicketOrder>();
        let mut kinds = BTreeMap::new();
        kinds.insert("District".to_string(), 8);
        let bump = fact("District", "d", "x/1", WKind::Update { field: "next".into(), add: true, value: mithaq::inspect::Expr::Lit(mithaq::inspect::Value::Int(1)) });
        let order = |at: &str, sets: Vec<(String, mithaq::inspect::Expr)>| fact("TicketOrder", "d", at, WKind::Insert { sets });
        let (w, no) = (mithaq::inspect::Expr::Input("w".into()), read_next());
        let mut ix = Index::default();
        ix.writes.insert("District".into(), vec![bump.clone()]);
        ix.writes.insert("TicketOrder".into(), vec![order("y/1", vec![("w".into(), w.clone()), ("no".into(), no.clone()), ("other".into(), mithaq::inspect::Expr::Input("o".into()))])]);
        assert_eq!(id_source(&ix, "TicketOrder", &kinds).0, IdSource::Counter { kind: 8, field: 1 });
        // the key field not taken from the counter: refused
        ix.writes.get_mut("TicketOrder").unwrap().push(order("y/2", vec![("w".into(), w.clone()), ("no".into(), mithaq::inspect::Expr::Lit(mithaq::inspect::Value::Int(1)))]));
        assert!(panics(|| drop(id_source(&ix, "TicketOrder", &kinds))).contains("its insert d@y/2 does not take a key field from District.next"));
        // the counter value put where no key is: refused
        ix.writes.get_mut("TicketOrder").unwrap().pop();
        ix.writes.get_mut("TicketOrder").unwrap().push(order("y/3", vec![("w".into(), w.clone()), ("other".into(), no.clone())]));
        assert!(panics(|| drop(id_source(&ix, "TicketOrder", &kinds))).contains("not a key field"));
        // a deed inserting without raising the counter: refused
        ix.writes.get_mut("TicketOrder").unwrap().pop();
        ix.writes.insert("District".into(), vec![]);
        assert!(panics(|| drop(id_source(&ix, "TicketOrder", &kinds))).contains("is not in a deed that raises District.next"));
    }
}

#[cfg(test)]
mod tests_2 {
    use super::path_claims;

    #[test]
    fn a_zero_write_path_emits_no_landing_claim() {
        assert!(path_claims(false, true), "a path that writes lands: its questions' locks are emitted");
        assert!(!path_claims(true, true), "a path that writes nothing claims no lock");
    }
}
