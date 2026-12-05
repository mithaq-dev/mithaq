
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    ArenaId, Atom, BeforeMsg, ClaimOwner, Clause, Deed, Design, DiffTerm, FieldId, InsertConflict,
    AggregateOp, Items, Join, Kind, KindId, Machine, OrderStatisticOp, PermId, PickOp, Pred, Query, ReadKind, ReadSource,
    OptimisticCheck, OptimisticClause, RetestTarget, StructuralClause, UniqueFilter, UpdateMode, Val, WhereAction, Write,
};

// ---------------------------------------------------------------------------
// Reads Analysis (`reads_of_*`)
// ---------------------------------------------------------------------------

pub fn reads_of_val(v: &Val) -> BTreeSet<crate::ir::ReadId> {
    let mut out = BTreeSet::new();
    collect_reads_val(v, &mut out);
    out
}

pub fn reads_of_pred(p: &Pred) -> BTreeSet<crate::ir::ReadId> {
    let mut out = BTreeSet::new();
    collect_reads_pred(p, &mut out);
    out
}

pub fn reads_of_query(q: &Query) -> BTreeSet<crate::ir::ReadId> {
    let mut out = BTreeSet::new();
    collect_reads_query(q, &mut out);
    out
}

pub fn reads_of_write(w: &Write) -> BTreeSet<crate::ir::ReadId> {
    let mut out = BTreeSet::new();
    collect_reads_write(w, &mut out);
    out
}

pub fn reads_of_deed(d: &Deed) -> BTreeSet<crate::ir::ReadId> {
    let mut out = BTreeSet::new();
    for (c, _) in d.protections.all_claims() {
        if let ClaimOwner::Values { vals } = &c.owner {
            for v in vals {
                collect_reads_val(v, &mut out);
            }
        }
    }
    for (read, _) in d.protections.row_cas() {
        out.insert(read);
    }
    for r in &d.reads {
        match &r.spec {
            ReadKind::ByKey { key } => collect_reads_val(key, &mut out),
            ReadKind::Select { q } => collect_reads_query(q, &mut out),
        }
    }
    for p in &d.premises {
        collect_reads_pred(&p.holds, &mut out);
    }
    for w in &d.writes {
        collect_reads_write(w, &mut out);
    }
    for v in &d.payload {
        collect_reads_val(v, &mut out);
    }
    for (_, v) in &d.notes {
        collect_reads_val(v, &mut out);
    }
    for s in &d.staged {
        if let Some(v) = &s.source {
            collect_reads_val(v, &mut out);
            continue;
        }
        out.insert(s.read);
        if let Some(op) = &s.pick {
            collect_reads_pick_op(op, &mut out);
        }
    }
    for c in &d.cases {
        collect_reads_pred(&c.when, &mut out);
        for w in &c.writes {
            collect_reads_write(w, &mut out);
        }
        for v in &c.payload {
            collect_reads_val(v, &mut out);
        }
        if let Some(before) = &c.before {
            for msg in before {
                collect_reads_before(msg, &mut out);
            }
        }
        if let Some(owed) = &c.owed {
            for w in owed {
                collect_reads_write(w, &mut out);
            }
        }
    }
    for msg in &d.before {
        collect_reads_before(msg, &mut out);
    }
    for w in &d.owed {
        collect_reads_write(w, &mut out);
    }
    for m in &d.marks {
        for &r in &m.scope {
            out.insert(r);
        }
    }
    out
}

fn collect_reads_atom(a: &Atom, out: &mut BTreeSet<crate::ir::ReadId>) {
    match a {
        Atom::Fact { read, .. } | Atom::KeyOf { read } => {
            out.insert(*read);
        }
        Atom::Input { .. } | Atom::Slot { .. } | Atom::Old => {}
    }
}

fn collect_reads_source(src: &ReadSource, out: &mut BTreeSet<crate::ir::ReadId>) {
    match src {
        ReadSource::Top { read } => {
            out.insert(*read);
        }
        ReadSource::Query { q } => collect_reads_query(q, out),
    }
}

fn collect_reads_join(j: &Join, out: &mut BTreeSet<crate::ir::ReadId>) {
    collect_reads_source(&j.source, out);
    for (_, v) in &j.on {
        collect_reads_val(v, out);
    }
}

fn collect_reads_pick_op(op: &PickOp, out: &mut BTreeSet<crate::ir::ReadId>) {
    match op {
        PickOp::Order(o) => collect_reads_val(o.index(), out),
        PickOp::Aggregate(a) => collect_reads_agg_op(a, out),
    }
}

fn collect_reads_agg_op(op: &AggregateOp, out: &mut BTreeSet<crate::ir::ReadId>) {
    match op {
        AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => {}
        AggregateOp::SumJoined { joins, body } => {
            for j in joins {
                collect_reads_join(j, out);
            }
            collect_reads_val(body, out);
        }
    }
}

fn collect_reads_items(items: &Items, out: &mut BTreeSet<crate::ir::ReadId>) {
    match items {
        Items::List { .. } => {}
        Items::Source { s } => collect_reads_source(s, out),
        Items::Opaque { v } => collect_reads_val(v, out),
    }
}

fn collect_reads_query(q: &Query, out: &mut BTreeSet<crate::ir::ReadId>) {
    match q {
        Query::Scan { when, .. } => {
            if let Some(p) = when {
                collect_reads_pred(p, out);
            }
        }
        Query::Limit { inner, n, .. } => {
            collect_reads_query(inner, out);
            collect_reads_val(n, out);
        }
        Query::Filter { inner, when } => {
            collect_reads_query(inner, out);
            collect_reads_pred(when, out);
        }
        Query::AsWritten { inner, .. } => collect_reads_query(inner, out),
    }
}

