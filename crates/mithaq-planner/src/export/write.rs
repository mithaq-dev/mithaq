//! Recursive write translator and exact `Write::When` combinatorial path collapse.
//!
//! Handles all 8 `mithaq_ir::Write` variants, recursive nested `Write::Each`, `Pred::InTuple`
//! call-list `DeleteWhere` / `Each`, and exact Boolean factoring of combinatorial optional write
//! blocks into `Write::When`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use mithaq_ir::{
    canonicalize_pred, BeforeMsg, CmpOp, FieldId, InsertConflict, Items, Join, Pred, Query,
    ReadId, ReadSource, SetOp, UniqueFilter, UpdateMode, Val, WhereAction, Write,
};
use mithaq::inspect::{kind_info, Branch, Expr, Over, SelRef, Src, Step, Value, W};

use crate::export::env::{canon_key_exprs, Binder, DeedEnv};
use crate::export::expr::{
    collect_expr_lists, collect_sel_lists, is_tautology, negate_cmp, translate_atom,
    translate_key, translate_key_from_fields, translate_sel_query,
    translate_sel_source, translate_val,
};
use crate::Index;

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


pub fn path_top_picks(p: &mithaq::inspect::PathModel, writes: &[W]) -> BTreeMap<String, Src> {
    let mut by_kind: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut first_src: BTreeMap<String, Src> = BTreeMap::new();
    let mut visit_expr = |e: &Expr| {
        let mut ls = Vec::new();
        e.leaves(&mut ls);
        for l in ls {
            if let Expr::Field {
                src: src @ Src::Aggregate { sel, .. },
                ..
            } = l
            {
                let sig = format!("{src:?}");
                by_kind.entry(sel.kind.clone()).or_default().insert(sig);
                first_src
                    .entry(sel.kind.clone())
                    .or_insert_with(|| src.clone());
            }
        }
    };
    for a in &p.asked {
        for e in a.atom.exprs() {
            visit_expr(e);
        }
    }
    for w in writes {
        match &w.write {
            mithaq::inspect::Write::Insert { fields, .. }
            | mithaq::inspect::Write::InsertAll { fields, .. }
            | mithaq::inspect::Write::ReplaceAll { fields, .. } => {
                for (_, e) in fields {
                    visit_expr(e);
                }
            }
            mithaq::inspect::Write::Set {
                key,
                sets,
                if_absent,
                ..
            } => {
                for (_, e) in key.iter().chain(sets).chain(if_absent.iter().flatten()) {
                    visit_expr(e);
                }
            }
            mithaq::inspect::Write::Delete { key, .. } => {
                for (_, e) in key {
                    visit_expr(e);
                }
            }
            _ => {}
        }
    }
    first_src
        .into_iter()
        .filter(|(k, _)| by_kind.get(k).is_some_and(|s| s.len() == 1))
        .collect()
}

fn subst_pick_sel(sel: &SelRef, repl: &[(Src, Src)]) -> SelRef {
    let mut o = sel.clone();
    for l in o.pred.iter_mut().flatten() {
        l.atom = subst_pick_atom(&l.atom, repl);
    }
    o.limit = o.limit.as_ref().map(|e| subst_pick_expr(e, repl));
    o.within = o.within.as_ref().map(|w| Box::new(subst_pick_sel(w, repl)));
    o
}

fn subst_pick_expr(e: &Expr, repl: &[(Src, Src)]) -> Expr {
    match e {
        Expr::Field { src, field, val } => {
            let new_src = repl
                .iter()
                .find(|(f, _)| f == src)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| match src {
                    Src::Rec { kind, key } => Src::Rec {
                        kind: kind.clone(),
                        key: key
                            .iter()
                            .map(|(c, x)| (c.clone(), subst_pick_expr(x, repl)))
                            .collect(),
                    },
                    Src::Aggregate { sel, order } => Src::Aggregate {
                        sel: Box::new(subst_pick_sel(sel, repl)),
                        order: order.clone(),
                    },
                    other => other.clone(),
                });
            Expr::Field {
                src: new_src,
                field: field.clone(),
                val: val.clone(),
            }
        }
        Expr::Agg {
            sel,
            op,
            field,
            val,
        } => Expr::Agg {
            sel: Box::new(subst_pick_sel(sel, repl)),
            op: *op,
            field: field.clone(),
            val: val.clone(),
        },
        Expr::Bin { op, l, r } => Expr::Bin {
            op: *op,
            l: Box::new(subst_pick_expr(l, repl)),
            r: Box::new(subst_pick_expr(r, repl)),
        },
        Expr::Call { name, args, val, f } => Expr::Call {
            name: name.clone(),
            args: args.iter().map(|a| subst_pick_expr(a, repl)).collect(),
            val: val.clone(),
            f: *f,
        },
        Expr::If { test, then, els } => Expr::If {
            test: Box::new(subst_pick_atom(test, repl)),
            then: Box::new(subst_pick_expr(then, repl)),
            els: Box::new(subst_pick_expr(els, repl)),
        },
        other => other.clone(),
    }
}

