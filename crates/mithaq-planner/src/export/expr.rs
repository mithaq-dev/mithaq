//! The expression, predicate and query translator for `mithaq-ir 1.0`.
//!
//! One compositional
//! translator over lexical de Bruijn binders (`Atom::Slot`), inline scoped
//! `Query` (`Scan | Limit | Filter`), `Pred::Follow`, `Pred::Found` over a query,
//! `Val::OpaqueFold`, `Pred::Every`, and `Val::ListFold`.

use std::collections::BTreeSet;

use mithaq_ir::{
    canonicalize_pred, AggregateOp, Atom, BinOp, CmpOp, OrderSpec, OrderStatisticOp, Pred, Query, ReadId, ReadKind, ReadSource, Val,
};
use mithaq::inspect::{kind_info, AggOp, Expr, Lit, SelRef, Src, Value};

use crate::export::env::{canon_key_exprs, Binder, DeedEnv};

pub fn map_bin_op(op: mithaq::inspect::BinOp) -> BinOp {
    match op {
        mithaq::inspect::BinOp::Add => BinOp::Add,
        mithaq::inspect::BinOp::Sub => BinOp::Sub,
        mithaq::inspect::BinOp::Mul => BinOp::Mul,
        mithaq::inspect::BinOp::Div => BinOp::Div,
        mithaq::inspect::BinOp::Min => BinOp::Min,
        mithaq::inspect::BinOp::Max => BinOp::Max,
    }
}

pub fn map_cmp_op(op: mithaq::inspect::CmpOp, holds: bool) -> CmpOp {
    let base = match op {
        mithaq::inspect::CmpOp::Eq => CmpOp::Eq,
        mithaq::inspect::CmpOp::Ne => CmpOp::Ne,
        mithaq::inspect::CmpOp::Lt => CmpOp::Lt,
        mithaq::inspect::CmpOp::Le => CmpOp::Le,
        mithaq::inspect::CmpOp::Gt => CmpOp::Gt,
        mithaq::inspect::CmpOp::Ge => CmpOp::Ge,
    };
    if holds {
        base
    } else {
        negate_cmp(base)
    }
}

pub fn negate_cmp(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
    }
}

pub fn flip_cmp(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        other => other,
    }
}

pub fn translate_value(env: &mut DeedEnv, v: &Value) -> Val {
    match v {
        Value::Null => Val::constant(0),
        Value::Bool(b) => Val::constant(i64::from(*b)),
        Value::Int(n) => Val::constant(*n),
        Value::Text(s) => Val::constant(env.shared.text_id(s)),
        Value::List(items) => {
            if items.is_empty() {
                Val::constant(0)
            } else {
                let args = items.iter().map(|x| translate_value(env, x)).collect();
                Val::Apply {
                    fn_id: env.shared.fn_id("list_lit"),
                    args,
                }
            }
        }
    }
}

/// The kind's key columns, each with the expression the write gives it (a column the write omits is
/// `NULL`); the write's own key when the kind declares none.
fn key_pairs(kind: &str, key: &[(String, Expr)]) -> Vec<(String, Expr)> {
    if let Some(info) = kind_info(kind) {
        if !info.key.is_empty() {
            return info
                .key
                .iter()
                .map(|c| {
                    (
                        (*c).to_string(),
                        key.iter()
                            .find(|(f, _)| f == c)
                            .map(|(_, e)| e.clone())
                            .unwrap_or(Expr::Lit(Value::Null)),
                    )
                })
                .collect();
        }
    }
    key.to_vec()
}

/// Packs a single-column or composite primary key into one deterministic `Val`.
pub fn translate_key(env: &mut DeedEnv, kind: &str, key: &[(String, Expr)]) -> Val {
    let vals: Vec<Val> = key_pairs(kind, key).iter().map(|(_, e)| translate_val(env, e)).collect();
    pack_key_vals(&vals)
}

pub fn translate_key_from_fields(env: &mut DeedEnv, kind: &str, fields: &[(String, Expr)]) -> Val {
    let ordered: Vec<Expr> = if let Some(info) = kind_info(kind) {
        info.key
            .iter()
            .map(|c| {
                fields
                    .iter()
                    .find(|(f, _)| f == c)
                    .map(|(_, e)| e.clone())
                    .unwrap_or(Expr::Lit(Value::Null))
            })
            .collect()
    } else {
        fields.first().map(|(_, e)| vec![e.clone()]).unwrap_or_default()
    };
    pack_key_exprs(env, &ordered)
}

fn pack_key_exprs(env: &mut DeedEnv, exprs: &[Expr]) -> Val {
    let vals: Vec<Val> = exprs.iter().map(|e| translate_val(env, e)).collect();
    pack_key_vals(&vals)
}

/// The fold the packed key is: `((k₁ pair k₂) pair k₃)`; one part is itself, none is `0`.
fn pack_key_vals(vals: &[Val]) -> Val {
    match vals {
        [] => Val::constant(0),
        [one] => one.clone(),
        many => {
            let mut acc = many[0].clone();
            for v in &many[1..] {
                acc = Val::bin(BinOp::Pair, acc, v.clone());
            }
            acc
        }
    }
}

/// `v` with `Atom::Old` written as the scanned row's field `f`: a `whereOp` set's value is
/// evaluated over the row its scan selects (`Meaning/Write.lean` `setWhere` pushes the row; there
/// is no `Old` binding), and under a scan pinned to the record's whole key that row is the record
/// `Old` names, so `Old` of the field set is `slot 0 f`.
pub fn old_as_slot(v: &Val, f: mithaq_ir::FieldId) -> Val {
    match v {
        Val::Atom { a: Atom::Old } => Val::slot(0, f),
        Val::Bin { op, l, r } => Val::Bin {
            op: *op,
            l: Box::new(old_as_slot(l, f)),
            r: Box::new(old_as_slot(r, f)),
        },
        Val::Ite { cond, t, f: fe } => Val::Ite {
            cond: Box::new(old_as_slot_pred(cond, f)),
            t: Box::new(old_as_slot(t, f)),
            f: Box::new(old_as_slot(fe, f)),
        },
        Val::Apply { fn_id, args } => Val::Apply {
            fn_id: *fn_id,
            args: args.iter().map(|a| old_as_slot(a, f)).collect(),
        },
        Val::InList { v, list } => Val::InList {
            v: Box::new(old_as_slot(v, f)),
            list: list.clone(),
        },
        Val::OpaqueFold { fn_id, sources, args, fields } => Val::OpaqueFold {
            fn_id: *fn_id,
            sources: sources.clone(),
            args: args.iter().map(|a| old_as_slot(a, f)).collect(),
            fields: fields.clone(),
        },
        Val::Among { source, v } => Val::Among {
            source: source.clone(),
            v: Box::new(old_as_slot(v, f)),
        },
        Val::ListFold { list, joins, body, summary, extra } => Val::ListFold {
            list: list.clone(),
            joins: joins.clone(),
            body: Box::new(old_as_slot(body, f)),
            summary: *summary,
            extra: extra.iter().map(|x| old_as_slot(x, f)).collect(),
        },
        // the remaining variants hold no `Val`
        _ => v.clone(),
    }
}

fn old_as_slot_pred(p: &Pred, f: mithaq_ir::FieldId) -> Pred {
    match p {
        Pred::Cmp { l, op, r } => Pred::Cmp {
            l: Box::new(old_as_slot(l, f)),
            op: *op,
            r: Box::new(old_as_slot(r, f)),
        },
        Pred::Holds { a } => Pred::Holds { a: a.clone() },
        Pred::Not { p: q } => Pred::Not {
            p: Box::new(old_as_slot_pred(q, f)),
        },
        Pred::And { ps } => Pred::And {
            ps: ps.iter().map(|q| old_as_slot_pred(q, f)).collect(),
        },
        Pred::Or { ps } => Pred::Or {
            ps: ps.iter().map(|q| old_as_slot_pred(q, f)).collect(),
        },
        _ => p.clone(),
    }
}