fn collect_reads_val(v: &Val, out: &mut BTreeSet<crate::ir::ReadId>) {
    match v {
        Val::Const { .. } => {}
        Val::Atom { a } | Val::Holds { a } => collect_reads_atom(a, out),
        Val::Bin { l, r, .. } => {
            collect_reads_val(l, out);
            collect_reads_val(r, out);
        }
        Val::Ite { cond, t, f } => {
            collect_reads_pred(cond, out);
            collect_reads_val(t, out);
            collect_reads_val(f, out);
        }
        Val::Apply { args, .. } => {
            for a in args {
                collect_reads_val(a, out);
            }
        }
        Val::InList { v, .. } => collect_reads_val(v, out),
        Val::OpaqueRead { reads, .. } => {
            for &r in reads {
                out.insert(r);
            }
        }
        Val::OpaqueFold { sources, args, .. } => {
            for s in sources {
                collect_reads_source(s, out);
            }
            for a in args {
                collect_reads_val(a, out);
            }
        }
        Val::OrderStatistic { source, op, .. } => {
            collect_reads_source(source, out);
            collect_reads_val(op.index(), out);
        }
        Val::Aggregate { source, op, .. } => {
            collect_reads_source(source, out);
            collect_reads_agg_op(op, out);
        }
        Val::Among { source, v } => {
            collect_reads_source(source, out);
            collect_reads_val(v, out);
        }
        Val::ListFold { joins, body, .. } => {
            for j in joins {
                collect_reads_join(j, out);
            }
            collect_reads_val(body, out);
        }
        Val::Carries { read, scope, .. } => {
            out.insert(*read);
            for (r, _) in scope {
                out.insert(*r);
            }
        }
    }
}

fn collect_reads_pred(p: &Pred, out: &mut BTreeSet<crate::ir::ReadId>) {
    match p {
        Pred::Cmp { l, r, .. } => {
            collect_reads_val(l, out);
            collect_reads_val(r, out);
        }
        Pred::Holds { a } => collect_reads_atom(a, out),
        Pred::InList { v, .. } => collect_reads_val(v, out),
        Pred::InTuple { pairs, .. } => {
            for (v, _) in pairs {
                collect_reads_val(v, out);
            }
        }
        Pred::Not { p } => collect_reads_pred(p, out),
        Pred::And { ps } | Pred::Or { ps } => {
            for sub in ps {
                collect_reads_pred(sub, out);
            }
        }
        Pred::Found { source } => collect_reads_source(source, out),
        Pred::CountAtLeast { source, n } => {
            collect_reads_source(source, out);
            collect_reads_val(n, out);
        }
        Pred::Follow { key, when, .. } => {
            collect_reads_val(key, out);
            collect_reads_pred(when, out);
        }
        Pred::Diffs {
            read, key, terms, ..
        } => {
            out.insert(*read);
            collect_reads_val(key, out);
            for t in terms {
                if let DiffTerm::Val { v } = t {
                    collect_reads_val(v, out);
                }
            }
        }
        Pred::Unmarked { read } => {
            out.insert(*read);
        }
        Pred::Every { items, joins, body } => {
            collect_reads_items(items, out);
            for j in joins {
                collect_reads_join(j, out);
            }
            collect_reads_pred(body, out);
        }
    }
}

fn collect_reads_write(w: &Write, out: &mut BTreeSet<crate::ir::ReadId>) {
    match w {
        Write::Insert {
            key,
            fields,
            on_conflict,
            ..
        } => {
            collect_reads_val(key, out);
            for (_, v) in fields {
                collect_reads_val(v, out);
            }
            if let InsertConflict::Nothing {
                filter: UniqueFilter::WherePred { when },
                ..
            } = on_conflict
            {
                collect_reads_pred(when, out);
            }
        }
        Write::Set {
            key,
            mode,
            if_absent,
            ..
        } => {
            collect_reads_val(key, out);
            match mode {
                UpdateMode::Fixed { val, .. }
                | UpdateMode::Live { val }
                | UpdateMode::ValueCas { val, .. } => collect_reads_val(val, out),
            }
            if let Some(absent) = if_absent {
                for (_, v) in absent {
                    collect_reads_val(v, out);
                }
            }
        }
        Write::Delete { key, .. } | Write::Unset { key, .. } => collect_reads_val(key, out),
        Write::Fill { key, val, .. } => {
            collect_reads_val(key, out);
            collect_reads_val(val, out);
        }
        Write::WhereOp { query, action } => {
            collect_reads_query(query, out);
            if let WhereAction::Set { val, .. } = action {
                collect_reads_val(val, out);
            }
        }
        Write::SetOneOf { among, change, pick_into, .. } => {
            collect_reads_pred(among, out);
            collect_reads_val(change, out);
            if let Some(p) = pick_into {
                collect_reads_val(&p.key, out);
            }
        }
        Write::Message { payload, .. } => {
            for (_, v) in payload {
                collect_reads_val(v, out);
            }
        }
        Write::When { cond, body } => {
            collect_reads_pred(cond, out);
            for sub in body {
                collect_reads_write(sub, out);
            }
        }
        Write::Each {
            items,
            joins,
            cond,
            body,
        } => {
            collect_reads_items(items, out);
            for j in joins {
                collect_reads_join(j, out);
            }
            if let Some(c) = cond {
                collect_reads_pred(c, out);
            }
            for sub in body {
                collect_reads_write(sub, out);
            }
        }
    }
}

