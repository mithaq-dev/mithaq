//! Structural canonicalization for IR predicates (`canonicalize_pred`).

use std::collections::BTreeSet;

use crate::ir::{
    AggregateOp, DiffTerm, Items, Join, OrderStatisticOp, Pred, Query, ReadSource, Val,
};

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