fn subst_pick_atom(a: &mithaq::inspect::Atom, repl: &[(Src, Src)]) -> mithaq::inspect::Atom {
    match a {
        mithaq::inspect::Atom::NonEmpty(s) => mithaq::inspect::Atom::NonEmpty(subst_pick_sel(s, repl)),
        other => other.map(&|x| Some(subst_pick_expr(x, repl))),
    }
}

fn subst_pick_w(w: &W, repl: &[(Src, Src)]) -> W {
    let mut out = w.clone();
    out.write = match &w.write {
        mithaq::inspect::Write::Insert {
            kind,
            fields,
            same,
            on,
        } => mithaq::inspect::Write::Insert {
            kind: kind.clone(),
            fields: fields
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            same: *same,
            on: on.clone(),
        },
        mithaq::inspect::Write::Set {
            kind,
            key,
            sets,
            if_absent,
        } => mithaq::inspect::Write::Set {
            kind: kind.clone(),
            key: key
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            sets: sets
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            if_absent: if_absent.as_ref().map(|fs| {
                fs.iter()
                    .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                    .collect()
            }),
        },
        mithaq::inspect::Write::Delete {
            kind,
            key,
            if_present,
        } => mithaq::inspect::Write::Delete {
            kind: kind.clone(),
            key: key
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
            if_present: *if_present,
        },
        mithaq::inspect::Write::DeleteWhere { sel } => mithaq::inspect::Write::DeleteWhere {
            sel: subst_pick_sel(sel, repl),
        },
        mithaq::inspect::Write::InsertAll { kind, over, fields } => mithaq::inspect::Write::InsertAll {
            kind: kind.clone(),
            over: match over {
                Over::List(e) => Over::List(subst_pick_expr(e, repl)),
                Over::Sel(s) => Over::Sel(subst_pick_sel(s, repl)),
            },
            fields: fields
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
        },
        mithaq::inspect::Write::ReplaceAll {
            sel,
            kind,
            over,
            fields,
        } => mithaq::inspect::Write::ReplaceAll {
            sel: subst_pick_sel(sel, repl),
            kind: kind.clone(),
            over: match over {
                Over::List(e) => Over::List(subst_pick_expr(e, repl)),
                Over::Sel(s) => Over::Sel(subst_pick_sel(s, repl)),
            },
            fields: fields
                .iter()
                .map(|(c, e)| (c.clone(), subst_pick_expr(e, repl)))
                .collect(),
        },
        mithaq::inspect::Write::Each { sel, branches } => mithaq::inspect::Write::Each {
            sel: subst_pick_sel(sel, repl),
            branches: branches
                .iter()
                .map(|b| subst_pick_branch(b, repl))
                .collect(),
        },
        other => other.clone(),
    };
    out
}

fn subst_pick_branch(b: &Branch, repl: &[(Src, Src)]) -> Branch {
    Branch {
        asked: b
            .asked
            .iter()
            .map(|a| mithaq::inspect::Asked {
                atom: subst_pick_atom(&a.atom, repl),
                ..a.clone()
            })
            .collect(),
        writes: b.writes.iter().map(|w| subst_pick_w(w, repl)).collect(),
    }
}

// ---------------------------------------------------------------------------
// Exact Boolean Simplification & Combinatorial `Write::When` Collapse
// ---------------------------------------------------------------------------

/// Splits a `Pred` into flat top-level conjuncts (sorted, deduplicated, tautologies dropped).
pub fn split_conjuncts(ps: &[Pred]) -> Vec<Pred> {
    let mut set = BTreeSet::new();
    for p in ps {
        match canonicalize_pred(p.clone()) {
            Pred::And { ps: inner } => {
                for x in inner {
                    set.insert(x);
                }
            }
            other => {
                set.insert(other);
            }
        }
    }
    set.into_iter().collect()
}

