//! `ClaimOwner::PerRow` locks for selection-driven `each (top z)` inline scans (Lean).
//!
//! A deed that ranges over one of its reads `z` (its page) and, inside that loop, scans another
//! kind `k` whose condition pins `k`'s fields to that row's columns (`k.f = slot 0 w`, seen from
//! the scan as `slot (d+1) w`, binder `d` the page) holds, per row of `z`, the group of `k` at
//! those fields. Lean's `perRow z vals` lock names exactly that group (`lockCovers`'s `.perRow`
//! arms, `Isolation.lean:236-249`), and `perRowReadKeptBefore` requires the page read `z` to be
//! kept by a call-named lock taken **before** it.
//!
//! The rule, with no deed, kind or table name in it:
//!
//! 1. **A page.** Some `each` of the deed's is `Items::Source (Top z)`, and where `/reads/z` is a
//!    selection kept by a call-named lock of the deed (an earlier `values` claim covering it).
//! 2. **A pinned scan.** Inside that loop the deed scans kind `k` whose condition has, as
//!    conjuncts, equalities `slot 0 f = slot (d+1) w` with binder `d` the page (a *row* pin) and,
//!    optionally, `slot 0 f = <a value of the call>` (*call* pins).
//! 3. **A shape the store keeps.** The store's own advisory name for `k` is `<k>|f|…` over a
//!    watched shape (`Index::watched`, `mithaq-pg/src/sql.rs` `writer_locks`); a shape whose
//!    `@site` filter admits every write of `k` is taken by every writer of `k`, so a lock naming it
//!    conflicts with all of them. Every field of the shape must be pinned, at least one by a row.
//! 4. **The store takes it here.** The deed *inserts* `k` and does not write it any other way: the
//!    landing takes `<k>|f|…` per record it writes, and Lean credits such an insert under the lock
//!    (`perRowGroupInsert`, `Locking.lean:1044`). A kind the deed only reads takes no such name; a
//!    kind the deed also `set`s by key is credited only by the item's own store key
//!    (`itemSelected`), never by `perRow`, so neither is claimed here.
//!
//! A scan pinning the store key (`slot 0 (-1)`) whose kind's single watched shape is the kind's key
//! is Lean's `.perRow z [slot 0 w]`, `.byKey` arm instead of the by-fields one. No catalogue design
//! has such a page-pinned scan today, so it is written and unit-tested, not exercised.

use std::collections::BTreeSet;

use mithaq_ir::{
    Claim, ClaimOwner, CmpOp, Deed, Design, FieldId, GroupingSpec, Items, KindId, Pred, Query,
    ReadId, ReadSource, Val, Write,
};
use crate::export::env::SharedIds;
use crate::Index;



/// What the pass did to one design.
#[derive(Clone, Debug, Default)]
pub struct Applied {
    /// `deed i: <kind> [<fields>] perRow read z [<vals>]` per lock emitted.
    pub emitted: Vec<String>,
    /// A pinned scan left without a lock, with why.
    pub left: Vec<String>,
}

// ---------------------------------------------------------------------------
// the shapes the store keeps
// ---------------------------------------------------------------------------

/// The store's watched shapes of kind `kn`, with whether every write of the kind is at a listed
/// site (`true`: the name is taken by every writer, `mithaq-pg/src/sql.rs` `writer_locks`).
fn watched_shapes(ix: &Index, kn: &str) -> Vec<(Vec<String>, bool)> {
    ix.watched
        .get(kn)
        .into_iter()
        .flatten()
        .filter_map(|full| {
            let shape: Vec<String> = full.iter().filter(|c| !c.starts_with('@')).cloned().collect();
            if shape.is_empty() || shape.iter().any(|c| c.contains('>') || crate::is_expr_key(c)) {
                return None;
            }
            let sites: Vec<&str> = full.iter().filter_map(|c| c.strip_prefix('@')).collect();
            let writes = ix.of(kn);
            let every = sites.is_empty()
                || writes.is_empty()
                || writes.iter().all(|f| sites.contains(&f.at.as_str()))
               ;
            Some((shape, every))
        })
        .collect()
}

