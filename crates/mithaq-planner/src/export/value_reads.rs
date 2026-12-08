//! (Lean) A declared read used only through one simple aggregate, which the landing re-checks: a
//! `value` read entry (`{"at": "/reads/<z>/spec/q", "as": "value"}`).
//!
//! Lean's `readValueListed` (`Deed/Check/Isolation/Unlocked.lean:170-177`) credits such an entry on
//! a top-level read `z` when the deed rests on its reads (`restsOnReads`), the keeper of the arena
//! it decides in is required a read validation (`requiresReadValidation`), read `z` is a local bare
//! `scan` or `filter (scan...)` (`Meaning.localValueScanQuery`: no declared read and no inline kind
//! in its predicate) of a kind of that arena, and **every** occurrence of `z` anywhere in the deed
//! is the same simple aggregate `count`/`sum f`/`max f`/`min f` (`Meaning.uniqueSimpleAggOfRead`).
//!
//! The structural half is Lean's, ported (`local_value_scan_query`, `unique_simple_agg_of_read`).
//! The half Lean cannot see is the store's: an entry claims the landing re-checks the aggregate, so
//! it is written only where **every writing path** of the trace asks, in its keeper's arena, a
//! question the store answers with a guarded re-check that names that exact aggregate (the same
//! selection, the same op and field). A path that does not would leave the claim unchecked on it:
//! an over-claim.

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::{
    AggregateOp, ArenaId, Atom, BeforeMsg, Claim, ClaimOwner, Clause, Deed, DiffTerm, FieldId,
    GroupingSpec, InsertConflict, Items, Join, KindId, OptimisticCheck, OptimisticClause, PickOp,
    Pred, Query, Read, ReadId, ReadKind, ReadSource, ScanAs, ScanEntry, Staged, UniqueFilter,
    UpdateMode, Val, WhereAction, Write,
};
use mithaq::inspect::{Expr, Outcome, SelRef};

use crate::export::env::{DeedEnv, NOTES_CODE};
use crate::{inserted_kinds, kinds_read, path_questions, Deployment, Index, Verdict};


/// The pointer an entry on read `z` names.
fn at_of(z: ReadId) -> String {
    format!("/reads/{z}/spec/q")
}

/// Lean `Meaning.isValueScanQuery`: a bare `scan` or a `filter` right above one.
fn is_value_scan_query(q: &Query) -> bool {
    match q {
        Query::Scan { .. } => true,
        Query::Filter { inner, .. } => matches!(&**inner, Query::Scan { .. }),
        Query::Limit { .. } | Query::AsWritten { .. } => false,
    }
}

/// Lean `Meaning.localValueScanQuery`: read `r`'s query is a bare `scan` or `filter (scan ...)` that
/// reads no declared read (`readsOfQueryRaw`) and no inline kind (`innerKindsOfQuery`).
pub fn local_value_scan_query(r: &Read) -> Option<&Query> {
    let ReadKind::Select { q } = &r.spec else { return None };
    if !is_value_scan_query(q) || !mithaq_ir::analyze::reads_of_query(q).is_empty() {
        return None;
    }
    // Lean's `innerKindsOfQuery` counts the kinds the predicates read, not the scanned kind
    let inner_kinds = match q {
        Query::Scan { when, .. } => when.as_ref().map_or(true, |p| mithaq_ir::analyze::kinds_read_in_pred(p).is_empty()),
        Query::Filter { inner, when } => {
            let Query::Scan { when: base, .. } = &**inner else { return None };
            base.as_ref().map_or(true, |p| mithaq_ir::analyze::kinds_read_in_pred(p).is_empty())
                && mithaq_ir::analyze::kinds_read_in_pred(when).is_empty()
        }
        Query::Limit { .. } | Query::AsWritten { .. } => false,
    };
    inner_kinds.then_some(q)
}

/// A simple aggregate op (`count`, `sum f`, `max f`, `min f`): Lean `SimpleAgg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Simple {
    Count,
    Sum(FieldId),
    Max(FieldId),
    Min(FieldId),
}

impl Simple {
    /// Lean `SimpleAgg.ofOp?`: `None` for a compound aggregate (`sumJoined`).
    fn of_op(op: &AggregateOp) -> Option<Simple> {
        match op {
            AggregateOp::Count => Some(Simple::Count),
            AggregateOp::Sum { field } => Some(Simple::Sum(*field)),
            AggregateOp::Max { field } => Some(Simple::Max(*field)),
            AggregateOp::Min { field } => Some(Simple::Min(*field)),
            AggregateOp::SumJoined { .. } => None,
        }
    }
}

/// Lean `AggUse`: no use of the read seen yet, one simple aggregate, or a use that is not one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AggUse {
    None,
    One(Simple),
    Conflict,
}

impl AggUse {
    /// Lean `AggUse.merge`.
    fn merge(self, o: AggUse) -> AggUse {
        match (self, o) {
            (AggUse::None, u) | (u, AggUse::None) => u,
            (AggUse::One(a), AggUse::One(b)) if a == b => AggUse::One(a),
            _ => AggUse::Conflict,
        }
    }
}

/// Lean `Meaning.dependentValue`: the value a `dependent` entry is.
fn dependent_value(s: &Staged) -> Val {
    if let Some(v) = &s.source {
        return v.clone();
    }
    let source = ReadSource::Top { read: s.read };
    match &s.pick {
        None => Val::Atom { a: Atom::Fact { read: s.read, field: s.field } },
        Some(PickOp::Order(o)) => Val::OrderStatistic { source, op: o.clone(), field: Some(s.field) },
        Some(PickOp::Aggregate(a)) => Val::Aggregate { source, op: a.clone(), field: Some(s.field) },
    }
}

fn conflict(z: ReadId, read: ReadId, u: &mut AggUse) {
    if read == z {
        *u = AggUse::Conflict;
    }
}

fn use_atom(z: ReadId, a: &Atom, u: &mut AggUse) {
    match a {
        Atom::Fact { read, .. } | Atom::KeyOf { read } => conflict(z, *read, u),
        Atom::Input { .. } | Atom::Slot { .. } | Atom::Old => {}
    }
}

fn use_source(z: ReadId, s: &ReadSource, u: &mut AggUse) {
    match s {
        ReadSource::Top { read } => conflict(z, *read, u),
        ReadSource::Query { q } => use_query(z, q, u),
    }
}

fn use_order(z: ReadId, op: &mithaq_ir::OrderStatisticOp, u: &mut AggUse) {
    match op {
        mithaq_ir::OrderStatisticOp::Nth { index } => use_val(z, index, u),
    }
}

/// Lean `aggUseOfAggregateOp`: a simple op names no read; a joined sum does.
fn use_agg_op(z: ReadId, op: &AggregateOp, u: &mut AggUse) {
    match op {
        AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => {}
        AggregateOp::SumJoined { joins, body } => {
            for j in joins {
                use_join(z, j, u);
            }
            use_val(z, body, u);
        }
    }
}

fn use_val(z: ReadId, v: &Val, u: &mut AggUse) {
    match v {
        Val::Const { .. } => {}
        Val::Atom { a } | Val::Holds { a } => use_atom(z, a, u),
        Val::Bin { l, r, .. } => {
            use_val(z, l, u);
            use_val(z, r, u);
        }
        Val::Ite { cond, t, f } => {
            use_pred(z, cond, u);
            use_val(z, t, u);
            use_val(z, f, u);
        }
        Val::Apply { args, .. } => {
            for a in args {
                use_val(z, a, u);
            }
        }
        Val::InList { v, .. } => use_val(z, v, u),
        Val::OpaqueRead { reads, .. } => {
            if reads.contains(&z) {
                *u = AggUse::Conflict;
            }
        }
        Val::OpaqueFold { sources, args, .. } => {
            for s in sources {
                use_source(z, s, u);
            }
            for a in args {
                use_val(z, a, u);
            }
        }
        Val::OrderStatistic { source, op, .. } => {
            use_source(z, source, u);
            use_order(z, op, u);
        }
        // Lean: `top z` with a simple op is the one use; any other source is walked as usual
        Val::Aggregate { source, op, .. } => match source {
            ReadSource::Top { read } => {
                if *read == z {
                    let one = match Simple::of_op(op) {
                        Some(s) => AggUse::One(s),
                        None => AggUse::Conflict,
                    };
                    *u = u.merge(one);
                } else {
                    use_agg_op(z, op, u);
                }
            }
            ReadSource::Query { q } => {
                use_query(z, q, u);
                use_agg_op(z, op, u);
            }
        },
        Val::Among { source, v } => {
            use_source(z, source, u);
            use_val(z, v, u);
        }
        Val::ListFold { joins, body, extra, .. } => {
            for j in joins {
                use_join(z, j, u);
            }
            use_val(z, body, u);
            for v in extra {
                use_val(z, v, u);
            }
        }
        Val::Carries { read, scope, .. } => {
            if *read == z || scope.iter().any(|(r, _)| *r == z) {
                *u = AggUse::Conflict;
            }
        }
    }
}