/// Checks whether two canonical predicates are exact logical complements.
pub fn are_complementary_preds(a: &Pred, b: &Pred) -> bool {
    match (a, b) {
        (Pred::Not { p }, x) | (x, Pred::Not { p }) if p.as_ref() == x => true,
        (
            Pred::Cmp {
                l: l1,
                op: op1,
                r: r1,
            },
            Pred::Cmp {
                l: l2,
                op: op2,
                r: r2,
            },
        ) if l1 == l2 && r1 == r2 && *op2 == negate_cmp(*op1) => true,
        _ => false,
    }
}

/// Collects finite value domains seen across `all_branches` for `Cmp(v, Eq, Const(c))`.
pub fn collect_variant_domains(all_branches: &[Vec<Pred>]) -> BTreeMap<Val, BTreeSet<i64>> {
    let mut dom: BTreeMap<Val, BTreeSet<i64>> = BTreeMap::new();
    for conj in all_branches {
        for lit in conj {
            if let Pred::Cmp {
                l,
                op: CmpOp::Eq,
                r,
            } = lit
            {
                if let Val::Const { n } = r.as_ref() {
                    dom.entry((**l).clone()).or_default().insert(*n);
                }
            }
        }
    }
    // Only keep multi-valued finite domains (e.g. >= 2 distinct constants).
    dom.retain(|_, vs| vs.len() >= 2);
    dom
}

fn is_subset_sorted(a: &[u32], b: &[u32]) -> bool {
    if a.len() > b.len() {
        return false;
    }
    let mut j = 0;
    for &x in a {
        while j < b.len() && b[j] < x {
            j += 1;
        }
        if j == b.len() || b[j] != x {
            return false;
        }
        j += 1;
    }
    true
}

