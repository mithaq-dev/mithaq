//! Small IR predicate/value query helpers and `found_key_input_pass` rewrites.

use std::collections::BTreeSet;

use mithaq_ir::{Deed, FieldId, KindId, Pred, ReadId, Val, Write};

use super::DeedSide;

pub(super) fn pred_has_inline_query(p: &Pred) -> bool {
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

pub(super) fn val_has_inline_query(v: &Val) -> bool {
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

pub(super) fn pred_reads_fact(p: &Pred, read: ReadId, field: FieldId) -> bool {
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

pub(super) fn val_contains_input(v: &Val) -> bool {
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

pub(super) fn val_contains_fact_or_keyof(v: &Val) -> bool {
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

pub(super) fn rewrite_insert_field_val(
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

/// A call-only value: canonical `mithaq_ir::call_only_val`.
pub(super) fn val_is_call_only(v: &Val) -> bool {
    mithaq_ir::call_only_val(v)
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
        Val::ListFold { joins, body, extra, .. } => {
            for j in joins {
                rewrite_key_of_source(&mut j.source, pairs, n);
                for (_, x) in &mut j.on {
                    rewrite_key_of_val(x, pairs, n);
                }
            }
            rewrite_key_of_val(body, pairs, n);
            for x in extra {
                rewrite_key_of_val(x, pairs, n);
            }
        }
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
pub(super) fn rewrite_key_of_write(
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

pub(super) fn val_reads_fact(v: &Val, read: ReadId, field: FieldId) -> bool {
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

