//! Read-ID collection (`reads_of_*`) across IR values, predicates, queries, writes, and deeds.

use std::collections::BTreeSet;

use crate::ir::{
    AggregateOp, Atom, BeforeMsg, ClaimOwner, Deed, DiffTerm, InsertConflict, Items, Join,
    OptimisticCheck, PickOp, Pred, Query, ReadKind, ReadSource, UniqueFilter, UpdateMode, Val,
    WhereAction, Write,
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
        match &c.owner {
            ClaimOwner::Values { vals } => {
                for v in vals {
                    collect_reads_val(v, &mut out);
                }
            }
            ClaimOwner::GroupOf { key, set, .. } => {
                collect_reads_val(key, &mut out);
                for (_, v) in set {
                    collect_reads_val(v, &mut out);
                }
            }
            ClaimOwner::PerRow { read, vals } => {
                out.insert(*read);
                for v in vals {
                    collect_reads_val(v, &mut out);
                }
            }
            ClaimOwner::GroupOfTarget { set, .. } => {
                for (_, v) in set {
                    collect_reads_val(v, &mut out);
                }
            }
            ClaimOwner::PerItem { .. }
            | ClaimOwner::Selected { .. }
            | ClaimOwner::GroupOfWhere { .. } => {}
        }
    }
    for c in &d.protections.optimistic {
        match c {
            OptimisticCheck::RowCas { read, .. } => {
                out.insert(*read);
            }
            OptimisticCheck::ReadsSnapshot { scans } => {
                for scan in scans {
                    if let Some(when) = &scan.when {
                        collect_reads_pred(when, &mut out);
                    }
                }
            }
            OptimisticCheck::LeaseCheck(_) => {}
        }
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
        for s in &c.sagas {
            if let Some(iv) = &s.if_version {
                out.insert(iv.read);
            }
        }
    }
    for msg in &d.before {
        collect_reads_before(msg, &mut out);
    }
    for w in &d.owed {
        collect_reads_write(w, &mut out);
    }
    for s in &d.sagas {
        if let Some(iv) = &s.if_version {
            out.insert(iv.read);
        }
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
        Val::ListFold { joins, body, extra, .. } => {
            for j in joins {
                collect_reads_join(j, out);
            }
            collect_reads_val(body, out);
            for v in extra {
                collect_reads_val(v, out);
            }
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

