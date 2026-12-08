//! Recursive write translator and exact `Write::When` combinatorial path collapse.
//!
//! Handles all 8 `mithaq_ir::Write` variants, recursive nested `Write::Each`, `Pred::InTuple`
//! call-list `DeleteWhere` / `Each`, and exact Boolean factoring of combinatorial optional write
//! blocks into `Write::When`.

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::{
    canonicalize_pred, BeforeMsg, CmpOp, FieldId, InsertConflict, Items, Join, Pred, Query,
    ReadId, ReadSource, SetOp, UniqueFilter, UpdateMode, Val, WhereAction, Write,
};
use mithaq::inspect::{kind_info, Branch, Expr, Over, SelRef, Src, Step, Value, W};

use crate::export::env::{canon_key_exprs, Binder, DeedEnv};
use crate::export::expr::{
    collect_expr_lists, collect_sel_lists, translate_atom,
    translate_key, translate_key_from_fields, translate_sel_query,
    translate_sel_source, translate_val,
};
use crate::Index;

mod collapse;
mod payload;
mod picks;

pub use collapse::*;
pub use payload::*;
pub use picks::*;

/// Output of translating a slice of `mithaq::inspect::W` writes, partitioned by delivery step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitWrites {
    pub deciding: Vec<Write>,
    pub before: Vec<BeforeMsg>,
    pub owed: Vec<Write>,
}

/// Information recorded when a `Write::Each` ranges over a call-list `InTuple` selection, so
/// `protect.rs` can attach the exact `ClaimOwner::PerItem` claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListEachRead {
    pub read: ReadId,
    pub list_name: String,
    pub kind_name: String,
    pub field_parts: Vec<(String, FieldId)>,
}