fn collect_reads_before(msg: &BeforeMsg, out: &mut BTreeSet<crate::ir::ReadId>) {
    for w in &msg.writes {
        collect_reads_write(w, out);
    }
    for (_, v) in &msg.notes {
        collect_reads_val(v, out);
    }
}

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
        Val::ListFold { joins, body, .. } => {
            for j in joins {
                collect_kinds_join(j, out);
            }
            collect_kinds_val(body, out);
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

// ---------------------------------------------------------------------------
// Predicate Canonicalization
// ---------------------------------------------------------------------------

/// Flattens nested `And`/`Or`, deduplicates and sorts conjuncts/disjuncts,
/// drops tautological `And []` inside `And` and `Or []` inside `Or`,
/// eliminates double negations, and recurses cleanly through nested expressions.
pub fn canonicalize_pred(p: Pred) -> Pred {
    match p {
        Pred::Cmp { l, op, r } => Pred::Cmp {
            l: Box::new(canonicalize_val(*l)),
            op,
            r: Box::new(canonicalize_val(*r)),
        },
        Pred::Holds { a } => Pred::Holds { a },
        Pred::InList { v, list } => Pred::InList {
            v: Box::new(canonicalize_val(*v)),
            list,
        },
        Pred::InTuple { pairs, list } => Pred::InTuple {
            pairs: pairs
                .into_iter()
                .map(|(v, f)| (canonicalize_val(v), f))
                .collect(),
            list,
        },
        Pred::Not { p } => match canonicalize_pred(*p) {
            Pred::Not { p: inner } => *inner,
            Pred::And { ps } if ps.is_empty() => Pred::Or { ps: Vec::new() },
            Pred::Or { ps } if ps.is_empty() => Pred::And { ps: Vec::new() },
            other => Pred::Not { p: Box::new(other) },
        },
        Pred::And { ps } => {
            let mut flat = BTreeSet::new();
            for sub in ps {
                match canonicalize_pred(sub) {
                    Pred::And { ps: inner } => {
                        for x in inner {
                            flat.insert(x);
                        }
                    }
                    Pred::Or { ps: inner } if inner.is_empty() => {
                        // False absorbs And
                        return Pred::Or { ps: Vec::new() };
                    }
                    other => {
                        flat.insert(other);
                    }
                }
            }
            if flat.len() == 1 {
                flat.into_iter().next().unwrap()
            } else {
                Pred::And {
                    ps: flat.into_iter().collect(),
                }
            }
        }
        Pred::Or { ps } => {
            let mut flat = BTreeSet::new();
            for sub in ps {
                match canonicalize_pred(sub) {
                    Pred::Or { ps: inner } => {
                        for x in inner {
                            flat.insert(x);
                        }
                    }
                    Pred::And { ps: inner } if inner.is_empty() => {
                        // True absorbs Or
                        return Pred::And { ps: Vec::new() };
                    }
                    other => {
                        flat.insert(other);
                    }
                }
            }
            if flat.len() == 1 {
                flat.into_iter().next().unwrap()
            } else {
                Pred::Or {
                    ps: flat.into_iter().collect(),
                }
            }
        }
        Pred::Found { source } => Pred::Found {
            source: canonicalize_source(source),
        },
        Pred::CountAtLeast { source, n } => Pred::CountAtLeast {
            source: canonicalize_source(source),
            n: Box::new(canonicalize_val(*n)),
        },
        Pred::Follow { kind, key, when } => Pred::Follow {
            kind,
            key: Box::new(canonicalize_val(*key)),
            when: Box::new(canonicalize_pred(*when)),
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
            key: Box::new(canonicalize_val(*key)),
            terms: terms
                .into_iter()
                .map(|t| match t {
                    DiffTerm::Field { f } => DiffTerm::Field { f },
                    DiffTerm::Val { v } => DiffTerm::Val {
                        v: Box::new(canonicalize_val(*v)),
                    },
                })
                .collect(),
            rels,
        },
        Pred::Unmarked { read } => Pred::Unmarked { read },
        Pred::Every { items, joins, body } => Pred::Every {
            items: canonicalize_items(items),
            joins: joins.into_iter().map(canonicalize_join).collect(),
            body: Box::new(canonicalize_pred(*body)),
        },
    }
}

fn canonicalize_source(src: ReadSource) -> ReadSource {
    match src {
        ReadSource::Top { read } => ReadSource::Top { read },
        ReadSource::Query { q } => ReadSource::Query {
            q: Box::new(canonicalize_query(*q)),
        },
    }
}

fn canonicalize_query(q: Query) -> Query {
    match q {
        Query::Scan { kind, when } => Query::Scan {
            kind,
            when: when.map(|p| Box::new(canonicalize_pred(*p))),
        },
        Query::Limit { inner, order, n } => Query::Limit {
            inner: Box::new(canonicalize_query(*inner)),
            order,
            n: Box::new(canonicalize_val(*n)),
        },
        Query::Filter { inner, when } => Query::Filter {
            inner: Box::new(canonicalize_query(*inner)),
            when: Box::new(canonicalize_pred(*when)),
        },
        Query::AsWritten { inner, up_to } => Query::AsWritten {
            inner: Box::new(canonicalize_query(*inner)),
            up_to,
        },
    }
}

fn canonicalize_join(j: Join) -> Join {
    Join {
        source: canonicalize_source(j.source),
        on: j
            .on
            .into_iter()
            .map(|(f, v)| (f, canonicalize_val(v)))
            .collect(),
    }
}

fn canonicalize_agg_op(op: AggregateOp) -> AggregateOp {
    match op {
        AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => op,
        AggregateOp::SumJoined { joins, body } => AggregateOp::SumJoined {
            joins: joins.into_iter().map(canonicalize_join).collect(),
            body: Box::new(canonicalize_val(*body)),
        },
    }
}

fn canonicalize_items(items: Items) -> Items {
    match items {
        Items::List { l } => Items::List { l },
        Items::Source { s } => Items::Source {
            s: canonicalize_source(s),
        },
        Items::Opaque { v } => Items::Opaque {
            v: Box::new(canonicalize_val(*v)),
        },
    }
}

fn canonicalize_val(v: Val) -> Val {
    match v {
        Val::Const { .. }
        | Val::Atom { .. }
        | Val::Holds { .. }
        | Val::OpaqueRead { .. }
        | Val::Carries { .. } => v,
        Val::Bin { op, l, r } => Val::Bin {
            op,
            l: Box::new(canonicalize_val(*l)),
            r: Box::new(canonicalize_val(*r)),
        },
        Val::Ite { cond, t, f } => Val::Ite {
            cond: Box::new(canonicalize_pred(*cond)),
            t: Box::new(canonicalize_val(*t)),
            f: Box::new(canonicalize_val(*f)),
        },
        Val::Apply { fn_id, args } => Val::Apply {
            fn_id,
            args: args.into_iter().map(canonicalize_val).collect(),
        },
        Val::InList { v, list } => Val::InList {
            v: Box::new(canonicalize_val(*v)),
            list,
        },
        Val::OpaqueFold {
            fn_id,
            sources,
            args,
            fields,
        } => Val::OpaqueFold {
            fn_id,
            sources: sources.into_iter().map(canonicalize_source).collect(),
            args: args.into_iter().map(canonicalize_val).collect(),
            fields,
        },
        Val::OrderStatistic { source, op, field } => Val::OrderStatistic {
            source: canonicalize_source(source),
            op: match op {
                OrderStatisticOp::Nth { index } => OrderStatisticOp::Nth {
                    index: Box::new(canonicalize_val(*index)),
                },
            },
            field,
        },
        Val::Aggregate { source, op, field } => Val::Aggregate {
            source: canonicalize_source(source),
            op: canonicalize_agg_op(op),
            field,
        },
        Val::Among { source, v } => Val::Among {
            source: canonicalize_source(source),
            v: Box::new(canonicalize_val(*v)),
        },
        Val::ListFold {
            list,
            joins,
            body,
            summary,
            extra,
        } => Val::ListFold {
            list,
            joins: joins.into_iter().map(canonicalize_join).collect(),
            body: Box::new(canonicalize_val(*body)),
            summary,
            extra: extra.into_iter().map(canonicalize_val).collect(),
        },
    }
}

// ---------------------------------------------------------------------------
// Scope & Reference Validator (`validate_scopes`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeError {
    SlotOutOfBounds {
        context: String,
        depth: u64,
        active_depth: u64,
    },
    OldOutsideLiveUpdate {
        context: String,
    },
    ReadOutOfBounds {
        context: String,
        read: crate::ir::ReadId,
        read_count: usize,
    },
    GroupingOutOfBounds {
        context: String,
        kind: KindId,
        grouping: u64,
        grouping_count: usize,
    },
    UnknownArena {
        context: String,
        arena: ArenaId,
    },
    UnknownKind {
        context: String,
        kind: KindId,
    },
    UnknownDeed {
        context: String,
        perm: PermId,
    },
    PremiseOutOfBounds {
        context: String,
        idx: u64,
        premise_count: usize,
    },
    CaseOutOfBounds {
        context: String,
        idx: u64,
        case_count: usize,
    },
    WritePathOutOfBounds {
        context: String,
        write_path: Vec<u64>,
    },
    MessageOutsideOutbox {
        context: String,
    },
    MessageKind {
        context: String,
        kind: KindId,
    },
    AsWrittenMisplaced {
        context: String,
        up_to: u64,
        writes: usize,
    },
}