/// Returns true if `e` reads any selection (`Agg` or `Pick`). A hatch taking both selections and
/// list stand-ins is a whole-call fold, NOT a per-item expression.
pub fn expr_reads_sel(e: &Expr) -> bool {
    let mut ls = Vec::new();
    e.leaves(&mut ls);
    ls.iter()
        .any(|l| matches!(l, Expr::Agg { .. } | Expr::Field { src: Src::Aggregate { .. }, .. }))
}

/// Unwraps any `within` chain and clears `limit`/`order` to recover the base selection
/// that the kit's key lock guards (matches `form.rs::whole`).
pub fn whole_sel(sel: &SelRef) -> SelRef {
    let mut w = sel.clone();
    while let Some(inner) = w.within {
        w = *inner;
    }
    w.limit = None;
    w.order = Vec::new();
    w
}

/// Returns true if `e` reads a `Src::Elem` record leaf directly or inside a keyed lookup's key
/// (not through a nested `Src::Aggregate`'s own selection; matches `form.rs::elem_leaf`).
pub fn elem_leaf(e: &Expr) -> bool {
    let mut ls = Vec::new();
    e.leaves(&mut ls);
    ls.iter().any(|l| match l {
        Expr::Field {
            src: Src::Elem { .. },
            ..
        } => true,
        Expr::Field {
            src: Src::Rec { key, .. },
            ..
        } => key.iter().any(|(_, k)| elem_leaf(k)),
        _ => false,
    })
}

/// Collects free `Src::Elem` binder depths referenced anywhere in `e`.
pub fn free_elem_depths_expr(e: &Expr, out: &mut BTreeSet<u32>) {
    match e {
        Expr::Field {
            src: Src::Elem { depth, .. },
            ..
        } => {
            out.insert(*depth);
        }
        Expr::Field {
            src: Src::Rec { key, .. },
            ..
        } => {
            for (_, k) in key {
                free_elem_depths_expr(k, out);
            }
        }
        Expr::Field {
            src: Src::Aggregate { sel, .. },
            ..
        }
        | Expr::Agg { sel, .. } => free_elem_depths_sel(sel, out),
        Expr::Bin { l, r, .. } => {
            free_elem_depths_expr(l, out);
            free_elem_depths_expr(r, out);
        }
        Expr::If { test, then, els } => {
            free_elem_depths_atom(test, out);
            free_elem_depths_expr(then, out);
            free_elem_depths_expr(els, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                free_elem_depths_expr(a, out);
            }
        }
        Expr::Lit(_) | Expr::Input(_) | Expr::Old => {}
    }
}

pub fn free_elem_depths_atom(a: &mithaq::inspect::Atom, out: &mut BTreeSet<u32>) {
    match a {
        mithaq::inspect::Atom::NonEmpty(sel) => free_elem_depths_sel(sel, out),
        mithaq::inspect::Atom::Exists { key, .. } => {
            for (_, k) in key {
                free_elem_depths_expr(k, out);
            }
        }
        other => {
            for e in other.exprs() {
                free_elem_depths_expr(e, out);
            }
        }
    }
}

pub fn free_elem_depths_sel(sel: &SelRef, out: &mut BTreeSet<u32>) {
    let mut inner = BTreeSet::new();
    for alt in &sel.pred {
        for l in alt {
            free_elem_depths_atom(&l.atom, &mut inner);
        }
    }
    if let Some(w) = &sel.within {
        free_elem_depths_sel(w, &mut inner);
    }
    if let Some(lim) = &sel.limit {
        free_elem_depths_expr(lim, &mut inner);
    }
    inner.remove(&sel.depth);
    out.extend(inner);
}

/// Returns `Some(key_exprs)` if `sel` selects by every primary key column of `sel.kind`
/// with non-literal equalities and no other filter/limit/within (matches `form.rs::sel_spec` `keyed`).
pub fn sel_by_key_exprs(sel: &SelRef) -> Option<Vec<(String, Expr)>> {
    if sel.within.is_some() || sel.limit.is_some() || sel.pred.len() != 1 {
        return None;
    }
    let info = kind_info(&sel.kind)?;
    if info.key.is_empty() {
        return None;
    }
    let is_elem = |e: &Expr| {
        matches!(e, Expr::Field { src: Src::Elem { depth, .. }, .. } if *depth == sel.depth)
    };
    let elem_field = |e: &Expr| match e {
        Expr::Field { field, .. } if is_elem(e) => Some(field.clone()),
        _ => None,
    };
    let mut eqs: Vec<(String, Expr)> = Vec::new();
    for lit in &sel.pred[0] {
        let (mithaq::inspect::Atom::Cmp { l, op: mithaq::inspect::CmpOp::Eq, r }, 0) = (&lit.atom, lit.answer) else {
            return None;
        };
        let (f, other) = match (elem_field(l), elem_field(r)) {
            (Some(f), None) => (f, r),
            (None, Some(f)) => (f, l),
            _ => return None,
        };
        if other.mentions_elem(sel.depth) || matches!(other, Expr::Lit(_)) {
            return None;
        }
        eqs.push((f, other.clone()));
    }
    let eqn: BTreeSet<&str> = eqs.iter().map(|(f, _)| f.as_str()).collect();
    let key_set: BTreeSet<&str> = info.key.iter().copied().collect();
    (eqn == key_set).then_some(eqs)
}

/// Collects all call-list names referenced via `list[*]` / `list[*].field` in `e`
/// (never treating the whole-list operand of `Atom::In` or a whole-call selection fold as a stand-in item).
pub fn collect_expr_lists(e: &Expr, out: &mut BTreeSet<String>) {
    match e {
        Expr::Input(name) => {
            if let Some((list, _)) = DeedEnv::split_list_input(name) {
                out.insert(list.to_string());
            }
        }
        Expr::Field { src, .. } => match src {
            Src::Rec { key, .. } => {
                for (_, k) in key {
                    collect_expr_lists(k, out);
                }
            }
            Src::Aggregate { sel, .. } => collect_sel_lists(sel, out),
            Src::Elem { .. } => {}
        },
        Expr::Agg { sel, .. } => collect_sel_lists(sel, out),
        Expr::Bin { l, r, .. } => {
            collect_expr_lists(l, out);
            collect_expr_lists(r, out);
        }
        Expr::Call { args, .. } => {
            if !args.iter().any(expr_reads_sel) {
                for a in args {
                    collect_expr_lists(a, out);
                }
            }
        }
        Expr::If { test, then, els } => {
            collect_atom_lists(test, out);
            collect_expr_lists(then, out);
            collect_expr_lists(els, out);
        }
        Expr::Lit(_) | Expr::Old => {}
    }
}

pub fn collect_atom_lists(a: &mithaq::inspect::Atom, out: &mut BTreeSet<String>) {
    match a {
        mithaq::inspect::Atom::NonEmpty(sel) => collect_sel_lists(sel, out),
        mithaq::inspect::Atom::In { e, .. } => collect_expr_lists(e, out),
        other => {
            for e in other.exprs() {
                collect_expr_lists(e, out);
            }
        }
    }
}

pub fn collect_sel_lists(sel: &SelRef, out: &mut BTreeSet<String>) {
    if let Some(w) = &sel.within {
        collect_sel_lists(w, out);
    }
    if let Some(lim) = &sel.limit {
        collect_expr_lists(lim, out);
    }
    for lit in sel.pred.iter().flatten() {
        collect_atom_lists(&lit.atom, out);
    }
}

