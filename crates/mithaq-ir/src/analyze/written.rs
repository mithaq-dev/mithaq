//! Kind-read analysis (`kinds_read_in_*`), written-field tracking (`fields_written_in_*`),
//! and write-tree sizing (`write_node_count`).

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AggregateOp, Deed, DiffTerm, FieldId, InsertConflict, Items, Join, KindId, Pred, Query,
    ReadSource, UniqueFilter, UpdateMode, Val, WhereAction, Write,
};

// ---------------------------------------------------------------------------
// Kinds Read Analysis (`kinds_read_in_*`)
// ---------------------------------------------------------------------------

pub fn kinds_read_in_query(q: &Query) -> BTreeSet<KindId> {
    let mut out = BTreeSet::new();
    collect_kinds_query(q, &mut out);
    out
}

pub fn kinds_read_in_val(v: &Val) -> BTreeSet<KindId> {
    let mut out = BTreeSet::new();
    collect_kinds_val(v, &mut out);
    out
}

pub fn kinds_read_in_pred(p: &Pred) -> BTreeSet<KindId> {
    let mut out = BTreeSet::new();
    collect_kinds_pred(p, &mut out);
    out
}

pub fn kinds_read_in_write(w: &Write) -> BTreeSet<KindId> {
    let mut out = BTreeSet::new();
    collect_kinds_write(w, &mut out);
    out
}

fn collect_kinds_source(src: &ReadSource, out: &mut BTreeSet<KindId>) {
    if let ReadSource::Query { q } = src {
        collect_kinds_query(q, out);
    }
}

fn collect_kinds_join(j: &Join, out: &mut BTreeSet<KindId>) {
    collect_kinds_source(&j.source, out);
    for (_, v) in &j.on {
        collect_kinds_val(v, out);
    }
}

fn collect_kinds_agg_op(op: &AggregateOp, out: &mut BTreeSet<KindId>) {
    match op {
        AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => {}
        AggregateOp::SumJoined { joins, body } => {
            for j in joins {
                collect_kinds_join(j, out);
            }
            collect_kinds_val(body, out);
        }
    }
}

fn collect_kinds_items(items: &Items, out: &mut BTreeSet<KindId>) {
    match items {
        Items::List { .. } => {}
        Items::Source { s } => collect_kinds_source(s, out),
        Items::Opaque { v } => collect_kinds_val(v, out),
    }
}

fn collect_kinds_query(q: &Query, out: &mut BTreeSet<KindId>) {
    match q {
        Query::Scan { kind, when } => {
            out.insert(*kind);
            if let Some(p) = when {
                collect_kinds_pred(p, out);
            }
        }
        Query::Limit { inner, n, .. } => {
            collect_kinds_query(inner, out);
            collect_kinds_val(n, out);
        }
        Query::Filter { inner, when } => {
            collect_kinds_query(inner, out);
            collect_kinds_pred(when, out);
        }
        Query::AsWritten { inner, .. } => collect_kinds_query(inner, out),
    }
}

fn collect_kinds_val(v: &Val, out: &mut BTreeSet<KindId>) {
    match v {
        Val::Const { .. }
        | Val::Atom { .. }
        | Val::Holds { .. }
        | Val::OpaqueRead { .. }
        | Val::Carries { .. } => {}
        Val::Bin { l, r, .. } => {
            collect_kinds_val(l, out);
            collect_kinds_val(r, out);
        }
        Val::Ite { cond, t, f } => {
            collect_kinds_pred(cond, out);
            collect_kinds_val(t, out);
            collect_kinds_val(f, out);
        }
        Val::Apply { args, .. } => {
            for a in args {
                collect_kinds_val(a, out);
            }
        }
        Val::InList { v, .. } => collect_kinds_val(v, out),
        Val::OpaqueFold { sources, args, .. } => {
            for s in sources {
                collect_kinds_source(s, out);
            }
            for a in args {
                collect_kinds_val(a, out);
            }
        }
        Val::OrderStatistic { source, op, .. } => {
            collect_kinds_source(source, out);
            collect_kinds_val(op.index(), out);
        }
        Val::Aggregate { source, op, .. } => {
            collect_kinds_source(source, out);
            collect_kinds_agg_op(op, out);
        }
        Val::Among { source, v } => {
            collect_kinds_source(source, out);
            collect_kinds_val(v, out);
        }
        Val::ListFold { joins, body, extra, .. } => {
            for j in joins {
                collect_kinds_join(j, out);
            }
            collect_kinds_val(body, out);
            for v in extra {
                collect_kinds_val(v, out);
            }
        }
    }
}

