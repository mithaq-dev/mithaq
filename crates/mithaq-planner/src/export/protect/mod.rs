//! Faithful protection & side-declaration lowering for `mithaq-ir 1.0`.
//!
//! Zero over-claiming:
//! - Pessimistic claims are owned exclusively by `lockplan` (`plan_claims::render`).
//! - Every `Clause` (`Notes`, `Unique`, `Pointer`, `Raises`, `ParentVersion`, `ForeignKey`,
//!   `Retest`) matches an actual keeper guarantee or landing re-check.
//! - Every `Window` (`Rest::AtLanding` / `Rest::Gap`) reflects the deed's accepted gaps faithfully.

mod clauses;
mod kinds;
mod rewrites;
mod versions;

pub use clauses::emit_clauses_and_side;
pub use kinds::{
    build_arenas, build_kinds_and_others, declare_answers, id_source, register_answers,
};
pub use rewrites::found_key_input_pass;
#[cfg(test)]
use rewrites::{rewrite_key_of_write, val_is_call_only};

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{PathModel, SelRef, W};
use mithaq_ir::{
    ArenaId, Clause, FieldId, KindId, Machine, PayloadDecl, ReadId, ReferenceDecl, Window,
    WrittenDecl,
};

use crate::export::env::DeedEnv;
use crate::export::expr::{
    collect_atom_lists, collect_sel_lists, elem_leaf, extract_sel_eqs, free_elem_depths_atom,
    free_elem_depths_sel, register_top_sel, sel_by_key_exprs, translate_key, whole_sel,
};
use crate::export::write::ListEachRead;
use crate::{Index, Scope, Verdict};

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
    /// An accepted gap covers this question and lets go every kind its atom reads.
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
    /// carried values written as their input inside inline queries
    pub inline_carried: usize,
    /// `(kind, grouping_field, const_code, input_field)` repins performed on reads by
    /// `pins_as_inputs`, replayed onto `protections.pessimistic` after `plan_claims::render`.
    pub lock_repins: Vec<(KindId, FieldId, i64, FieldId)>,
    /// Per-read metadata from `DeedEnv`, kept for post-plan `value_reads::apply`.
    pub read_meta: Vec<crate::export::env::ReadMeta>,
    /// Translated conditions of each writing path, kept for post-plan `value_reads::apply`.
    pub writing_conds: Vec<Vec<mithaq_ir::Pred>>,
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