/// Translates a top-level value expression (e.g. a payload field). If it mentions a single
/// unbound call list via `list[*]`, wraps it cleanly in `Val::ListFold`.
pub fn translate_top_val(env: &mut DeedEnv, e: &Expr, label: &str) -> Val {
    let mut lists = BTreeSet::new();
    collect_expr_lists(e, &mut lists);
    let unbound: Vec<String> = lists
        .into_iter()
        .filter(|l| env.lookup_list_depth(l).is_none())
        .collect();
    if unbound.len() == 1 {
        let list_name = &unbound[0];
        let spec = env.list_spec(list_name);
        env.push_binder(Binder::ListItem {
            list: list_name.clone(),
        });
        let body = translate_val(env, e);
        env.pop_binder();
        let summary = Some(env.shared.fn_id(&format!("list_fold:{label}")));
        Val::ListFold { extra: Vec::new(),
            list: spec,
            joins: Vec::new(),
            body: Box::new(body),
            summary,
        }
    } else {
        translate_val(env, e)
    }
}

/// Translates a top-level atom (e.g. a premise or case condition). If it mentions a single
/// unbound call list via `list[*]`, wraps it cleanly in `Pred::Every { items: Items::List }`.
pub fn translate_top_atom(env: &mut DeedEnv, a: &mithaq::inspect::Atom, answer: usize) -> Pred {
    let mut lists = BTreeSet::new();
    collect_atom_lists(a, &mut lists);
    let unbound: Vec<String> = lists
        .into_iter()
        .filter(|l| env.lookup_list_depth(l).is_none())
        .collect();
    if unbound.len() == 1 {
        let list_name = &unbound[0];
        let spec = env.list_spec(list_name);
        env.push_binder(Binder::ListItem {
            list: list_name.clone(),
        });
        let body = translate_atom(env, a, answer);
        env.pop_binder();
        canonicalize_pred(Pred::Every {
            items: mithaq_ir::Items::List { l: spec },
            joins: Vec::new(),
            body: Box::new(body),
        })
    } else {
        canonicalize_pred(translate_atom(env, a, answer))
    }
}

/// Translates any `mithaq::inspect::Expr` into `mithaq_ir::Val` under the active lexical binder stack.
pub fn translate_val(env: &mut DeedEnv, e: &Expr) -> Val {
    match e {
        Expr::Lit(v) => translate_value(env, v),
        Expr::Old => {
            if env.allow_old {
                Val::old()
            } else {
                Val::constant(0)
            }
        }
        Expr::Input(name) => {
            if let Some((list, part)) = DeedEnv::split_list_input(name) {
                if let Some(depth) = env.lookup_list_depth(list) {
                    let part_id = env.list_part(list, part);
                    return Val::slot(depth, part_id);
                }
                // `list[*].part` outside a binder: the whole column, the list of every
                // item's part (as the Rust passes it), not a scalar input no call fills
                return whole_list(env, list, part);
            }
            if env.call_lists.contains(name.as_str()) {
                return whole_list(env, name, "");
            }
            Val::input(env.input_id(name))
        }
        Expr::Field { src, field, .. } => translate_field_val(env, src, field),
        Expr::Agg { sel, op, field, .. } => translate_agg_val(env, sel, *op, field.as_deref()),
        Expr::Bin { op, l, r } => {
            let lv = translate_val(env, l);
            let rv = translate_val(env, r);
            Val::bin(map_bin_op(*op), lv, rv)
        }
        Expr::Call { name, args, .. } => translate_call_val(env, name, args),
        Expr::If { test, then, els } => {
            let cond = translate_atom(env, test, 0);
            let t = translate_val(env, then);
            let f = translate_val(env, els);
            Val::Ite {
                cond: Box::new(cond),
                t: Box::new(t),
                f: Box::new(f),
            }
        }
    }
}

/// A call list (or one part of its items) as one value: the list of its items' values,
/// in order (`listFold` with no summary).
fn whole_list(env: &mut DeedEnv, list: &str, part: &str) -> Val {
    let spec = env.list_spec(list);
    let part_id = env.list_part(list, part);
    Val::ListFold { extra: Vec::new(),
        list: spec,
        joins: Vec::new(),
        body: Box::new(Val::slot(0, part_id)),
        summary: None,
    }
}

fn translate_field_val(env: &mut DeedEnv, src: &Src, field: &str) -> Val {
    match src {
        Src::Elem { kind, depth } => {
            let _ = env.shared.kind_id(kind);
            if let Some(d) = env.lookup_elem_depth(kind, *depth) {
                let fid = env.field_id_or_0(kind, field);
                return Val::slot(d, fid);
            }
            // `rows()` stand-in outside `Write::Each`: lower to an OpaqueFold over the selection.
            if let Some(sel) = env.stand_ins.get(&(kind.clone(), *depth)).cloned() {
                let source = translate_sel_source(env, &sel);
                let fn_id = env.shared.fn_id(&format!("rows_field:{kind}.{field}"));
                // the stand-in reads this one field of each row
                let fid_of_stand_in = env.field_id_or_0(kind, field);
                return Val::OpaqueFold {
                    fn_id,
                    sources: vec![source],
                    args: Vec::new(),
                    fields: Some(vec![fid_of_stand_in]).filter(|_| true),
                };
            }
            Val::input(env.input_id(&format!("elem:{kind}:{depth}:{field}")))
        }
        Src::Rec { kind, key } => {
            let kid = env.shared.kind_id(kind);
            let kc = canon_key_exprs(key);
            if let Some(d) = env.lookup_follow_depth(kind, &kc) {
                let fid = env.field_id_or_0(kind, field);
                return Val::slot(d, fid);
            }
            if key.iter().any(|(_, e)| env.expr_mentions_active_binder(e)) {
                // Correlated keyed lookup inside a `Val`: inline scoped `Query::Scan` + `orderStatistic` first.
                let q = build_correlated_key_query(env, kind, kid, key);
                let fid = env.field_id_or_0(kind, field);
                return Val::OrderStatistic {
                    source: ReadSource::Query { q: Box::new(q) },
                    op: OrderStatisticOp::first(),
                    field: Some(fid),
                };
            }
            let key_val = translate_key(env, kind, key);
            let rid = env.register_key_read(kind, key_val);
            if kind_info(kind).is_some_and(|i| i.key == [field]) {
                Val::key_of(rid)
            } else {
                let fid = env.field_id_or_0(kind, field);
                Val::fact(rid, fid)
            }
        }
        Src::Aggregate { sel, order } => {
            let fid = env.field_id_or_0(&sel.kind, field);
            // (B4) the last, in the order turned, of the first `m` in one order: the `m`-th of
            // those `m` (`orderStatistic(r, nth(m - 1))` over the read of the first `m`)
            if let (Some((ord_field, desc)), [(f, d)], Some(Expr::Lit(mithaq::inspect::Value::Int(m))), None) = (order, &sel.order[..], &sel.limit, &sel.within) {
                if f == ord_field && d != desc && *m > 0 {
                    let source = translate_sel_source(env, sel);
                    return Val::OrderStatistic { source, op: OrderStatisticOp::Nth { index: Box::new(Val::constant(m - 1)) }, field: Some(fid) };
                }
            }
            if let Some((ord_field, desc)) = order {
                let ord_fid = env.field_id_or_0(&sel.kind, ord_field);
                let base_q = translate_sel_query(env, sel);
                let lim_q = Query::limit(
                    base_q,
                    vec![OrderSpec {
                        field: ord_fid,
                        desc: *desc,
                    }],
                    Val::constant(1),
                );
                let source = sel_query_to_source(env, sel, lim_q);
                Val::OrderStatistic {
                    source,
                    op: OrderStatisticOp::Nth {
                        index: Box::new(Val::constant(0)),
                    },
                    field: Some(fid),
                }
            } else {
                let source = translate_sel_source(env, sel);
                Val::OrderStatistic {
                    source,
                    op: OrderStatisticOp::first(),
                    field: Some(fid),
                }
            }
        }
    }
}

