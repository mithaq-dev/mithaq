//! Final stages of per-deed IR lowering:
//! - [`emit_refusal_premises`]: refusal-only premises and enum-domain closing;
//! - [`emit_answered_and_payloads`]: deferred `PathModel::answered`, payload alignment, and
//!   declared accepted-gap `WrittenDecl`/premises;
//! - [`build_and_postpass_deed`]: path collapsing, protection/clause lowering, and the per-deed
//!   IR post-pass pipeline.

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{DeedTrace, Outcome, PathModel, Step, Value, W};
use mithaq_ir::{
    canonicalize_pred, Deed, DeedProtections, OptimisticCheck, PayloadDecl, PermId, Pred, Premise,
    Query, ReadId, ReadSource, Val, WrittenDecl,
};

use crate::export::collapse::{collapse_or_group_paths, LoweredPath};
use crate::export::dependent;
use crate::export::env::DeedEnv;
use crate::export::expr::{translate_top_atom, translate_top_val, translate_val};
use crate::export::guard;
use crate::export::postpass::{
    answer_reads_nothing, declared_set_reads, derive_set_reads, eaches_carry_their_when,
    guard_plan_by_its_pick, opaque_tests_as_filters, packed_keys_as_picks, pins_as_equal_inputs,
    pins_as_inputs, split_upserts,
};
use crate::export::protect::{
    collect_question_protections, emit_clauses_and_side, found_key_input_pass, DeedSide,
    QuestionRecord,
};
use crate::export::write::{
    self, collect_variant_domains, dnf_to_pred, path_top_picks, simplify_dnf, split_conjuncts,
    ListEachRead, PayloadVal,
};
use crate::export::written;
use crate::export::{optional_atoms, optional_kinds};
use crate::{inserted_kinds, split_answers, Deployment, Index, Verdict};

use super::lower::{
    atom_is_per_item, collect_exists_query_kinds_query, is_value_label, refusing_label, retest_way,
};

/// Deferred `PathModel::answered` translation context captured per done path.
#[allow(clippy::type_complexity)]
pub(super) type DeferredAnswer<'a> = (
    usize,
    &'a PathModel,
    BTreeMap<String, mithaq::inspect::Src>,
    Vec<(String, String, String, Value)>,
    BTreeSet<(String, String)>,
    BTreeMap<String, Option<Val>>,
);

/// Per-deed lowering state passed across the stages of `export_deed_inner`.
pub(super) struct LoweredDeedState<'a> {
    pub(super) done: Vec<(&'a PathModel, &'a Vec<W>)>,
    pub(super) per_path_qs: Vec<Vec<QuestionRecord>>,
    pub(super) copied_values: BTreeMap<(String, String), (usize, usize)>,
    pub(super) simple_premises: BTreeMap<String, usize>,
    pub(super) premises: Vec<Premise>,
    pub(super) premise_labels: Vec<String>,
    pub(super) premise_keys: Vec<String>,
    pub(super) premise_retest_state: Vec<(bool, bool)>,
    pub(super) per_item_row_retest: BTreeSet<usize>,
    pub(super) per_record_set_retest: BTreeSet<usize>,
    pub(super) premise_gaps: BTreeSet<usize>,
    pub(super) all_questions: Vec<QuestionRecord>,
    pub(super) list_each_reads: Vec<ListEachRead>,
    pub(super) lowered_paths: Vec<LoweredPath>,
    pub(super) payload_slots: Vec<String>,
    pub(super) deferred_answers: Vec<DeferredAnswer<'a>>,
    pub(super) declared_written_fields: BTreeSet<(String, String)>,
    pub(super) declared_payload_slots: BTreeSet<String>,
    pub(super) side: DeedSide,
}