pub(crate) fn written_kinds(d: &Deed) -> (BTreeSet<KindId>, BTreeSet<KindId>) {
    fn walk(w: &Write, ins: &mut BTreeSet<KindId>, other: &mut BTreeSet<KindId>) {
        match w {
            Write::Insert { kind, .. } => {
                ins.insert(*kind);
            }
            Write::Set { kind, .. } | Write::Delete { kind, .. } | Write::Unset { kind, .. } | Write::Fill { kind, .. } => {
                other.insert(*kind);
            }
            Write::WhereOp { query, .. } => {
                other.insert(mithaq_ir::analyze::query_root_kind(query));
            }
            Write::When { body, .. } | Write::Each { body, .. } => body.iter().for_each(|b| walk(b, ins, other)),
            Write::Message { .. } => {}
            Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
        }
    }
    let mut ins = BTreeSet::new();
    let mut other = BTreeSet::new();
    for w in d.writes.iter().chain(d.owed.iter()) {
        walk(w, &mut ins, &mut other);
    }
    for c in &d.cases {
        for w in c.writes.iter().chain(c.owed.iter().flatten()) {
            walk(w, &mut ins, &mut other);
        }
    }
    (ins, other)
}

// ---------------------------------------------------------------------------
// what a scan pins
// ---------------------------------------------------------------------------

/// A scan of kind `k` met inside `stack` (binders, innermost first; `Some z` a page read of the
/// deed's, `None` any other stream).
struct Hit {
    kind: KindId,
    when: Option<Pred>,
    stack: Vec<Option<ReadId>>,
}

/// Every scan the deed's writes range over or condition on, with the binder stack it sits in.
fn hits(d: &Deed) -> Vec<Hit> {
    let mut out = Vec::new();
    let mut stack: Vec<Option<ReadId>> = Vec::new();
    for w in d.writes.iter().chain(d.owed.iter()) {
        walk_write(w, &mut stack, &mut out);
    }
    for c in &d.cases {
        for w in c.writes.iter().chain(c.owed.iter().flatten()) {
            walk_write(w, &mut stack, &mut out);
        }
    }
    out
}

fn walk_write(w: &Write, stack: &mut Vec<Option<ReadId>>, out: &mut Vec<Hit>) {
    match w {
        Write::Each { items, joins, cond, body } => {
            if let Items::Source { s } = items {
                walk_source(s, stack, out);
            } else if let Items::Opaque { v } = items {
                walk_val(v, stack, out);
            }
            for _ in joins {
                stack.push(None);
            }
            let page = match (items, joins.is_empty()) {
                (Items::Source { s: ReadSource::Top { read } }, true) => Some(*read),
                _ => None,
            };
            stack.push(page);
            // the condition is evaluated per item, inside the `each` binder.
            if let Some(c) = cond {
                walk_pred(c, stack, out);
            }
            for b in body {
                walk_write(b, stack, out);
            }
            stack.pop();
            for _ in joins {
                stack.pop();
            }
        }
        Write::When { cond, body } => {
            walk_pred(cond, stack, out);
            for b in body {
                walk_write(b, stack, out);
            }
        }
        Write::WhereOp { query, .. } => walk_query(query, stack, out),
        Write::Insert { key, fields, .. } => {
            walk_val(key, stack, out);
            for (_, v) in fields {
                walk_val(v, stack, out);
            }
        }
        Write::Set { key, mode, if_absent, .. } => {
            walk_val(key, stack, out);
            match mode {
                mithaq_ir::UpdateMode::Fixed { val, .. }
                | mithaq_ir::UpdateMode::Live { val }
                | mithaq_ir::UpdateMode::ValueCas { val, .. } => walk_val(val, stack, out),
            }
            for (_, v) in if_absent.iter().flatten() {
                walk_val(v, stack, out);
            }
        }
        Write::Delete { key, .. } | Write::Unset { key, .. } | Write::Fill { key, .. } => {
            walk_val(key, stack, out);
            if let Write::Fill { val, .. } = w {
                walk_val(val, stack, out);
            }
        }
        Write::Message { payload, .. } => {
            for (_, v) in payload {
                walk_val(v, stack, out);
            }
        }
        Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
    }
}