fn use_query(z: ReadId, q: &Query, u: &mut AggUse) {
    match q {
        Query::Scan { when, .. } => {
            if let Some(p) = when {
                use_pred(z, p, u);
            }
        }
        Query::Limit { inner, n, .. } => {
            use_query(z, inner, u);
            use_val(z, n, u);
        }
        Query::Filter { inner, when } => {
            use_query(z, inner, u);
            use_pred(z, when, u);
        }
        Query::AsWritten { inner, .. } => use_query(z, inner, u),
    }
}

fn use_join(z: ReadId, j: &Join, u: &mut AggUse) {
    use_source(z, &j.source, u);
    for (_, v) in &j.on {
        use_val(z, v, u);
    }
}

fn use_items(z: ReadId, it: &Items, u: &mut AggUse) {
    match it {
        Items::List { .. } => {}
        Items::Source { s } => use_source(z, s, u),
        Items::Opaque { v } => use_val(z, v, u),
    }
}

fn use_terms(z: ReadId, ts: &[DiffTerm], u: &mut AggUse) {
    for t in ts {
        match t {
            DiffTerm::Field { .. } => {}
            DiffTerm::Val { v } => use_val(z, v, u),
        }
    }
}

fn use_pred(z: ReadId, p: &Pred, u: &mut AggUse) {
    match p {
        Pred::Cmp { l, r, .. } => {
            use_val(z, l, u);
            use_val(z, r, u);
        }
        Pred::Holds { a } => use_atom(z, a, u),
        Pred::InList { v, .. } => use_val(z, v, u),
        Pred::InTuple { pairs, .. } => {
            for (v, _) in pairs {
                use_val(z, v, u);
            }
        }
        Pred::Not { p } => use_pred(z, p, u),
        Pred::And { ps } | Pred::Or { ps } => {
            for p in ps {
                use_pred(z, p, u);
            }
        }
        Pred::Found { source } => use_source(z, source, u),
        Pred::CountAtLeast { source, n } => {
            use_source(z, source, u);
            use_val(z, n, u);
        }
        Pred::Follow { key, when, .. } => {
            use_val(z, key, u);
            use_pred(z, when, u);
        }
        Pred::Diffs { read, key, terms, .. } => {
            conflict(z, *read, u);
            use_val(z, key, u);
            use_terms(z, terms, u);
        }
        Pred::Unmarked { read } => conflict(z, *read, u),
        Pred::Every { items, joins, body } => {
            use_items(z, items, u);
            for j in joins {
                use_join(z, j, u);
            }
            use_pred(z, body, u);
        }
    }
}

fn use_unique_filter(z: ReadId, f: &UniqueFilter, u: &mut AggUse) {
    match f {
        UniqueFilter::All | UniqueFilter::WhereHeld => {}
        UniqueFilter::WherePred { when } => use_pred(z, when, u),
    }
}

fn use_mode(z: ReadId, m: &UpdateMode, u: &mut AggUse) {
    match m {
        UpdateMode::Fixed { val, .. } | UpdateMode::Live { val } | UpdateMode::ValueCas { val, .. } => {
            use_val(z, val, u)
        }
    }
}

fn use_action(z: ReadId, a: &WhereAction, u: &mut AggUse) {
    match a {
        WhereAction::Delete => {}
        WhereAction::Set { val, .. } => use_val(z, val, u),
    }
}

fn use_write(z: ReadId, w: &Write, u: &mut AggUse) {
    match w {
        Write::Insert { key, fields, on_conflict, .. } => {
            use_val(z, key, u);
            for (_, v) in fields {
                use_val(z, v, u);
            }
            if let InsertConflict::Nothing { filter, .. } = on_conflict {
                use_unique_filter(z, filter, u);
            }
        }
        Write::Set { key, mode, if_absent, .. } => {
            use_val(z, key, u);
            use_mode(z, mode, u);
            if let Some(fs) = if_absent {
                for (_, v) in fs {
                    use_val(z, v, u);
                }
            }
        }
        Write::Delete { key, .. } | Write::Unset { key, .. } => use_val(z, key, u),
        Write::Fill { key, val, .. } => {
            use_val(z, key, u);
            use_val(z, val, u);
        }
        Write::WhereOp { query, action } => {
            use_query(z, query, u);
            use_action(z, action, u);
        }
        Write::When { cond, body } => {
            use_pred(z, cond, u);
            for w in body {
                use_write(z, w, u);
            }
        }
        Write::Each { items, joins, cond, body } => {
            use_items(z, items, u);
            for j in joins {
                use_join(z, j, u);
            }
            if let Some(c) = cond {
                use_pred(z, c, u);
            }
            for w in body {
                use_write(z, w, u);
            }
        }
        Write::Message { payload, .. } => {
            for (_, v) in payload {
                use_val(z, v, u);
            }
        }
        Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
    }
}

fn use_before(z: ReadId, b: &BeforeMsg, u: &mut AggUse) {
    for w in &b.writes {
        use_write(z, w, u);
    }
    for (_, v) in &b.notes {
        use_val(z, v, u);
    }
}

/// Lean `aggUseOfLockGranule` (a claim's granule).
fn use_owner(z: ReadId, c: &ClaimOwner, u: &mut AggUse) {
    match c {
        ClaimOwner::Values { vals } => {
            for v in vals {
                use_val(z, v, u);
            }
        }
        ClaimOwner::PerItem { .. } => {}
        ClaimOwner::GroupOf { key, set, .. } => {
            use_val(z, key, u);
            for (_, v) in set {
                use_val(z, v, u);
            }
        }
        ClaimOwner::GroupOfTarget { set, .. } => {
            for (_, v) in set {
                use_val(z, v, u);
            }
        }
        ClaimOwner::Selected { .. } | ClaimOwner::GroupOfWhere { .. } => {}
        ClaimOwner::PerRow { read, vals } => {
            conflict(z, *read, u);
            for v in vals {
                use_val(z, v, u);
            }
        }
    }
}

fn use_claim(z: ReadId, c: &Claim, u: &mut AggUse) {
    use_owner(z, &c.owner, u)
}

fn use_optimistic(z: ReadId, o: &OptimisticCheck, u: &mut AggUse) {
    match o {
        OptimisticCheck::RowCas { read, .. } => conflict(z, *read, u),
        OptimisticCheck::LeaseCheck(c) => use_claim(z, c, u),
        OptimisticCheck::ReadsSnapshot { scans } => {
            for s in scans {
                if let Some(w) = &s.when {
                    use_pred(z, w, u);
                }
            }
        }
    }
}

/// Lean `Meaning.uniqueSimpleAggOfRead`: `Some s` iff read `z` is used at least once in `d` and
/// every occurrence of `z` anywhere in it is `Aggregate { source: Top z, op: s }`.
fn unique_simple_agg_of_read(d: &Deed, z: ReadId) -> Option<Simple> {
    let mut u = AggUse::None;
    for r in &d.reads {
        match &r.spec {
            ReadKind::ByKey { key } => use_val(z, key, &mut u),
            ReadKind::Select { q } => use_query(z, q, &mut u),
        }
    }
    for p in &d.premises {
        use_pred(z, &p.holds, &mut u);
    }
    for w in &d.writes {
        use_write(z, w, &mut u);
    }
    for v in &d.payload {
        use_val(z, v, &mut u);
    }
    for (_, v) in &d.notes {
        use_val(z, v, &mut u);
    }
    for s in &d.staged {
        use_val(z, &dependent_value(s), &mut u);
    }
    for c in &d.cases {
        use_pred(z, &c.when, &mut u);
        for w in &c.writes {
            use_write(z, w, &mut u);
        }
        for v in &c.payload {
            use_val(z, v, &mut u);
        }
        if let Some(bs) = &c.before {
            for b in bs {
                use_before(z, b, &mut u);
            }
        }
        if let Some(ws) = &c.owed {
            for w in ws {
                use_write(z, w, &mut u);
            }
        }
        for s in &c.sagas {
            if let Some(iv) = &s.if_version {
                conflict(z, iv.read, &mut u);
            }
        }
    }
    for b in &d.before {
        use_before(z, b, &mut u);
    }
    for w in &d.owed {
        use_write(z, w, &mut u);
    }
    for s in &d.sagas {
        if let Some(iv) = &s.if_version {
            conflict(z, iv.read, &mut u);
        }
    }
    for m in &d.marks {
        if m.scope.contains(&z) {
            u = AggUse::Conflict;
        }
    }
    for c in &d.protections.pessimistic {
        use_claim(z, c, &mut u);
    }
    for o in &d.protections.optimistic {
        use_optimistic(z, o, &mut u);
    }
    match u {
        AggUse::One(s) => Some(s),
        AggUse::None | AggUse::Conflict => None,
    }
}