/// Translates a path's `mithaq::inspect::W` writes into `(deciding, before, owed)`, preserving
/// `Write::Each` binders across both deciding and owed writes.
pub fn translate_path_writes(
    env: &mut DeedEnv,
    ix: &Index,
    ws: &[W],
    per_item_conds: &BTreeMap<String, Vec<(mithaq::inspect::Atom, usize)>>,
    list_each_reads: &mut Vec<ListEachRead>,
) -> SplitWrites {
    let mut out = SplitWrites::default();
    for w in ws {
        match &w.write {
            mithaq::inspect::Write::Each { sel, branches } => {
                let (repl, repl_sig, cacheable) = each_cache_probe(env, w, branches);
                let can_cache = cacheable
                    && per_item_conds.is_empty()
                    && detect_list_tuple_sel(env, sel).is_none();
                if can_cache {
                    let key = (
                        w.at.clone(),
                        format!("{sel:?}"),
                        format!("{:?}", env.binders),
                        repl_sig,
                    );
                    if let Some((dec, bef, ow)) = env.each_cache.get(&key).cloned() {
                        out.deciding.extend(dec);
                        for bm in bef {
                            match out.before.last_mut() {
                                Some(msg) if msg.arena == bm.arena => msg.writes.extend(bm.writes),
                                _ => out.before.push(bm),
                            }
                        }
                        out.owed.extend(ow);
                        continue;
                    }
                    let effective_branches = materialize_each_branches(env, w, branches, &repl);
                    let mut sub = SplitWrites::default();
                    translate_each_write(
                        env,
                        ix,
                        sel,
                        &effective_branches,
                        per_item_conds,
                        list_each_reads,
                        &mut sub,
                    );
                    env.each_cache.insert(
                        key,
                        (sub.deciding.clone(), sub.before.clone(), sub.owed.clone()),
                    );
                    out.deciding.extend(sub.deciding);
                    for bm in sub.before {
                        match out.before.last_mut() {
                            Some(msg) if msg.arena == bm.arena => msg.writes.extend(bm.writes),
                            _ => out.before.push(bm),
                        }
                    }
                    out.owed.extend(sub.owed);
                } else {
                    let effective_branches = materialize_each_branches(env, w, branches, &repl);
                    translate_each_write(
                        env,
                        ix,
                        sel,
                        &effective_branches,
                        per_item_conds,
                        list_each_reads,
                        &mut out,
                    );
                }
            }
            _ => {
                // Check if this non-Each write mentions a single unbound call list (`list[*]`)
                // and is NOT a `DeleteWhere` (which handles call lists via `Pred::InTuple`).
                let list_opt = if !matches!(w.write, mithaq::inspect::Write::DeleteWhere { .. }) {
                    single_unbound_write_list(env, &w.write)
                } else {
                    None
                };
                let translated = if let Some(list_name) = list_opt {
                    let spec = env.list_spec(&list_name);
                    env.push_binder(Binder::ListItem {
                        list: list_name.clone(),
                    });
                    let cond = per_item_conds.get(&list_name).and_then(|atoms| {
                        if atoms.is_empty() {
                            None
                        } else {
                            let ps = atoms
                                .iter()
                                .map(|(a, ans)| translate_atom(env, a, *ans))
                                .collect();
                            Some(canonicalize_pred(Pred::and(ps)))
                        }
                    });
                    let body = translate_leaf_write(env, ix, &w.write);
                    env.pop_binder();
                    if body.is_empty() {
                        Vec::new()
                    } else {
                        vec![Write::Each {
                            items: Items::List { l: spec },
                            joins: Vec::new(),
                            cond,
                            body,
                        }]
                    }
                } else {
                    translate_leaf_write(env, ix, &w.write)
                };
                if translated.is_empty() {
                    continue;
                }
                // a message is sent only from the outbox, whatever step the trace notes
                if matches!(w.write, mithaq::inspect::Write::Message { .. }) {
                    out.owed.extend(translated);
                    continue;
                }
                match &w.step {
                    Step::Deciding => out.deciding.extend(translated),
                    Step::Before => {
                        let a = env
                            .shared
                            .arena_of_kind(w.write.kind(), &env.decides_arena_name);
                        match out.before.last_mut() {
                            Some(msg) if msg.arena == a => msg.writes.extend(translated),
                            _ => out.before.push(BeforeMsg {
                                arena: a,
                                writes: translated,
                                notes: Vec::new(),
                            }),
                        }
                    }
                    Step::Outbox { .. } => {
                        // an insert of a kind kept in another arena is a message to that arena,
                        // carrying the kind and the insert's fields: the step the relay sends. So
                        // is a replace of a whole record there (`File::put(..)`, an upsert: one
                        // `set .. else {record}` per field), carrying the record it writes. The
                        // kind's declared changes still come from the write itself (`Index`).
                        let a = env.shared.arena_of_kind(w.write.kind(), &env.decides_arena_name);
                        let replaced = match translated.first() {
                            Some(Write::Set { if_absent: Some(record), .. }) if a != env.decides_arena && translated.iter().all(|t| matches!(t, Write::Set { if_absent: Some(r), .. } if r == record)) => Some(record.clone()),
                            _ => None,
                        };
                        if let Some(payload) = replaced {
                            out.owed.push(Write::Message { arena: a, kind: env.shared.message_kind_id(w.write.kind()), payload });
                            continue;
                        }
                        for t in translated {
                            out.owed.push(match t {
                                Write::Insert { fields, .. } if a != env.decides_arena => Write::Message { arena: a, kind: env.shared.message_kind_id(w.write.kind()), payload: fields },
                                t => t,
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

fn each_cache_probe(
    env: &DeedEnv,
    w: &W,
    branches: &[Branch],
) -> (Vec<(Src, Src)>, String, bool) {
    if !branches.is_empty() {
        let matches_saved = env
            .each_branches
            .get(&w.at)
            .is_some_and(|(_, saved)| saved.len() == branches.len());
        return (Vec::new(), String::new(), matches_saved);
    }
    let Some((src_picks, _)) = env.each_branches.get(&w.at) else {
        return (Vec::new(), String::new(), false);
    };
    let repl: Vec<(Src, Src)> = src_picks
        .iter()
        .filter_map(|(k, from)| {
            let to = env.cur_path_picks.get(k)?;
            (from != to).then(|| (from.clone(), to.clone()))
        })
        .collect();
    let rsig = if repl.is_empty() {
        String::new()
    } else {
        format!("{repl:?}")
    };
    (repl, rsig, true)
}

fn materialize_each_branches(
    env: &DeedEnv,
    w: &W,
    branches: &[Branch],
    repl: &[(Src, Src)],
) -> Vec<Branch> {
    if !branches.is_empty() {
        return branches.to_vec();
    }
    let Some((_, saved)) = env.each_branches.get(&w.at) else {
        return Vec::new();
    };
    if repl.is_empty() {
        saved.clone()
    } else {
        saved.iter().map(|b| subst_pick_branch(b, repl)).collect()
    }
}

fn translate_each_write(
    env: &mut DeedEnv,
    ix: &Index,
    sel: &SelRef,
    branches: &[Branch],
    per_item_conds: &BTreeMap<String, Vec<(mithaq::inspect::Atom, usize)>>,
    list_each_reads: &mut Vec<ListEachRead>,
    out: &mut SplitWrites,
) {
    // Special case: `sel` filters on a single unbound call list via `elem.field == list[*].part`
    // (e.g.
    if let Some((list_name, field_parts)) = detect_list_tuple_sel(env, sel) {
        let kid = env.shared.kind_id(&sel.kind);
        let spec = env.list_spec(&list_name);
        let mut pairs = Vec::new();
        let mut join_on = Vec::new();
        let mut fp_meta = Vec::new();
        for (fname, part_name) in &field_parts {
            let fid = env.field_id_or_0(&sel.kind, fname);
            let part_id = env.list_part(&list_name, part_name);
            pairs.push((Val::slot(0, fid), part_id));
            join_on.push((fid, Val::slot(0, part_id)));
            fp_meta.push((fname.clone(), part_id));
        }
        let in_tuple_q = Query::scan(kid, Some(Pred::InTuple { pairs, list: spec }));
        let read_id = env.register_sel_read(&sel.kind, in_tuple_q, Some(sel.clone()), Vec::new());
        let meta = ListEachRead {
            read: read_id,
            list_name: list_name.clone(),
            kind_name: sel.kind.clone(),
            field_parts: fp_meta,
        };
        if !list_each_reads.contains(&meta) {
            list_each_reads.push(meta);
        }

        // Push list item (outer) then joined record (inner, depth 0).
        env.push_binder(Binder::ListItem { list: list_name });
        env.push_binder(Binder::Join {
            kind: sel.kind.clone(),
            elem_depth: Some(sel.depth),
            key_canon: None,
        });
        let (dec_branches, bef_branches, owed_branches) =
            translate_each_branch_list(env, ix, branches, per_item_conds, list_each_reads);
        env.pop_binder();
        env.pop_binder();

        let joins = vec![Join {
            source: ReadSource::Top { read: read_id },
            on: join_on,
        }];
        emit_collapsed_each(
            Items::List { l: spec },
            joins,
            dec_branches,
            bef_branches,
            owed_branches,
            out,
        );
        return;
    }

    // Standard selection `Write::Each`.
    let source = translate_sel_source(env, sel);
    env.push_binder(Binder::Elem {
        kind: sel.kind.clone(),
        kit_depth: sel.depth,
    });
    let (dec_branches, bef_branches, owed_branches) =
        translate_each_branch_list(env, ix, branches, per_item_conds, list_each_reads);
    env.pop_binder();

    emit_collapsed_each(
        Items::Source { s: source },
        Vec::new(),
        dec_branches,
        bef_branches,
        owed_branches,
        out,
    );
}

#[allow(clippy::type_complexity)]
fn translate_each_branch_list(
    env: &mut DeedEnv,
    ix: &Index,
    branches: &[Branch],
    per_item_conds: &BTreeMap<String, Vec<(mithaq::inspect::Atom, usize)>>,
    list_each_reads: &mut Vec<ListEachRead>,
) -> (
    Vec<(Vec<Pred>, Vec<Write>)>,
    Vec<(Vec<Pred>, Vec<BeforeMsg>)>,
    Vec<(Vec<Pred>, Vec<Write>)>,
) {
    let mut dec_branches = Vec::new();
    let mut bef_branches = Vec::new();
    let mut owed_branches = Vec::new();
    for b in branches {
        let conds: Vec<Pred> = b
            .asked
            .iter()
            .filter(|a| !a.real)
            .map(|a| translate_atom(env, &a.atom, a.answer))
            .collect();
        let split = translate_path_writes(env, ix, &b.writes, per_item_conds, list_each_reads);
        dec_branches.push((conds.clone(), split.deciding));
        if !split.before.is_empty() {
            bef_branches.push((conds.clone(), split.before));
        }
        owed_branches.push((conds, split.owed));
    }
    (dec_branches, bef_branches, owed_branches)
}

fn emit_collapsed_each(
    items: Items,
    joins: Vec<Join>,
    dec_branches: Vec<(Vec<Pred>, Vec<Write>)>,
    bef_branches: Vec<(Vec<Pred>, Vec<BeforeMsg>)>,
    owed_branches: Vec<(Vec<Pred>, Vec<Write>)>,
    out: &mut SplitWrites,
) {
    // A list item's joined record: the join is a left join (`-2` the matched flag); the Rust writes
    // nothing for an item no record matches, so the guard `matched == 1` is explicit.
    let guard = |cond: Option<Pred>| -> Option<Pred> {
        if joins.is_empty() || !matches!(items, Items::List { .. }) {
            return cond;
        }
        let matched = Pred::cmp(Val::slot(0, -2), CmpOp::Eq, Val::constant(1));
        Some(match cond {
            None => matched,
            Some(c) => canonicalize_pred(Pred::and(vec![matched, c])),
        })
    };
    if dec_branches.iter().any(|(_, ws)| !ws.is_empty()) {
        let (cond, body) = collapse_branch_writes(&dec_branches);
        let cond = guard(cond);
        if !body.is_empty() {
            out.deciding.push(Write::Each {
                items: items.clone(),
                joins: joins.clone(),
                cond,
                body,
            });
        }
    }
    if owed_branches.iter().any(|(_, ws)| !ws.is_empty()) {
        let (cond, body) = collapse_branch_writes(&owed_branches);
        let cond = guard(cond);
        if !body.is_empty() {
            out.owed.push(Write::Each {
                items: items.clone(),
                joins: joins.clone(),
                cond,
                body,
            });
        }
    }
    if !bef_branches.is_empty() {
        let mut by_arena: BTreeMap<mithaq_ir::ArenaId, Vec<(Vec<Pred>, Vec<Write>)>> =
            BTreeMap::new();
        for (cs, bms) in bef_branches {
            for bm in bms {
                by_arena
                    .entry(bm.arena)
                    .or_default()
                    .push((cs.clone(), bm.writes));
            }
        }
        for (arena, bws) in by_arena {
            let (cond, body) = collapse_branch_writes(&bws);
            let cond = guard(cond);
            if !body.is_empty() {
                let each_w = Write::Each {
                    items: items.clone(),
                    joins: joins.clone(),
                    cond,
                    body,
                };
                match out.before.last_mut() {
                    Some(msg) if msg.arena == arena => msg.writes.push(each_w),
                    _ => out.before.push(BeforeMsg {
                        arena,
                        writes: vec![each_w],
                        notes: Vec::new(),
                    }),
                }
            }
        }
    }
}

/// `e` with the record's own field `field` (the record `kind` at `key_canon`)
/// read as `Old`.
fn own_field_old(e: &Expr, kind: &str, key_canon: &str, field: &str) -> Expr {
    let rec = |x: &Expr| own_field_old(x, kind, key_canon, field);
    match e {
        Expr::Field { src: Src::Rec { kind: k, key }, field: f, .. }
            if k == kind && f == field && canon_key_exprs(key) == key_canon =>
        {
            Expr::Old
        }
        Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(rec(l)), r: Box::new(rec(r)) },
        Expr::If { test, then, els } => Expr::If {
            test: Box::new(match &**test {
                mithaq::inspect::Atom::Cmp { l, op, r } => mithaq::inspect::Atom::Cmp { l: rec(l), op: *op, r: rec(r) },
                other => other.clone(),
            }),
            then: Box::new(rec(then)),
            els: Box::new(rec(els)),
        },
        other => other.clone(),
    }
}

/// An `Expr::If` tree with a `NULL` leaf.
fn if_has_null_leaf(e: &Expr) -> bool {
    match e {
        Expr::If { then, els, .. } => {
            matches!(**then, Expr::Lit(Value::Null))
                || matches!(**els, Expr::Lit(Value::Null))
                || if_has_null_leaf(then)
                || if_has_null_leaf(els)
        }
        _ => false,
    }
}

/// A field set by an `Expr::If` tree: each branch under a `when`; a `NULL` leaf clears
/// the field (`unset`), an `Old` leaf keeps it (no write), any other leaf sets it.
fn lower_if_set(env: &mut DeedEnv, kid: mithaq_ir::KindId, key: &Val, fid: FieldId, e: &Expr) -> Vec<Write> {
    match e {
        Expr::If { test, then, els } => {
            let cond = translate_atom(env, test, 0);
            let mut out = Vec::new();
            for (c, b) in [(cond.clone(), then), (Pred::negate(cond), els)] {
                let body = lower_if_set(env, kid, key, fid, b);
                if !body.is_empty() {
                    out.push(Write::When { cond: c, body });
                }
            }
            out
        }
        Expr::Old => Vec::new(),
        Expr::Lit(Value::Null) => vec![Write::Unset { kind: kid, key: key.clone(), field: fid }],
        other if other.has_old() => {
            let prev = env.allow_old;
            env.allow_old = true;
            let v = translate_val(env, other);
            env.allow_old = prev;
            vec![Write::Set { kind: kid, key: key.clone(), field: fid, mode: UpdateMode::Live { val: v }, if_absent: None }]
        }
        other => {
            let val = translate_val(env, other);
            vec![Write::Set {
                kind: kid,
                key: key.clone(),
                field: fid,
                mode: UpdateMode::Fixed { op: SetOp::Assign, val },
                if_absent: None,
            }]
        }
    }
}

/// Translates a single non-`Each` `mithaq::inspect::Write` into 0+ `mithaq_ir::Write` nodes.
fn translate_leaf_write(env: &mut DeedEnv, ix: &Index, w: &mithaq::inspect::Write) -> Vec<Write> {
    match w {
        // a message the outbox sends after the commit: its kind a message kind, its fields the
        // payload (the caller puts it in the outbox)
        mithaq::inspect::Write::Message { kind, fields } => {
            let kid = env.shared.message_kind_id(kind);
            let arena_name = env.shared.kind_arena_name(kind, &env.decides_arena_name);
            let arena = env.shared.arena_id(&arena_name);
            let payload = fields
                .iter()
                .map(|(f, e)| (env.shared.field_id(kind, f).unwrap_or(0), translate_val(env, e)))
                .collect();
            vec![Write::Message { arena, kind: kid, payload }]
        }
        mithaq::inspect::Write::Insert {
            kind,
            fields,
            same,
            on,
        } => {
            let kid = env.shared.kind_id(kind);
            let key = translate_key_from_fields(env, kind, fields);
            let fvals = translate_record_fields(env, kind, fields);
            let on_conflict = resolve_insert_conflict(env, ix, kind, fields, *same, on);
            vec![Write::Insert {
                kind: kid,
                key,
                fields: fvals,
                on_conflict,
            }]
        }
        mithaq::inspect::Write::Set {
            kind,
            key,
            sets,
            if_absent,
        } => {
            let kid = env.shared.kind_id(kind);
            let key_val = translate_key(env, kind, key);
            let key_canon = canon_key_exprs(key);
            let info = kind_info(kind);
            let absent_fields = if_absent
                .as_ref()
                .map(|rec| translate_record_fields(env, kind, rec));
            let mut out = Vec::new();
            for (fname, raw_expr) in sets {
                let fid = env.field_id_or_0(kind, fname);
                // A set of a record read as this request's writes leave it
                // (`Stock::by_key(..).as_written`, new_order's line after line): its own field is
                // the value it holds at landing (`Old`, live), not the value as read
                let raw = if env.written_keys.contains(&(kind.clone(), key_canon.clone())) {
                    own_field_old(raw_expr, kind, &key_canon, fname)
                } else {
                    raw_expr.clone()
                };
                let e = raw.canon_old();
                let is_opt = info.is_some_and(|i| i.optional.contains(&fname.as_str()));

                // `Unset` when explicitly setting an optional field to `Null` without upsert.
                if is_opt && absent_fields.is_none() && matches!(e, Expr::Lit(Value::Null)) {
                    out.push(Write::Unset {
                        kind: kid,
                        key: key_val.clone(),
                        field: fid,
                    });
                    continue;
                }
                // An optional field cleared under a condition: each branch under a
                // `when`, a `NULL` leaf an `unset`, an `Old` leaf no write (kept), never the value
                // `0`.
                if is_opt && absent_fields.is_none() && if_has_null_leaf(&e) {
                    out.extend(lower_if_set(env, kid, &key_val, fid, &e));
                    continue;
                }

                // Determine `UpdateMode`: Fixed (Add/Sub/Assign), Live (Atom::Old), or Guarded (state machine).
                let mode = match &e {
                    Expr::Bin {
                        op: mithaq::inspect::BinOp::Add,
                        l,
                        r,
                    } if **l == Expr::Old && !r.mentions_old() => match r.as_ref() {
                        Expr::Lit(Value::Int(n)) if *n < 0 && *n != i64::MIN => {
                            UpdateMode::Fixed {
                                op: SetOp::Sub,
                                val: Val::constant(-*n),
                            }
                        }
                        other => UpdateMode::Fixed {
                            op: SetOp::Add,
                            val: translate_val(env, other),
                        },
                    },
                    other if other.has_old() => {
                        let prev = env.allow_old;
                        env.allow_old = true;
                        let v = translate_val(env, other);
                        env.allow_old = prev;
                        UpdateMode::Live { val: v }
                    }
                    other => {
                        let val = translate_val(env, other);
                        // Check if this field is a state machine with a pinned from-state.
                        let guard = env.machines.get(kind.as_str()).and_then(|(mf, states)| {
                            if mf != fname {
                                return None;
                            }
                            let pinned = env.pinned_machine.iter().find(|(k, kc, f, _)| {
                                k == kind && kc == &key_canon && f == fname
                            })?;
                            let gv = match &pinned.3 {
                                Value::Text(s) => states
                                    .iter()
                                    .find(|(sn, _)| *sn == s.as_str())
                                    .map(|(_, v)| *v)
                                    .unwrap_or_else(|| env.shared.text_id(s)),
                                Value::Bool(b) => i64::from(*b),
                                Value::Int(n) => *n,
                                _ => return None,
                            };
                            Some(gv)
                        });
                        if let Some(guard_val) = guard {
                            UpdateMode::ValueCas {
                                guard_field: fid,
                                guard_val,
                                op: SetOp::Assign,
                                val,
                            }
                        } else {
                            UpdateMode::Fixed {
                                op: SetOp::Assign,
                                val,
                            }
                        }
                    }
                };

                // Optional field set from known-null to a non-null literal/non-null expr without upsert: `Fill`.
                if is_opt
                    && absent_fields.is_none()
                    && matches!(mode, UpdateMode::Fixed { op: SetOp::Assign, .. })
                    && crate::never_null(&e)
                {
                    if let UpdateMode::Fixed { val, .. } = mode {
                        out.push(Write::Fill {
                            kind: kid,
                            key: key_val.clone(),
                            field: fid,
                            val,
                        });
                        continue;
                    }
                }

                out.push(Write::Set {
                    kind: kid,
                    key: key_val.clone(),
                    field: fid,
                    mode,
                    if_absent: absent_fields.clone(),
                });
            }
            // Edge case: `Set` with empty `sets` and `if_absent: Some(rec)` -> `Insert { Same }`.
            if out.is_empty() {
                if let Some(rec) = absent_fields {
                    out.push(Write::Insert {
                        kind: kid,
                        key: key_val,
                        fields: rec,
                        on_conflict: InsertConflict::Same,
                    });
                }
            }
            out
        }
        mithaq::inspect::Write::Delete {
            kind,
            key,
            if_present,
        } => {
            let kid = env.shared.kind_id(kind);
            let key_val = translate_key(env, kind, key);
            vec![Write::Delete {
                kind: kid,
                key: key_val,
                if_present: *if_present,
            }]
        }
        mithaq::inspect::Write::DeleteWhere { sel } => {
            vec![translate_delete_where(env, sel)]
        }
        mithaq::inspect::Write::InsertAll { kind, over, fields } => {
            vec![translate_insert_all(env, kind, over, fields)]
        }
        mithaq::inspect::Write::ReplaceAll {
            sel,
            kind,
            over,
            fields,
        } => {
            let del = translate_delete_where(env, sel);
            let ins = translate_insert_all(env, kind, over, fields);
            vec![del, ins]
        }
        mithaq::inspect::Write::Take {
            kind,
            among,
            used,
            taken,
            fields,
            ..
        } => {
            let kid = env.shared.kind_id(kind);
            let used_fid = env.field_id_or_0(kind, used);
            let pool_key = translate_key(env, kind, among);
            let tkid = env.shared.kind_id(taken);
            let tkey = translate_key_from_fields(env, taken, fields);
            let tfields = translate_record_fields(env, taken, fields);
            vec![
                Write::Set {
                    kind: kid,
                    key: pool_key,
                    field: used_fid,
                    mode: UpdateMode::Fixed {
                        op: SetOp::Add,
                        val: Val::constant(1),
                    },
                    if_absent: None,
                },
                Write::Insert {
                    kind: tkid,
                    key: tkey,
                    fields: tfields,
                    on_conflict: InsertConflict::Refuse,
                },
            ]
        }
        mithaq::inspect::Write::Each { .. } => unreachable!("handled in translate_path_writes"),
    }
}

fn translate_delete_where(env: &mut DeedEnv, sel: &SelRef) -> Write {
    // Call-list `delete_each`: emit `Write::WhereOp` with `Pred::InTuple`, registering ZERO
    // top-level read and ZERO claim!
    if let Some((list_name, field_parts)) = detect_list_tuple_sel(env, sel) {
        let kid = env.shared.kind_id(&sel.kind);
        let spec = env.list_spec(&list_name);
        let pairs: Vec<(Val, FieldId)> = field_parts
            .iter()
            .map(|(fname, part_name)| {
                let fid = env.field_id_or_0(&sel.kind, fname);
                let part_id = env.list_part(&list_name, part_name);
                (Val::slot(0, fid), part_id)
            })
            .collect();
        let query = Query::scan(kid, Some(Pred::InTuple { pairs, list: spec }));
        return Write::WhereOp {
            query,
            action: WhereAction::Delete,
        };
    }

    let query = translate_sel_query(env, sel);
    Write::WhereOp {
        query,
        action: WhereAction::Delete,
    }
}

fn translate_insert_all(
    env: &mut DeedEnv,
    kind: &str,
    over: &Over,
    fields: &[(String, Expr)],
) -> Write {
    let kid = env.shared.kind_id(kind);
    match over {
        Over::Sel(sel) => {
            let source = translate_sel_source(env, sel);
            env.push_binder(Binder::Elem {
                kind: sel.kind.clone(),
                kit_depth: sel.depth,
            });
            let key = translate_key_from_fields(env, kind, fields);
            let fvals = translate_record_fields(env, kind, fields);
            env.pop_binder();
            Write::Each {
                items: Items::Source { s: source },
                joins: Vec::new(),
                cond: None,
                body: vec![Write::Insert {
                    kind: kid,
                    key,
                    fields: fvals,
                    on_conflict: InsertConflict::Refuse,
                }],
            }
        }
        Over::List(list_expr) => {
            if let Expr::Input(list_name) = list_expr {
                let spec = env.list_spec(list_name);
                env.push_binder(Binder::ListItem {
                    list: list_name.clone(),
                });
                let key = translate_key_from_fields(env, kind, fields);
                let fvals = translate_record_fields(env, kind, fields);
                env.pop_binder();
                Write::Each {
                    items: Items::List { l: spec },
                    joins: Vec::new(),
                    cond: None,
                    body: vec![Write::Insert {
                        kind: kid,
                        key,
                        fields: fvals,
                        on_conflict: InsertConflict::Refuse,
                    }],
                }
            } else {
                // Computed list (e.g. a `periods` hatch over `AggOp::Records`).
                let list_val = translate_val(env, list_expr);
                let prefix = detect_opaque_item_prefix(fields).unwrap_or_else(|| "item".to_string());
                env.push_binder(Binder::OpaqueItem {
                    list_prefix: prefix,
                });
                let key = translate_key_from_fields(env, kind, fields);
                let fvals = translate_record_fields(env, kind, fields);
                env.pop_binder();
                Write::Each {
                    items: Items::Opaque {
                        v: Box::new(list_val),
                    },
                    joins: Vec::new(),
                    cond: None,
                    body: vec![Write::Insert {
                        kind: kid,
                        key,
                        fields: fvals,
                        on_conflict: InsertConflict::Refuse,
                    }],
                }
            }
        }
    }
}

fn detect_opaque_item_prefix(fields: &[(String, Expr)]) -> Option<String> {
    let mut ls = BTreeSet::new();
    for (_, e) in fields {
        collect_expr_lists(e, &mut ls);
    }
    ls.into_iter().next()
}

fn translate_record_fields(
    env: &mut DeedEnv,
    kind: &str,
    fields: &[(String, Expr)],
) -> Vec<(FieldId, Val)> {
    let info = kind_info(kind);
    let mut out = Vec::with_capacity(fields.len());
    for (fname, expr) in fields {
        let is_opt = info.is_some_and(|i| i.optional.contains(&fname.as_str()));
        // Omit explicit `Value::Null` on optional fields (absent in IR).
        if is_opt && matches!(expr, Expr::Lit(Value::Null)) {
            continue;
        }
        let fid = env.field_id_or_0(kind, fname);
        let v = translate_val(env, expr);
        out.push((fid, v));
    }
    out
}

fn resolve_insert_conflict(
    env: &mut DeedEnv,
    ix: &Index,
    kind: &str,
    fields: &[(String, Expr)],
    same: bool,
    on: &[String],
) -> InsertConflict {
    if !same {
        return InsertConflict::Refuse;
    }
    if on.len() == 1 && on[0] == mithaq::inspect::UNIQUE_KEY {
        let ucols = ix.unique_key(kind).unwrap_or_else(|| {
            kind_info(kind)
                .map(|i| i.key.iter().map(|c| (*c).to_string()).collect())
                .unwrap_or_default()
        });
        let fids: Vec<FieldId> = ucols
            .iter()
            .filter_map(|c| env.shared.field_id(kind, c))
            .collect();
        let is_nullable = ix.is_nullable(kind, &ucols)
            && kind_info(kind)
                .is_some_and(|i| ucols.iter().any(|c| i.optional.contains(&c.as_str())));
        let filter = if is_nullable {
            UniqueFilter::WhereHeld
        } else {
            UniqueFilter::All
        };
        env.used_uniques
            .insert((kind.to_string(), fids.clone(), None, is_nullable));
        return InsertConflict::Nothing {
            unique_fields: fids,
            by_fn: None,
            filter,
        };
    }
    if !on.is_empty() {
        let fids: Vec<FieldId> = on
            .iter()
            .filter_map(|c| env.shared.field_id(kind, c))
            .collect();
        let is_nullable = ix.is_nullable(kind, on)
            && kind_info(kind)
                .is_some_and(|i| on.iter().any(|c| i.optional.contains(&c.as_str())));
        let filter = if is_nullable {
            UniqueFilter::WhereHeld
        } else {
            UniqueFilter::All
        };
        env.used_uniques
            .insert((kind.to_string(), fids.clone(), None, is_nullable));
        return InsertConflict::Nothing {
            unique_fields: fids,
            by_fn: None,
            filter,
        };
    }
    // Top-level insert-or-same (`same: true, on: []`): record the all-fields unique clause.
    if env.binders.is_empty() {
        let all_fids: Vec<FieldId> = fields
            .iter()
            .filter_map(|(fname, _)| env.shared.field_id(kind, fname))
            .collect();
        if !all_fids.is_empty() {
            env.used_uniques
                .insert((kind.to_string(), all_fids, None, false));
        }
    }
    InsertConflict::Same
}

/// Detects a selection whose single conjunction matches `elem.field == list[*].part` for one
/// unbound call list `list`.
pub fn detect_list_tuple_sel(
    env: &DeedEnv,
    sel: &SelRef,
) -> Option<(String, Vec<(String, String)>)> {
    if sel.within.is_some() || sel.limit.is_some() || sel.pred.len() != 1 {
        return None;
    }
    let mut lists = BTreeSet::new();
    collect_sel_lists(sel, &mut lists);
    let unbound: Vec<String> = lists
        .into_iter()
        .filter(|l| env.lookup_list_depth(l).is_none())
        .collect();
    if unbound.len() != 1 {
        return None;
    }
    let list_name = unbound[0].clone();
    let mut field_parts: Vec<(String, String)> = Vec::new();
    for lit in &sel.pred[0] {
        let (mithaq::inspect::Atom::Cmp { l, op: mithaq::inspect::CmpOp::Eq, r }, 0) = (&lit.atom, lit.answer) else {
            return None;
        };
        let mut matched = false;
        for (elem_side, inp_side) in [(l, r), (r, l)] {
            if let (
                Expr::Field {
                    src: Src::Elem { depth, .. },
                    field,
                    ..
                },
                Expr::Input(inp_name),
            ) = (elem_side, inp_side)
            {
                if *depth == sel.depth {
                    if let Some((ln, part)) = DeedEnv::split_list_input(inp_name) {
                        if ln == list_name {
                            field_parts.push((field.clone(), part.to_string()));
                            matched = true;
                            break;
                        }
                    }
                }
            }
        }
        if !matched {
            return None;
        }
    }
    if field_parts.is_empty() {
        None
    } else {
        Some((list_name, field_parts))
    }
}

fn single_unbound_write_list(env: &DeedEnv, w: &mithaq::inspect::Write) -> Option<String> {
    let mut ls = BTreeSet::new();
    match w {
        mithaq::inspect::Write::Insert { fields, .. } => {
            for (_, e) in fields {
                collect_expr_lists(e, &mut ls);
            }
        }
        mithaq::inspect::Write::Set {
            key,
            sets,
            if_absent,
            ..
        } => {
            for (_, e) in key.iter().chain(sets).chain(if_absent.iter().flatten()) {
                collect_expr_lists(e, &mut ls);
            }
        }
        mithaq::inspect::Write::Delete { key, .. } => {
            for (_, e) in key {
                collect_expr_lists(e, &mut ls);
            }
        }
        mithaq::inspect::Write::Take { among, fields, .. } => {
            for (_, e) in among.iter().chain(fields) {
                collect_expr_lists(e, &mut ls);
            }
        }
        mithaq::inspect::Write::InsertAll { .. }
        | mithaq::inspect::Write::ReplaceAll { .. }
        | mithaq::inspect::Write::DeleteWhere { .. }
        | mithaq::inspect::Write::Each { .. }
        | mithaq::inspect::Write::Message { .. } => return None,
    }
    let unbound: Vec<String> = ls
        .into_iter()
        .filter(|l| env.lookup_list_depth(l).is_none())
        .collect();
    if unbound.len() == 1 && list_outside_calls(w, &unbound[0]) {
        Some(unbound[0].clone())
    } else {
        None
    }
}

/// Does the write mention `list` outside every hatch's arguments? A call list only in a
/// hatch's arguments is the whole list passed to it (`new_order`'s `all_local(w, lines)`): one
/// write, not one per item.
fn list_outside_calls(w: &mithaq::inspect::Write, list: &str) -> bool {
    fn walk(e: &Expr, list: &str) -> bool {
        match e {
            Expr::Call { .. } => false,
            Expr::Input(name) => DeedEnv::split_list_input(name).is_some_and(|(l, _)| l == list),
            Expr::Bin { l, r, .. } => walk(l, list) || walk(r, list),
            Expr::If { test, then, els } => {
                let mut ls = BTreeSet::new();
                crate::export::expr::collect_atom_lists(test, &mut ls);
                ls.contains(list) || walk(then, list) || walk(els, list)
            }
            other => {
                let mut ls = BTreeSet::new();
                collect_expr_lists(other, &mut ls);
                ls.contains(list)
            }
        }
    }
    let exprs: Vec<&Expr> = match w {
        mithaq::inspect::Write::Insert { fields, .. } => fields.iter().map(|(_, e)| e).collect(),
        mithaq::inspect::Write::Set { key, sets, if_absent, .. } => key
            .iter()
            .chain(sets)
            .chain(if_absent.iter().flatten())
            .map(|(_, e)| e)
            .collect(),
        mithaq::inspect::Write::Delete { key, .. } => key.iter().map(|(_, e)| e).collect(),
        mithaq::inspect::Write::Take { among, fields, .. } => among.iter().chain(fields).map(|(_, e)| e).collect(),
        _ => return true,
    };
    exprs.into_iter().any(|e| walk(e, list))
}