fn walk_source(s: &ReadSource, stack: &mut Vec<Option<ReadId>>, out: &mut Vec<Hit>) {
    match s {
        ReadSource::Top { .. } => {}
        ReadSource::Query { q } => walk_query(q, stack, out),
    }
}

fn walk_query(q: &Query, stack: &mut Vec<Option<ReadId>>, out: &mut Vec<Hit>) {
    match q {
        Query::Scan { kind, when } => out.push(Hit {
            kind: *kind,
            when: when.as_deref().cloned(),
            stack: stack.clone(),
        }),
        Query::Limit { inner, n, .. } => {
            walk_query(inner, stack, out);
            walk_val(n, stack, out);
        }
        Query::Filter { inner, when } => {
            walk_query(inner, stack, out);
            walk_pred(when, stack, out);
        }
        Query::AsWritten { inner, .. } => walk_query(inner, stack, out),
    }
}

fn walk_pred(p: &Pred, stack: &mut Vec<Option<ReadId>>, out: &mut Vec<Hit>) {
    match p {
        Pred::Cmp { l, r, .. } => {
            walk_val(l, stack, out);
            walk_val(r, stack, out);
        }
        Pred::Holds { .. } | Pred::InList { .. } | Pred::InTuple { .. } | Pred::Unmarked { .. } => {}
        Pred::Not { p } => walk_pred(p, stack, out),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().for_each(|q| walk_pred(q, stack, out)),
        Pred::Found { source } | Pred::CountAtLeast { source, .. } => walk_source(source, stack, out),
        Pred::Follow { when, .. } => walk_pred(when, stack, out),
        Pred::Diffs { key, .. } => walk_val(key, stack, out),
        // like `Write::Each`: walk the items, then bind `joins` and the item before the body.
        Pred::Every { items, joins, body } => {
            if let Items::Source { s } = items {
                walk_source(s, stack, out);
            } else if let Items::Opaque { v } = items {
                walk_val(v, stack, out);
            }
            for _ in joins {
                stack.push(None);
            }
            stack.push(None);
            walk_pred(body, stack, out);
            stack.pop();
            for _ in joins {
                stack.pop();
            }
        }
    }
}

fn walk_val(v: &Val, stack: &mut Vec<Option<ReadId>>, out: &mut Vec<Hit>) {
    match v {
        Val::Const { .. } | Val::Atom { .. } | Val::Holds { .. } | Val::Carries { .. } => {}
        Val::Bin { l, r, .. } => {
            walk_val(l, stack, out);
            walk_val(r, stack, out);
        }
        Val::Ite { cond, t, f } => {
            walk_pred(cond, stack, out);
            walk_val(t, stack, out);
            walk_val(f, stack, out);
        }
        Val::Apply { args, .. } => {
            for a in args {
                walk_val(a, stack, out);
            }
        }
        // a fold's `sources` are reads like any other: skipping them hid every scan inside.
        Val::OpaqueFold { sources, args, .. } => {
            for s in sources {
                walk_source(s, stack, out);
            }
            for a in args {
                walk_val(a, stack, out);
            }
        }
        Val::InList { v, .. } => walk_val(v, stack, out),
        Val::OpaqueRead { .. } => {}
        Val::OrderStatistic { source, .. }
        | Val::Aggregate { source, .. }
        | Val::Among { source, .. } => {
            walk_source(source, stack, out);
            if let Val::Among { v, .. } = v {
                walk_val(v, stack, out);
            }
        }
        Val::ListFold { body, .. } => {
            walk_val(body, stack, out);
        }
    }
}

/// The value is one of the call's, naming no row of any stream (`sameKey`'s domain).
fn call_only(v: &Val) -> bool {
    match v {
        Val::Const { .. } | Val::Atom { a: mithaq_ir::Atom::Input { .. } } => true,
        Val::Holds { .. } => false,
        Val::Atom { .. } => false,
        Val::Bin { l, r, .. } => call_only(l) && call_only(r),
        Val::Apply { args, .. } => args.iter().all(call_only),
        _ => false,
    }
}