/// `pk::apply` (Lean) reads a bare scan that pins every key column of its kind to a call value or a
/// constant as a read **by key**, a stronger credit than a `value` entry (and it leaves such a read
/// a scan where a scan validation names it, `pk.rs`).
fn pk_would_key(kind: &str, q: &Query) -> bool {
    let Query::Scan { when: Some(when), .. } = q else { return false };
    let Some(info) = mithaq::inspect::kind_info(kind) else { return false };
    if info.key.is_empty() {
        return false;
    }
    let key_ids: Vec<FieldId> = info
        .key
        .iter()
        .filter_map(|k| info.fields.iter().position(|(f, _)| f == k).map(|p| p as FieldId))
        .collect();
    let plain = |v: &Val| matches!(v, Val::Const { .. } | Val::Atom { a: Atom::Input { .. } });
    let conj: Vec<&Pred> = match &**when {
        Pred::And { ps } => ps.iter().collect(),
        p => vec![p],
    };
    let mut pinned: Vec<FieldId> = Vec::new();
    for c in conj {
        let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = c else { return false };
        let at = |v: &Val, other: &Val| match v {
            Val::Atom { a: Atom::Slot { depth: 0, field } } if plain(other) => Some(*field),
            _ => None,
        };
        match at(l, r).or_else(|| at(r, l)) {
            Some(f) => pinned.push(f),
            None => return false,
        }
    }
    pinned.len() == key_ids.len() && key_ids.iter().all(|k| pinned.contains(k))
}

/// A selection's structure, without the traced values (`Expr::val` is not serialised): two sels
/// with the same signature are the same selection.
fn sel_sig(sel: &SelRef) -> String {
    serde_json::to_string(sel).unwrap_or_default()
}

/// The simple aggregate a traced `Expr::Agg` names, as the deed's own numbering has it.
/// `field_of(kind, field name)` resolves the deed's field number.
fn simple_of_expr(
    field_of: &dyn Fn(&str, &str) -> Option<FieldId>,
    sel: &SelRef,
    op: mithaq::inspect::AggOp,
    field: Option<&str>,
) -> Option<Simple> {
    let fid = |f: Option<&str>| field_of(&sel.kind, f?);
    match op {
        mithaq::inspect::AggOp::Count => Some(Simple::Count),
        // a fold over the selection's rows (`Fig::SumOf`) is no simple sum: it is `sumJoined`
        mithaq::inspect::AggOp::Sum => match field.and_then(mithaq::inspect::fig) {
            Some(mithaq::inspect::Fig::SumOf { .. }) => None,
            _ => Some(Simple::Sum(fid(field)?)),
        },
        mithaq::inspect::AggOp::Max => Some(Simple::Max(fid(field)?)),
        mithaq::inspect::AggOp::Min => Some(Simple::Min(fid(field)?)),
        mithaq::inspect::AggOp::Records | mithaq::inspect::AggOp::Keys => None,
    }
}

/// Does value `e` hold, anywhere, the simple aggregate `want` over the selection `sig`?
fn expr_has_agg(field_of: &dyn Fn(&str, &str) -> Option<FieldId>, e: &Expr, sig: &str, want: Simple) -> bool {
    match e {
        Expr::Agg { sel, op, field, .. } => {
            sel_sig(sel) == sig && simple_of_expr(field_of, sel, *op, field.as_deref()) == Some(want)
        }
        Expr::Bin { l, r, .. } => expr_has_agg(field_of, l, sig, want) || expr_has_agg(field_of, r, sig, want),
        Expr::Call { args, .. } => args.iter().any(|a| expr_has_agg(field_of, a, sig, want)),
        Expr::If { then, els, .. } => expr_has_agg(field_of, then, sig, want) || expr_has_agg(field_of, els, sig, want),
        Expr::Lit(_) | Expr::Input(_) | Expr::Field { .. } | Expr::Old => false,
    }
}

fn atom_has_agg(field_of: &dyn Fn(&str, &str) -> Option<FieldId>, a: &mithaq::inspect::Atom, sig: &str, want: Simple) -> bool {
    a.exprs().iter().any(|e| expr_has_agg(field_of, e, sig, want))
}


/// What the store does on the trace's writing paths for one read's aggregate: of the writing paths
/// (non-empty writes), how many ask a guarded re-check of it, and how many read the selection.
#[derive(Default, Debug)]
struct Coverage {
    writing: usize,
    using: usize,
    covered: usize,
    covered_using: usize,
    miss: Option<String>,
    /// The writing paths (their index among the writing paths, in trace order) that do and do not
    /// ask the guarded re-check: the guard of a `value` entry is true on all of the first and
    /// contradicted on all of the second.
    rechecked: Vec<usize>,
    missed: Vec<usize>,
}

/// Did path `p` read the selection at `site` of `kind`?
fn path_uses(p: &mithaq::inspect::PathModel, kind: &str, site: &str) -> bool {
    let base = site.split('+').next().unwrap_or(site);
    p.reads.iter().any(|r| match r {
        mithaq::inspect::ReadRef::Sel(s) => s.kind == kind && s.site.split('+').next() == Some(base),
        mithaq::inspect::ReadRef::Records(r) | mithaq::inspect::ReadRef::Figure(r, _) => r.split('+').next() == Some(base),
        _ => false,
    })
}

/// Does the store re-check the aggregate on the trace's writing paths?
fn store_rechecks(
    ix: &Index,
    dep: &Deployment,
    t: &mithaq::inspect::DeedTrace,
    arena: &str,
    kind: &str,
    site: &str,
    field_of: &dyn Fn(&str, &str) -> Option<FieldId>,
    sig: &str,
    want: Simple,
) -> Coverage {
    let mut c = Coverage::default();
    let mut wi = 0_usize;
    for (pi, p) in t.paths.iter().enumerate() {
        let Outcome::Done { writes } = &p.outcome else { continue };
        if writes.is_empty() {
            continue;
        }
        c.writing += 1;
        let uses = path_uses(p, kind, site);
        if uses {
            c.using += 1;
        }
        let inserted = inserted_kinds(writes);
        let hit = path_questions(&p.asked, writes).into_iter().any(|a| {
            // the keeper re-checks only a question wholly in the arena it decides in (`sql.rs`)
            if !kinds_read(&a.atom).iter().all(|k| dep.arena_of(k) == arena) {
                return false;
            }
            if !atom_has_agg(field_of, &a.atom, sig, want) {
                return false;
            }
            // the store drops a gapped question (`Index::gapped`) and re-checks only a `Guard`
            matches!(ix.gapped(&t.name, &a, ix.verdict_store_for(&t.name, &a.atom, a.answer, writes, &inserted)), Verdict::Guard { .. })
        });
        if hit {
            c.covered += 1;
            c.rechecked.push(wi);
            if uses {
                c.covered_using += 1;
            }
        } else {
            c.missed.push(wi);
            if c.miss.is_none() {
                let ws: Vec<String> = writes
                    .iter()
                    .map(|w| format!("{} {:?} {}", w.write.kind(), w.step, w.at))
                    .collect();
                c.miss = Some(format!(
                    "path {pi} {} the selection: {} writes [{}], asks no guarded re-check of it",
                    if uses { "reads" } else { "does not read" },
                    writes.len(),
                    ws.join("; ")
                ));
            }
        }
        wi += 1;
    }
    c
}

// --------------------------------------------------------------------------- (Lean with the
// store's unconditional backing) A `value` entry the store keeps on every writing path
// ---------------------------------------------------------------------------
//
// The rule (`apply` below) claims a `value` entry only where **every** writing path asks a guarded
// re-check naming the aggregate. One shape misses it: a writing path that never reads the selection
// at all (a deed's branch that returns before the aggregate is used) re-checks nothing there, so
// the entry would claim more than the store does.
//
// Every trip therefore re-checks it on every writing path, so the entry needs no guard (`when:
// None`), whatever the path decided.
//
// This side states the shape: the selection's predicate names only the selection's own record
// (`Src::Elem { depth: 0 }`), the call's inputs and constants, and sums and calls over them, so
// trip 1 can always substitute the request's values into it — even on a path whose decision never
// read it — and the read is used as one plain aggregate (`count`, `sum f`, `max f`, `min f`), never
// as a whole set, a key list or a fold. Both sides call this one function, so the export claims
// exactly what the store does.
//
// Everything else is refused by one of the conditions above.