struct Validator<'a> {
    arenas: BTreeSet<ArenaId>,
    kinds: BTreeMap<KindId, &'a Kind>,
    deeds: BTreeMap<PermId, &'a Deed>,
    errors: Vec<ScopeError>,
}

#[derive(Clone, Copy)]
struct ScopeCtx {
    active_depth: u64,
    allow_old: bool,
    read_count: usize,
}

impl<'a> Validator<'a> {
    fn new(design: &'a Design) -> Self {
        let arenas = design.arenas.iter().map(|a| a.arena).collect();
        let kinds = design.kinds.iter().map(|k| (k.kind, k)).collect();
        let deeds = design.deeds.iter().map(|d| (d.permission, d)).collect();
        Self {
            arenas,
            kinds,
            deeds,
            errors: Vec::new(),
        }
    }

    fn check_arena(&mut self, ctx_label: &str, arena: ArenaId) {
        if !self.arenas.contains(&arena) {
            self.errors.push(ScopeError::UnknownArena {
                context: ctx_label.to_string(),
                arena,
            });
        }
    }

    fn check_kind(&mut self, ctx_label: &str, kind: KindId) {
        if !self.kinds.contains_key(&kind) {
            self.errors.push(ScopeError::UnknownKind {
                context: ctx_label.to_string(),
                kind,
            });
        }
    }

