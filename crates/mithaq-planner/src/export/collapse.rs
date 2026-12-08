//! Path collapsing, case grouping, sent-message splitting, complementary-path merging,
//! and unbound-element/each-branch helpers for per-deed IR lowering.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use mithaq::inspect::W;
use mithaq_ir::{BeforeMsg, DeedCase, Pred, Val, Write};

use crate::export::env::DeedEnv;
use crate::export::expr::is_tautology;
use crate::export::write::{
    are_complementary_preds, collapse_write_set, collect_variant_domains, dnf_to_pred,
    merge_payloads, simplify_dnf, split_conjuncts, PayloadVal,
};

/// Threshold above which combinatorial done paths sharing `(before, owed)` are factored into
/// `Write::When` + `Val::Ite`.
pub(super) const COLLAPSE_PATH_THRESHOLD: usize = 12;

#[derive(Clone, Debug)]
pub(super) struct LoweredPath {
    pub(super) conds: Vec<Pred>,
    pub(super) writes: Vec<Write>,
    pub(super) payload: Vec<PayloadVal>,
    pub(super) payload_labeled: Vec<(String, Val)>,
    /// the answer as stated it (without `PathModel::answered`): what paths group by, so stating
    /// every answer splits no case and changes no plan
    pub(super) payload_key: Vec<PayloadVal>,
    /// `payload_key` by label, as aligned when declared a slot
    pub(super) payload_key_labeled: Vec<(String, Val)>,
    pub(super) before: Vec<BeforeMsg>,
    pub(super) owed: Vec<Rc<Write>>,
    /// The outbox's messages, apart from `owed` while paths are grouped: a message sent on some
    /// paths only does not split a group (it is a `when` in its outbox).
    pub(super) sent: Vec<Rc<Write>>,
    pub(super) retest_cond: (bool, bool),
    pub(super) accepted_conds: Vec<(Pred, bool)>,
}

pub(super) fn collapse_or_group_paths(
    mut paths: Vec<LoweredPath>,
    refusals_complete: bool,
    request_tags: &BTreeSet<Val>,
) -> (
    Vec<Write>,
    Vec<PayloadVal>,
    Vec<BeforeMsg>,
    Vec<Write>,
    Vec<(DeedCase, Vec<PayloadVal>)>,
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
    let mut group_pay: Vec<Vec<(Vec<Pred>, Vec<PayloadVal>)>> = Vec::new();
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

        let mut collapsed_cases: Vec<(Pred, Vec<Write>, Vec<PayloadVal>, Vec<BeforeMsg>, Vec<Write>, bool)> =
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
            let pay_inputs: Vec<(Vec<Pred>, Vec<PayloadVal>)> = bucket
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
    let mut built_cases: Vec<(Pred, Vec<Write>, Vec<PayloadVal>, Vec<BeforeMsg>, Vec<Write>, bool)> =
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
    mut all: Vec<(Pred, Vec<Write>, Vec<PayloadVal>, Vec<BeforeMsg>, Vec<Write>, bool)>,
    refusals_complete: bool,
    request_tags: &BTreeSet<Val>,
) -> (
    Vec<Write>,
    Vec<PayloadVal>,
    Vec<BeforeMsg>,
    Vec<Write>,
    Vec<(DeedCase, Vec<PayloadVal>)>,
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
        cases.push((
            DeedCase {
                when,
                writes,
                payload: Vec::new(),
                before: case_before,
                owed: case_owed,
                sagas: Vec::new(),
                ends: None,
            },
            payload,
        ));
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
pub(super) fn intern(pool: &mut HashSet<Rc<Write>>, w: Write) -> Rc<Write> {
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

pub(super) fn collect_each_branches_rec(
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

pub(super) fn collect_each_asked_rec(ws: &[W]) -> BTreeSet<String> {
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

pub(super) fn expr_has_unbound_elem(e: &mithaq::inspect::Expr, env: &DeedEnv) -> bool {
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

pub(super) fn sel_has_unbound_elem(sel: &mithaq::inspect::SelRef, env: &DeedEnv) -> bool {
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

pub(super) fn expr_has_unbound_elem_except(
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

pub(super) fn find_enclosing_each_sel(ws: &[W], atom: &mithaq::inspect::Atom) -> Option<mithaq::inspect::SelRef> {
    for w in ws {
        if let mithaq::inspect::Write::Each { sel, .. } = &w.write {
            if atom.mentions_elem(sel.depth) {
                return Some(sel.clone());
            }
        }
    }
    None
}