/// A predicate Postgres can state from the call alone: no declared read, no other kind, no nested
/// selection — only the selection's own record (`Src::Elem` at the selection's depth), the call's
/// inputs, constants, and sums and calls over them.
fn call_only_atom(a: &mithaq::inspect::Atom, depth: u32) -> bool {
    fn e(x: &Expr, depth: u32) -> bool {
        match x {
            Expr::Lit(_) | Expr::Input(_) => true,
            Expr::Field { src: mithaq::inspect::Src::Elem { depth: d, .. }, .. } => *d == depth,
            Expr::Bin { l, r, .. } => e(l, depth) && e(r, depth),
            Expr::Call { args, .. } => args.iter().all(|a| e(a, depth)),
            Expr::Field { .. } | Expr::Agg { .. } | Expr::If { .. } | Expr::Old => false,
        }
    }
    match a {
        mithaq::inspect::Atom::Cmp { l, r, .. } => e(l, depth) && e(r, depth),
        mithaq::inspect::Atom::Truth(x) | mithaq::inspect::Atom::Null(x) | mithaq::inspect::Atom::Variant { e: x, .. } => e(x, depth),
        mithaq::inspect::Atom::In { e: x, list } => e(x, depth) && e(list, depth),
        mithaq::inspect::Atom::Exists { .. } | mithaq::inspect::Atom::NonEmpty(_) => false,
    }
}

/// `pk_would_key` for a traced selection: its predicate (one alternative) pins every key column of
/// its kind to a call value or a constant. Such a read is a read by key, a stronger credit
/// (`pk::apply`), so no `value` entry is written for it.
fn pk_would_key_sel(sel: &SelRef) -> bool {
    let Some(info) = mithaq::inspect::kind_info(&sel.kind) else { return false };
    if info.key.is_empty() || sel.pred.len() != 1 {
        return false;
    }
    let plain = |x: &Expr| matches!(x, Expr::Lit(_) | Expr::Input(_));
    let mut pinned: Vec<String> = Vec::new();
    for l in &sel.pred[0] {
        let mithaq::inspect::Atom::Cmp { l, op: mithaq::inspect::CmpOp::Eq, r } = &l.atom else { return false };
        let field = |a: &Expr, b: &Expr| match a {
            Expr::Field { src: mithaq::inspect::Src::Elem { depth, .. }, field, .. } if *depth == sel.depth && plain(b) => Some(field.clone()),
            _ => None,
        };
        match field(l, r).or_else(|| field(r, l)) {
            Some(f) => pinned.push(f),
            None => return false,
        }
    }
    info.key.iter().all(|k| pinned.iter().any(|p| p == k))
}

/// A simple aggregate op a `value` entry can name: `count`, `sum f`, `max f`, `min f` (never a
/// whole set, a key list or a joined sum).
fn simple_agg(op: mithaq::inspect::AggOp, field: Option<&str>) -> bool {
    match op {
        mithaq::inspect::AggOp::Count => true,
        mithaq::inspect::AggOp::Sum | mithaq::inspect::AggOp::Max | mithaq::inspect::AggOp::Min => field.is_some(),
        mithaq::inspect::AggOp::Records | mithaq::inspect::AggOp::Keys => false,
    }
}

/// Every `Expr::Agg` in a value, with the selection it aggregates.
fn aggs_in(e: &Expr, out: &mut Vec<(SelRef, mithaq::inspect::AggOp, Option<String>)>) {
    match e {
        Expr::Agg { sel, op, field, .. } => out.push(((**sel).clone(), *op, field.clone())),
        Expr::Bin { l, r, .. } => {
            aggs_in(l, out);
            aggs_in(r, out);
        }
        Expr::Call { args, .. } => args.iter().for_each(|a| aggs_in(a, out)),
        Expr::If { test, then, els } => {
            for x in test.exprs() {
                aggs_in(x, out);
            }
            aggs_in(then, out);
            aggs_in(els, out);
        }
        Expr::Lit(_) | Expr::Input(_) | Expr::Field { .. } | Expr::Old => {}
    }
}

/// The simple `(op, field)` a figure name states (`count`, `sum:f`, `max:f`, `min:f`); `None` for
/// any other (`keys`, a fold's `sum_of:..`).
fn figure_simple(name: &str) -> Option<(mithaq::inspect::AggOp, Option<String>)> {
    if name == "count" {
        return Some((mithaq::inspect::AggOp::Count, None));
    }
    let (op, f) = name.split_once(':')?;
    let op = match op {
        "sum" => mithaq::inspect::AggOp::Sum,
        "max" => mithaq::inspect::AggOp::Max,
        "min" => mithaq::inspect::AggOp::Min,
        _ => return None,
    };
    Some((op, Some(f.to_string())))
}

/// Every use of the selection in the trace is the same simple aggregate: no whole-set read of its
/// site (`ReadRef::Records`), no key list or fold (`ReadRef::Figure` of another name), and no second
/// aggregate over it.
fn only_that_agg(t: &mithaq::inspect::DeedTrace, sel: &SelRef, op: mithaq::inspect::AggOp, field: Option<&str>) -> bool {
    let base = sel.site.split('+').next().unwrap_or(&sel.site);
    let sig = sel_sig(sel);
    let same = |o: mithaq::inspect::AggOp, f: &Option<String>| o == op && f.as_deref() == field;
    for p in &t.paths {
        for r in &p.reads {
            match r {
                mithaq::inspect::ReadRef::Sel(s) => {
                    if s.site.split('+').next() == Some(base) && sel_sig(s) != sig && !s.pred.is_empty() {
                        return false;
                    }
                }
                mithaq::inspect::ReadRef::Records(s) if s.split('+').next() == Some(base) => return false,
                mithaq::inspect::ReadRef::Figure(s, name) if s.split('+').next() == Some(base) => {
                    if !figure_simple(name).is_some_and(|(o, f)| same(o, &f)) {
                        return false;
                    }
                }
                mithaq::inspect::ReadRef::Elems(k, d, _) if *k == sel.kind && *d == sel.depth => return false,
                _ => {}
            }
        }
        for a in &p.asked {
            let mut found = Vec::new();
            for e in a.atom.exprs() {
                aggs_in(e, &mut found);
            }
            if found.iter().any(|(s, o, f)| sel_sig(s) == sig && !same(*o, f)) {
                return false;
            }
        }
    }
    true
}

/// Does the path ask a guarded re-check of exactly this aggregate over this selection (`sql.rs`: a
/// `Verdict::Guard`, wholly in the deciding arena, never a gapped question)?
fn asks_guarded_agg(ix: &Index, dep: &Deployment, t: &mithaq::inspect::DeedTrace, p: &mithaq::inspect::PathModel, writes: &[mithaq::inspect::W], arena: &str, sig: &str, op: mithaq::inspect::AggOp, field: Option<&str>) -> bool {
    let inserted = inserted_kinds(writes);
    path_questions(&p.asked, writes).into_iter().any(|a| {
        if !kinds_read(&a.atom).iter().all(|k| dep.arena_of(k) == arena) {
            return false;
        }
        let mut found = Vec::new();
        for e in a.atom.exprs() {
            aggs_in(e, &mut found);
        }
        if !found.iter().any(|(s, o, f)| sel_sig(s) == sig && *o == op && f.as_deref() == field) {
            return false;
        }
        matches!(ix.gapped(&t.name, &a, ix.verdict_store_for(&t.name, &a.atom, a.answer, writes, &inserted)), Verdict::Guard { .. })
    })
}