fn build_correlated_key_query(
    env: &mut DeedEnv,
    kind: &str,
    kid: mithaq_ir::KindId,
    key: &[(String, Expr)],
) -> Query {
    // Evaluate key expressions in the outer scope, then shift slot depths by +1 inside Scan.when.
    let key_vals: Vec<(mithaq_ir::FieldId, Val)> = key
        .iter()
        .map(|(col, expr)| {
            let fid = env.field_id_or_0(kind, col);
            let v = translate_val(env, expr);
            (fid, shift_val_slots(v, 1))
        })
        .collect();
    let conds: Vec<Pred> = key_vals
        .into_iter()
        .map(|(fid, v)| Pred::cmp(Val::slot(0, fid), CmpOp::Eq, v))
        .collect();
    let when = if conds.is_empty() {
        None
    } else {
        Some(canonicalize_pred(Pred::and(conds)))
    };
    Query::scan(kid, when)
}

fn translate_agg_val(
    env: &mut DeedEnv,
    sel: &SelRef,
    op: AggOp,
    field: Option<&str>,
) -> Val {
    match op {
        AggOp::Count => {
            if let Some(fname) = field {
                if let Some(mithaq::inspect::Fig::CountWhere { depth, alts }) = mithaq::inspect::fig(fname) {
                    let base_q = translate_sel_query(env, sel);
                    env.push_binder(Binder::Elem {
                        kind: sel.kind.clone(),
                        kit_depth: depth,
                    });
                    let pred = translate_dnf(env, &alts);
                    env.pop_binder();
                    let filtered_q = Query::filter(base_q, pred);
                    let source = sel_query_to_source(env, sel, filtered_q);
                    return Val::Aggregate {
                        source,
                        op: AggregateOp::Count,
                        field: None,
                    };
                }
            }
            let source = translate_sel_source(env, sel);
            Val::Aggregate {
                source,
                op: AggregateOp::Count,
                field: None,
            }
        }
        AggOp::Sum => {
            if let Some(fname) = field {
                if let Some(mithaq::inspect::Fig::SumOf { depth, expr }) = mithaq::inspect::fig(fname) {
                    let source = translate_sel_source(env, sel);
                    env.push_binder(Binder::Elem {
                        kind: sel.kind.clone(),
                        kit_depth: depth,
                    });
                    let body = translate_val(env, &expr);
                    env.pop_binder();
                    return Val::Aggregate {
                        source,
                        op: AggregateOp::SumJoined {
                            joins: Vec::new(),
                            body: Box::new(body),
                        },
                        field: None,
                    };
                }
            }
            let source = translate_sel_source(env, sel);
            let fid = field
                .map(|f| env.field_id_or_0(&sel.kind, f))
                .unwrap_or(0);
            Val::Aggregate {
                source,
                op: AggregateOp::Sum { field: fid },
                field: None,
            }
        }
        AggOp::Max => {
            let source = translate_sel_source(env, sel);
            let fid = field
                .map(|f| env.field_id_or_0(&sel.kind, f))
                .unwrap_or(0);
            Val::Aggregate {
                source,
                op: AggregateOp::Max { field: fid },
                field: None,
            }
        }
        AggOp::Min => {
            let source = translate_sel_source(env, sel);
            let fid = field
                .map(|f| env.field_id_or_0(&sel.kind, f))
                .unwrap_or(0);
            Val::Aggregate {
                source,
                op: AggregateOp::Min { field: fid },
                field: None,
            }
        }
        AggOp::Records | AggOp::Keys => {
            let source = translate_sel_source(env, sel);
            let tag = if op == AggOp::Records { "rows" } else { "keys" };
            let fn_id = env.shared.fn_id(&format!("agg:{tag}:{}", sel.kind));
            Val::OpaqueFold {
                fn_id,
                sources: vec![source],
                args: Vec::new(),
                // keys: none of the fields; rows: the whole record
                fields: (op == AggOp::Keys).then(Vec::new),
            }
        }
    }
}

fn translate_call_val(env: &mut DeedEnv, name: &str, args: &[Expr]) -> Val {
    // `list.len()` lowers directly to `ListSpec.count`.
    if name == "len" {
        if let [Expr::Input(list_name)] = args {
            let spec = env.list_spec(list_name);
            return Val::input(spec.count);
        }
    }

    let mut sources = Vec::new();
    let mut val_args = Vec::new();
    // (IR) the fields the hatch is handed from each row: a `Sel::fold` part names the fields its
    // closure reads (`mithaq` `Folded::fold`, `Agg.field = "a,b"`; the runtime hands the closure
    // only those, `mithaq::world::fold_view`), `keys` none; a whole `rows` part (an `opaque` hatch
    // handed `rows_value`) the whole record, so the fold declares no list
    let mut fold_fields: Option<std::collections::BTreeSet<mithaq_ir::FieldId>> = Some(Default::default());
    for arg in args {
        if let Expr::Agg {
            sel,
            op: op @ (AggOp::Records | AggOp::Keys),
            field,
            ..
        } = arg
        {
            match (op, field) {
                (AggOp::Keys, _) => {}
                (_, Some(fs)) => {
                    if let Some(acc) = fold_fields.as_mut() {
                        for f in fs.split(',').filter(|f| !f.is_empty()) {
                            acc.insert(env.field_id_or_0(&sel.kind, f));
                        }
                    }
                }
                _ => fold_fields = None,
            }
            sources.push(translate_sel_source(env, sel));
        } else {
            val_args.push(translate_val(env, arg));
        }
    }

    let fn_id = env.shared.fn_id(name);
    let fold_fields = fold_fields.map(|s| s.into_iter().collect::<Vec<_>>()).filter(|_| true);
    if !sources.is_empty() {
        Val::OpaqueFold {
            fn_id,
            sources,
            args: val_args,
            fields: fold_fields,
        }
    } else {
        Val::Apply {
            fn_id,
            args: val_args,
        }
    }
}

/// Translates `mithaq::inspect::SelRef` into a composable 3-constructor `mithaq_ir::Query` (`Scan | Limit | Filter`).
pub fn translate_sel_query(env: &mut DeedEnv, sel: &SelRef) -> Query {
    let kid = env.shared.kind_id(&sel.kind);
    let mut q = if let Some(inner_sel) = &sel.within {
        let inner_q = translate_sel_query(env, inner_sel);
        env.push_binder(Binder::Elem {
            kind: sel.kind.clone(),
            kit_depth: sel.depth,
        });
        let pred = translate_dnf(env, &sel.pred);
        env.pop_binder();
        if is_tautology(&pred) {
            inner_q
        } else {
            Query::filter(inner_q, pred)
        }
    } else {
        env.push_binder(Binder::Elem {
            kind: sel.kind.clone(),
            kit_depth: sel.depth,
        });
        let pred = translate_dnf(env, &sel.pred);
        env.pop_binder();
        let when = if is_tautology(&pred) {
            None
        } else {
            Some(pred)
        };
        Query::scan(kid, when)
    };

    if let Some(lim_expr) = &sel.limit {
        let n = translate_val(env, lim_expr);
        let order: Vec<OrderSpec> = sel
            .order
            .iter()
            .map(|(f, desc)| OrderSpec {
                field: env.field_id_or_0(&sel.kind, f),
                desc: *desc,
            })
            .collect();
        q = Query::limit(q, order, n);
    }
    q
}

/// Translates a `SelRef` into either `ReadSource::Top` (if uncorrelated with active binders)
/// or inline `ReadSource::Query` (if correlated with an enclosing binder).
pub fn translate_sel_source(env: &mut DeedEnv, sel: &SelRef) -> ReadSource {
    let q = translate_sel_query(env, sel);
    sel_query_to_source(env, sel, q)
}

/// Registers an uncorrelated `SelRef` as a top-level `Read` and returns its `ReadId`,
/// or `None` if `sel` mentions an active binder.
pub fn register_top_sel(env: &mut DeedEnv, sel: &SelRef) -> Option<ReadId> {
    if env.sel_mentions_active_binder(sel) {
        return None;
    }
    let q = translate_sel_query(env, sel);
    let eqs = extract_sel_eqs(env, sel);
    Some(env.register_sel_read(&sel.kind, q, Some(sel.clone()), eqs))
}