    fn check_deed(&mut self, ctx_label: &str, perm: PermId) -> Option<&'a Deed> {
        match self.deeds.get(&perm) {
            Some(d) => Some(*d),
            None => {
                self.errors.push(ScopeError::UnknownDeed {
                    context: ctx_label.to_string(),
                    perm,
                });
                None
            }
        }
    }

    fn check_read_id(&mut self, ctx_label: &str, read: crate::ir::ReadId, scope: ScopeCtx) {
        if (read as usize) >= scope.read_count {
            self.errors.push(ScopeError::ReadOutOfBounds {
                context: ctx_label.to_string(),
                read,
                read_count: scope.read_count,
            });
        }
    }

    fn check_atom(&mut self, ctx_label: &str, atom: &Atom, scope: ScopeCtx) {
        match atom {
            Atom::Input { .. } => {}
            Atom::Fact { read, .. } | Atom::KeyOf { read } => {
                self.check_read_id(ctx_label, *read, scope);
            }
            Atom::Slot { depth, .. } => {
                if *depth >= scope.active_depth {
                    self.errors.push(ScopeError::SlotOutOfBounds {
                        context: ctx_label.to_string(),
                        depth: *depth,
                        active_depth: scope.active_depth,
                    });
                }
            }
            Atom::Old => {
                if !scope.allow_old {
                    self.errors.push(ScopeError::OldOutsideLiveUpdate {
                        context: ctx_label.to_string(),
                    });
                }
            }
        }
    }

    fn check_source(&mut self, ctx_label: &str, src: &ReadSource, scope: ScopeCtx) {
        match src {
            ReadSource::Top { read } => self.check_read_id(ctx_label, *read, scope),
            ReadSource::Query { q } => self.check_query(ctx_label, q, scope),
        }
    }

    fn check_query(&mut self, ctx_label: &str, q: &Query, scope: ScopeCtx) {
        match q {
            Query::Scan { kind, when } => {
                self.check_kind(ctx_label, *kind);
                if let Some(p) = when {
                    let inner_scope = ScopeCtx {
                        active_depth: scope.active_depth + 1,
                        allow_old: false,
                        read_count: scope.read_count,
                    };
                    self.check_pred(ctx_label, p, inner_scope);
                }
            }
            Query::Limit { inner, n, .. } => {
                self.check_query(ctx_label, inner, scope);
                self.check_val(ctx_label, n, scope);
            }
            Query::Filter { inner, when } => {
                self.check_query(ctx_label, inner, scope);
                let inner_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                self.check_pred(ctx_label, when, inner_scope);
            }
            Query::AsWritten { inner, .. } => self.check_query(ctx_label, inner, scope),
        }
    }

    fn check_joins(&mut self, ctx_label: &str, joins: &[Join], mut scope: ScopeCtx) -> ScopeCtx {
        for j in joins {
            self.check_source(ctx_label, &j.source, scope);
            for (_, v) in &j.on {
                self.check_val(ctx_label, v, scope);
            }
            scope.active_depth += 1;
        }
        scope
    }

    fn check_pick_op(&mut self, ctx_label: &str, op: &PickOp, scope: ScopeCtx) {
        match op {
            PickOp::Order(o) => self.check_val(ctx_label, o.index(), scope),
            PickOp::Aggregate(a) => self.check_agg_op(ctx_label, a, scope),
        }
    }

    fn check_agg_op(&mut self, ctx_label: &str, op: &AggregateOp, scope: ScopeCtx) {
        match op {
            AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => {}
            AggregateOp::SumJoined { joins, body } => {
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                self.check_val(ctx_label, body, body_scope);
            }
        }
    }

    fn check_items(&mut self, ctx_label: &str, items: &Items, scope: ScopeCtx) {
        match items {
            Items::List { .. } => {}
            Items::Source { s } => self.check_source(ctx_label, s, scope),
            Items::Opaque { v } => self.check_val(ctx_label, v, scope),
        }
    }

    fn check_val(&mut self, ctx_label: &str, v: &Val, scope: ScopeCtx) {
        match v {
            Val::Const { .. } => {}
            Val::Atom { a } | Val::Holds { a } => self.check_atom(ctx_label, a, scope),
            Val::Bin { l, r, .. } => {
                self.check_val(ctx_label, l, scope);
                self.check_val(ctx_label, r, scope);
            }
            Val::Ite { cond, t, f } => {
                self.check_pred(ctx_label, cond, scope);
                self.check_val(ctx_label, t, scope);
                self.check_val(ctx_label, f, scope);
            }
            Val::Apply { args, .. } => {
                for a in args {
                    self.check_val(ctx_label, a, scope);
                }
            }
            Val::InList { v, .. } => self.check_val(ctx_label, v, scope),
            Val::OpaqueRead { reads, .. } => {
                for &r in reads {
                    self.check_read_id(ctx_label, r, scope);
                }
            }
            Val::OpaqueFold { sources, args, .. } => {
                for s in sources {
                    self.check_source(ctx_label, s, scope);
                }
                for a in args {
                    self.check_val(ctx_label, a, scope);
                }
            }
            Val::OrderStatistic { source, op, .. } => {
                self.check_source(ctx_label, source, scope);
                self.check_val(ctx_label, op.index(), scope);
            }
            Val::Aggregate { source, op, .. } => {
                self.check_source(ctx_label, source, scope);
                self.check_agg_op(ctx_label, op, scope);
            }
            Val::Among { source, v } => {
                self.check_source(ctx_label, source, scope);
                self.check_val(ctx_label, v, scope);
            }
            Val::ListFold { joins, body, .. } => {
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                self.check_val(ctx_label, body, body_scope);
            }
            Val::Carries { read, scope: sc, .. } => {
                self.check_read_id(ctx_label, *read, scope);
                for (r, _) in sc {
                    self.check_read_id(ctx_label, *r, scope);
                }
            }
        }
    }

    fn check_pred(&mut self, ctx_label: &str, p: &Pred, scope: ScopeCtx) {
        match p {
            Pred::Cmp { l, r, .. } => {
                self.check_val(ctx_label, l, scope);
                self.check_val(ctx_label, r, scope);
            }
            Pred::Holds { a } => self.check_atom(ctx_label, a, scope),
            Pred::InList { v, .. } => self.check_val(ctx_label, v, scope),
            Pred::InTuple { pairs, .. } => {
                for (v, _) in pairs {
                    self.check_val(ctx_label, v, scope);
                }
            }
            Pred::Not { p } => self.check_pred(ctx_label, p, scope),
            Pred::And { ps } | Pred::Or { ps } => {
                for sub in ps {
                    self.check_pred(ctx_label, sub, scope);
                }
            }
            Pred::Found { source } => {
                self.check_source(ctx_label, source, scope);
            }
            Pred::CountAtLeast { source, n } => {
                self.check_source(ctx_label, source, scope);
                self.check_val(ctx_label, n, scope);
            }
            Pred::Follow { kind, key, when } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, scope);
                let inner_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                self.check_pred(ctx_label, when, inner_scope);
            }
            Pred::Diffs {
                read,
                kind,
                key,
                terms,
                ..
            } => {
                self.check_read_id(ctx_label, *read, scope);
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, scope);
                for t in terms {
                    if let DiffTerm::Val { v } = t {
                        self.check_val(ctx_label, v, scope);
                    }
                }
            }
            Pred::Unmarked { read } => self.check_read_id(ctx_label, *read, scope),
            Pred::Every { items, joins, body } => {
                self.check_items(ctx_label, items, scope);
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                self.check_pred(ctx_label, body, body_scope);
            }
        }
    }

    fn check_unique_filter(&mut self, ctx_label: &str, filter: &UniqueFilter, scope: ScopeCtx) {
        if let UniqueFilter::WherePred { when } = filter {
            let rec_scope = ScopeCtx {
                active_depth: scope.active_depth + 1,
                allow_old: false,
                read_count: scope.read_count,
            };
            self.check_pred(ctx_label, when, rec_scope);
        }
    }

    fn check_write(&mut self, ctx_label: &str, w: &Write, scope: ScopeCtx) {
        let no_old = ScopeCtx {
            allow_old: false,
            ..scope
        };
        match w {
            Write::Insert {
                kind,
                key,
                fields,
                on_conflict,
            } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
                for (_, v) in fields {
                    self.check_val(ctx_label, v, no_old);
                }
                if let InsertConflict::Nothing { filter, .. } = on_conflict {
                    self.check_unique_filter(ctx_label, filter, no_old);
                }
            }
            Write::Set {
                kind,
                key,
                mode,
                if_absent,
                ..
            } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
                match mode {
                    UpdateMode::Fixed { val, .. } | UpdateMode::ValueCas { val, .. } => {
                        self.check_val(ctx_label, val, no_old);
                    }
                    UpdateMode::Live { val } => {
                        let live_scope = ScopeCtx {
                            allow_old: true,
                            ..scope
                        };
                        self.check_val(ctx_label, val, live_scope);
                    }
                }
                if let Some(absent) = if_absent {
                    for (_, v) in absent {
                        self.check_val(ctx_label, v, no_old);
                    }
                }
            }
            Write::Delete { kind, key, .. } | Write::Unset { kind, key, .. } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
            }
            Write::Fill { kind, key, val, .. } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
                self.check_val(ctx_label, val, no_old);
            }
            Write::WhereOp { query, action } => {
                self.check_query(ctx_label, query, no_old);
                if let WhereAction::Set { val, .. } = action {
                    let action_scope = ScopeCtx {
                        active_depth: scope.active_depth + 1,
                        allow_old: false,
                        read_count: scope.read_count,
                    };
                    self.check_val(ctx_label, val, action_scope);
                }
            }
            Write::SetOneOf { kind, among, change, pick_into, .. } => {
                self.check_kind(ctx_label, *kind);
                // `among` and `change` are read on the candidate record, one binder deeper
                let row = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: true,
                    read_count: scope.read_count,
                };
                self.check_pred(ctx_label, among, row);
                self.check_val(ctx_label, change, row);
                if let Some(p) = pick_into {
                    self.check_kind(ctx_label, p.kind);
                    self.check_val(ctx_label, &p.key, no_old);
                }
            }
            Write::Message { arena, kind, payload } => {
                self.check_arena(ctx_label, *arena);
                self.check_kind(ctx_label, *kind);
                for (_, v) in payload {
                    self.check_val(ctx_label, v, no_old);
                }
            }
            Write::When { cond, body } => {
                self.check_pred(ctx_label, cond, no_old);
                for sub in body {
                    self.check_write(ctx_label, sub, no_old);
                }
            }
            Write::Each {
                items,
                joins,
                cond,
                body,
            } => {
                self.check_items(ctx_label, items, no_old);
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                if let Some(c) = cond {
                    self.check_pred(ctx_label, c, body_scope);
                }
                for sub in body {
                    self.check_write(ctx_label, sub, body_scope);
                }
            }
        }
    }

    fn check_before(&mut self, ctx_label: &str, msg: &BeforeMsg, scope: ScopeCtx) {
        self.check_arena(ctx_label, msg.arena);
        for w in &msg.writes {
            self.check_write(ctx_label, w, scope);
        }
        for (_, v) in &msg.notes {
            self.check_val(ctx_label, v, scope);
        }
    }

    fn check_write_path(&mut self, ctx_label: &str, writes: &[Write], path: &[u64]) {
        if path.is_empty() {
            self.errors.push(ScopeError::WritePathOutOfBounds {
                context: ctx_label.to_string(),
                write_path: path.to_vec(),
            });
            return;
        }
        let mut current_list = writes;
        for (step_idx, &idx) in path.iter().enumerate() {
            let Some(node) = current_list.get(idx as usize) else {
                self.errors.push(ScopeError::WritePathOutOfBounds {
                    context: ctx_label.to_string(),
                    write_path: path.to_vec(),
                });
                return;
            };
            if step_idx + 1 < path.len() {
                match node {
                    Write::When { body, .. } | Write::Each { body, .. } => {
                        current_list = body;
                    }
                    _ => {
                        self.errors.push(ScopeError::WritePathOutOfBounds {
                            context: ctx_label.to_string(),
                            write_path: path.to_vec(),
                        });
                        return;
                    }
                }
            }
        }
    }

    fn check_clause(&mut self, ctx_label: &str, clause: &Clause) {
        let top_scope = ScopeCtx {
            active_depth: 0,
            allow_old: false,
            read_count: 0,
        };
        match clause {
            Clause::Structural { mech } => match mech {
                StructuralClause::Pointer { kind, target, .. }
                | StructuralClause::ForeignKey { kind, target, .. } => {
                    self.check_kind(ctx_label, *kind);
                    self.check_kind(ctx_label, *target);
                }
                StructuralClause::Raises { kind, .. }
                | StructuralClause::Rises { kind, .. }
                | StructuralClause::Count { kind, .. }
                | StructuralClause::Steps { kind, .. } => {
                    self.check_kind(ctx_label, *kind);
                }
                StructuralClause::Unique { kind, filter, .. } => {
                    self.check_kind(ctx_label, *kind);
                    self.check_unique_filter(ctx_label, filter, top_scope);
                }
            },
            Clause::Optimistic {
                mech: OptimisticClause::Notes { .. },
            } => {}
            Clause::Optimistic {
                mech: OptimisticClause::PredicateCas { perm, target, .. },
            } => {
                if let Some(deed) = self.check_deed(ctx_label, *perm) {
                    let deed_scope = ScopeCtx {
                        active_depth: 0,
                        allow_old: false,
                        read_count: deed.reads.len(),
                    };
                    match target {
                        RetestTarget::Premise { idx } => {
                            if (*idx as usize) >= deed.premises.len() {
                                self.errors.push(ScopeError::PremiseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *idx,
                                    premise_count: deed.premises.len(),
                                });
                            }
                        }
                        RetestTarget::Kase { idx } => {
                            if (*idx as usize) >= deed.cases.len() {
                                self.errors.push(ScopeError::CaseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *idx,
                                    case_count: deed.cases.len(),
                                });
                            }
                        }
                        RetestTarget::Value { v } => {
                            self.check_val(ctx_label, v, deed_scope);
                        }
                        RetestTarget::Write { kase, write_path } => match kase {
                            None => self.check_write_path(ctx_label, &deed.writes, write_path),
                            Some(k_idx) => match deed.cases.get(*k_idx as usize) {
                                Some(c) => self.check_write_path(ctx_label, &c.writes, write_path),
                                None => self.errors.push(ScopeError::CaseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *k_idx,
                                    case_count: deed.cases.len(),
                                }),
                            },
                        },
                        RetestTarget::Outbox { kase, write_path } => match kase {
                            None => self.check_write_path(ctx_label, &deed.owed, write_path),
                            Some(k_idx) => match deed.cases.get(*k_idx as usize) {
                                Some(c) => self.check_write_path(
                                    ctx_label,
                                    c.owed.as_deref().unwrap_or(&deed.owed),
                                    write_path,
                                ),
                                None => self.errors.push(ScopeError::CaseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *k_idx,
                                    case_count: deed.cases.len(),
                                }),
                            },
                        },
                    }
                }
            }
            Clause::Optimistic {
                mech:
                    OptimisticClause::ParentVersionCas {
                        child_kind,
                        parent_kind,
                        ..
                    },
            } => {
                self.check_kind(ctx_label, *child_kind);
                self.check_kind(ctx_label, *parent_kind);
            }
        }
    }

    fn check_machine(&mut self, ctx_label: &str, m: &Machine) {
        self.check_kind(ctx_label, m.kind);
    }

    fn validate_design(&mut self, design: &'a Design) {
        if !design.deadlines.is_empty() || !design.timed_ties.is_empty() {
            self.check_kind("design.time", design.time);
            self.check_arena("design.clock", design.clock);
        }

        for k in &design.kinds {
            let ctx = format!("kind[{}]", k.kind);
            self.check_arena(&ctx, k.arena);
        }

        for a in &design.arenas {
            let ctx = format!("arena[{}]", a.arena);
            if let Some(owed) = a.owed {
                self.check_kind(&format!("{ctx}.owed"), owed);
            }
            for (idx, c) in a.required.iter().enumerate() {
                self.check_clause(&format!("{ctx}.required[{idx}]"), c);
            }
            for (idx, c) in a.runs.iter().enumerate() {
                self.check_clause(&format!("{ctx}.runs[{idx}]"), c);
            }
        }

        for d in &design.deeds {
            let dctx = format!("deed[{}]", d.permission);
            self.check_arena(&format!("{dctx}.decidesIn"), d.decides_in);
            let scope = ScopeCtx {
                active_depth: 0,
                allow_old: false,
                read_count: d.reads.len(),
            };

            let claims = d
                .protections
                .pessimistic
                .iter()
                .enumerate()
                .map(|(i, c)| (format!("pessimistic[{i}]"), c))
                .chain(d.protections.optimistic.iter().enumerate().filter_map(
                    |(i, c)| match c {
                        OptimisticCheck::LeaseCheck(cl) => Some((format!("optimistic[{i}]"), cl)),
                        _ => None,
                    },
                ));
            for (place, c) in claims {
                let cctx = format!("{dctx}.protections.{place}");
                self.check_arena(&cctx, c.arena);
                if let Some(kind_def) = self.kinds.get(&c.kind) {
                    if (c.grouping as usize) >= kind_def.groupings.len() {
                        self.errors.push(ScopeError::GroupingOutOfBounds {
                            context: cctx.clone(),
                            kind: c.kind,
                            grouping: c.grouping,
                            grouping_count: kind_def.groupings.len(),
                        });
                    }
                } else {
                    self.check_kind(&cctx, c.kind);
                }
                if let ClaimOwner::Values { vals } = &c.owner {
                    for v in vals {
                        self.check_val(&cctx, v, scope);
                    }
                } else if let ClaimOwner::GroupOfTarget { kind, set, .. } = &c.owner {
                    self.check_kind(&cctx, *kind);
                    for (_, v) in set {
                        self.check_val(&cctx, v, scope);
                    }
                }
            }

            for (idx, c) in d.protections.optimistic.iter().enumerate() {
                if let OptimisticCheck::RowCas { read, .. } = c {
                    self.check_read_id(
                        &format!("{dctx}.protections.optimistic[{idx}]"),
                        *read,
                        scope,
                    );
                }
            }

            for (idx, r) in d.reads.iter().enumerate() {
                let rctx = format!("{dctx}.reads[{idx}]");
                self.check_kind(&rctx, r.kind);
                match &r.spec {
                    ReadKind::ByKey { key } => self.check_val(&rctx, key, scope),
                    ReadKind::Select { q } => self.check_query(&rctx, q, scope),
                }
            }

            for (idx, p) in d.premises.iter().enumerate() {
                self.check_pred(&format!("{dctx}.premises[{idx}]"), &p.holds, scope);
            }

            for (idx, w) in d.writes.iter().enumerate() {
                self.check_write(&format!("{dctx}.writes[{idx}]"), w, scope);
            }

            for (idx, v) in d.payload.iter().enumerate() {
                self.check_val(&format!("{dctx}.payload[{idx}]"), v, scope);
            }

            for (idx, (_, v)) in d.notes.iter().enumerate() {
                self.check_val(&format!("{dctx}.notes[{idx}]"), v, scope);
            }

            for (idx, s) in d.staged.iter().enumerate() {
                let sctx = format!("{dctx}.staged[{idx}]");
                if let Some(v) = &s.source {
                    self.check_val(&sctx, v, scope);
                    continue;
                }
                self.check_read_id(&sctx, s.read, scope);
                if let Some(op) = &s.pick {
                    self.check_pick_op(&sctx, op, scope);
                }
            }

            for (idx, c) in d.cases.iter().enumerate() {
                let kctx = format!("{dctx}.cases[{idx}]");
                self.check_pred(&format!("{kctx}.when"), &c.when, scope);
                for (widx, w) in c.writes.iter().enumerate() {
                    self.check_write(&format!("{kctx}.writes[{widx}]"), w, scope);
                }
                for (pidx, v) in c.payload.iter().enumerate() {
                    self.check_val(&format!("{kctx}.payload[{pidx}]"), v, scope);
                }
                if let Some(before) = &c.before {
                    for (bidx, msg) in before.iter().enumerate() {
                        self.check_before(&format!("{kctx}.before[{bidx}]"), msg, scope);
                    }
                }
                if let Some(owed) = &c.owed {
                    for (oidx, w) in owed.iter().enumerate() {
                        self.check_write(&format!("{kctx}.owed[{oidx}]"), w, scope);
                    }
                }
            }

            for (idx, msg) in d.before.iter().enumerate() {
                self.check_before(&format!("{dctx}.before[{idx}]"), msg, scope);
            }

            for (idx, w) in d.owed.iter().enumerate() {
                self.check_write(&format!("{dctx}.owed[{idx}]"), w, scope);
            }

            for (idx, m) in d.marks.iter().enumerate() {
                let mctx = format!("{dctx}.marks[{idx}]");
                if (m.premise as usize) >= d.premises.len() {
                    self.errors.push(ScopeError::PremiseOutOfBounds {
                        context: mctx.clone(),
                        idx: m.premise,
                        premise_count: d.premises.len(),
                    });
                }
                for &r in &m.scope {
                    self.check_read_id(&mctx, r, scope);
                }
            }
        }

        let no_reads = ScopeCtx {
            active_depth: 0,
            allow_old: false,
            read_count: 0,
        };
        for (idx, b) in design.others.iter().enumerate() {
            let bctx = format!("others[{idx}]");
            self.check_arena(&bctx, b.arena);
            for (widx, w) in b.writes.iter().enumerate() {
                self.check_write(&format!("{bctx}.writes[{widx}]"), w, no_reads);
            }
        }

        for (idx, w) in design.pessimistic.wait_ranks.iter().enumerate() {
            let wctx = format!("pessimistic.waitRanks[{idx}]");
            self.check_arena(&wctx, w.arena);
            self.check_kind(&wctx, w.kind);
        }

        for (idx, g) in design.pessimistic.guards.iter().enumerate() {
            let gctx = format!("pessimistic.guards[{idx}]");
            self.check_kind(&gctx, g.kind);
            self.check_arena(&gctx, g.arena);
            self.check_kind(&gctx, g.claim_kind);
        }

        for (idx, wd) in design.written.iter().enumerate() {
            let wctx = format!("written[{idx}]");
            self.check_kind(&wctx, wd.kind);
            if let Some(d) = self.check_deed(&wctx, wd.perm) {
                let sc = ScopeCtx {
                    active_depth: 0,
                    allow_old: false,
                    read_count: d.reads.len(),
                };
                self.check_val(&wctx, &wd.value, sc);
            }
        }

        for (idx, pd) in design.payload.iter().enumerate() {
            let pctx = format!("payload[{idx}]");
            if let Some(d) = self.check_deed(&pctx, pd.perm) {
                let sc = ScopeCtx {
                    active_depth: 0,
                    allow_old: false,
                    read_count: d.reads.len(),
                };
                self.check_val(&pctx, &pd.value, sc);
            }
        }

        for (idx, rd) in design.references.iter().enumerate() {
            let rctx = format!("references[{idx}]");
            self.check_kind(&rctx, rd.kind);
            self.check_kind(&rctx, rd.target);
            if let Some(d) = self.check_deed(&rctx, rd.perm) {
                let sc = ScopeCtx {
                    active_depth: 0,
                    allow_old: false,
                    read_count: d.reads.len(),
                };
                self.check_val(&rctx, &rd.value, sc);
            }
        }

        for (idx, m) in design.machines.iter().enumerate() {
            self.check_machine(&format!("machines[{idx}]"), m);
        }

        for (idx, t) in design.ties.iter().enumerate() {
            self.check_machine(&format!("ties[{idx}].one"), &t.one);
            self.check_machine(&format!("ties[{idx}].other"), &t.other);
        }

        for (idx, dl) in design.deadlines.iter().enumerate() {
            self.check_machine(&format!("deadlines[{idx}]"), &dl.machine);
        }

        for (idx, tt) in design.timed_ties.iter().enumerate() {
            self.check_machine(&format!("timedTies[{idx}].one"), &tt.one.machine);
            self.check_machine(&format!("timedTies[{idx}].other"), &tt.other.machine);
        }

        if let Some(windows) = &design.windows {
            for (idx, w) in windows.iter().enumerate() {
                self.check_deed(&format!("windows[{idx}]"), w.perm);
            }
        }
    }
}