/// The `(selection, aggregate op, field)` triples the store backs unconditionally on **every**
/// writing path of `t`, so a `value` entry can be written without a guard.
pub fn store_backed_value_reads(ix: &Index, dep: &Deployment, t: &mithaq::inspect::DeedTrace) -> Vec<(SelRef, mithaq::inspect::AggOp, Option<String>)> {
    let mut out: Vec<(SelRef, mithaq::inspect::AggOp, Option<String>)> = Vec::new();
    if t.truncated {
        return out;
    }
    let debug = false;
    // every simple aggregate the trace names over a selection the call alone describes
    let mut candid: BTreeMap<String, (SelRef, mithaq::inspect::AggOp, Option<String>)> = BTreeMap::new();
    for p in &t.paths {
        for a in &p.asked {
            let mut found = Vec::new();
            for e in a.atom.exprs() {
                aggs_in(e, &mut found);
            }
            for (sel, op, field) in found {
                let why = if !simple_agg(op, field.as_deref()) {
                    "not a simple aggregate"
                } else if sel.limit.is_some() {
                    "limited"
                } else if sel.within.is_some() {
                    "within another"
                } else if dep.arena_of(&sel.kind) != t.decides_in {
                    "another arena"
                } else if !sel.pred.iter().flatten().all(|l| call_only_atom(&l.atom, sel.depth)) {
                    "a predicate of more than the call"
                } else if pk_would_key_sel(&sel) {
                    "a read by key"
                } else {
                    ""
                };
                if debug {
                    note!("{}: found {} {op:?} {field:?} depth {} at {}: {}", t.name, sel.kind, sel.depth, sel.site, if why.is_empty() { "a candidate" } else { why });
                }
                if !why.is_empty() {
                    continue;
                }
                let sig = format!("{}|{}|{op:?}|{field:?}", sel.kind, sel_sig(&sel));
                candid.entry(sig).or_insert((sel, op, field));
            }
        }
    }
    for (sel, op, field) in candid.into_values() {
        let sig = sel_sig(&sel);
        let (mut writing, mut using, mut covered_using) = (0_usize, 0_usize, 0_usize);
        for p in &t.paths {
            let mithaq::inspect::Outcome::Done { writes } = &p.outcome else { continue };
            if writes.is_empty() {
                continue;
            }
            writing += 1;
            if !path_uses(p, &sel.kind, &sel.site) {
                continue;
            }
            using += 1;
            if asks_guarded_agg(ix, dep, t, p, writes, t.decides_in, &sig, op, field.as_deref()) {
                covered_using += 1;
            }
        }
        let unique = only_that_agg(t, &sel, op, field.as_deref());
        let backed = writing > 0 && using > 0 && using < writing && covered_using == using && unique;
        if debug {
            note!("{}: {} {op:?} {field:?} {}: {using}/{writing} writing paths read it, {covered_using} of those re-check it{}",
                t.name,
                sel.kind,
                if backed { "backed" } else { "not backed" },
                if unique { "" } else { ", used as more than that aggregate" }
            );
        }
        if backed {
            out.push((sel, op, field));
        }
    }
    out
}

// --------------------------------------------------------------------------- (Lean) The guard of a
// guarded `value` entry (`ScanEntry.when`)
// ---------------------------------------------------------------------------
//
// A landing that re-checks a read's aggregate on *some* writing paths but not on others can still
// claim the `value` entry if the entry carries a guard `w`: the keeper re-checks it only where `w`
// holds on the decision's facts (`Meaning.scanEntryActive`). The export may write such a guard only
// where the model's two conditions hold, and this module checks both:
//
// 1. **The guard separates re-checked from missed paths.** Every writing path whose landing asks
//    the guarded re-check satisfies some atom of `w`, and every writing path that does not ask it
//    *contradicts* every atom of `w` (the 4 rehearsal paths, where the same field is 1010, or the
//    read is not found). Absence alone is not enough: a path that merely does not mention the atom
//    could still satisfy it.
// 2. **The guard is stable (the stability: this port).** Every declared read `y` the guard names is
//    either a `ByKey` read of the deed's arena whose used fields no writer in `ix` sets, or a read
//    an exclusive lock of the deed covers (`lock_covers`, a port of Lean `lockCovers`).
//
// and then, as already does for `set` entries, **every use of the read lies under the guard**
// (`deed_uses_guarded`, a port of `predGuarded`/`writeGuarded`): an unguarded use would be a use
// the entry does not cover, i.e. an over-claim.


/// The top-level conjuncts of `ps`, flattened through `And` (Lean `conjunctsOf`).
fn flat_conjuncts(ps: &[Pred], out: &mut Vec<Pred>) {
    for p in ps {
        match p {
            Pred::And { ps } => flat_conjuncts(ps, out),
            q => out.push(q.clone()),
        }
    }
}

fn conj_of(p: &Pred) -> Vec<Pred> {
    let mut out = Vec::new();
    flat_conjuncts(std::slice::from_ref(p), &mut out);
    out
}

/// A value computed from the call only: canonical `mithaq_ir::call_only_val`.
fn is_call_only(v: &Val) -> bool {
    mithaq_ir::call_only_val(v)
}

/// The guard atom a path's conjunct is, in canonical form (`l` the tested value, `r` its constant):
/// `f == c` where `f` is call-only, a recorded field of a declared read, or a `nth 0` of one. Only
/// such a value's reading cannot fail on its own: a `first` of a selection is a row, an input is a
/// value of the call, and both compare as data.
fn guard_atom(p: &Pred) -> Option<Pred> {
    let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = p else { return None };
    let testable = |v: &Val| match v {
        Val::Const { .. } => false,
        Val::Atom { a: Atom::Fact { .. } } => true,
        Val::OrderStatistic { source: ReadSource::Top { .. }, op, field: Some(_) } => op.is_first(),
        v => is_call_only(v),
    };
    match (&**l, &**r) {
        (x, Val::Const { .. }) if testable(x) => Some(p.clone()),
        (Val::Const { .. }, x) if testable(x) => Some(Pred::Cmp { l: r.clone(), op: mithaq_ir::CmpOp::Eq, r: l.clone() }),
        _ => None,
    }
}

/// The declared reads a value names, and the fields of them it uses (Lean `fieldsUsedByPred`).
fn val_read_fields(v: &Val, out: &mut Vec<(ReadId, FieldId)>) {
    match v {
        Val::Const { .. } | Val::OpaqueRead { .. } | Val::ListFold { .. } | Val::Carries { .. } => {}
        Val::Atom { a } | Val::Holds { a } => match a {
            Atom::Fact { read, field } => out.push((*read, *field)),
            Atom::KeyOf { read } => out.push((*read, -1)),
            Atom::Input { .. } | Atom::Slot { .. } | Atom::Old => {}
        },
        Val::Bin { l, r, .. } => {
            val_read_fields(l, out);
            val_read_fields(r, out);
        }
        Val::Ite { cond, t, f } => {
            pred_read_fields(cond, out);
            val_read_fields(t, out);
            val_read_fields(f, out);
        }
        Val::Apply { args, .. } => args.iter().for_each(|a| val_read_fields(a, out)),
        Val::InList { v, .. } => val_read_fields(v, out),
        Val::OpaqueFold { sources, args, .. } => {
            for s in sources {
                if let ReadSource::Top { read } = s {
                    out.push((*read, -1));
                }
            }
            args.iter().for_each(|a| val_read_fields(a, out));
        }
        Val::OrderStatistic { source, op, field } => {
            if let ReadSource::Top { read } = source {
                out.push((*read, field.unwrap_or(-1)));
            }
            val_read_fields(op.index(), out);
        }
        Val::Aggregate { source, op, field } => {
            if let ReadSource::Top { read } = source {
                out.push((*read, field.unwrap_or(-1)));
            }
            if let AggregateOp::SumJoined { joins, body } = op {
                let _ = joins;
                val_read_fields(body, out);
            }
        }
        Val::Among { source, v } => {
            if let ReadSource::Top { read } = source {
                out.push((*read, -1));
            }
            val_read_fields(v, out);
        }
    }
}

fn pred_read_fields(p: &Pred, out: &mut Vec<(ReadId, FieldId)>) {
    match p {
        Pred::Cmp { l, r, .. } => {
            val_read_fields(l, out);
            val_read_fields(r, out);
        }
        Pred::Holds { a } => val_read_fields(&Val::Atom { a: a.clone() }, out),
        Pred::InList { v, .. } => val_read_fields(v, out),
        Pred::InTuple { pairs, .. } => pairs.iter().for_each(|(v, _)| val_read_fields(v, out)),
        Pred::Not { p } => pred_read_fields(p, out),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().for_each(|p| pred_read_fields(p, out)),
        Pred::Found { source } | Pred::CountAtLeast { source, .. } => {
            if let ReadSource::Top { read } = source {
                out.push((*read, -1));
            }
        }
        Pred::Follow { .. } | Pred::Diffs { .. } | Pred::Unmarked { .. } | Pred::Every { .. } => {}
    }
}

/// Field `f` of kind `kind` as the kit names it.
fn field_name(kind: &str, f: FieldId) -> Option<&'static str> {
    if f < 0 {
        return None;
    }
    mithaq::inspect::kind_info(kind).and_then(|i| i.fields.get(f as usize).map(|(n, _)| *n))
}

/// No writer in the catalog sets field `f` of `kind` (Lean `fixedField`'s first half; the kind's
/// declared raise/lower/clear/fill lists are not reachable here, so a field they name is treated as
/// fixed only if no traced write sets it, which is what those declarations are compiled into).
fn field_fixed(ix: &Index, kind: &str, f: FieldId) -> bool {
    let Some(name) = field_name(kind, f) else { return false };
    ix.writes.get(kind).map_or(true, |facts| !facts.iter().any(|wf| crate::writes_field(&wf.what, name)))
}

/// Lean `sameKey`: one value of the call written alike. Compared as data (`Val`'s equality).
fn same_val(a: &Val, b: &Val) -> bool {
    a == b
}