fn collect_kinds_pred(p: &Pred, out: &mut BTreeSet<KindId>) {
    match p {
        Pred::Cmp { l, r, .. } => {
            collect_kinds_val(l, out);
            collect_kinds_val(r, out);
        }
        Pred::Holds { .. } | Pred::Unmarked { .. } => {}
        Pred::InList { v, .. } => collect_kinds_val(v, out),
        Pred::InTuple { pairs, .. } => {
            for (v, _) in pairs {
                collect_kinds_val(v, out);
            }
        }
        Pred::Not { p } => collect_kinds_pred(p, out),
        Pred::And { ps } | Pred::Or { ps } => {
            for sub in ps {
                collect_kinds_pred(sub, out);
            }
        }
        Pred::Found { source } => collect_kinds_source(source, out),
        Pred::CountAtLeast { source, n } => {
            collect_kinds_source(source, out);
            collect_kinds_val(n, out);
        }
        Pred::Follow { kind, key, when } => {
            out.insert(*kind);
            collect_kinds_val(key, out);
            collect_kinds_pred(when, out);
        }
        Pred::Diffs {
            kind, key, terms, ..
        } => {
            out.insert(*kind);
            collect_kinds_val(key, out);
            for t in terms {
                if let DiffTerm::Val { v } = t {
                    collect_kinds_val(v, out);
                }
            }
        }
        Pred::Every { items, joins, body } => {
            collect_kinds_items(items, out);
            for j in joins {
                collect_kinds_join(j, out);
            }
            collect_kinds_pred(body, out);
        }
    }
}