/// Validates lexical slot depths, `Atom::Old` placement, `ReadId` bounds,
/// `Claim.grouping` bounds, and `Arena`/`Kind`/`Deed` ID references across `design`.
pub fn validate_scopes(design: &Design) -> Vec<ScopeError> {
    validate_scopes_in(design, None)
}

/// [`validate_scopes`] of a design that differs from one with no scope error in its deed `j` and
/// in no other deed, nor in which kinds are messages (a control): the checks of one deed's write
/// forms, which read that deed and the message kinds alone, are run for deed `j` only. They are
/// most of the cost: a control of a 73-deed design validates in 0.3 ms instead of 21 ms.
pub(crate) fn validate_scopes_of_changed_deed(design: &Design, j: usize) -> Vec<ScopeError> {
    validate_scopes_in(design, Some(j))
}

fn validate_scopes_in(design: &Design, only: Option<usize>) -> Vec<ScopeError> {
    let mut validator = Validator::new(design);
    validator.validate_design(design);
    let mut errors = validator.errors;
    validate_v12_forms(design, only, &mut errors);
    errors
}

/// Every node tagged `tag` under `x`, as its JSON object (the wire is the one shape every form shares).
fn tagged<'v>(x: &'v serde_json::Value, tag: &str, out: &mut Vec<&'v serde_json::Map<String, serde_json::Value>>) {
    match x {
        serde_json::Value::Array(xs) => xs.iter().for_each(|v| tagged(v, tag, out)),
        serde_json::Value::Object(m) => {
            if m.get("tag").and_then(|t| t.as_str()) == Some(tag) {
                out.push(m);
            }
            m.values().for_each(|v| tagged(v, tag, out));
        }
        _ => {}
    }
}