/// Lean `pinsField`: `p` pins the candidate's field `f` to `v` — an equality with it, a conjunct
/// doing so, or a disjunction every disjunct of which does so.
fn pins_field(f: FieldId, v: &Val, p: &Pred) -> bool {
    match p {
        Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } => {
            let slot = |x: &Val, y: &Val| match x {
                Val::Atom { a: Atom::Slot { depth: 0, field } } if *field == f => same_val(y, v),
                _ => false,
            };
            slot(l, r) || slot(r, l)
        }
        Pred::And { ps } => ps.iter().any(|p| pins_field(f, v, p)),
        Pred::Or { ps } => ps.iter().all(|p| pins_field(f, v, p)),
        _ => false,
    }
}

/// Lean `heldIn`: `p` accepts only records holding the candidate's field `f`.
fn held_in(f: FieldId, p: &Pred) -> bool {
    match p {
        Pred::Holds { a: Atom::Slot { depth: 0, field } } => *field >= 0 && *field == f,
        Pred::And { ps } => ps.iter().any(|p| held_in(f, p)),
        Pred::Or { ps } => ps.iter().all(|p| held_in(f, p)),
        _ => false,
    }
}

/// Lean `heldOptional`: every optional field of the lock's grouping is held by the scan (a record
/// lacking it is in no group, so a pin alone would not keep it in the lock's group).
fn held_optional(kind: &str, fields: &[FieldId], p: &Pred) -> bool {
    let optional: Vec<FieldId> = mithaq::inspect::kind_info(kind)
        .map(|i| {
            i.optional
                .iter()
                .filter_map(|n| i.fields.iter().position(|(f, _)| f == n).map(|pos| pos as FieldId))
                .collect()
        })
        .unwrap_or_default();
    fields.iter().all(|f| !optional.contains(f) || held_in(*f, p))
}

/// The scan condition of a query (Lean `Meaning.scanWhen`).
fn scan_when(q: &Query) -> Option<&Pred> {
    match q {
        Query::Scan { when, .. } => when.as_deref(),
        Query::Limit { inner, .. } | Query::Filter { inner, .. } | Query::AsWritten { inner, .. } => scan_when(inner),
    }
}

/// The read facts a guard's stability is judged on: the deed's read kinds and arenas, the catalog's
/// kind numbers and groupings (a lock's `grouping` is an index into its kind's).
pub struct GuardCtx<'a> {
    pub metas: &'a [crate::export::env::ReadMeta],
    pub arena: &'a str,
    pub kinds: &'a BTreeMap<String, KindId>,
    pub groupings: &'a BTreeMap<String, Vec<GroupingSpec>>,
}

impl<'a> GuardCtx<'a> {
    fn of(env: &'a DeedEnv) -> Self {
        GuardCtx {
            metas: &env.read_meta,
            arena: &env.decides_arena_name,
            kinds: &env.shared.kinds,
            groupings: &env.shared.kind_groupings,
        }
    }
}

/// Lean `lockCovers`, for the lock shapes an exclusive lock takes: whole group, by key, by fields
/// (no function). An intent lock, a shared lock and a field-scoped lock cover no read here.
fn lock_covers(g: &GuardCtx, deed: &Deed, l: &Claim, y: ReadId) -> bool {
    let Some(meta) = g.metas.get(y as usize) else { return false };
    if l.intent || l.shared || l.fields.is_some() || meta.arena != g.arena {
        return false;
    }
    let Some(kind) = g.kinds.iter().find(|(_, &id)| id == l.kind).map(|(n, _)| n.to_string()) else {
        return false;
    };
    if kind != meta.kind {
        return false;
    }
    let Some(gr) = g.groupings.get(&kind).and_then(|gs| gs.get(l.grouping as usize)) else {
        return false;
    };
    let read = &deed.reads[y as usize];
    let ClaimOwner::Values { vals } = &l.owner else { return false };
    match (gr, vals.as_slice()) {
        (mithaq_ir::GroupingSpec::WholeKind, []) => true,
        (mithaq_ir::GroupingSpec::ByKey, [v]) => matches!(&read.spec, ReadKind::ByKey { key } if same_val(key, v)),
        (mithaq_ir::GroupingSpec::ByFields { fields, by_fn: None }, vs) => {
            let ReadKind::Select { q } = &read.spec else { return false };
            if fields.len() != vs.len() {
                return false;
            }
            let Some(p) = scan_when(q) else { return false };
            fields.iter().zip(vs).all(|(f, v)| pins_field(*f, v, p)) && held_optional(&kind.as_str(), fields, p)
        }
        _ => false,
    }
}

/// The guard atom `a` is stable: every declared read it names is a `ByKey` read of the deed's arena
/// whose used fields no writer sets, or is covered by an exclusive lock of the deed.
fn guard_atom_stable(ix: &Index, g: &GuardCtx, deed: &Deed, a: &Pred) -> bool {
    let mut used: Vec<(ReadId, FieldId)> = Vec::new();
    pred_read_fields(a, &mut used);
    if used.is_empty() {
        // a call-only atom names no declared read: stable by construction
        return true;
    }
    used.iter().all(|&(y, f)| {
        let Some(meta) = g.metas.get(y as usize) else { return false };
        if meta.arena != g.arena {
            return false;
        }
        let by_key_fixed =
            (meta.by_key || matches!(deed.reads[y as usize].spec, ReadKind::ByKey { .. }))
                && field_fixed(ix, &meta.kind, f);
        let locked = deed.protections.pessimistic.iter().any(|l| lock_covers(g, deed, l, y));
        by_key_fixed || locked
    })
}

/// A missed path establishes that declared read `y` found nothing.
fn not_found_in(conds: &[Pred], y: ReadId) -> bool {
    let mut cs = Vec::new();
    flat_conjuncts(conds, &mut cs);
    cs.iter().any(|c| match c {
        Pred::Not { p } => matches!(&**p, Pred::Found { source: ReadSource::Top { read } } if *read == y),
        _ => false,
    })
}

/// The missed path `conds` contradicts guard atom `g`: the same tested value is pinned to another
/// constant, or `g` is a `nth 0` of a read the path establishes found nothing. A conjunction is
/// contradicted when one conjunct is; a `not found` literal when the path establishes the finding.
fn cmp_eq_pin(p: &Pred) -> Option<(Val, i64)> {
    let Pred::Cmp { l, op: mithaq_ir::CmpOp::Eq, r } = p else { return None };
    match (&**l, &**r) {
        (x, Val::Const { n }) if !matches!(x, Val::Const { .. }) => Some((x.clone(), *n)),
        (Val::Const { n }, x) if !matches!(x, Val::Const { .. }) => Some((x.clone(), *n)),
        _ => None,
    }
}

fn cmp_ne_pin(p: &Pred) -> Option<(Val, i64)> {
    let Pred::Cmp { l, op: mithaq_ir::CmpOp::Ne, r } = p else { return None };
    match (&**l, &**r) {
        (x, Val::Const { n }) if !matches!(x, Val::Const { .. }) => Some((x.clone(), *n)),
        (Val::Const { n }, x) if !matches!(x, Val::Const { .. }) => Some((x.clone(), *n)),
        _ => None,
    }
}

fn contradicted(conds: &[Pred], g: &Pred) -> bool {
    let Some((lhs, n)) = cmp_eq_pin(g) else { return false };
    let mut cs = Vec::new();
    flat_conjuncts(conds, &mut cs);
    let pinned_elsewhere = cs.iter().any(|c| match cmp_eq_pin(c) {
        Some((l2, m)) => l2 == lhs && m != n,
        None => matches!(cmp_ne_pin(c), Some((l2, m)) if l2 == lhs && m == n),
    });
    pinned_elsewhere
        || match &lhs {
            Val::OrderStatistic { source: ReadSource::Top { read }, .. } => not_found_in(conds, *read),
            _ => false,
        }
}

/// Lean `predImplies`: does `p` imply `w`, up to the disjunction/conjunction split? A disjunction
/// implies `w` when each disjunct does; a conjunction when one conjunct does; `w`'s disjuncts and
/// conjuncts are asked of `p` the same way; otherwise the two must be equal.
pub fn pred_implies(p: &Pred, w: &Pred) -> bool {
    match p {
        Pred::Or { ps } => !ps.is_empty() && ps.iter().all(|d| pred_implies(d, w)),
        Pred::And { ps } => ps.iter().any(|q| pred_implies(q, w)),
        _ => match w {
            Pred::Or { ps } => ps.iter().any(|wi| pred_implies(p, wi)),
            Pred::And { ps } => ps.iter().all(|wi| pred_implies(p, wi)),
            _ => p == w,
        },
    }
}

/// Every enclosing condition of `ctx` implying `w` — the guard holds where a use sits.
pub fn guard_implied_by(ctx: &[Pred], w: &Pred) -> bool {
    ctx.iter().any(|c| pred_implies(c, w))
}