/// Exact DNF simplification via integer-interned literals, linear hash-indexed
/// complementary literal absorption, exhaustive finite-domain absorption, and subsumption.
pub fn simplify_dnf(
    terms: &[Vec<Pred>],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<Vec<Pred>> {
    if terms.is_empty() {
        return Vec::new();
    }
    if terms.iter().any(|t| t.is_empty()) {
        return vec![Vec::new()];
    }

    // Intern all unique atomic `Pred` literals to `u32` IDs for fast, low-memory simplification.
    let mut lit_to_id: BTreeMap<&Pred, u32> = BTreeMap::new();
    let mut id_to_lit: Vec<&Pred> = Vec::new();
    let mut cubes: Vec<Vec<u32>> = Vec::with_capacity(terms.len());
    for term in terms {
        let mut c: Vec<u32> = Vec::with_capacity(term.len());
        for lit in term {
            let id = if let Some(&existing) = lit_to_id.get(lit) {
                existing
            } else {
                let next = id_to_lit.len() as u32;
                lit_to_id.insert(lit, next);
                id_to_lit.push(lit);
                next
            };
            c.push(id);
        }
        c.sort_unstable();
        c.dedup();
        cubes.push(c);
    }
    cubes.sort_unstable();
    cubes.dedup();

    let n_lits = id_to_lit.len();
    let mut comp: Vec<Option<u32>> = vec![None; n_lits];
    for i in 0..n_lits {
        if comp[i].is_some() {
            continue;
        }
        for j in (i + 1)..n_lits {
            if comp[j].is_none() && are_complementary_preds(id_to_lit[i], id_to_lit[j]) {
                comp[i] = Some(j as u32);
                comp[j] = Some(i as u32);
                break;
            }
        }
    }

    // Precompute interned finite-domain literal groups (`v == d` for all `d ∈ D`).
    let mut dom_groups: Vec<Vec<u32>> = Vec::new();
    for (v, vals) in domains {
        let mut group = Vec::with_capacity(vals.len());
        for &d in vals {
            let probe = Pred::Cmp {
                l: Box::new(v.clone()),
                op: CmpOp::Eq,
                r: Box::new(Val::constant(d)),
            };
            if let Some(&id) = lit_to_id.get(&probe) {
                group.push(id);
            } else {
                group.clear();
                break;
            }
        }
        if group.len() == vals.len() && group.len() >= 2 {
            group.sort_unstable();
            dom_groups.push(group);
        }
    }

    // Converges in O(number of variables) iterations (e.g. ~8 iterations on 3^5 cubes).
    for _ in 0..64 {
        if cubes.iter().any(|c| c.is_empty()) {
            return vec![Vec::new()];
        }

        // 1. Subsumption: sort by length ascending so shorter cubes subsume longer ones.
        cubes.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        cubes.dedup();
        let mut kept: Vec<Vec<u32>> = Vec::with_capacity(cubes.len());
        for c in cubes {
            if !kept.iter().any(|k| is_subset_sorted(k, &c)) {
                kept.push(c);
            }
        }
        cubes = kept;

        if cubes.iter().any(|c| c.is_empty()) {
            return vec![Vec::new()];
        }

        // 2. Linear hash-indexed complementary literal absorption: `(A ∧ L) ∨ (A ∧ ¬L) → A`.
        //    Do NOT skip already-absorbed cubes when forming consensus pairs across distinct
        //    dimensions (exact Quine-McCluskey prime-implicant generation).
        let mut buckets: HashMap<Vec<u32>, Vec<(usize, u32)>> = HashMap::new();
        for (ci, c) in cubes.iter().enumerate() {
            for (pos, &lit) in c.iter().enumerate() {
                if comp[lit as usize].is_some() {
                    let mut rest = Vec::with_capacity(c.len() - 1);
                    rest.extend_from_slice(&c[..pos]);
                    rest.extend_from_slice(&c[pos + 1..]);
                    buckets.entry(rest).or_default().push((ci, lit));
                }
            }
        }
        let mut absorbed = vec![false; cubes.len()];
        let mut merged_cubes: Vec<Vec<u32>> = Vec::new();
        for (rest, entries) in buckets {
            if entries.len() < 2 {
                continue;
            }
            let mut merged_this_rest = false;
            for a in 0..entries.len() {
                let (ci, li) = entries[a];
                let want = comp[li as usize].unwrap();
                for &(cj, lj) in &entries[a + 1..] {
                    if lj == want {
                        absorbed[ci] = true;
                        absorbed[cj] = true;
                        merged_this_rest = true;
                    }
                }
            }
            if merged_this_rest {
                merged_cubes.push(rest);
            }
        }
        if !merged_cubes.is_empty() {
            let mut next = Vec::with_capacity(cubes.len());
            for (c, abs) in cubes.into_iter().zip(absorbed) {
                if !abs {
                    next.push(c);
                }
            }
            next.extend(merged_cubes);
            cubes = next;
            continue;
        }

        // 3. Linear hash-indexed exhaustive finite-domain absorption.
        let mut dom_merged = false;
        for group in &dom_groups {
            let mut dbuckets: HashMap<Vec<u32>, Vec<(usize, u32)>> = HashMap::new();
            for (ci, c) in cubes.iter().enumerate() {
                for (pos, &lit) in c.iter().enumerate() {
                    if group.binary_search(&lit).is_ok() {
                        let mut rest = Vec::with_capacity(c.len() - 1);
                        rest.extend_from_slice(&c[..pos]);
                        rest.extend_from_slice(&c[pos + 1..]);
                        dbuckets.entry(rest).or_default().push((ci, lit));
                    }
                }
            }
            let mut d_abs = vec![false; cubes.len()];
            let mut d_new: Vec<Vec<u32>> = Vec::new();
            for (rest, entries) in dbuckets {
                if entries.len() < group.len() {
                    continue;
                }
                let mut seen: Vec<u32> = entries.iter().map(|&(_, l)| l).collect();
                seen.sort_unstable();
                seen.dedup();
                if seen == *group {
                    for &(ci, _) in &entries {
                        d_abs[ci] = true;
                    }
                    d_new.push(rest);
                }
            }
            if !d_new.is_empty() {
                let mut next = Vec::with_capacity(cubes.len());
                for (c, abs) in cubes.into_iter().zip(d_abs) {
                    if !abs {
                        next.push(c);
                    }
                }
                next.extend(d_new);
                cubes = next;
                dom_merged = true;
                break;
            }
        }
        if dom_merged {
            continue;
        }

        // 4. Batched asymmetric resolution: if `A ∧ L` and `B ∧ ¬L` with `A ⊆ B`, drop `¬L` from `B ∧ ¬L`.
        let mut asym_changed = false;
        let asym_cap = { 1024 };
        if cubes.len() <= asym_cap {
            let mut removals: Vec<(usize, u32)> = Vec::new();
            for i in 0..cubes.len() {
                let ci = &cubes[i];
                for j in (i + 1)..cubes.len() {
                    let cj = &cubes[j];
                    let mut missing_lit = None;
                    let mut too_many = false;
                    for &li in ci {
                        if cj.binary_search(&li).is_err() {
                            if missing_lit.is_some() {
                                too_many = true;
                                break;
                            }
                            missing_lit = Some(li);
                        }
                    }
                    if !too_many {
                        if let Some(li) = missing_lit {
                            if let Some(cli) = comp[li as usize] {
                                if cj.binary_search(&cli).is_ok() {
                                    removals.push((j, cli));
                                }
                            }
                        }
                    }
                }
            }
            if !removals.is_empty() {
                for (j, cli) in removals {
                    cubes[j].retain(|&x| x != cli);
                }
                asym_changed = true;
            }
        }

        if !asym_changed {
            break;
        }
    }

    cubes
        .into_iter()
        .map(|c| c.into_iter().map(|id| id_to_lit[id as usize].clone()).collect())
        .collect()
}

/// Converts a simplified DNF back into a canonical `Pred`.
pub fn dnf_to_pred(dnf: &[Vec<Pred>]) -> Pred {
    if dnf.is_empty() {
        return Pred::or(Vec::new());
    }
    if dnf.iter().any(|c| c.is_empty()) {
        return Pred::and(Vec::new());
    }
    let disj: Vec<Pred> = dnf.iter().map(|c| Pred::and(c.clone())).collect();
    canonicalize_pred(Pred::or(disj))
}

/// Collapses mutually exclusive branches `(conds, writes)` inside a `Write::Each`
/// into an optional outer `Each.cond` plus a compact `Vec<Write>` using `Write::When`.
pub fn collapse_branch_writes(branches: &[(Vec<Pred>, Vec<Write>)]) -> (Option<Pred>, Vec<Write>) {
    let active: Vec<(Vec<Pred>, Vec<Write>)> = branches
        .iter()
        .filter(|(_, ws)| !ws.is_empty())
        .map(|(cs, ws)| (split_conjuncts(cs), ws.clone()))
        .collect();
    if active.is_empty() {
        return (None, Vec::new());
    }
    if active.len() == 1 {
        let (cs, ws) = &active[0];
        let cond = if cs.is_empty() {
            None
        } else {
            Some(canonicalize_pred(Pred::and(cs.clone())))
        };
        return (cond, ws.clone());
    }
    let all_conds: Vec<Vec<Pred>> = branches.iter().map(|(cs, _)| split_conjuncts(cs)).collect();
    let domains = collect_variant_domains(&all_conds);

    // Check if there is a shared condition common to ALL writing branches (not all branches).
    let common_lits: Vec<Pred> = active[0]
        .0
        .iter()
        .filter(|lit| active[1..].iter().all(|(cs, _)| cs.contains(lit)))
        .cloned()
        .collect();

    let stripped: Vec<(Vec<Pred>, Vec<Write>)> = active
        .iter()
        .map(|(cs, ws)| {
            let rem: Vec<Pred> = cs
                .iter()
                .filter(|lit| !common_lits.contains(lit))
                .cloned()
                .collect();
            (rem, ws.clone())
        })
        .collect();

    let all_stripped: Vec<Vec<Pred>> = branches
        .iter()
        .filter(|(cs, _)| {
            let sc = split_conjuncts(cs);
            common_lits.iter().all(|cl| sc.contains(cl))
        })
        .map(|(cs, _)| {
            split_conjuncts(cs)
                .into_iter()
                .filter(|lit| !common_lits.contains(lit))
                .collect()
        })
        .collect();

    let body = collapse_write_set(&stripped, &all_stripped, &domains);
    let cond = if common_lits.is_empty() {
        None
    } else {
        Some(canonicalize_pred(Pred::and(common_lits)))
    };
    (cond, body)
}

/// Factors a set of mutually exclusive `(cond_conjuncts, writes)` paths into a compact
/// `Vec<Write>` using `Write::When`, grouping writes with identical simplified conditions
/// and nesting shared outer conjuncts.
/// (MEM) A path's writes are borrowed or owned, each a `Write` or shared (`Rc<Write>`): the
/// collapse copies only what it emits.
pub fn collapse_write_set<T: std::borrow::Borrow<Write> + PartialEq, S: std::ops::Deref<Target = [T]>>(
    writing_paths: &[(Vec<Pred>, S)],
    all_paths_in_group: &[Vec<Pred>],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<Write> {
    if writing_paths.is_empty() {
        return Vec::new();
    }
    // Fast-path: if every writing path produces the exact same write sequence, emit it once!
    if writing_paths.iter().all(|(_, ws)| **ws == *writing_paths[0].1) {
        let ws: Vec<Write> = writing_paths[0].1.iter().map(|w| w.borrow().clone()).collect();
        if (!all_paths_in_group.is_empty() && writing_paths.len() == all_paths_in_group.len())
            || writing_paths.iter().any(|(cs, _)| cs.is_empty())
        {
            return ws;
        }
        let raw_terms: Vec<Vec<Pred>> = writing_paths.iter().map(|(cs, _)| cs.clone()).collect();
        let simp = simplify_dnf(&raw_terms, domains);
        let cond = dnf_to_pred(&simp);
        if is_tautology(&cond) {
            return ws;
        }
        return vec![Write::When { cond, body: ws }];
    }

    // Attempt exact write-occurrence factoring: collect unique writes in first-seen topological
    // order. (1) A write one path makes n times is n writes, the k-th copy kept under the paths
    // making at least k.
    let occur = true;
    let mut ordered_writes: Vec<Write> = Vec::new();
    let mut write_idx_map: HashMap<(&Write, usize), usize> = HashMap::new();
    let mut write_paths: Vec<Vec<usize>> = Vec::new();
    let mut path_ids: Vec<Vec<usize>> = Vec::with_capacity(writing_paths.len());
    let mut duplicate_in_single_path = false;

    for (p_idx, (_, ws)) in writing_paths.iter().enumerate() {
        let mut copies: HashMap<&Write, usize> = HashMap::new();
        let mut ids = Vec::with_capacity(ws.len());
        for w in ws.iter().map(|w| w.borrow()) {
            let n = copies.entry(w).or_insert(0);
            *n += 1;
            if *n > 1 && !occur {
                duplicate_in_single_path = true;
            }
            let key = (w, if occur { *n } else { 1 });
            let pos = *write_idx_map.entry(key).or_insert_with(|| {
                ordered_writes.push(w.clone());
                write_paths.push(Vec::new());
                ordered_writes.len() - 1
            });
            if write_paths[pos].last() != Some(&p_idx) {
                write_paths[pos].push(p_idx);
            }
            ids.push(pos);
        }
        path_ids.push(ids);
    }

    // Compute an exact topological order over all unique writes across writing paths
    // (Kahn's algorithm with deterministic first-seen tie-breaking).
    let n_writes = ordered_writes.len();
    let topo_order: Option<Vec<usize>> = if duplicate_in_single_path {
        None
    } else {
        let mut edges: BTreeSet<(usize, usize)> = BTreeSet::new();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_writes];
        let mut in_deg: Vec<usize> = vec![0; n_writes];
        for ids in &path_ids {
            for pair in ids.windows(2) {
                let (u, v) = (pair[0], pair[1]);
                if u != v && edges.insert((u, v)) {
                    adj[u].push(v);
                    in_deg[v] += 1;
                }
            }
        }
        let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
        for (idx, &deg) in in_deg.iter().enumerate() {
            if deg == 0 {
                ready.push(Reverse(idx));
            }
        }
        let mut order = Vec::with_capacity(n_writes);
        while let Some(Reverse(u)) = ready.pop() {
            order.push(u);
            for &v in &adj[u] {
                in_deg[v] -= 1;
                if in_deg[v] == 0 {
                    ready.push(Reverse(v));
                }
            }
        }
        (order.len() == n_writes).then_some(order)
    };

    let Some(topo) = topo_order else {
        // Fallback: group by unique write sequence, simplify each sequence's DNF condition, and
        // factor prefixes.
        let mut by_seq: Vec<(&[T], Vec<Vec<Pred>>)> = Vec::new();
        for (cs, ws) in writing_paths {
            let ws: &[T] = ws;
            if let Some((_, terms)) = by_seq.iter_mut().find(|(prev, _)| *prev == ws) {
                terms.push(cs.clone());
            } else {
                by_seq.push((ws, vec![cs.clone()]));
            }
        }
        let mut out = Vec::with_capacity(by_seq.len());
        for (ws, terms) in by_seq {
            if !all_paths_in_group.is_empty() && terms.len() == all_paths_in_group.len() {
                out.extend(ws.iter().map(|w| w.borrow().clone()));
                continue;
            }
            let simp = simplify_dnf(&terms, domains);
            let cond = dnf_to_pred(&simp);
            if is_tautology(&cond) {
                out.extend(ws.iter().map(|w| w.borrow().clone()));
            } else {
                out.push(Write::When { cond, body: ws.iter().map(|w| w.borrow().clone()).collect() });
            }
        }
        return factor_common_when_prefixes(out);
    };

    // Build `(simplified_cond, write)` for every unique write in exact topological order,
    // simplifying with exact DNF minimization.
    // Note: a write occurring in ALL `all_paths_in_group` simplifies to tautology `Pred::And([])`.
    let mut items: Vec<(Pred, Write)> = Vec::with_capacity(n_writes);
    for idx in topo {
        let w = ordered_writes[idx].clone();
        let pidxs = &write_paths[idx];
        let cond = if !all_paths_in_group.is_empty() && pidxs.len() == all_paths_in_group.len() {
            Pred::and(Vec::new())
        } else {
            let raw_terms: Vec<Vec<Pred>> = pidxs
                .iter()
                .map(|&i| writing_paths[i].0.clone())
                .collect();
            let simp = simplify_dnf(&raw_terms, domains);
            dnf_to_pred(&simp)
        };
        items.push((cond, w));
    }

    // Group consecutive writes sharing the exact same condition into one `Write::When`.
    let mut grouped: Vec<Write> = Vec::new();
    for (cond, w) in items {
        if is_tautology(&cond) {
            grouped.push(w);
        } else if let Some(Write::When {
            cond: prev_cond,
            body,
        }) = grouped.last_mut()
        {
            if *prev_cond == cond {
                body.push(w);
            } else {
                grouped.push(Write::When {
                    cond,
                    body: vec![w],
                });
            }
        } else {
            grouped.push(Write::When {
                cond,
                body: vec![w],
            });
        }
    }

    // One pass of outer-conjunct nesting: if 2+ consecutive `Write::When` blocks share a top-level
    // conjunct, factor it outward.
    factor_common_when_prefixes(grouped)
}

fn factor_common_when_prefixes(writes: Vec<Write>) -> Vec<Write> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < writes.len() {
        let Some(first_conj) = when_conjuncts(&writes[i]) else {
            out.push(writes[i].clone());
            i += 1;
            continue;
        };
        if first_conj.len() < 2 {
            out.push(writes[i].clone());
            i += 1;
            continue;
        }
        // Look for the longest run starting at `i` sharing at least one conjunct.
        let mut best_end = i;
        let mut best_shared: Vec<Pred> = Vec::new();
        let mut cur_shared: Vec<Pred> = first_conj.clone();
        for (j, wj) in writes.iter().enumerate().skip(i + 1) {
            let Some(cj) = when_conjuncts(wj) else {
                break;
            };
            cur_shared.retain(|p| cj.contains(p));
            if cur_shared.is_empty() {
                break;
            }
            best_end = j;
            best_shared = cur_shared.clone();
        }
        if best_end > i && !best_shared.is_empty() {
            let mut inner_body = Vec::new();
            for w in &writes[i..=best_end] {
                if let Write::When { cond, body } = w {
                    let rem: Vec<Pred> = split_conjuncts(std::slice::from_ref(cond))
                        .into_iter()
                        .filter(|p| !best_shared.contains(p))
                        .collect();
                    if rem.is_empty() {
                        inner_body.extend(body.clone());
                    } else {
                        inner_body.push(Write::When {
                            cond: canonicalize_pred(Pred::and(rem)),
                            body: body.clone(),
                        });
                    }
                }
            }
            out.push(Write::When {
                cond: canonicalize_pred(Pred::and(best_shared)),
                body: inner_body,
            });
            i = best_end + 1;
        } else {
            out.push(writes[i].clone());
            i += 1;
        }
    }
    out
}