fn sel_query_to_source(env: &mut DeedEnv, sel: &SelRef, q: Query) -> ReadSource {
    if env.sel_mentions_active_binder(sel) || query_has_free_slots(&q, 0) {
        ReadSource::Query { q: Box::new(q) }
    } else {
        let eqs = extract_sel_eqs(env, sel);
        let rid = env.register_sel_read(&sel.kind, q, Some(sel.clone()), eqs);
        ReadSource::Top { read: rid }
    }
}

/// Extracts top-level equality `(field_name, Val)` pairs pinned across all alternatives of `sel.base()`.
pub fn extract_sel_eqs(env: &mut DeedEnv, sel: &SelRef) -> Vec<(String, Val)> {
    let base = sel.base();
    let eq_names = crate::eq_fields(base);
    if eq_names.is_empty() {
        return Vec::new();
    }
    let Some(first_alt) = base.pred.first() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for field_name in eq_names {
        for lit in first_alt {
            match (&lit.atom, lit.answer) {
                (mithaq::inspect::Atom::Cmp { l, op: mithaq::inspect::CmpOp::Eq, r }, 0) => {
                    for (elem_side, val_side) in [(l, r), (r, l)] {
                        if let Expr::Field {
                            src: Src::Elem { depth, .. },
                            field,
                            ..
                        } = elem_side
                        {
                            if *depth == base.depth
                                && field == &field_name
                                && !val_side.mentions_elem(base.depth)
                            {
                                let v = translate_val(env, val_side);
                                if !out.iter().any(|(f, _)| f == &field_name) {
                                    out.push((field_name.clone(), v));
                                }
                            }
                        }
                    }
                }
                (
                    mithaq::inspect::Atom::Variant {
                        e:
                            Expr::Field {
                                src: Src::Elem { depth, .. },
                                field,
                                ..
                            },
                        of,
                    },
                    ans,
                ) if *depth == base.depth && field == &field_name => {
                    if let Some(txt) = of.get(ans) {
                        let v = Val::constant(env.shared.text_id(txt));
                        if !out.iter().any(|(f, _)| f == &field_name) {
                            out.push((field_name.clone(), v));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Translates a `mithaq` DNF predicate (`Vec<Vec<Lit>>`) into a canonical `Pred`.
pub fn translate_dnf(env: &mut DeedEnv, alts: &[Vec<Lit>]) -> Pred {
    if alts.is_empty() {
        return Pred::or(Vec::new()); // false
    }
    let mut disjuncts = Vec::with_capacity(alts.len());
    for conj in alts {
        if conj.is_empty() {
            return Pred::and(Vec::new()); // true
        }
        let mut ps = Vec::with_capacity(conj.len());
        for lit in conj {
            ps.push(translate_atom(env, &lit.atom, lit.answer));
        }
        {
            fold_guard_follows(&mut ps);
        }
        disjuncts.push(Pred::and(ps));
    }
    canonicalize_pred(Pred::or(disjuncts))
}

/// Both are conditions on the one record at that kind and key, so `and(follow(k, key, a), follow(k,
/// key, holds(f)))` is `follow(k, key, and(a, holds(f)))`: the guard is moved into the `follow` it
/// guards.
fn fold_guard_follows(ps: &mut Vec<Pred>) {
    let mut i = 0;
    while i < ps.len() {
        let target = match &ps[i] {
            Pred::Follow { kind, key, when } if matches!(**when, Pred::Holds { .. }) => ps.iter().position(|q| {
                matches!(q, Pred::Follow { kind: k2, key: key2, when: w2 }
                    if k2 == kind && key2 == key && !matches!(**w2, Pred::Holds { .. }))
            }),
            _ => None,
        };
        let Some(j) = target else {
            i += 1;
            continue;
        };
        let Pred::Follow { when: guard, .. } = ps.remove(i) else { unreachable!() };
        let j = if j > i { j - 1 } else { j };
        if let Pred::Follow { when, .. } = &mut ps[j] {
            let w = std::mem::replace(&mut **when, Pred::and(Vec::new()));
            **when = Pred::and(vec![w, *guard]);
        }
    }
}

/// Translates a `mithaq::inspect::Atom` + `answer` into `mithaq_ir::Pred`, peeling any correlated
/// `Src::Rec` lookups into nested `Pred::Follow` frames.
pub fn translate_atom(env: &mut DeedEnv, a: &mithaq::inspect::Atom, answer: usize) -> Pred {
    // Peel correlated `Src::Rec` references (not inside nested `SelRef`s) into `Pred::Follow`.
    if let Some((fkind, fkey, fk_src)) = find_peelable_follow(env, a) {
        if let Some((src_kind, fk_field)) = fk_src {
            env.followed_fks.insert((src_kind, fk_field, fkind.clone()));
        }
        let fkid = env.shared.kind_id(&fkind);
        let key_val = translate_key(env, &fkind, &fkey);
        let kc = canon_key_exprs(&fkey);
        env.push_binder(Binder::Follow {
            kind: fkind,
            key_canon: kc,
        });
        let inner = translate_atom(env, a, answer);
        env.pop_binder();
        return canonicalize_pred(Pred::Follow {
            kind: fkid,
            key: Box::new(key_val),
            when: Box::new(inner),
        });
    }

    let holds = answer == 0;
    let pred = match a {
        mithaq::inspect::Atom::Cmp { l, op, r } => translate_cmp_atom(env, l, *op, r, holds),
        mithaq::inspect::Atom::Truth(e) => {
            let v = translate_val(env, e);
            Pred::cmp(v, if holds { CmpOp::Ne } else { CmpOp::Eq }, Val::constant(0))
        }
        mithaq::inspect::Atom::Variant { e, of } => {
            let v = translate_val(env, e);
            let txt = of.get(answer).map(String::as_str).unwrap_or("");
            let code = env.shared.text_id(txt);
            Pred::cmp(v, CmpOp::Eq, Val::constant(code))
        }
        mithaq::inspect::Atom::Null(e) => translate_null_atom(env, e, holds),
        mithaq::inspect::Atom::Exists { kind, key } => {
            let kid = env.shared.kind_id(kind);
            if key.iter().any(|(_, e)| env.expr_mentions_active_binder(e)) {
                let key_val = translate_key(env, kind, key);
                let f = Pred::Follow {
                    kind: kid,
                    key: Box::new(key_val),
                    when: Box::new(Pred::and(Vec::new())),
                };
                if holds { f } else { Pred::negate(f) }
            } else {
                let key_val = translate_key(env, kind, key);
                let rid = env.register_key_read(kind, key_val);
                let src = ReadSource::Top { read: rid };
                if holds {
                    Pred::Found { source: src }
                } else {
                    Pred::negate(Pred::Found { source: src })
                }
            }
        }
        mithaq::inspect::Atom::NonEmpty(sel) => {
            let q = translate_sel_query(env, sel);
            if env.sel_mentions_active_binder(sel) || query_has_free_slots(&q, 0) {
                let ex = Pred::Found { source: ReadSource::Query { q: Box::new(q) } };
                if holds { ex } else { Pred::negate(ex) }
            } else {
                let eqs = extract_sel_eqs(env, sel);
                let rid = env.register_sel_read(&sel.kind, q, Some(sel.clone()), eqs);
                let src = ReadSource::Top { read: rid };
                if holds {
                    Pred::Found { source: src }
                } else {
                    Pred::negate(Pred::Found { source: src })
                }
            }
        }
        mithaq::inspect::Atom::In { e, list } => {
            let v = translate_val(env, e);
            let p = match list {
                Expr::Input(list_name) => {
                    let (base_name, part) = DeedEnv::split_list_input(list_name)
                        .unwrap_or((list_name.as_str(), ""));
                    let spec = env.list_spec(base_name);
                    // Membership in the items' own part (`assets.project("upload")`),
                    // not (`inList` reads only)
                    let part_id = env.list_part(base_name, part);
                    if part_id == 0 {
                        Pred::InList {
                            v: Box::new(v),
                            list: spec,
                        }
                    } else {
                        Pred::InTuple {
                            pairs: vec![(v, part_id)],
                            list: spec,
                        }
                    }
                }
                Expr::Agg {
                    sel,
                    op: AggOp::Keys | AggOp::Records,
                    ..
                } => {
                    let source = translate_sel_source(env, sel);
                    Pred::cmp(
                        Val::Among {
                            source,
                            v: Box::new(v),
                        },
                        CmpOp::Ne,
                        Val::constant(0),
                    )
                }
                other => {
                    let lv = translate_val(env, other);
                    let fn_id = env.shared.fn_id("in_list");
                    Pred::cmp(
                        Val::Apply {
                            fn_id,
                            args: vec![v, lv],
                        },
                        CmpOp::Ne,
                        Val::constant(0),
                    )
                }
            };
            if holds { p } else { Pred::negate(p) }
        }
    };
    canonicalize_pred(pred)
}

fn translate_cmp_atom(
    env: &mut DeedEnv,
    l: &Expr,
    op: mithaq::inspect::CmpOp,
    r: &Expr,
    holds: bool,
) -> Pred {
    // Handle `e == Null` / `e != Null` cleanly using `Pred::Holds` on atoms.
    if matches!(op, mithaq::inspect::CmpOp::Eq | mithaq::inspect::CmpOp::Ne) {
        let eq_null = (op == mithaq::inspect::CmpOp::Eq) == holds;
        if matches!(r, Expr::Lit(Value::Null)) {
            return translate_null_atom(env, l, eq_null);
        }
        if matches!(l, Expr::Lit(Value::Null)) {
            return translate_null_atom(env, r, eq_null);
        }
    }

    // Count threshold comparisons lower to `Pred::CountAtLeast` / `Pred::CountFewer` when clean.
    let eff_op = map_cmp_op(op, holds);
    let try_count = |env: &mut DeedEnv, sel: &SelRef, cmp: CmpOp, bound: &Expr| -> Option<Pred> {
        let source = translate_sel_source(env, sel);
        let n = translate_val(env, bound);
        match cmp {
            CmpOp::Ge => Some(Pred::CountAtLeast {
                source,
                n: Box::new(n),
            }),
            CmpOp::Gt => Some(Pred::CountAtLeast {
                source,
                n: Box::new(Val::bin(BinOp::Add, n, Val::constant(1))),
            }),
            CmpOp::Lt => Some(Pred::negate(Pred::CountAtLeast {
                source,
                n: Box::new(n),
            })),
            CmpOp::Le => Some(Pred::negate(Pred::CountAtLeast {
                source,
                n: Box::new(Val::bin(BinOp::Add, n, Val::constant(1))),
            })),
            _ => None,
        }
    };
    if let Expr::Agg {
        sel,
        op: AggOp::Count,
        field: None,
        ..
    } = l
    {
        if let Some(p) = try_count(env, sel, eff_op, r) {
            return p;
        }
    }
    if let Expr::Agg {
        sel,
        op: AggOp::Count,
        field: None,
        ..
    } = r
    {
        if let Some(p) = try_count(env, sel, flip_cmp(eff_op), l) {
            return p;
        }
    }

    let lv = translate_val(env, l);
    let rv = translate_val(env, r);
    Pred::cmp(lv, eff_op, rv)
}

fn translate_null_atom(env: &mut DeedEnv, e: &Expr, is_null: bool) -> Pred {
    match e {
        Expr::Lit(mithaq::Value::Null) => {
            return if is_null { Pred::and(Vec::new()) } else { Pred::or(Vec::new()) };
        }
        Expr::Lit(_) => {
            return if is_null { Pred::or(Vec::new()) } else { Pred::and(Vec::new()) };
        }
        Expr::Input(n) if !n.ends_with('?') && !n.contains("[*]") && !n.starts_with(mithaq::inspect::UNSET) => {
            return if is_null { Pred::or(Vec::new()) } else { Pred::and(Vec::new()) };
        }
        _ => {}
    }
    let v = translate_val(env, e);
    // A picked record's own field is null, not "the record is missing": the first row of
    // the selection, with the field held. Only its key field stands for its presence.
    if let (
        Val::OrderStatistic {
            source: ReadSource::Top { read },
            op,
            field: Some(f),
        },
        Expr::Field {
            src: Src::Aggregate { sel, order: None },
            field,
            ..
        },
    ) = (&v, e)
    {
      if op.is_first() {
        let is_key = mithaq::inspect::kind_info(&sel.kind).is_some_and(|i| i.key.contains(&field.as_str()));
        if let (false, Some(ReadKind::Select { q })) =
            (is_key, env.reads.get(*read as usize).map(|r| &r.spec))
        {
            let first_held = Pred::Found {
                source: ReadSource::Query { q: Box::new(Query::Filter {
                    inner: Box::new(Query::Limit {
                        inner: Box::new(q.clone()),
                        order: Vec::new(),
                        n: Box::new(Val::constant(1)),
                    }),
                    when: Box::new(Pred::Holds {
                        a: Atom::Slot { depth: 0, field: *f },
                    }),
                }) },
            };
            return if is_null { Pred::negate(first_held) } else { first_held };
        }
      }
    }
    match v {
        Val::Atom { a } => {
            if is_null {
                Pred::negate(Pred::Holds { a })
            } else {
                Pred::Holds { a }
            }
        }
        Val::OrderStatistic { source, .. } => {
            if is_null {
                Pred::negate(Pred::Found { source })
            } else {
                Pred::Found { source }
            }
        }
        Val::Aggregate {
            source: ReadSource::Top { read },
            op: mithaq_ir::AggregateOp::Max { field } | mithaq_ir::AggregateOp::Min { field },
            ..
        } if field >= 0 => {
            let none_held = Pred::Every {
                items: mithaq_ir::Items::Source { s: ReadSource::Top { read } },
                joins: Vec::new(),
                body: Box::new(Pred::negate(Pred::Holds { a: Atom::Slot { depth: 0, field } })),
            };
            if is_null {
                none_held
            } else {
                Pred::negate(none_held)
            }
        }
        other => Pred::cmp(
            other,
            if is_null { CmpOp::Eq } else { CmpOp::Ne },
            Val::constant(0),
        ),
    }
}

/// Finds an innermost un-bound correlated `Src::Rec` inside `atom` (not inside nested `SelRef`s)
/// whose key depends on an active binder (and not on another un-bound correlated `Src::Rec`),
/// along with its `(src_kind, fk_field)` if the key is a single `Src::Elem` field.
fn find_peelable_follow(
    env: &DeedEnv,
    a: &mithaq::inspect::Atom,
) -> Option<(String, Vec<(String, Expr)>, Option<(String, String)>)> {
    if matches!(a, mithaq::inspect::Atom::NonEmpty(_) | mithaq::inspect::Atom::Exists { .. }) {
        return None;
    }
    for e in a.exprs() {
        if let Some(found) = find_peelable_in_expr(env, e) {
            return Some(found);
        }
    }
    None
}

fn find_peelable_in_expr(
    env: &DeedEnv,
    e: &Expr,
) -> Option<(String, Vec<(String, Expr)>, Option<(String, String)>)> {
    match e {
        Expr::Field {
            src: Src::Rec { kind, key },
            ..
        } => {
            // Check inner key expressions first (handles chained `follow(follow(x).y).z`).
            for (_, ke) in key {
                if let Some(inner) = find_peelable_in_expr(env, ke) {
                    return Some(inner);
                }
            }
            let kc = canon_key_exprs(key);
            if env.lookup_follow_depth(kind, &kc).is_none()
                && key.iter().any(|(_, ke)| env.expr_mentions_active_binder(ke))
            {
                let fk_src = match key.as_slice() {
                    [(_, Expr::Field { src: Src::Elem { kind: sk, .. }, field, .. })] => {
                        Some((sk.clone(), field.clone()))
                    }
                    _ => None,
                };
                return Some((kind.clone(), key.clone(), fk_src));
            }
            None
        }
        Expr::Bin { l, r, .. } => {
            find_peelable_in_expr(env, l).or_else(|| find_peelable_in_expr(env, r))
        }
        Expr::Call { args, .. } => args.iter().find_map(|a| find_peelable_in_expr(env, a)),
        Expr::If { test, then, els } => find_peelable_follow(env, test)
            .or_else(|| find_peelable_in_expr(env, then))
            .or_else(|| find_peelable_in_expr(env, els)),
        _ => None,
    }
}

pub fn is_tautology(p: &Pred) -> bool {
    matches!(p, Pred::And { ps } if ps.is_empty())
}

/// Shifts all free `Atom::Slot { depth, field }` in `v` with `depth >= cutoff` by `+delta`.
pub fn shift_val_slots(v: Val, delta: u64) -> Val {
    shift_val_from(v, 0, delta)
}

fn shift_atom_from(a: Atom, cutoff: u64, delta: u64) -> Atom {
    match a {
        Atom::Slot { depth, field } if depth >= cutoff => Atom::Slot {
            depth: depth + delta,
            field,
        },
        other => other,
    }
}

fn shift_val_from(v: Val, cutoff: u64, delta: u64) -> Val {
    match v {
        Val::Const { .. } | Val::OpaqueRead { .. } | Val::Carries { .. } => v,
        Val::Atom { a } => Val::Atom {
            a: shift_atom_from(a, cutoff, delta),
        },
        Val::Holds { a } => Val::Holds {
            a: shift_atom_from(a, cutoff, delta),
        },
        Val::Bin { op, l, r } => Val::Bin {
            op,
            l: Box::new(shift_val_from(*l, cutoff, delta)),
            r: Box::new(shift_val_from(*r, cutoff, delta)),
        },
        Val::Ite { cond, t, f } => Val::Ite {
            cond: Box::new(shift_pred_from(*cond, cutoff, delta)),
            t: Box::new(shift_val_from(*t, cutoff, delta)),
            f: Box::new(shift_val_from(*f, cutoff, delta)),
        },
        Val::Apply { fn_id, args } => Val::Apply {
            fn_id,
            args: args
                .into_iter()
                .map(|a| shift_val_from(a, cutoff, delta))
                .collect(),
        },
        Val::InList { v, list } => Val::InList {
            v: Box::new(shift_val_from(*v, cutoff, delta)),
            list,
        },
        Val::OpaqueFold {
            fn_id,
            sources,
            args,
            fields,
        } => Val::OpaqueFold {
            fields,
            fn_id,
            sources: sources
                .into_iter()
                .map(|s| shift_source_from(s, cutoff, delta))
                .collect(),
            args: args
                .into_iter()
                .map(|a| shift_val_from(a, cutoff, delta))
                .collect(),
        },
        Val::OrderStatistic { source, op, field } => Val::OrderStatistic {
            source: shift_source_from(source, cutoff, delta),
            op: match op {
                OrderStatisticOp::Nth { index } => OrderStatisticOp::Nth {
                    index: Box::new(shift_val_from(*index, cutoff, delta)),
                },
            },
            field,
        },
        Val::Aggregate { source, op, field } => Val::Aggregate {
            source: shift_source_from(source, cutoff, delta),
            op: shift_agg_op_from(op, cutoff, delta),
            field,
        },
        Val::Among { source, v } => Val::Among {
            source: shift_source_from(source, cutoff, delta),
            v: Box::new(shift_val_from(*v, cutoff, delta)),
        },
        Val::ListFold {
            list,
            joins,
            body,
            summary,
            extra,
        } => {
            let mut cur = cutoff + 1;
            let mut new_joins = Vec::with_capacity(joins.len());
            for j in joins {
                new_joins.push(mithaq_ir::Join {
                    source: shift_source_from(j.source, cur, delta),
                    on: j
                        .on
                        .into_iter()
                        .map(|(f, x)| (f, shift_val_from(x, cur, delta)))
                        .collect(),
                });
                cur += 1;
            }
            Val::ListFold {
                list,
                joins: new_joins,
                body: Box::new(shift_val_from(*body, cur, delta)),
                summary,
                extra: extra.into_iter().map(|x| shift_val_from(x, cur, delta)).collect(),
            }
        }
    }
}

fn shift_source_from(s: ReadSource, cutoff: u64, delta: u64) -> ReadSource {
    match s {
        ReadSource::Top { read } => ReadSource::Top { read },
        ReadSource::Query { q } => ReadSource::Query {
            q: Box::new(shift_query_from(*q, cutoff, delta)),
        },
    }
}

fn shift_query_from(q: Query, cutoff: u64, delta: u64) -> Query {
    match q {
        Query::Scan { kind, when } => Query::Scan {
            kind,
            when: when.map(|p| Box::new(shift_pred_from(*p, cutoff + 1, delta))),
        },
        Query::Limit { inner, order, n } => Query::Limit {
            inner: Box::new(shift_query_from(*inner, cutoff, delta)),
            order,
            n: Box::new(shift_val_from(*n, cutoff, delta)),
        },
        Query::Filter { inner, when } => Query::Filter {
            inner: Box::new(shift_query_from(*inner, cutoff, delta)),
            when: Box::new(shift_pred_from(*when, cutoff + 1, delta)),
        },
        Query::AsWritten { inner, up_to } => Query::AsWritten {
            inner: Box::new(shift_query_from(*inner, cutoff, delta)),
            up_to,
        },
    }
}

fn shift_agg_op_from(op: AggregateOp, cutoff: u64, delta: u64) -> AggregateOp {
    match op {
        AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => op,
        AggregateOp::SumJoined { joins, body } => {
            let mut cur = cutoff + 1;
            let mut new_joins = Vec::with_capacity(joins.len());
            for j in joins {
                new_joins.push(mithaq_ir::Join {
                    source: shift_source_from(j.source, cur, delta),
                    on: j
                        .on
                        .into_iter()
                        .map(|(f, x)| (f, shift_val_from(x, cur, delta)))
                        .collect(),
                });
                cur += 1;
            }
            AggregateOp::SumJoined {
                joins: new_joins,
                body: Box::new(shift_val_from(*body, cur, delta)),
            }
        }
    }
}

fn shift_pred_from(p: Pred, cutoff: u64, delta: u64) -> Pred {
    match p {
        Pred::Cmp { l, op, r } => Pred::Cmp {
            l: Box::new(shift_val_from(*l, cutoff, delta)),
            op,
            r: Box::new(shift_val_from(*r, cutoff, delta)),
        },
        Pred::Holds { a } => Pred::Holds {
            a: shift_atom_from(a, cutoff, delta),
        },
        Pred::InList { v, list } => Pred::InList {
            v: Box::new(shift_val_from(*v, cutoff, delta)),
            list,
        },
        Pred::InTuple { pairs, list } => Pred::InTuple {
            pairs: pairs
                .into_iter()
                .map(|(v, f)| (shift_val_from(v, cutoff, delta), f))
                .collect(),
            list,
        },
        Pred::Not { p } => Pred::Not {
            p: Box::new(shift_pred_from(*p, cutoff, delta)),
        },
        Pred::And { ps } => Pred::And {
            ps: ps
                .into_iter()
                .map(|x| shift_pred_from(x, cutoff, delta))
                .collect(),
        },
        Pred::Or { ps } => Pred::Or {
            ps: ps
                .into_iter()
                .map(|x| shift_pred_from(x, cutoff, delta))
                .collect(),
        },
        Pred::Found { source } => Pred::Found {
            source: shift_source_from(source, cutoff, delta),
        },
        Pred::CountAtLeast { source, n } => Pred::CountAtLeast {
            source: shift_source_from(source, cutoff, delta),
            n: Box::new(shift_val_from(*n, cutoff, delta)),
        },
        Pred::Follow { kind, key, when } => Pred::Follow {
            kind,
            key: Box::new(shift_val_from(*key, cutoff, delta)),
            when: Box::new(shift_pred_from(*when, cutoff + 1, delta)),
        },
        Pred::Diffs {
            read,
            kind,
            key,
            terms,
            rels,
        } => Pred::Diffs {
            read,
            kind,
            key: Box::new(shift_val_from(*key, cutoff, delta)),
            terms: terms
                .into_iter()
                .map(|t| match t {
                    mithaq_ir::DiffTerm::Field { f } => mithaq_ir::DiffTerm::Field { f },
                    mithaq_ir::DiffTerm::Val { v } => mithaq_ir::DiffTerm::Val {
                        v: Box::new(shift_val_from(*v, cutoff, delta)),
                    },
                })
                .collect(),
            rels,
        },
        Pred::Unmarked { read } => Pred::Unmarked { read },
        Pred::Every { items, joins, body } => {
            let new_items = match items {
                mithaq_ir::Items::List { l } => mithaq_ir::Items::List { l },
                mithaq_ir::Items::Source { s } => mithaq_ir::Items::Source {
                    s: shift_source_from(s, cutoff, delta),
                },
                mithaq_ir::Items::Opaque { v } => mithaq_ir::Items::Opaque {
                    v: Box::new(shift_val_from(*v, cutoff, delta)),
                },
            };
            let mut cur = cutoff + 1;
            let mut new_joins = Vec::with_capacity(joins.len());
            for j in joins {
                new_joins.push(mithaq_ir::Join {
                    source: shift_source_from(j.source, cur, delta),
                    on: j
                        .on
                        .into_iter()
                        .map(|(f, x)| (f, shift_val_from(x, cur, delta)))
                        .collect(),
                });
                cur += 1;
            }
            Pred::Every {
                items: new_items,
                joins: new_joins,
                body: Box::new(shift_pred_from(*body, cur, delta)),
            }
        }
    }
}

/// Returns true iff `q` contains any `Atom::Slot { depth, .. }` with `depth >= active`.
pub fn query_has_free_slots(q: &Query, active: u64) -> bool {
    match q {
        Query::Scan { when, .. } => when
            .as_ref()
            .is_some_and(|p| pred_has_free_slots(p, active + 1)),
        Query::Limit { inner, n, .. } => {
            query_has_free_slots(inner, active) || val_has_free_slots(n, active)
        }
        Query::Filter { inner, when } => {
            query_has_free_slots(inner, active) || pred_has_free_slots(when, active + 1)
        }
        Query::AsWritten { inner, .. } => query_has_free_slots(inner, active),
    }
}

fn source_has_free_slots(s: &ReadSource, active: u64) -> bool {
    match s {
        ReadSource::Top { .. } => false,
        ReadSource::Query { q } => query_has_free_slots(q, active),
    }
}

fn val_has_free_slots(v: &Val, active: u64) -> bool {
    match v {
        Val::Const { .. } | Val::OpaqueRead { .. } | Val::Carries { .. } => false,
        Val::Atom { a } | Val::Holds { a } => {
            matches!(a, Atom::Slot { depth, .. } if *depth >= active)
        }
        Val::Bin { l, r, .. } => val_has_free_slots(l, active) || val_has_free_slots(r, active),
        Val::Ite { cond, t, f } => {
            pred_has_free_slots(cond, active)
                || val_has_free_slots(t, active)
                || val_has_free_slots(f, active)
        }
        Val::Apply { args, .. } => args.iter().any(|a| val_has_free_slots(a, active)),
        Val::InList { v, .. } => val_has_free_slots(v, active),
        Val::OpaqueFold { sources, args, .. } => {
            sources.iter().any(|s| source_has_free_slots(s, active))
                || args.iter().any(|a| val_has_free_slots(a, active))
        }
        Val::OrderStatistic { source, op, .. } => {
            source_has_free_slots(source, active) || val_has_free_slots(op.index(), active)
        }
        Val::Aggregate { source, op, .. } => {
            source_has_free_slots(source, active)
                || match op {
                    AggregateOp::SumJoined { joins, body } => {
                        let mut cur = active + 1;
                        for j in joins {
                            if source_has_free_slots(&j.source, cur)
                                || j.on.iter().any(|(_, x)| val_has_free_slots(x, cur))
                            {
                                return true;
                            }
                            cur += 1;
                        }
                        val_has_free_slots(body, cur)
                    }
                    _ => false,
                }
        }
        Val::Among { source, v } => {
            source_has_free_slots(source, active) || val_has_free_slots(v, active)
        }
        Val::ListFold { joins, body, extra, .. } => {
            let mut cur = active + 1;
            for j in joins {
                if source_has_free_slots(&j.source, cur)
                    || j.on.iter().any(|(_, x)| val_has_free_slots(x, cur))
                {
                    return true;
                }
                cur += 1;
            }
            val_has_free_slots(body, cur) || extra.iter().any(|x| val_has_free_slots(x, cur))
        }
    }
}

fn pred_has_free_slots(p: &Pred, active: u64) -> bool {
    match p {
        Pred::Cmp { l, r, .. } => val_has_free_slots(l, active) || val_has_free_slots(r, active),
        Pred::Holds { a } => matches!(a, Atom::Slot { depth, .. } if *depth >= active),
        Pred::InList { v, .. } => val_has_free_slots(v, active),
        Pred::InTuple { pairs, .. } => pairs.iter().any(|(v, _)| val_has_free_slots(v, active)),
        Pred::Not { p } => pred_has_free_slots(p, active),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().any(|x| pred_has_free_slots(x, active)),
        Pred::Found { source } => source_has_free_slots(source, active),
        Pred::CountAtLeast { source, n } => {
            source_has_free_slots(source, active) || val_has_free_slots(n, active)
        }
        Pred::Follow { key, when, .. } => {
            val_has_free_slots(key, active) || pred_has_free_slots(when, active + 1)
        }
        Pred::Diffs { key, terms, .. } => {
            val_has_free_slots(key, active)
                || terms.iter().any(|t| match t {
                    mithaq_ir::DiffTerm::Field { .. } => false,
                    mithaq_ir::DiffTerm::Val { v } => val_has_free_slots(v, active),
                })
        }
        Pred::Unmarked { .. } => false,
        Pred::Every { items, joins, body } => {
            let item_free = match items {
                mithaq_ir::Items::List { .. } => false,
                mithaq_ir::Items::Source { s } => source_has_free_slots(s, active),
                mithaq_ir::Items::Opaque { v } => val_has_free_slots(v, active),
            };
            if item_free {
                return true;
            }
            let mut cur = active + 1;
            for j in joins {
                if source_has_free_slots(&j.source, cur)
                    || j.on.iter().any(|(_, x)| val_has_free_slots(x, cur))
                {
                    return true;
                }
                cur += 1;
            }
            pred_has_free_slots(body, cur)
        }
    }
}

#[cfg(test)]
mod list_fold_extra_tests {
    use super::*;

    #[test]
    fn val_has_free_slots_walks_list_fold_extra() {
        let list = mithaq_ir::ListSpec { count: 0, base: 100, width: 1 };
        let closed = Val::ListFold {
            list: list.clone(),
            joins: vec![],
            body: Box::new(Val::slot(0, 0)),
            summary: None,
            extra: vec![Val::slot(0, 1)],
        };
        assert!(!val_has_free_slots(&closed, 0));

        let free_in_extra = Val::ListFold {
            list,
            joins: vec![],
            body: Box::new(Val::slot(0, 0)),
            summary: None,
            extra: vec![Val::slot(1, 0)],
        };
        assert!(val_has_free_slots(&free_in_extra, 0));
    }
}