fn claim_reads(l: &Claim) -> Vec<ReadId> {
    let mut out = Vec::new();
    match &l.owner {
        ClaimOwner::Values { vals } => vals.iter().for_each(|v| val_read_fields(v, &mut out)),
        ClaimOwner::GroupOf { key, set, .. } => {
            val_read_fields(key, &mut out);
            set.iter().for_each(|(_, v)| val_read_fields(v, &mut out));
        }
        ClaimOwner::GroupOfTarget { set, .. } => {
            set.iter().for_each(|(_, v)| val_read_fields(v, &mut out));
        }
        ClaimOwner::PerRow { read, vals } => {
            out.push((*read, -1));
            vals.iter().for_each(|v| val_read_fields(v, &mut out));
        }
        ClaimOwner::PerItem { .. } | ClaimOwner::Selected { .. } | ClaimOwner::GroupOfWhere { .. } => {}
    }
    out.into_iter().map(|(r, _)| r).collect()
}

/// Every use of read `z` inside `deed.writes` and `deed.owed` sits under the guard, and it is used
/// nowhere else (Lean `writeGuarded`; the value/predicate walk is conservative: only an equality of
/// the conjunct itself with the guard implies it, not an `ite` inside one).
fn write_guarded(z: ReadId, w: &Pred, ctx: &[Pred], wr: &Write) -> bool {
    match wr {
        Write::When { cond, body } => {
            if guard_implied_by(ctx, w) {
                return true;
            }
            if mithaq_ir::analyze::reads_of_pred(cond).contains(&z) {
                return false;
            }
            let mut inside = ctx.to_vec();
            inside.extend(conj_of(cond));
            body.iter().all(|b| write_guarded(z, w, &inside, b))
        }
        _ => guard_implied_by(ctx, w) || !mithaq_ir::analyze::reads_of_write(wr).contains(&z),
    }
}

fn before_uses(b: &BeforeMsg, z: ReadId) -> bool {
    b.writes.iter().any(|w| mithaq_ir::analyze::reads_of_write(w).contains(&z))
        || b.notes.iter().any(|(_, v)| mithaq_ir::analyze::reads_of_val(v).contains(&z))
}

pub fn deed_uses_guarded(deed: &Deed, z: ReadId, w: &Pred) -> bool {
    let uses = mithaq_ir::analyze::reads_of_val;
    let preds = mithaq_ir::analyze::reads_of_pred;
    let outside = deed.premises.iter().any(|p| preds(&p.holds).contains(&z))
        || deed.payload.iter().any(|v| uses(v).contains(&z))
        || deed.notes.iter().any(|(_, v)| uses(v).contains(&z))
        || deed.staged.iter().any(|s| uses(&dependent_value(s)).contains(&z))
        || deed.before.iter().any(|b| before_uses(b, z))
        || deed.cases.iter().any(|c| {
            preds(&c.when).contains(&z)
                || c.writes.iter().any(|w| mithaq_ir::analyze::reads_of_write(w).contains(&z))
                || c.payload.iter().any(|v| uses(v).contains(&z))
                || c.before.iter().flatten().any(|b| before_uses(b, z))
                || c.owed.iter().flatten().any(|w| mithaq_ir::analyze::reads_of_write(w).contains(&z))
                || c.sagas.iter().any(|s| s.if_version.as_ref().is_some_and(|iv| iv.read == z))
        })
        || deed.sagas.iter().any(|s| s.if_version.as_ref().is_some_and(|iv| iv.read == z))
        || deed.marks.iter().any(|m| m.scope.contains(&z))
        || deed.protections.pessimistic.iter().any(|l| claim_reads(l).contains(&z))
        || deed.protections.optimistic.iter().any(|o| match o {
            OptimisticCheck::RowCas { read, .. } => *read == z,
            OptimisticCheck::LeaseCheck(l) => claim_reads(l).contains(&z),
            OptimisticCheck::ReadsSnapshot { scans } => {
                scans.iter().any(|s| s.when.as_ref().is_some_and(|p| preds(p).contains(&z)))
            }
        });
    !outside
        && deed.writes.iter().all(|wr| write_guarded(z, w, &[], wr))
        && deed.owed.iter().all(|wr| write_guarded(z, w, &[], wr))
}

/// The canonical text of a predicate: the deterministic tie-break and the candidate's identity.
fn canon(p: &Pred) -> String {
    serde_json::to_string(p).unwrap_or_default()
}

/// The guard of read `z`: `None` unless one atom holds on every re-checked writing path, is stable,
/// is contradicted on every missed one, and the deed's uses of `z` all sit under it. The smallest
/// such set of atoms, picked greedily (most uncovered re-checked paths first, ties by canonical
/// text), then joined in a `Or`; one atom alone is written as itself.
fn derive_guard(
    ix: &Index,
    g: &GuardCtx<'_>,
    deed: &Deed,
    z: ReadId,
    conds: &[Vec<Pred>],
    c: &Coverage,
) -> Option<Pred> {
    // the stable candidate atoms, and the re-checked paths each holds on
    let mut cands: BTreeMap<String, (Pred, BTreeSet<usize>)> = BTreeMap::new();
    for &wi in &c.rechecked {
        let Some(path) = conds.get(wi) else { return None };
        let mut cs = Vec::new();
        flat_conjuncts(path, &mut cs);
        for p in &cs {
            let Some(a) = guard_atom(p) else { continue };
            if !guard_atom_stable(ix, g, deed, &a) {
                continue;
            }
            if c.missed.iter().any(|&mi| conds.get(mi).map_or(true, |m| !contradicted(m, &a))) {
                continue;
            }
            cands.entry(canon(&a)).or_insert_with(|| (a, BTreeSet::new())).1.insert(wi);
        }
    }
    // the greedy cover: most uncovered re-checked paths, ties by canonical text (the map's order)
    let mut uncovered: BTreeSet<usize> = c.rechecked.iter().copied().collect();
    let mut chosen: Vec<Pred> = Vec::new();
    while !uncovered.is_empty() {
        let mut best: Option<(usize, &Pred)> = None;
        for (p, paths) in cands.values() {
            let gain = paths.intersection(&uncovered).count();
            if gain == 0 {
                continue;
            }
            if best.map_or(true, |(g, _)| gain > g) {
                best = Some((gain, p));
            }
        }
        let Some((_, p)) = best else { return None };
        chosen.push(p.clone());
        let paths = &cands[&canon(p)].1;
        uncovered.retain(|w| !paths.contains(w));
        if chosen.len() > 8 {
            return None;
        }
    }
    let w = if chosen.len() == 1 { chosen[0].clone() } else { Pred::Or { ps: chosen } };
    deed_uses_guarded(deed, z, &w).then_some(w)
}

/// Writes the `value` entries each deed's landing keeps on an assembled `Design`, after
/// `plan_claims::render` and `canonicalize` have populated `protections.pessimistic` and declared
/// kind groupings on `design.kinds`.
pub fn apply_design(
    ix: &Index,
    dep: &Deployment,
    traces: &[mithaq::inspect::DeedTrace],
    shared: &crate::export::env::SharedIds,
    metas: &[Vec<crate::export::env::ReadMeta>],
    writing_conds: &[Vec<Vec<Pred>>],
    design: &mut mithaq_ir::Design,
) {
    let required: BTreeMap<ArenaId, Vec<Clause>> = design
        .arenas
        .iter()
        .map(|a| (a.arena, a.required.clone()))
        .collect();
    let groupings: BTreeMap<String, Vec<GroupingSpec>> = shared
        .kinds
        .iter()
        .filter_map(|(name, &kid)| {
            design
                .kinds
                .iter()
                .find(|k| k.kind == kid)
                .map(|k| (name.clone(), k.groupings.clone()))
        })
        .collect();
    for (((deed, t), read_meta), conds) in design
        .deeds
        .iter_mut()
        .zip(traces)
        .zip(metas)
        .zip(writing_conds)
    {
        let g = GuardCtx {
            metas: read_meta,
            arena: t.decides_in,
            kinds: &shared.kinds,
            groupings: &groupings,
        };
        apply_with_ctx(ix, dep, t, shared, &g, &required, conds, deed);
    }
}

/// Writes the `value` entries this deed's landing keeps. Called after the deed's other read
/// declarations (a read already listed as a `set` is not listed again), after the arena's
/// required clauses are final, and after `protections.pessimistic` is populated.
pub fn apply(
    ix: &Index,
    dep: &Deployment,
    t: &mithaq::inspect::DeedTrace,
    env: &DeedEnv,
    required: &BTreeMap<ArenaId, Vec<Clause>>,
    write_conds: &[Vec<Pred>],
    deed: &mut Deed,
) {
    let g = GuardCtx::of(env);
    apply_with_ctx(ix, dep, t, env.shared, &g, required, write_conds, deed);
}