/// Collects non-claim protection facts (`rests`, `uniq`, locked/held read sets, expression
/// unique declarations, and read registrations) needed by `emit_clauses_and_side`.
///
/// Pessimistic claims themselves are owned exclusively by `lockplan` (`plan_claims::render`).
#[allow(clippy::too_many_arguments)]
pub fn collect_question_protections(
    env: &mut DeedEnv,
    ix: &Index,
    done: &[(&PathModel, &Vec<W>)],
    deed_plan: Option<&crate::lockplan::DeedLockPlan>,
    questions: &[QuestionRecord],
    list_each_reads: &[ListEachRead],
    rests: &mut bool,
    uniq: &mut bool,
    key_locked_reads: &mut BTreeSet<ReadId>,
    claimed_sels: &mut BTreeSet<ReadId>,
    fixed_held_sels: &mut BTreeSet<ReadId>,
    held_keyed_reads: &mut BTreeSet<ReadId>,
) {
    let same_base_sel = |a: &SelRef, b: &SelRef| -> bool { sel_eq_no_site(a, b) };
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
    let inserted_any: BTreeSet<String> =
        done.iter().flat_map(|(_, ws)| crate::inserted_kinds(ws)).collect();

    // 1. Protection facts from planner verdicts on questions (Scope::Row, Scope::Opaque, Scope::Set).
    for q in questions {
        let mut atom_lists = BTreeSet::new();
        collect_atom_lists(&q.atom, &mut atom_lists);
        let per_item_q = !atom_lists.is_empty();
        match &q.verdict {
            Verdict::Guard { scope: Scope::Row, .. } => {
                *rests = true;
                if !per_item_q {
                    collect_held_keyed_reads(env, &q.atom, held_keyed_reads);
                }
            }
            Verdict::Guard { scope: Scope::Opaque, .. } => {
                *rests = true;
                if !per_item_q {
                    collect_held_keyed_reads(env, &q.atom, held_keyed_reads);
                }
                for sel in crate::opaque_sels(&q.atom) {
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
                        } else if sel_has_lock_shape(env, ix, &base, rid) {
                            key_locked_reads.insert(rid);
                            claimed_sels.insert(rid);
                            mark_matching_sels(env, &base, key_locked_reads);
                            mark_matching_sels(env, &base, claimed_sels);
                        }
                    }
                }
            }
            Verdict::Guard { scope: Scope::Set { by_constraint: true, .. }, .. } => {
                *rests = true;
                *uniq = true;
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
                        let _ = register_top_sel(env, &base);
                    }
                }
            }
            Verdict::Guard { scope: Scope::Set { by_constraint: false, .. }, .. } => {
                for sel in crate::sels_of(&q.atom) {
                    if q.was_unique {
                        *rests = true;
                        *uniq = true;
                    }
                    if let (Some(expr_k), true) = (ix.expr_lock_key(sel), inserted_any.contains(&sel.kind)) {
                        let fn_name = expr_k.split('(').next().unwrap_or(&expr_k);
                        let fn_id = env.shared.fn_id(fn_name);
                        let fids: Vec<FieldId> = crate::expr_key_fields(&expr_k)
                            .iter()
                            .filter_map(|c| env.shared.field_id(&sel.kind, c))
                            .collect();
                        if !fids.is_empty() {
                            env.used_uniques
                                .insert((sel.kind.clone(), fids, Some(fn_id), false));
                        }
                    }
                    let mut ls = BTreeSet::new();
                    collect_sel_lists(sel, &mut ls);
                    let mut s_ds = BTreeSet::new();
                    free_elem_depths_sel(sel, &mut s_ds);
                    if !ls.is_empty() || !s_ds.is_empty() || env.sel_mentions_active_binder(sel) {
                        continue;
                    }
                    let base = whole_sel(sel);
                    if let Some(key_exprs) = sel_by_key_exprs(&base) {
                        if !key_exprs.iter().any(|(_, e)| elem_leaf(e)) {
                            let kv = translate_key(env, &base.kind, &key_exprs);
                            let rid = env.register_key_read(&base.kind, kv);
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
                        } else if sel_has_lock_shape(env, ix, &base, rid) {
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
                            let rid = env.register_key_read(kind, kv);
                            key_locked_reads.insert(rid);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // 2. Ensure every kind/arena named by explicit locks or the deed's lock plan is registered in
    //    `shared` (a region parent locked via `world.lock(Parent::by_key(..))` may never be read or
    //    written directly by this deed).
    for (p, _) in done {
        for cr in &p.locks {
            env.shared.kind_id(&cr.kind);
            env.shared.arena_of_kind(&cr.kind, &env.decides_arena_name);
        }
    }
    if let Some(plan) = deed_plan {
        for l in &plan.locks {
            env.shared.kind_id(&l.kind);
            env.shared.arena_of_kind(&l.kind, &env.decides_arena_name);
            if let crate::lockplan::Granularity::Join { target, .. } = &l.granularity {
                env.shared.kind_id(target);
                env.shared.arena_of_kind(target, &env.decides_arena_name);
            }
        }
    }

    // 3. Per-item list reads are covered by their per-item locks.
    for ler in list_each_reads {
        key_locked_reads.insert(ler.read);
        claimed_sels.insert(ler.read);
    }
}

fn sel_has_lock_shape(env: &mut DeedEnv, ix: &Index, sel: &SelRef, rid: ReadId) -> bool {
    let shape = ix.lock_fields(sel);
    if shape.is_empty() {
        return !ix.fixed_membership(sel);
    }
    if shape.len() == 1 && crate::is_expr_key(&shape[0]) {
        let expr_key = &shape[0];
        let fn_name = expr_key.split('(').next().unwrap_or(expr_key);
        env.shared.fn_id(fn_name);
        let col_names = crate::expr_key_fields(expr_key);
        let fids: Vec<FieldId> = col_names
            .iter()
            .filter_map(|c| env.shared.field_id(&sel.kind, c))
            .collect();
        if fids.is_empty() {
            return false;
        }
        let base = sel.base();
        return base.pred.first().is_some_and(|conj| {
            conj.iter().any(|lit| {
                if let (mithaq::inspect::Atom::Cmp { l, op: mithaq::inspect::CmpOp::Eq, r }, 0) =
                    (&lit.atom, lit.answer)
                {
                    [(l, r), (r, l)].into_iter().any(|(f, o)| {
                        crate::call_of_fields(f, base.depth).as_deref() == Some(expr_key.as_str())
                            && !o.mentions_elem(base.depth)
                    })
                } else {
                    false
                }
            })
        });
    }
    if shape.len() == 1 && shape[0].contains('>') {
        if let Some(j) = crate::join_pin(sel) {
            env.shared.kind_id(&j.target);
            env.shared.arena_of_kind(&j.target, &env.decides_arena_name);
            return true;
        }
        return false;
    }
    let eqs = if !env.read_meta[rid as usize].sel_eqs.is_empty() {
        env.read_meta[rid as usize].sel_eqs.clone()
    } else {
        extract_sel_eqs(env, sel)
    };
    shape.iter().all(|f| {
        env.shared.field_id(&sel.kind, f).is_some() && eqs.iter().any(|(ef, _)| ef == f)
    })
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


#[cfg(test)]
mod tests {
    use super::*;
    use crate::WKind;
    use mithaq::inspect::Step;
    use mithaq_ir::{IdSource, Val, Write};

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


