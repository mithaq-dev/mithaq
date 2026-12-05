//! A fold over selections the deed reads as its own writes leave them (`Sel::as_written`, mithaq's
//! `DeedTrace::written_folds`): its sources become `query (asWritten <the read's query> upTo)`,
//! `upTo` the branch's writes before the fold.
//!
//! `upTo` counts top-level writes of the branch (Lean's `branchEnv`). A fold inside a `when` body
//! after a write of the same body to a kind it reads has no such prefix. Those sites are returned,
//! not rewritten (the caller refuses or names them).

use std::collections::BTreeSet;

use mithaq_ir::{Deed, FnId, KindId, Query, Read, ReadKind, ReadSource, Val, Write};

/// A fold the export could not write as an `asWritten` read: where, and why.
#[derive(Clone, Debug)]
pub struct Unexpressed {
    pub at: String,
    pub why: String,
}

/// Rewrite every fold of `deed` named in `written` (by `FnId`) as read `asWritten`.
/// Returns the sites rewritten and the sites it cannot express.
pub fn apply(deed: &mut Deed, written: &BTreeSet<FnId>) -> (Vec<String>, Vec<Unexpressed>) {
    let mut done = Vec::new();
    let mut not = Vec::new();
    if written.is_empty() {
        return (done, not);
    }
    let reads = deed.reads.clone();
    split_whens(&mut deed.writes, written, &reads, "deed", &mut done);
    for (i, c) in deed.cases.iter_mut().enumerate() {
        split_whens(&mut c.writes, written, &reads, &format!("cases[{i}]"), &mut done);
    }
    branch(&reads, written, "deed", &mut deed.writes, &mut deed.payload, &mut deed.owed, &mut done, &mut not);
    for (i, c) in deed.cases.iter_mut().enumerate() {
        let mut no_owed = Vec::new();
        let owed = c.owed.as_mut().unwrap_or(&mut no_owed);
        branch(&reads, written, &format!("cases[{i}]"), &mut c.writes, &mut c.payload, owed, &mut done, &mut not);
    }
    // a fold read as written outside every branch (a read, a precondition, a case's condition)
    let mut stray = Vec::new();
    for p in &deed.premises {
        each_fold_pred(&p.holds, &mut |f, _| stray.push(f));
    }
    for c in &deed.cases {
        each_fold_pred(&c.when, &mut |f, _| stray.push(f));
    }
    if stray.iter().any(|f| written.contains(f)) {
        not.push(Unexpressed { at: "preconditions / case conditions".into(), why: "a read as written outside a branch".into() });
    }
    (done, not)
}

#[allow(clippy::too_many_arguments)]
fn branch(
    reads: &[Read],
    written: &BTreeSet<FnId>,
    at: &str,
    writes: &mut [Write],
    payload: &mut [Val],
    owed: &mut [Write],
    done: &mut Vec<String>,
    not: &mut Vec<Unexpressed>,
) {
    let kinds_written: Vec<BTreeSet<KindId>> = writes.iter().map(leaf_kinds).collect();
    for j in 0..writes.len() {
        let (before_kinds, _) = leaves_before_fold(&writes[j], written, reads);
        let r2 = in_each_body(&writes[j], written, reads);
        let up = |src_kinds: &BTreeSet<KindId>| trim(&kinds_written[..j], src_kinds);
        let ok = before_kinds.is_none() && r2.is_none();
        let why = match r2 {
            Some(Some(n)) => Some(format!("a fold read as written inside an `each` body: `upTo` {n} of its innermost body, which the IR does not carry")),
            Some(None) => Some("a fold read as written inside an `each` body, in a `when` after that `when`'s own writes (no R2 prefix names it)".to_string()),
            None => before_kinds.is_some().then(|| "a fold read as written inside a `when` body after a write of the same body to a kind it reads".to_string()),
        };
        let w = &mut writes[j];
        rewrite_write(w, written, reads, &mut |srcs| {
            if !ok {
                return None;
            }
            Some(up(srcs))
        }, &format!("{at}.writes[{j}]"), done, not, why);
    }
    let n = writes.len();
    for (i, v) in payload.iter_mut().enumerate() {
        rewrite_val(v, written, reads, &mut |srcs| Some(trim(&kinds_written[..n], srcs)), &format!("{at}.payload[{i}]"), done);
    }
    for (i, w) in owed.iter_mut().enumerate() {
        rewrite_write(w, written, reads, &mut |srcs| Some(trim(&kinds_written[..n], srcs)), &format!("{at}.outbox[{i}]"), done, not, None);
    }
}