fn when_conjuncts(w: &Write) -> Option<Vec<Pred>> {
    match w {
        Write::When { cond, .. } => {
            let cs = split_conjuncts(std::slice::from_ref(cond));
            (!cs.is_empty()).then_some(cs)
        }
        _ => None,
    }
}

/// Merges payload columns across a collapsed group of paths using `Val::Ite` where a column
/// varies across paths.
pub fn merge_payloads(
    paths: &[(Vec<Pred>, Vec<Val>)],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<Val> {
    let max_len = paths.iter().map(|(_, p)| p.len()).max().unwrap_or(0);
    if max_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_len);
    for col in 0..max_len {
        let mut by_val: Vec<(Val, Vec<Vec<Pred>>)> = Vec::new();
        for (cs, pay) in paths {
            // a path without this slot leaves it absent
            let v = pay.get(col).cloned().unwrap_or_else(|| Val::constant(ABSENT_SLOT));
            if let Some((_, conds)) = by_val.iter_mut().find(|(prev, _)| *prev == v) {
                conds.push(cs.clone());
            } else {
                by_val.push((v, vec![cs.clone()]));
            }
        }
        if by_val.len() == 1 {
            out.push(by_val.into_iter().next().unwrap().0);
        } else {
            // Put the most common value as the final `else` branch for compactness.
            by_val.sort_by_key(|(_, cs)| cs.len());
            let mut it = by_val.into_iter().rev();
            let (default_val, _) = it.next().unwrap();
            let mut acc = default_val;
            for (val, conds) in it {
                let simp = simplify_dnf(&conds, domains);
                let pred = dnf_to_pred(&simp);
                acc = Val::Ite {
                    cond: Box::new(pred),
                    t: Box::new(val),
                    f: Box::new(acc),
                };
            }
            out.push(acc);
        }
    }
    out
}

