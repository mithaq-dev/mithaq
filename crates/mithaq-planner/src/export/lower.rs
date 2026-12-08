//! Front half of per-deed IR lowering: input/list/binder setup, planner question verdict
//! collection, and done-path lowering into [`LoweredPath`]s.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use mithaq::inspect::{DeedTrace, Outcome, PathModel, ReadRef, Value, W};
use mithaq_ir::{
    canonicalize_pred, Deed, KindId, PermId, Pred, Premise, Query, ReadSource, Val, Write,
};

use crate::export::collapse::{
    collect_each_asked_rec, collect_each_branches_rec, expr_has_unbound_elem,
    find_enclosing_each_sel, intern, sel_has_unbound_elem, LoweredPath,
};
use crate::export::env::{DeedEnv, SharedIds};
use crate::export::expr::{
    collect_atom_lists, elem_leaf, free_elem_depths_atom, translate_top_atom, translate_top_val,
};
use crate::export::lower_finish::{
    build_and_postpass_deed, emit_answered_and_payloads, emit_refusal_premises, DeferredAnswer,
    LoweredDeedState,
};
use crate::export::postpass::{answer_reads_nothing, note_pin, ReadIdCollector};
use crate::export::protect::{DeedSide, QuestionRecord};
use crate::export::write::{
    path_top_picks, split_conjuncts, translate_path_writes, ListEachRead, PayloadVal,
};
use crate::{inserted_kinds, kinds_read, path_questions, split_answers, Deployment, Index, Verdict};

/// A question about a loop's element or a list item (asked per item, inside `each`).
pub(super) fn atom_is_per_item(a: &mithaq::inspect::Atom) -> bool {
    let mut ds = BTreeSet::new();
    free_elem_depths_atom(a, &mut ds);
    let mut ls = BTreeSet::new();
    collect_atom_lists(a, &mut ls);
    !ds.is_empty() || !ls.is_empty()
}

pub(super) fn refusing_label(plain: &[mithaq::inspect::Asked]) -> Option<String> {
    plain.iter().rev().find_map(|a| {
        a.preconditions()
            .flatten()
            .filter(|l| !is_value_label(l) && !l.starts_with(mithaq::inspect::ANSWER))
            .last()
            .map(String::from)
    })
}

pub(super) fn is_value_label(l: &str) -> bool {
    l.starts_with("value of ") || l.starts_with(mithaq::inspect::SOURCE)
}



pub(super) fn export_deed_into(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    t: &DeedTrace,
    perm: PermId,
    deed_plan: Option<&crate::lockplan::DeedLockPlan>,
) -> Result<(Deed, DeedSide), Vec<String>> {
    export_deed_inner(shared, ix, dep, t, perm, deed_plan)
}

fn export_deed_inner(
    shared: &mut SharedIds,
    ix: &Index,
    dep: &Deployment,
    t: &DeedTrace,
    perm: PermId,
    deed_plan: Option<&crate::lockplan::DeedLockPlan>,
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
    let mut list_each_reads: Vec<ListEachRead> = Vec::new();
    let mut lowered_paths: Vec<LoweredPath> = Vec::with_capacity(done.len());
    let mut payload_slots: Vec<String> = Vec::new();
    // each path's `PathModel::answered`, translated after the loop, with the path's translation
    // context
    let mut deferred_answers: Vec<DeferredAnswer<'_>> = Vec::new();
    let mut declared_written_fields: BTreeSet<(String, String)> = BTreeSet::new();
    let mut declared_payload_slots: BTreeSet<String> = BTreeSet::new();
    let side = DeedSide::default();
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
            use mithaq_ir::Visit;
            let mut used = BTreeSet::new();
            let mut col = ReadIdCollector(&mut used);
            for w in &split.deciding {
                col.visit_write(w);
            }
            for b in &split.before {
                col.visit_before_msg(b);
            }
            for w in &split.owed {
                col.visit_write(w);
            }
            for (_, v) in &path_payload {
                col.visit_val(v);
            }
            for r in used {
                note_pin(&mut env, r);
            }
        }

        for (lbl, _) in &path_payload {
            if !payload_slots.contains(lbl) {
                payload_slots.push(lbl.clone());
            }
        }
        let pay_vals: Vec<PayloadVal> = path_payload.iter().map(|(_, v)| PayloadVal::Present(v.clone())).collect();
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


    let mut st = LoweredDeedState {
        done,
        per_path_qs,
        copied_values,
        simple_premises,
        premises,
        premise_labels,
        premise_keys,
        premise_retest_state,
        per_item_row_retest,
        per_record_set_retest,
        premise_gaps,
        all_questions,
        list_each_reads,
        lowered_paths,
        payload_slots,
        deferred_answers,
        declared_written_fields,
        declared_payload_slots,
        side,
    };

    let (refusals_complete, premise_retest) = emit_refusal_premises(&mut env, ix, t, &mut st);
    emit_answered_and_payloads(&mut env, t, perm, &mut st);
    build_and_postpass_deed(
        env,
        ix,
        dep,
        t,
        perm,
        deed_plan,
        retest_on,
        refusals_complete,
        premise_retest,
        st,
    )
}

pub(super) fn retest_way(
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

pub(super) fn collect_exists_query_kinds_pred(p: &Pred, out: &mut BTreeSet<KindId>) {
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

pub(super) fn collect_exists_query_kinds_query(q: &Query, out: &mut BTreeSet<KindId>) {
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