/// Split a top-level `when` before a body write holding a fold read as written over a kind an
/// earlier write of the same body writes: `when c {A; B}` is `when c {A}; when c {B}` (a condition
/// is over the state as read), and `upTo` then names `A`. Each split is listed (`when split`).
fn split_whens(writes: &mut Vec<Write>, written: &BTreeSet<FnId>, reads: &[Read], at: &str, done: &mut Vec<String>) {
    let mut out = Vec::with_capacity(writes.len());
    for w in writes.drain(..) {
        let Write::When { cond, body } = w else {
            out.push(w);
            continue;
        };
        let mut cur: Vec<Write> = Vec::new();
        let mut seen: BTreeSet<KindId> = BTreeSet::new();
        for b in body {
            let mut srcs = BTreeSet::new();
            each_fold_write(&b, &mut |f, sources| {
                if written.contains(&f) {
                    srcs.extend(source_kinds(sources, reads));
                }
            });
            if !cur.is_empty() && !seen.is_disjoint(&srcs) {
                done.push(format!("{at}.writes[{}] when split", out.len()));
                out.push(Write::When { cond: cond.clone(), body: std::mem::take(&mut cur) });
                seen.clear();
            }
            seen.extend(leaf_kinds(&b));
            cur.push(b);
        }
        out.push(Write::When { cond, body: cur });
    }
    *writes = out;
}

/// The writes before the fold that matter: `upTo` is the prefix up to the last write to a kind the
/// fold reads (later writes of other kinds leave its rows as they are; the same meaning).
fn trim(prefix: &[BTreeSet<KindId>], src_kinds: &BTreeSet<KindId>) -> u64 {
    prefix.iter().rposition(|ks| !ks.is_disjoint(src_kinds)).map_or(0, |i| i as u64 + 1)
}

/// Inside top-level write `w`: `Some(kinds)` when a leaf write before the first written fold writes a
/// kind that fold reads (the in-body prefix Lean's `upTo` cannot name); `None` otherwise.
fn leaves_before_fold(w: &Write, written: &BTreeSet<FnId>, reads: &[Read]) -> (Option<BTreeSet<KindId>>, ()) {
    let mut seen: BTreeSet<KindId> = BTreeSet::new();
    let mut bad = None;
    let mut found = false;
    walk_leaves(w, &mut |leaf| {
        if found {
            return;
        }
        let mut srcs = BTreeSet::new();
        each_fold_write(leaf, &mut |f, sources| {
            if written.contains(&f) {
                srcs.extend(source_kinds(sources, reads));
            }
        });
        if !srcs.is_empty() {
            found = true;
            // `in_each_body` names its `upTo`)
            let body = if matches!(w, Write::Each { .. }) { leaf_kinds(w) } else { seen.clone() };
            if !body.is_disjoint(&srcs) {
                bad = Some(body);
            }
            return;
        }
        seen.extend(leaf_kinds(leaf));
    });
    (bad, ())
}

/// A fold read as written inside an `each` body of `w`: `Some(Some(n))`, its `upTo` in its
/// innermost `each` body; `Some(None)` where it sits in a `when` of that body (the `when`'s own
/// earlier writes have no prefix); `None` where no `each` body of `w` holds one.
fn in_each_body(w: &Write, written: &BTreeSet<FnId>, reads: &[Read]) -> Option<Option<u64>> {
    match w {
        Write::When { body, .. } => body.iter().find_map(|b| in_each_body(b, written, reads)),
        Write::Each { body, .. } => {
            let kinds: Vec<BTreeSet<KindId>> = body.iter().map(leaf_kinds).collect();
            for (i, b) in body.iter().enumerate() {
                if matches!(b, Write::Each { .. }) {
                    if let Some(r) = in_each_body(b, written, reads) {
                        return Some(r);
                    }
                    continue;
                }
                let mut srcs = BTreeSet::new();
                each_fold_write(b, &mut |f, sources| {
                    if written.contains(&f) {
                        srcs.extend(source_kinds(sources, reads));
                    }
                });
                if !srcs.is_empty() {
                    let in_when = matches!(b, Write::When { body, .. } if body.len() > 1);
                    return Some((!in_when).then(|| trim(&kinds[..i], &srcs)));
                }
            }
            None
        }
        _ => None,
    }
}