/// The conjuncts of a condition (`Meaning.conjuncts`).
fn conjuncts(p: &Pred) -> Vec<&Pred> {
    match p {
        Pred::And { ps } => ps.iter().collect(),
        _ => vec![p],
    }
}

/// The candidate's field `f` pinned to the call's value `v`, as `pinsField` reads it.
fn pins_field(f: FieldId, v: &Val, p: &Pred) -> bool {
    match p {
        Pred::Cmp { l, op: CmpOp::Eq, r } => {
            let slot = |x: &Val| match x {
                Val::Atom { a: mithaq_ir::Atom::Slot { depth: 0, field } } => Some(*field),
                _ => None,
            };
            if let Some(g) = slot(l) {
                g == f && r.as_ref() == v
            } else if let Some(g) = slot(r) {
                g == f && l.as_ref() == v
            } else {
                false
            }
        }
        Pred::And { ps } => ps.iter().any(|q| pins_field(f, v, q)),
        Pred::Or { ps } => ps.iter().all(|q| pins_field(f, v, q)),
        _ => false,
    }
}

/// The records `p` accepts hold the candidate's field `f` (`heldIn`).
fn held_in(f: FieldId, p: &Pred) -> bool {
    match p {
        Pred::Holds { a: mithaq_ir::Atom::Slot { depth: 0, field } } => *field == f && f >= 0,
        Pred::And { ps } => ps.iter().any(|q| held_in(f, q)),
        Pred::Or { ps } => ps.iter().all(|q| held_in(f, q)),
        _ => false,
    }
}

/// The pins of a scan's condition, as `(field, page column)` row pins and `(field, value)` call
/// pins. A pin is read off the condition's top-level conjuncts only (`Meaning.correlatedWhen`,
/// `itemPair`): a pin under a `follow`, a `not` or a disjunct is not one.
fn pins_of(p: &Pred, stack: &[Option<ReadId>]) -> (Vec<(FieldId, FieldId, ReadId)>, Vec<(FieldId, Val)>) {
    let mut rows = Vec::new();
    let mut calls = Vec::new();
    for c in conjuncts(p) {
        let Pred::Cmp { l, op: CmpOp::Eq, r } = c else { continue };
        let slot = |x: &Val| match x {
            Val::Atom { a: mithaq_ir::Atom::Slot { depth: 0, field } } => Some(*field),
            _ => None,
        };
        for (a, b) in [(l.as_ref(), r.as_ref()), (r.as_ref(), l.as_ref())] {
            let Some(f) = slot(a) else { continue };
            if f < -1 {
                continue;
            }
            match b {
                Val::Atom { a: mithaq_ir::Atom::Slot { depth, field: w } } if *depth >= 1 => {
                    // binder `d` is `depth - 1`, counted from the innermost stream outwards
                    if let Some(Some(z)) = stack.len().checked_sub(*depth as usize).and_then(|i| stack.get(i)) {
                        if !rows.iter().any(|(g, x, r)| *g == f && *x == *w && *r == *z) {
                            rows.push((f, *w, *z));
                        }
                    }
                }
                v if call_only(v) => {
                    if !calls.iter().any(|(g, x)| *g == f && x == v) {
                        calls.push((f, v.clone()));
                    }
                }
                _ => {}
            }
        }
    }
    (rows, calls)
}


// ---------------------------------------------------------------------------
// the pass
// ---------------------------------------------------------------------------

/// A `perRow` lock the pass decided on: the deed's index in the design, the kind, the grouping's
/// fields and the page's values, and the page read.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    kind: KindId,
    fields: Vec<FieldId>,
    vals: Vec<Val>,
    read: ReadId,
    kind_name: String,
    /// The lock is on the kind's `byKey` grouping (its key, a single column), not on `fields`.
    by_key: bool,
}

impl Plan {
    fn spec(&self) -> GroupingSpec {
        if self.by_key {
            GroupingSpec::ByKey
        } else {
            GroupingSpec::ByFields { fields: self.fields.clone(), by_fn: None }
        }
    }
}