/// A payload slot a path leaves out, until `pair_absent_slots` (never exported).
pub const ABSENT_SLOT: i64 = i64::MIN + 7;

fn has_absent(v: &Val, opt: &crate::export::guard::Optional) -> bool {
    match v {
        Val::Const { n } => *n == ABSENT_SLOT,
        Val::Ite { t, f, .. } => has_absent(t, opt) || has_absent(f, opt),
        // a field that may be absent, answered: absent when not held
        Val::Atom { a: mithaq_ir::Atom::Fact { read, field } } => opt.contains(&(*read, *field)),
        // (3J) the first row's field of a top read, as its `fact`
        v => crate::export::guard::first_row(v).is_some_and(|a| opt.contains(&a)),
    }
}

pub fn guarded_value(v: &Val, opt: &crate::export::guard::Optional) -> Val {
    match v {
        Val::Atom { a: a @ mithaq_ir::Atom::Fact { read, field } } if opt.contains(&(*read, *field)) => Val::Ite {
            cond: Box::new(mithaq_ir::Pred::Holds { a: a.clone() }),
            t: Box::new(v.clone()),
            f: Box::new(Val::constant(0)),
        },
        Val::Ite { cond, t, f } => Val::Ite { cond: cond.clone(), t: Box::new(guarded_value(t, opt)), f: Box::new(guarded_value(f, opt)) },
        o if crate::export::guard::first_row(o).is_some_and(|a| opt.contains(&a)) => {
            let (read, field) = crate::export::guard::first_row(o).unwrap();
            Val::Ite { cond: Box::new(mithaq_ir::Pred::Holds { a: mithaq_ir::Atom::Fact { read, field } }), t: Box::new(o.clone()), f: Box::new(Val::constant(0)) }
        }
        o => absent_as_zero(o),
    }
}