fn walk_leaves(w: &Write, f: &mut dyn FnMut(&Write)) {
    match w {
        Write::When { body, .. } | Write::Each { body, .. } => {
            // the body's leaves; an `each`'s items / a `when`'s condition read before any of them
            f(&strip(w));
            for b in body {
                walk_leaves(b, f);
            }
        }
        _ => f(w),
    }
}

/// `w` without its body (its condition and items only).
fn strip(w: &Write) -> Write {
    match w {
        Write::When { cond, .. } => Write::When { cond: cond.clone(), body: vec![] },
        Write::Each { items, joins, cond, .. } => Write::Each { items: items.clone(), joins: joins.clone(), cond: cond.clone(), body: vec![] },
        other => other.clone(),
    }
}

fn leaf_kinds(w: &Write) -> BTreeSet<KindId> {
    let mut out = BTreeSet::new();
    fn go(w: &Write, out: &mut BTreeSet<KindId>) {
        match w {
            Write::Insert { kind, .. } | Write::Set { kind, .. } | Write::Delete { kind, .. } | Write::Unset { kind, .. } | Write::Fill { kind, .. } => {
                out.insert(*kind);
            }
            Write::WhereOp { query, .. } => {
                out.insert(mithaq_ir::query_root_kind(query));
            }
            Write::When { body, .. } | Write::Each { body, .. } => body.iter().for_each(|b| go(b, out)),
            Write::Message { .. } => {}
            Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
        }
    }
    go(w, &mut out);
    out
}

fn source_kinds(sources: &[ReadSource], reads: &[Read]) -> BTreeSet<KindId> {
    sources
        .iter()
        .map(|s| match s {
            ReadSource::Top { read } => reads[*read as usize].kind,
            ReadSource::Query { q } => mithaq_ir::query_root_kind(q),
        })
        .collect()
}

/// The source `s` read as written: a top read's own query, or the inline query, under `asWritten`.
fn as_written(s: &ReadSource, reads: &[Read], up_to: u64) -> Option<ReadSource> {
    let inner = match s {
        ReadSource::Top { read } => match &reads[*read as usize].spec {
            ReadKind::Select { q } => q.clone(),
            ReadKind::ByKey { .. } => return None,
        },
        ReadSource::Query { q } => (**q).clone(),
    };
    Some(ReadSource::Query { q: Box::new(Query::AsWritten { inner: Box::new(inner), up_to }) })
}

#[allow(clippy::too_many_arguments)]
fn rewrite_write(
    w: &mut Write,
    written: &BTreeSet<FnId>,
    reads: &[Read],
    up: &mut dyn FnMut(&BTreeSet<KindId>) -> Option<u64>,
    at: &str,
    done: &mut Vec<String>,
    not: &mut Vec<Unexpressed>,
    in_body: Option<String>,
) {
    let mut missed = false;
    each_val_mut_write(w, &mut |v| {
        rewrite_val_inner(v, written, reads, up, &mut |r| match r {
            Ok(()) => {}
            Err(()) => missed = true,
        }, done, at)
    });
    if missed {
        not.push(Unexpressed {
            at: at.to_string(),
            why: in_body.unwrap_or_else(|| "a fold read as written over a keyed read".into()),
        });
    }
}

fn rewrite_val(v: &mut Val, written: &BTreeSet<FnId>, reads: &[Read], up: &mut dyn FnMut(&BTreeSet<KindId>) -> Option<u64>, at: &str, done: &mut Vec<String>) {
    rewrite_val_inner(v, written, reads, up, &mut |_| {}, done, at);
}