/// Every `perRow` lock deed `d` (at index `di`) may claim, and why not where it may not.
fn plans(d: &Deed, di: usize, shared: &SharedIds, ix: &Index) -> (Vec<Plan>, Vec<String>) {
    let mut out: Vec<Plan> = Vec::new();
    let mut left = Vec::new();
    let by_id: std::collections::BTreeMap<KindId, String> = shared.kinds.iter().map(|(n, k)| (*k, n.clone())).collect();
    // the rule: only a kind the deed inserts takes a name here
    let (written, other) = written_kinds(d);
    let push = |p: Plan, out: &mut Vec<Plan>| {
        if !out.iter().any(|q| q.kind == p.kind && q.spec() == p.spec() && q.read == p.read && q.vals == p.vals) {
            out.push(p);
        }
    };
    for h in hits(d) {
        let Some(kn) = by_id.get(&h.kind) else { continue };
        let Some(when) = &h.when else { continue };
        let (rows, calls) = pins_of(when, &h.stack);
        if rows.is_empty() {
            continue;
        }
        if !written.contains(&h.kind) {
            left.push(format!("deed {di} {kn}: not inserted, the landing takes no name for it"));
            continue;
        }
        if other.contains(&h.kind) {
            left.push(format!("deed {di} {kn}: also written by key, no `perRow` credit for it"));
            continue;
        }
        for z in rows.iter().map(|(_, _, z)| *z).collect::<BTreeSet<_>>() {
            let Some(read) = d.reads.get(z as usize) else { continue };
            if !kept(d, shared, read) {
                left.push(format!("deed {di} {kn}: the page read {z} is not kept by a call-named lock"));
                continue;
            }
            // a scan pinning the store key (`slot 0 (-1)`) names the kind's `byKey` group: the
            // store's name for a shape of exactly the kind's (single) key column
            let key = mithaq::inspect::kind_info(kn).map(|i| i.key.to_vec()).unwrap_or_default();
            let key_name = key.first().map(|c| c.to_string());
            if key.len() == 1 {
                if let Some((_, w, _)) = rows.iter().find(|(f, _, r)| *f == -1 && *r == z) {
                    let by_key_watched = watched_shapes(ix, kn)
                        .into_iter()
                        .any(|(shape, every)| every && shape.len() == 1 && Some(&shape[0]) == key_name.as_ref());
                    if by_key_watched {
                        push(
                            Plan {
                                kind: h.kind,
                                fields: Vec::new(),
                                vals: vec![Val::Atom { a: mithaq_ir::Atom::Slot { depth: 0, field: *w } }],
                                read: z,
                                kind_name: kn.clone(),
                                by_key: true,
                            },
                            &mut out,
                        );
                    }
                }
            }
            let mut cands: Vec<(Vec<FieldId>, Vec<Val>)> = Vec::new();
            for (shape, every) in watched_shapes(ix, kn) {
                if !every {
                    continue;
                }
                let Some(fids) = shape.iter().map(|c| shared.field_id(kn, c)).collect::<Option<Vec<FieldId>>>() else { continue };
                let mut vals = Vec::new();
                let mut ok = true;
                let mut any_row = false;
                for f in &fids {
                    if let Some((_, w, _)) = rows.iter().find(|(g, _, r)| g == f && *r == z) {
                        vals.push(Val::Atom { a: mithaq_ir::Atom::Slot { depth: 0, field: *w } });
                        any_row = true;
                    } else if let Some((_, v)) = calls.iter().find(|(g, _)| g == f) {
                        vals.push(v.clone());
                    } else {
                        ok = false;
                        break;
                    }
                }
                // a grouping field the kind lists as optional must be held by the scan
                if ok && any_row && fids.iter().all(|f| *f >= 0) {
                    if let Some(info) = mithaq::inspect::kind_info(kn) {
                        let optional: BTreeSet<FieldId> =
                            info.optional.iter().filter_map(|f| shared.field_id(kn, f)).collect();
                        if fids.iter().any(|f| optional.contains(f)) && !fids.iter().any(|f| held_in(*f, when)) {
                            ok = false;
                        }
                    }
                }
                if ok && any_row && !cands.iter().any(|(g, _)| *g == fids) {
                    cands.push((fids, vals));
                }
            }
            cands.sort_by_key(|(f, _)| f.len());
            let Some((fields, vals)) = cands.into_iter().next() else {
                left.push(format!("deed {di} {kn}: no watched shape is fully pinned by the scan"));
                continue;
            };
            out.push(Plan { kind: h.kind, fields, vals, read: z, kind_name: kn.clone(), by_key: false });
        }
    }
    (out, left)
}