fn nodes<T: serde::Serialize>(x: &T, tag: &str) -> Vec<serde_json::Map<String, serde_json::Value>> {
    let v = serde_json::to_value(x).expect("IR serializes");
    let mut out = Vec::new();
    tagged(&v, tag, &mut out);
    out.into_iter().cloned().collect()
}

/// `asWritten` only inside a branch, with `up_to <= |writes|`, feeding only writes at index `>=
/// up_to`, the outbox or the answer.
fn validate_v12_forms(design: &Design, only: Option<usize>, errors: &mut Vec<ScopeError>) {
    let message_kinds: BTreeSet<KindId> = design.kinds.iter().filter(|k| k.message).map(|k| k.kind).collect();
    let up_to = |m: &serde_json::Map<String, serde_json::Value>| m["upTo"].as_u64().unwrap_or(u64::MAX);
    for (di, d) in design.deeds.iter().enumerate().filter(|(di, _)| only.is_none_or(|j| j == *di)) {
        let dctx = format!("deeds[{di}]");
        let mut branches: Vec<(String, &Vec<Write>, &Vec<Val>, Vec<&Write>, Vec<&BeforeMsg>)> =
            vec![(dctx.clone(), &d.writes, &d.payload, d.owed.iter().collect(), d.before.iter().collect())];
        for (ci, c) in d.cases.iter().enumerate() {
            let owed = c.owed.iter().flatten().collect();
            let before = c.before.iter().flatten().collect();
            branches.push((format!("{dctx}.cases[{ci}]"), &c.writes, &c.payload, owed, before));
            for _ in nodes(&c.when, "asWritten") {
                errors.push(ScopeError::AsWrittenMisplaced { context: format!("{dctx}.cases[{ci}].when"), up_to: 0, writes: 0 });
            }
        }
        for m in nodes(&d.reads, "asWritten").iter().chain(nodes(&d.premises, "asWritten").iter()) {
            errors.push(ScopeError::AsWrittenMisplaced { context: format!("{dctx}.reads/preconditions"), up_to: up_to(m), writes: 0 });
        }
        for (bctx, writes, payload, owed, before) in branches {
            for (wi, w) in writes.iter().enumerate() {
                if !nodes(w, "message").is_empty() {
                    errors.push(ScopeError::MessageOutsideOutbox { context: format!("{bctx}.writes[{wi}]") });
                }
                for m in nodes(w, "asWritten") {
                    if up_to(&m) > wi as u64 {
                        errors.push(ScopeError::AsWrittenMisplaced { context: format!("{bctx}.writes[{wi}]"), up_to: up_to(&m), writes: writes.len() });
                    }
                }
                for k in nodes(w, "insert").iter().chain(nodes(w, "set").iter()).chain(nodes(w, "delete").iter()) {
                    if let Some(kind) = k.get("kind").and_then(|v| v.as_i64()).filter(|k| message_kinds.contains(k)) {
                        errors.push(ScopeError::MessageKind { context: format!("{bctx}.writes[{wi}]"), kind });
                    }
                }
            }
            for (bi, b) in before.iter().enumerate() {
                if !nodes(b, "message").is_empty() {
                    errors.push(ScopeError::MessageOutsideOutbox { context: format!("{bctx}.compensatable[{bi}]") });
                }
            }
            for m in nodes(payload, "asWritten").iter().chain(nodes(&owed, "asWritten").iter()) {
                if up_to(m) > writes.len() as u64 {
                    errors.push(ScopeError::AsWrittenMisplaced { context: format!("{bctx}.payload/outbox"), up_to: up_to(m), writes: writes.len() });
                }
            }
            for m in nodes(&owed, "message") {
                let kind = m["kind"].as_i64().unwrap_or(-1);
                if !message_kinds.contains(&kind) {
                    errors.push(ScopeError::MessageKind { context: format!("{bctx}.outbox"), kind });
                }
            }
        }
    }
}