fn rewrite_val_inner(
    v: &mut Val,
    written: &BTreeSet<FnId>,
    reads: &[Read],
    up: &mut dyn FnMut(&BTreeSet<KindId>) -> Option<u64>,
    res: &mut dyn FnMut(Result<(), ()>),
    done: &mut Vec<String>,
    at: &str,
) {
    each_val_mut(v, &mut |x| {
        if let Val::OpaqueFold { fn_id, sources, .. } = x {
            if written.contains(fn_id) {
                let ks = source_kinds(sources, reads);
                match up(&ks) {
                    Some(n) => {
                        let new: Option<Vec<ReadSource>> = sources.iter().map(|s| as_written(s, reads, n)).collect();
                        match new {
                            Some(ns) => {
                                *sources = ns;
                                done.push(format!("{at} fn {fn_id} upTo {n}"));
                                res(Ok(()));
                            }
                            None => res(Err(())),
                        }
                    }
                    None => res(Err(())),
                }
            }
        }
    });
}

/// Every top `Val` inside `w` (its keys, values, items, payloads), mutably.
fn each_val_mut_write(w: &mut Write, f: &mut dyn FnMut(&mut Val)) {
    match w {
        Write::Insert { key, fields, .. } => {
            f(key);
            fields.iter_mut().for_each(|(_, v)| f(v));
        }
        Write::Set { key, mode, if_absent, .. } => {
            f(key);
            match mode {
                mithaq_ir::UpdateMode::Fixed { val, .. } | mithaq_ir::UpdateMode::Live { val } | mithaq_ir::UpdateMode::ValueCas { val, .. } => f(val),
            }
            if_absent.iter_mut().flatten().for_each(|(_, v)| f(v));
        }
        Write::Delete { key, .. } | Write::Unset { key, .. } => f(key),
        Write::Fill { key, val, .. } => {
            f(key);
            f(val);
        }
        Write::WhereOp { action, .. } => {
            if let mithaq_ir::WhereAction::Set { val, .. } = action {
                f(val);
            }
        }
        Write::When { body, .. } => body.iter_mut().for_each(|b| each_val_mut_write(b, f)),
        Write::Each { items, body, .. } => {
            if let mithaq_ir::Items::Opaque { v } = items {
                f(v);
            }
            body.iter_mut().for_each(|b| each_val_mut_write(b, f));
        }
        Write::Message { payload, .. } => payload.iter_mut().for_each(|(_, v)| f(v)),
        Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
    }
}

/// Every value node of `v` (pre-order) that may be an `opaqueFold`, mutably.
fn each_val_mut(v: &mut Val, f: &mut dyn FnMut(&mut Val)) {
    f(v);
    match v {
        Val::Bin { l, r, .. } => {
            each_val_mut(l, f);
            each_val_mut(r, f);
        }
        Val::Ite { t, f: e, .. } => {
            each_val_mut(t, f);
            each_val_mut(e, f);
        }
        Val::Apply { args, .. } | Val::OpaqueFold { args, .. } => args.iter_mut().for_each(|a| each_val_mut(a, f)),
        Val::InList { v, .. } | Val::Among { v, .. } => each_val_mut(v, f),
        Val::ListFold { body, .. } => each_val_mut(body, f),
        _ => {}
    }
}

/// Every `opaqueFold` (fn, sources) inside a write.
fn each_fold_write(w: &Write, f: &mut dyn FnMut(FnId, &[ReadSource])) {
    let mut w = w.clone();
    each_val_mut_write(&mut w, &mut |v| {
        each_val_mut(v, &mut |x| {
            if let Val::OpaqueFold { fn_id, sources, .. } = x {
                f(*fn_id, sources);
            }
        })
    });
}

/// Every `opaqueFold` fn inside a predicate (its compared values).
fn each_fold_pred(p: &mithaq_ir::Pred, f: &mut dyn FnMut(FnId, ())) {
    let s = serde_json::to_value(p).unwrap_or_default();
    fn go(x: &serde_json::Value, f: &mut dyn FnMut(FnId, ())) {
        match x {
            serde_json::Value::Array(xs) => xs.iter().for_each(|v| go(v, f)),
            serde_json::Value::Object(m) => {
                if m.get("tag").and_then(|t| t.as_str()) == Some("opaqueFold") {
                    if let Some(n) = m.get("fn").and_then(|n| n.as_u64()) {
                        f(n, ());
                    }
                }
                m.values().for_each(|v| go(v, f));
            }
            _ => {}
        }
    }
    go(&s, f);
}