fn apply_with_ctx(
    ix: &Index,
    dep: &Deployment,
    t: &mithaq::inspect::DeedTrace,
    shared: &crate::export::env::SharedIds,
    g: &GuardCtx<'_>,
    required: &BTreeMap<ArenaId, Vec<Clause>>,
    write_conds: &[Vec<Pred>],
    deed: &mut Deed,
) {
    if t.truncated {
        return;
    }
    let debug = false;
    // Lean `restsOnReads`: the deed rests on its reads (a `ReadsSnapshot` is there to add to)
    if !deed.protections.reads_snapshot() {
        return;
    }
    // Lean `requiresReadValidation`: its keeper is required a read validation
    let notes = Clause::Optimistic { mech: OptimisticClause::Notes { code: NOTES_CODE } };
    if !required.get(&deed.decides_in).is_some_and(|cs| cs.contains(&notes)) {
        if debug {
            note!("{}: the keeper is not required a read validation", t.name);
        }
        return;
    }
    let listed: Vec<String> = deed
        .protections
        .optimistic
        .iter()
        .filter_map(|o| match o {
            OptimisticCheck::ReadsSnapshot { scans } => Some(scans),
            _ => None,
        })
        .flatten()
        .map(|s| s.at.clone())
        .collect();
    let mut add: Vec<(ReadId, Simple, Option<Pred>)> = Vec::new();
    // the aggregates the store backs unconditionally on every writing path: such a read needs no
    // guard and no per-path coverage (the store re-checks it whatever the path decided)
    let backed = { store_backed_value_reads(ix, dep, t) };
    for z in 0..deed.reads.len() as ReadId {
        let Some(meta) = g.metas.get(z as usize) else { continue };
        let Some(q) = local_value_scan_query(&deed.reads[z as usize]) else { continue };
        if dep.arena_of(&meta.kind) != t.decides_in {
            continue;
        }
        // a read `pk::apply` keys by its primary key is left to it (a stronger credit)
        if pk_would_key(&meta.kind, q) {
            continue;
        }
        let Some(want) = unique_simple_agg_of_read(deed, z) else { continue };
        if listed.contains(&at_of(z)) {
            continue;
        }
        let Some(sel) = &meta.sel else { continue };
        // the store re-reads this aggregate at every landing of the deed: an unconditional entry,
        // no guard (`when: None`)
        if !backed.is_empty() {
            let field_of = |k: &str, f: &str| shared.field_id(k, f);
            if backed.iter().any(|(s, op, f)| sel_sig(s) == sel_sig(sel) && simple_of_expr(&field_of, s, *op, f.as_deref()) == Some(want)) {
                if debug {
                    note!("{}: read {z} as value ({want:?}), the store backs every writing path", t.name);
                }
                add.push((z, want, None));
                continue;
            }
        }
        let field_of = |k: &str, f: &str| shared.field_id(k, f);
        let c = store_rechecks(ix, dep, t, t.decides_in, &meta.kind, &sel.site, &field_of, &sel_sig(sel), want);
        // the guarded entry: every *reading* writing path re-checks the aggregate, and the paths
        // that do not read it are separated by a stable guard
        if c.covered > 0 && c.covered < c.writing && c.covered == c.covered_using {
            match derive_guard(ix, g, deed, z, write_conds, &c) {
                Some(w) => {
                    if debug {
                        note!("{}: read {z} as value, guarded: {}", t.name, canon(&w));
                    }
                    add.push((z, want, Some(w)));
                }
                None => {
                    if debug {
                        note!("{}: read {z} {want:?} not guarded: {}/{} writing paths re-check it, no stable separating guard{}",
                            t.name,
                            c.covered,
                            c.writing,
                            c.miss.map(|m| format!(" ({m})")).unwrap_or_default()
                        );
                    }
                }
            }
            continue;
        }
        let (covered, seen, rule) = {
            (c.covered, c.writing, "writing")
        };
        if covered == 0 || covered != seen {
            if debug {
                note!("{}: read {z} {want:?} not claimed: {covered}/{seen} {rule} paths re-check it (all writing paths: {}/{}){}",
                    t.name,
                    c.covered,
                    c.writing,
                    c.miss.map(|m| format!(" ({m})")).unwrap_or_default()
                );
            }
            continue;
        }
        add.push((z, want, None));
    }
    if add.is_empty() {
        return;
    }
    let entries: Vec<ScanEntry> = add
        .iter()
        .map(|(z, _, when)| ScanEntry { at: at_of(*z), as_: ScanAs::Value, when: when.clone() })
        .collect();
    let opt = &mut deed.protections.optimistic;
    match opt.iter_mut().find_map(|o| match o {
        OptimisticCheck::ReadsSnapshot { scans } => Some(scans),
        _ => None,
    }) {
        Some(scans) => scans.extend(entries),
        None => opt.push(OptimisticCheck::ReadsSnapshot { scans: entries }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::env::ReadMeta;
    use mithaq_ir::{CmpOp, DeedProtections, GroupingSpec, Read, ReadKind};

    /// Regression test for R2-P0-4: `value_reads` checks (`unique_simple_agg_of_read` and
    /// `guard_atom_stable`) must see populated `deed.protections.pessimistic` claims.
    #[test]
    fn value_reads_observes_populated_pessimistic_claims() {
        let mut deed = Deed {
            permission: 1,
            claimed: true,
            decides_in: 0,
            protections: DeedProtections {
                pessimistic: vec![Claim {
                    arena: 0,
                    kind: 0,
                    grouping: 0,
                    owner: ClaimOwner::Values { vals: vec![Val::input(0)] },
                    shared: false,
                    fields: None,
                    intent: false,
                }],
                optimistic: vec![OptimisticCheck::ReadsSnapshot { scans: vec![] }],
            },
            reads: vec![
                Read { kind: 0, spec: ReadKind::ByKey { key: Val::input(0) }, proposal: false },
                Read { kind: 1, spec: ReadKind::Select { q: Query::scan(1, None) }, proposal: false },
            ],
            premises: vec![mithaq_ir::Premise {
                holds: Pred::cmp(
                    Val::Aggregate { source: ReadSource::Top { read: 1 }, op: AggregateOp::Count, field: None },
                    CmpOp::Lt,
                    Val::constant(5),
                ),
                code: 1,
            }],
            writes: vec![],
            payload: vec![],
            notes: vec![],
            staged: vec![],
            cases: vec![],
            before: vec![],
            owed: vec![],
            marks: vec![],
            sagas: vec![],
            ends: None,
            key: None,
        };

        // 1. `guard_atom_stable` sees the exclusive `ByKey` lock on read 0 and accepts a guard
        // atom naming read 0's mutable field (which would be rejected if `pessimistic` were empty).
        let ix = Index::build(&[], &Deployment::default());
        let metas = vec![
            ReadMeta { kind: "Account".into(), arena: "A".into(), by_key: true, key_val: None, sel: None, sel_eqs: vec![] },
            ReadMeta { kind: "Item".into(), arena: "A".into(), by_key: false, key_val: None, sel: None, sel_eqs: vec![] },
        ];
        let kinds = BTreeMap::from([("Account".into(), 0), ("Item".into(), 1)]);
        let groupings = BTreeMap::from([("Account".into(), vec![GroupingSpec::ByKey])]);
        let g = GuardCtx { metas: &metas, arena: "A", kinds: &kinds, groupings: &groupings };
        let atom = Pred::cmp(
            Val::Atom { a: Atom::Fact { read: 0, field: 1 } },
            CmpOp::Eq,
            Val::constant(42),
        );
        assert!(guard_atom_stable(&ix, &g, &deed, &atom));

        // Removing the pessimistic lock makes the same atom unstable (since field_name is unknown
        // -> `field_fixed` returns false).
        let saved_lock = deed.protections.pessimistic.pop().unwrap();
        assert!(!guard_atom_stable(&ix, &g, &deed, &atom));
        deed.protections.pessimistic.push(saved_lock);

        // 2. `unique_simple_agg_of_read` sees a `PerRow` lock referencing read 1 as a non-aggregate
        // conflict (returning `None`), whereas without it read 1 is uniquely `Simple::Count`.
        assert_eq!(unique_simple_agg_of_read(&deed, 1), Some(Simple::Count));
        deed.protections.pessimistic.push(Claim {
            arena: 0,
            kind: 1,
            grouping: 0,
            owner: ClaimOwner::PerRow { read: 1, vals: vec![Val::slot(0, 0)] },
            shared: false,
            fields: None,
            intent: false,
        });
        assert_eq!(unique_simple_agg_of_read(&deed, 1), None);
    }
}