/// Stage 2: emits refusal-only premises and closes enum domains; returns
/// `(refusals_complete, premise_retest)`.
pub(super) fn emit_refusal_premises(
    env: &mut DeedEnv,
    ix: &Index,
    t: &DeedTrace,
    st: &mut LoweredDeedState<'_>,
) -> (bool, BTreeSet<usize>) {
    let simple_premises = &st.simple_premises;
    let per_path_qs = &st.per_path_qs;
    let premises = &mut st.premises;
    let premise_labels = &mut st.premise_labels;
    let premise_keys = &mut st.premise_keys;
    let premise_retest_state = &mut st.premise_retest_state;
    let per_item_row_retest = &mut st.per_item_row_retest;
    let per_record_set_retest = &mut st.per_record_set_retest;
    let premise_gaps = &mut st.premise_gaps;
    let done = &st.done;
    let lowered_paths = &st.lowered_paths;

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
                    domain_seed.push(vec![translate_top_atom(env, &a.atom, i)]);
                }
            }
            term.push(translate_top_atom(env, &a.atom, a.answer));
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
        for ((_, writes), recs) in done.iter().zip(per_path_qs) {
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
            *premises = order.iter().map(|&i| premises[i].clone()).collect();
            *premise_labels = order.iter().map(|&i| premise_labels[i].clone()).collect();
            *premise_retest_state = order.iter().map(|&i| premise_retest_state[i]).collect();
            *per_item_row_retest = remap(per_item_row_retest);
            *per_record_set_retest = remap(per_record_set_retest);
            *premise_gaps = remap(premise_gaps);
        }
    }
    let refusals_complete = uncovered.is_empty();

    let premise_retest: BTreeSet<usize> = premise_retest_state
        .iter()
        .enumerate()
        .filter(|(_, &(ok, some))| ok && some)
        .map(|(i, _)| i)
        .collect();


    (refusals_complete, premise_retest)
}

