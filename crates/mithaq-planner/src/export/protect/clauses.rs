//! Clause & side-declaration emission (`emit_clauses_and_side`).

use std::collections::{BTreeMap, BTreeSet};

use mithaq::inspect::{kind_info, DeedTrace, PathModel, Step, W};
use mithaq_ir::{
    reads_of_pred, ArenaId, Clause, Deed, FieldId, KeepKind, KindId, Machine,
    OptimisticClause, PermId, Pred, ReadId, ReferenceDecl, Rest, RetestTarget,
    StructuralClause, UniqueFilter, UpdateMode, Val, Window, Write,
};

use crate::export::env::{
    DeedEnv, CLOCK_ARENA, FK_CODE, NOTES_CODE, OWED_KIND_NAME, POINTER_CODE, RETEST_CODE,
    UNIQUE_CODE,
};
use crate::export::expr::translate_val;
use crate::export::outside_versions;
use crate::{Deployment, Index, Need};

use super::rewrites::{
    pred_has_inline_query, rewrite_insert_field_val, val_contains_fact_or_keyof,
    val_contains_input,
};
use super::versions::{emit_mark_rules, emit_parent_versions};
use super::DeedSide;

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
            Val::ListFold { body, extra, .. } => inline(body) || extra.iter().any(inline),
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
    deed_plan: Option<&crate::lockplan::DeedLockPlan>,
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
        if keeper.offer.realizes.contains_key(&Need::ConditionalLanding) || outside_versions::versions_only(&keeper.offer) {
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
        let has_exclusive_claim = deed_plan.is_some_and(|plan| {
            plan.locks.iter().any(|l| {
                l.kind == src_kind
                    && l.mode == crate::lockplan::LockMode::Exclusive
                    && l.exported == crate::lockplan::Exported::Claim
            })
        });
        // without an exclusive claim: a deleted target's foreign key, or a followed one where the
        // deed locks the source kind in some mode (its selection's records are its own)
        let is_followed = followed.contains(&(src_kind.clone(), fk_field.clone(), dst_kind.clone()));
        let any_claim = deed_plan.is_some_and(|plan| {
            plan.locks.iter().any(|l| {
                l.kind == src_kind && l.exported == crate::lockplan::Exported::Claim
            })
        });
        let refs_on = (!is_followed && deletes_of.contains(&dst_kind)) || (is_followed && any_claim);
        if !has_exclusive_claim && !refs_on {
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
            let foreign_claimed_kinds: BTreeSet<KindId> = deed_plan
                .into_iter()
                .flat_map(|plan| plan.locks.iter())
                .filter(|l| {
                    l.arena != env.decides_arena_name
                        && l.mode == crate::lockplan::LockMode::Exclusive
                        && l.exported == crate::lockplan::Exported::Claim
                })
                .filter_map(|l| env.shared.kinds.get(&l.kind).copied())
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