/// Register the groupings a `perRow` lock will name, before the kinds are built.
pub fn register(d: &Deed, shared: &mut SharedIds, ix: &Index) -> Vec<String> {
    let mut out = Vec::new();
    for p in plans(d, 0, shared, ix).0 {
        if p.by_key {
            out.push(format!("{} byKey", p.kind_name));
            continue;
        }
        let spec = p.spec();
        shared.grouping_idx(&p.kind_name, spec.clone());
        out.push(format!("{} {spec:?}", p.kind_name));
    }
    out
}

/// Every `perRow` lock of the deed, appended after its other claims.
pub fn apply(design: &mut Design, shared: &SharedIds, ix: &Index) -> Applied {
    let mut s = Applied::default();
    let mut claims: Vec<(usize, Claim)> = Vec::new();
    for (di, d) in design.deeds.iter().enumerate() {
        let (found, left) = plans(d, di, shared, ix);
        s.left.extend(left);
        for p in found {
            let Some(ki) = design.kinds.iter().position(|k| k.kind == p.kind) else { continue };
            let spec = p.spec();
            let Some(grouping) = design.kinds[ki].groupings.iter().position(|g| *g == spec) else {
                s.left.push(format!("deed {di} {}: grouping not registered", p.kind_name));
                continue;
            };
            s.emitted.push(format!(
                "deed {di} {} {spec:?} perRow read {} {:?}",
                p.kind_name,
                p.read,
                p.vals
            ));
            claims.push((
                di,
                Claim {
                    arena: design.kinds[ki].arena,
                    kind: p.kind,
                    grouping: grouping as u64,
                    owner: ClaimOwner::PerRow { read: p.read, vals: p.vals },
                    shared: false,
                    fields: None,
                    intent: false,
                    row_on_found: false,
                },
            ));
        }
    }
    s.left.sort();
    s.left.dedup();
    s.emitted.sort();
    s.emitted.dedup();
    for (di, claim) in claims {
        if !design.deeds[di].protections.pessimistic.contains(&claim) {
            design.deeds[di].protections.pessimistic.push(claim);
        }
    }
    s
}

/// Read `z` of `deed` is kept by a call-named lock (`values`) that covers it (`lockCovers`,
/// `Isolation.lean:203-250`).
fn kept(deed: &Deed, shared: &SharedIds, read: &mithaq_ir::Read) -> bool {
    deed.protections.pessimistic.iter().any(|c| {
        if c.fields.is_some() || c.kind != read.kind {
            return false;
        }
        let Some(kn) = shared.kinds.iter().find(|(_, k)| **k == c.kind).map(|(n, _)| n.clone()) else { return false };
        let Some(spec) = shared.kind_groupings.get(&kn).and_then(|g| g.get(c.grouping as usize)) else { return false };
        let ClaimOwner::Values { vals } = &c.owner else { return false };
        match (spec, &read.spec) {
            (GroupingSpec::WholeKind, _) => vals.is_empty(),
            (GroupingSpec::ByKey, mithaq_ir::ReadKind::ByKey { .. }) => false,
            (GroupingSpec::ByFields { fields, by_fn: None }, mithaq_ir::ReadKind::Select { q }) => {
                let Some(p) = scan_when(q) else { return false };
                !fields.is_empty()
                    && fields.len() == vals.len()
                    && fields.iter().zip(vals).all(|(f, v)| pins_field(*f, v, p))
            }
            _ => false,
        }
    })
}

/// The innermost scan's condition (`Meaning.scanWhen`).
fn scan_when(q: &Query) -> Option<&Pred> {
    match q {
        Query::Scan { when, .. } => when.as_deref(),
        Query::Limit { inner, .. } | Query::Filter { inner, .. } | Query::AsWritten { inner, .. } => scan_when(inner),
    }
}
