//! Parent-version CAS clause emission and mark-rule lowering.

use std::collections::BTreeSet;

use mithaq::inspect::{kind_info, DeedTrace, Value};
use mithaq_ir::{
    Clause, Deed, FieldId, MarkRule, OptimisticCheck, OptimisticClause, Policy, Pred, ReadId,
    StructuralClause,
};

use crate::export::env::{DeedEnv, PARENT_VERSION_CODE, RAISES_CODE};
use crate::{Index, WKind};

use super::rewrites::pred_reads_fact;
use super::DeedSide;

pub(super) fn emit_parent_versions(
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

pub(super) fn emit_mark_rules(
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