fn collect_kinds_write(w: &Write, out: &mut BTreeSet<KindId>) {
    match w {
        Write::Insert {
            key,
            fields,
            on_conflict,
            ..
        } => {
            collect_kinds_val(key, out);
            for (_, v) in fields {
                collect_kinds_val(v, out);
            }
            if let InsertConflict::Nothing {
                filter: UniqueFilter::WherePred { when },
                ..
            } = on_conflict
            {
                collect_kinds_pred(when, out);
            }
        }
        Write::Set {
            key,
            mode,
            if_absent,
            ..
        } => {
            collect_kinds_val(key, out);
            match mode {
                UpdateMode::Fixed { val, .. }
                | UpdateMode::Live { val }
                | UpdateMode::ValueCas { val, .. } => collect_kinds_val(val, out),
            }
            if let Some(absent) = if_absent {
                for (_, v) in absent {
                    collect_kinds_val(v, out);
                }
            }
        }
        Write::Delete { key, .. } | Write::Unset { key, .. } => collect_kinds_val(key, out),
        Write::Fill { key, val, .. } => {
            collect_kinds_val(key, out);
            collect_kinds_val(val, out);
        }
        Write::SetOneOf { kind, among, change, pick_into, .. } => {
            out.insert(*kind);
            collect_kinds_pred(among, out);
            collect_kinds_val(change, out);
            if let Some(p) = pick_into {
                collect_kinds_val(&p.key, out);
            }
        }
        Write::WhereOp { query, action } => {
            collect_kinds_query(query, out);
            if let WhereAction::Set { val, .. } = action {
                collect_kinds_val(val, out);
            }
        }
        Write::Message { payload, .. } => {
            for (_, v) in payload {
                collect_kinds_val(v, out);
            }
        }
        Write::When { cond, body } => {
            collect_kinds_pred(cond, out);
            for sub in body {
                collect_kinds_write(sub, out);
            }
        }
        Write::Each {
            items,
            joins,
            cond,
            body,
        } => {
            collect_kinds_items(items, out);
            for j in joins {
                collect_kinds_join(j, out);
            }
            if let Some(c) = cond {
                collect_kinds_pred(c, out);
            }
            for sub in body {
                collect_kinds_write(sub, out);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fields Written Analysis (`fields_written_in_*`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrittenFields {
    pub arrive: bool,
    pub leave: bool,
    pub fields_set: BTreeSet<FieldId>,
    pub fields_unset: BTreeSet<FieldId>,
    pub fields_filled: BTreeSet<FieldId>,
}

pub fn query_root_kind(q: &Query) -> KindId {
    match q {
        Query::Scan { kind, .. } => *kind,
        Query::Limit { inner, .. } | Query::Filter { inner, .. } | Query::AsWritten { inner, .. } => query_root_kind(inner),
    }
}

pub fn fields_written_in_write(w: &Write) -> BTreeMap<KindId, WrittenFields> {
    let mut out = BTreeMap::new();
    collect_written_write(w, &mut out);
    out
}

pub fn fields_written_in_deed(d: &Deed) -> BTreeMap<KindId, WrittenFields> {
    let mut out = BTreeMap::new();
    for w in &d.writes {
        collect_written_write(w, &mut out);
    }
    for msg in &d.before {
        for w in &msg.writes {
            collect_written_write(w, &mut out);
        }
    }
    for w in &d.owed {
        collect_written_write(w, &mut out);
    }
    for c in &d.cases {
        for w in &c.writes {
            collect_written_write(w, &mut out);
        }
        if let Some(before) = &c.before {
            for msg in before {
                for w in &msg.writes {
                    collect_written_write(w, &mut out);
                }
            }
        }
        if let Some(owed) = &c.owed {
            for w in owed {
                collect_written_write(w, &mut out);
            }
        }
    }
    out
}

fn collect_written_write(w: &Write, out: &mut BTreeMap<KindId, WrittenFields>) {
    match w {
        Write::Insert { kind, fields, .. } => {
            let entry = out.entry(*kind).or_default();
            entry.arrive = true;
            for (f, _) in fields {
                entry.fields_set.insert(*f);
            }
        }
        Write::Set {
            kind,
            field,
            if_absent,
            ..
        } => {
            let entry = out.entry(*kind).or_default();
            entry.fields_set.insert(*field);
            if let Some(absent) = if_absent {
                entry.arrive = true;
                for (f, _) in absent {
                    entry.fields_set.insert(*f);
                }
            }
        }
        Write::Delete { kind, .. } => {
            out.entry(*kind).or_default().leave = true;
        }
        Write::Unset { kind, field, .. } => {
            out.entry(*kind).or_default().fields_unset.insert(*field);
        }
        Write::Fill { kind, field, .. } => {
            out.entry(*kind).or_default().fields_filled.insert(*field);
        }
        Write::WhereOp { query, action } => {
            let kind = query_root_kind(query);
            let entry = out.entry(kind).or_default();
            match action {
                WhereAction::Delete => entry.leave = true,
                WhereAction::Set { field, .. } => {
                    entry.fields_set.insert(*field);
                }
            }
        }
        Write::When { body, .. } | Write::Each { body, .. } => {
            for sub in body {
                collect_written_write(sub, out);
            }
        }
        Write::SetOneOf { kind, field, pick_into, .. } => {
            out.entry(*kind).or_default().fields_set.insert(*field);
            if let Some(p) = pick_into {
                out.entry(p.kind).or_default().fields_set.insert(p.field);
            }
        }
        // a message changes no stored state
        Write::Message { .. } => {}
    }
}

// ---------------------------------------------------------------------------
// Write AST Node Count
// ---------------------------------------------------------------------------

/// Counts write AST nodes recursively across `Write::When` and `Write::Each`.
pub fn write_node_count(writes: &[Write]) -> usize {
    writes
        .iter()
        .map(|w| match w {
            Write::When { body, .. } | Write::Each { body, .. } => 1 + write_node_count(body),
            Write::Insert { .. }
            | Write::Set { .. }
            | Write::Delete { .. }
            | Write::Unset { .. }
            | Write::Fill { .. }
            | Write::WhereOp { .. }
            | Write::SetOneOf { .. }
            | Write::Message { .. } => 1,
        })
        .sum()
}