/// A slot's value, an absent leaf written 0 (its `holds` slot tells it apart).
pub fn absent_as_zero(v: &Val) -> Val {
    match v {
        Val::Const { n } if *n == ABSENT_SLOT => Val::constant(0),
        Val::Ite { cond, t, f } => Val::Ite { cond: cond.clone(), t: Box::new(absent_as_zero(t)), f: Box::new(absent_as_zero(f)) },
        o => o.clone(),
    }
}

/// A slot's `holds`: 0 where absent, `holds(a)` for a read atom (itself possibly absent), else 1.
fn holds_of(v: &Val) -> Val {
    match v {
        Val::Const { n } if *n == ABSENT_SLOT => Val::constant(0),
        Val::Ite { cond, t, f } => {
            let (t, f) = (holds_of(t), holds_of(f));
            if t == f {
                t
            } else {
                Val::Ite { cond: cond.clone(), t: Box::new(t), f: Box::new(f) }
            }
        }
        Val::Atom { a } => Val::Holds { a: a.clone() },
        o if crate::export::guard::first_row(o).is_some() => {
            let (read, field) = crate::export::guard::first_row(o).unwrap();
            Val::Holds { a: mithaq_ir::Atom::Fact { read, field } }
        }
        _ => Val::constant(1),
    }
}

/// Absent is absent: every payload position some branch may leave out keeps its value slot (absent
/// written 0) and gets a `holds` slot (the pair), appended after the branch's own slots in position
/// order, so declared positions (`PayloadDecl`) stay. Gives the positions paired.
pub fn pair_absent_slots(own: &mut Vec<Val>, cases: &mut [mithaq_ir::DeedCase], opt: &crate::export::guard::Optional) -> Vec<usize> {
    let mut paired: BTreeSet<usize> = BTreeSet::new();
    for p in std::iter::once(&*own).chain(cases.iter().map(|c| &c.payload)) {
        paired.extend(p.iter().enumerate().filter(|(_, v)| has_absent(v, opt)).map(|(i, _)| i));
    }
    for p in std::iter::once(own).chain(cases.iter_mut().map(|c| &mut c.payload)) {
        let holds: Vec<Val> = paired.iter().filter(|s| **s < p.len()).map(|s| holds_of(&p[*s])).collect();
        for (i, v) in p.iter_mut().enumerate() {
            *v = if paired.contains(&i) { guarded_value(v, opt) } else { absent_as_zero(v) };
        }
        p.extend(holds);
    }
    paired.into_iter().collect()
}