/// Stage 3: translates deferred `PathModel::answered` values, aligns payload slots across paths,
/// and emits `WrittenDecl` + explicit kind-scoped gap premises.
pub(super) fn emit_answered_and_payloads(
    env: &mut DeedEnv,
    t: &DeedTrace,
    perm: PermId,
    st: &mut LoweredDeedState<'_>,
) {
    let payload_slots = &mut st.payload_slots;
    let declared_payload_slots = &mut st.declared_payload_slots;
    let deferred_answers = &mut st.deferred_answers;
    let lowered_paths = &mut st.lowered_paths;
    let side = &mut st.side;
    let declared_written_fields = &st.declared_written_fields;
    let done = &st.done;
    let premises = &mut st.premises;
    let premise_labels = &mut st.premise_labels;
    let premise_gaps = &mut st.premise_gaps;

    // the answer's values only the export states (`PathModel::answered`): values of the payload,
    // never questions (no claim, guard or re-check comes of them), in slots after every slot
    // stated, so no declared slot moves
    let slots: Vec<String> = payload_slots.clone();
    let declared_reads = !declared_payload_slots.is_empty();
    for (li, p, picks, pinned, written, resolved) in std::mem::take(deferred_answers) {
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
            let val = translate_top_val(env, &unit, &label);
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
            lp.payload.push(PayloadVal::Present(val.clone()));
            lp.payload_labeled.push((label, val));
        }
    }

    // Align payload slots across paths if any `PayloadDecl` is present.
    if !declared_payload_slots.is_empty() {
        for lp in lowered_paths.iter_mut() {
            lp.payload = payload_slots
                .iter()
                .map(|slot| {
                    lp.payload_labeled
                        .iter()
                        .find(|(l, _)| l == slot)
                        .map(|(_, v)| PayloadVal::Present(v.clone()))
                        // a slot this path does not give: absent, paired with its `holds` after the
                        // collapse (`write::pair_absent_slots`)
                        .unwrap_or(PayloadVal::Absent)
                })
                .collect();
            // the key as aligned it: its slots, its values, only where it declared one
            if declared_reads {
                lp.payload_key = slots
                    .iter()
                    .map(|slot| lp.payload_key_labeled.iter().find(|(l, _)| l == slot).map(|(_, v)| PayloadVal::Present(v.clone())).unwrap_or(PayloadVal::Absent))
                    .collect();
            }
        }
        for (pos, slot) in payload_slots.iter().enumerate() {
            if !declared_payload_slots.contains(slot) {
                continue;
            }
            for lp in lowered_paths.iter() {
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
        for (_, writes) in done {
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
                            let val = translate_val(env, &expr.clone().canon_old());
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
        env,
        t,
        lowered_paths,
        &side.payload,
        premises,
        premise_labels,
        premise_gaps,
    );


}

/// Stage 4: collapses paths into cases/writes, lowers protections/clauses, and runs the per-deed
/// IR post-pass pipeline.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_and_postpass_deed(
    mut env: DeedEnv,
    ix: &Index,
    dep: &Deployment,
    t: &DeedTrace,
    perm: PermId,
    deed_plan: Option<&crate::lockplan::DeedLockPlan>,
    retest_on: bool,
    refusals_complete: bool,
    premise_retest: BTreeSet<usize>,
    st: LoweredDeedState<'_>,
) -> Result<(Deed, DeedSide), Vec<String>> {
    let LoweredDeedState {
        done,
        per_path_qs,
        copied_values,
        premises,
        premise_labels,
        per_item_row_retest,
        per_record_set_retest,
        premise_gaps,
        all_questions,
        list_each_reads,
        lowered_paths,
        mut side,
        ..
    } = st;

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
    let (deed_writes, raw_deed_payload, deed_before, deed_owed, raw_cases, case_retest) =
        collapse_or_group_paths(lowered_paths, refusals_complete, &request_tags);
    let (deed_payload, cases, answer_holds) =
        write::pair_absent_slots(raw_deed_payload, raw_cases, &optional_atoms(&env));
    side.answer_holds = answer_holds;
    let opt = optional_atoms(&env);
    expand_answer_holds_payload(perm, &deed_payload, &cases, &side.answer_holds, &opt, &mut side.payload);

    // Collect non-claim protection facts; pessimistic claims are rendered from `CatalogLockPlan`.
    let mut rests = false;
    let mut uniq = false;
    let mut key_locked_reads = BTreeSet::new();
    let mut claimed_sels = BTreeSet::new();
    let mut fixed_held_sels = BTreeSet::new();
    let mut held_keyed_reads = BTreeSet::new();

    collect_question_protections(
        &mut env,
        ix,
        &done,
        deed_plan,
        &all_questions,
        &list_each_reads,
        &mut rests,
        &mut uniq,
        &mut key_locked_reads,
        &mut claimed_sels,
        &mut fixed_held_sels,
        &mut held_keyed_reads,
    );

    // A locked deed that copies a read into a declared written field (an accepted written-value gap)
    // claims no read-set validation where its by-key locks keep every keyed read it holds. Its
    // landing does not re-check the tolerated read (that question's verdict is `Accepted`), and a
    // read-set validation would say the keeper re-checks every record the deed read. The checker
    // then asks nothing of the declared field alone (Lean `writtenRouteOk`).
    let rests = rests && !{
        let by_key_lock = |rid: &ReadId| {
            env.read_meta.get(*rid as usize).is_some_and(|m| {
                m.by_key
                    && deed_plan.is_some_and(|plan| {
                        plan.locks.iter().any(|l| {
                            l.kind == m.kind
                                && l.granularity == crate::lockplan::Granularity::Key
                                && l.mode != crate::lockplan::LockMode::Intent
                                && l.exported == crate::lockplan::Exported::Claim
                        })
                    })
            })
        };
        let copies = ix.gaps.get(t.name).is_some_and(|g| g.iter().any(|a| a.written().is_some()));
        copies && !uniq && !held_keyed_reads.is_empty() && held_keyed_reads.iter().all(by_key_lock)
    };

    let mut deed = Deed {
        permission: perm,
        claimed: false,
        decides_in: env.decides_arena,
        protections: DeedProtections {
            pessimistic: Vec::new(),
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

    // Split an upsert at a key the deed read and locks into its present-update (`set at keyOf(r)`)
    // and absent-insert halves so the checker can credit the `set at keyOf(r)` half under the lock.
    split_upserts(&env, &mut deed, deed_plan);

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
        deed_plan,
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

    // Sync any reads registered during `collect_question_protections` / `emit_clauses_and_side`.
    deed.reads = env.reads.clone();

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
    // (`note_pin`): one read per value, pinned to the input; matching locks are repinned after
    // `plan_claims::render` populates `protections.pessimistic`.
    {
        side.lock_repins = pins_as_inputs(&mut deed, &mut env);
        env.reads = deed.reads.clone();
    }

    // (pass 3) reads keyed by an earlier read: `dependent` entries with their pins
    let staging = dependent::apply(&mut deed, &mut env);
    env.reads = deed.reads.clone();
    side.dependent = staging.made;
    side.not_dependent = staging.left;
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

    // Defer `value_reads::apply` to `build_whole` so it sees populated `protections.pessimistic`,
    // declared kind groupings, and `d.sagas`/`c.sagas`.
    side.read_meta = env.read_meta.clone();
    side.writing_conds = writing_conds;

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

/// Expands `side_payload` declarations to cover the appended `holds` slots produced by
/// `write::pair_absent_slots`, computing the base payload width from the maximum length across
/// both `deed_payload` and all `cases` (so case-only deeds with an empty `deed_payload` do not
/// collapse `n` to `0`).
fn expand_answer_holds_payload(
    perm: PermId,
    deed_payload: &[Val],
    cases: &[mithaq_ir::DeedCase],
    answer_holds: &[usize],
    opt: &guard::Optional,
    side_payload: &mut Vec<PayloadDecl>,
) {
    for pd in side_payload.iter_mut().filter(|pd| answer_holds.contains(&(pd.field as usize))) {
        pd.value = write::guarded_value(&pd.value, opt);
    }
    let max_len = std::iter::once(deed_payload.len())
        .chain(cases.iter().map(|c| c.payload.len()))
        .max()
        .unwrap_or(0);
    let n = max_len.saturating_sub(answer_holds.len());
    let mut extra = Vec::new();
    for pd in side_payload.iter().filter(|pd| pd.perm == perm) {
        let Some(rank) = answer_holds.iter().position(|s| *s == pd.field as usize) else { continue };
        let slot = n + rank;
        for v in std::iter::once(deed_payload.get(slot)).chain(cases.iter().map(|c| c.payload.get(slot))).flatten() {
            let d = PayloadDecl { perm, field: slot as i64, value: v.clone() };
            if !side_payload.contains(&d) && !extra.contains(&d) {
                extra.push(d);
            }
        }
    }
    side_payload.extend(extra);
    let fields: BTreeSet<i64> = side_payload.iter().filter(|pd| pd.perm == perm).map(|pd| pd.field).collect();
    let mut more = Vec::new();
    for f in fields {
        for v in std::iter::once(deed_payload.get(f as usize)).chain(cases.iter().map(|c| c.payload.get(f as usize))).flatten() {
            let d = PayloadDecl { perm, field: f, value: v.clone() };
            if !side_payload.contains(&d) && !more.contains(&d) {
                more.push(d);
            }
        }
    }
    side_payload.extend(more);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for R2-P1-8: when all branches live in `cases` (`deed_payload` is empty),
    /// the appended `holds` slot index must be computed from the max payload length across
    /// `deed_payload` and `cases`, NOT `deed_payload.len().saturating_sub(answer_holds.len())` (0).
    #[test]
    fn answer_holds_slot_uses_case_payload_length_when_deed_payload_empty() {
        let opt = BTreeSet::from([(0u64, 1i64)]);
        let fact = Val::Atom { a: mithaq_ir::Atom::Fact { read: 0, field: 1 } };
        let case0 = mithaq_ir::DeedCase {
            when: Pred::cmp(Val::input(0), mithaq_ir::CmpOp::Eq, Val::constant(1)),
            writes: vec![],
            payload: vec![
                Val::constant(10), // slot 0
                Val::Ite {
                    cond: Box::new(Pred::Holds { a: mithaq_ir::Atom::Fact { read: 0, field: 1 } }),
                    t: Box::new(fact.clone()),
                    f: Box::new(Val::constant(0)),
                }, // slot 1 (paired optional)
                Val::Holds { a: mithaq_ir::Atom::Fact { read: 0, field: 1 } }, // slot 2 (appended holds)
            ],
            before: None,
            owed: None,
            sagas: vec![],
            ends: None,
        };
        let mut side_payload = vec![PayloadDecl { perm: 1, field: 1, value: fact }];
        expand_answer_holds_payload(1, &[], &[case0], &[1], &opt, &mut side_payload);

        // Appended holds slot must be at index 2 (base width 2 + rank 0), NOT index 0!
        assert!(
            side_payload.iter().any(|pd| pd.field == 2
                && pd.value == Val::Holds { a: mithaq_ir::Atom::Fact { read: 0, field: 1 } }),
            "expected holds declaration at slot 2, got: {side_payload:#?}"
        );
        assert!(
            !side_payload.iter().any(|pd| pd.field == 0),
            "slot 0 must not be polluted by a zero-collapsed holds offset: {side_payload:#?}"
        );
    }
}

