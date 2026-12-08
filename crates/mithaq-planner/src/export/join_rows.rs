//! A record joined per row of a kept selection, copied into an insert (Lean B2,
//! `Check/Trials/Part9.lean`).
//!
//! ```text
//! let items = world.lock_shared(TemplateItem::group(req.template));
//! world.insert_each(items.all(), |it| {
//!     let q = world.expect(Question::by_key(it.question_id), "..");
//!     RunItem::new().id(it.id).answer_ver(q.answer_ver)
//! });
//! ```
//!
//! is exported with the question read inline per row, `orderStatistic((scan Question where s0.key ==
//! s1.question_id), nth(0), field=answer_ver)`. Written as a join of the each, `each(source(r0),
//! [join((scan Question), {.-1 = s0.question_id})], _, [insert .. {.. = s0.answer_ver}])`, Lean reads
//! it per row of read 0 (`joinScanUse`), and `lock Question byKey perRow(0, [s0.question_id])
//! shared` covers it. The store's landing holds each joined record by its shared `Kind#row` (the
//! value re-check of the copied field, `mithaq-pg` `landing`), and every landing that writes a
//! record of a `row_held` kind takes that record's `Kind#row` exclusively.
//!
//! The rule:
//! 1. a top-level `each(source(top z), [], _, body)` whose body is inserts, every inline read of
//!    which is `orderStatistic((scan k where s0.key == s1.w), nth(0), field=f)` with one `(k, w)`,
//!    each a whole field value;
//! 2. read `z` is held by a lock of the deed on its kind listed before (`perRowReadKeptBefore`);
//! 3. `k` is `row_held` (`Index::row_held`), has a `byKey` grouping, and the deed writes no record
//!    of it.

use mithaq_ir::{Atom, ClaimOwner, CmpOp, Design, FieldId, GroupingSpec, Items, Join, KindId, OrderStatisticOp, Pred, Query, ReadId, ReadSource, Val, Write};

use crate::export::env::SharedIds;
use crate::export::expr::shift_val_slots;
use crate::Index;

/// `(k, w, f)` of `orderStatistic((scan k where s0.key == s1.w), nth(0), field=f)`.
fn joined(v: &Val) -> Option<(KindId, FieldId, FieldId)> {
    let Val::OrderStatistic { source: ReadSource::Query { q }, op: OrderStatisticOp::Nth { index }, field: Some(f) } = v else { return None };
    if !matches!(**index, Val::Const { n: 0 }) {
        return None;
    }
    let Query::Scan { kind, when: Some(when) } = &**q else { return None };
    let Pred::Cmp { l, op: CmpOp::Eq, r } = &**when else { return None };
    let slot = |v: &Val| match v {
        Val::Atom { a: Atom::Slot { depth, field } } => Some((*depth, *field)),
        _ => None,
    };
    match (slot(l)?, slot(r)?) {
        ((0, -1), (1, w)) | ((1, w), (0, -1)) => Some((*kind, w, *f)),
        _ => None,
    }
}

/// Whether `v` reads a record inline (any other `orderStatistic`, aggregate, fold or scan).
fn reads_inline(v: &Val) -> bool {
    use mithaq_ir::{
        visit::{walk_query, walk_read_source},
        Visit,
    };
    struct HasInlineRead(bool);
    impl Visit for HasInlineRead {
        fn visit_query(&mut self, query: &Query) {
            if matches!(query, Query::Scan { .. }) {
                self.0 = true;
                return;
            }
            walk_query(self, query);
        }
        fn visit_read_source(&mut self, source: &ReadSource) {
            if matches!(source, ReadSource::Top { .. }) {
                self.0 = true;
                return;
            }
            walk_read_source(self, source);
        }
    }
    let mut h = HasInlineRead(false);
    h.visit_val(v);
    h.0
}

/// The join form of an each's insert body: `(k, w, body)`, or `None` where the body is not one.
fn as_join(body: &[Write]) -> Option<(KindId, FieldId, Vec<Write>)> {
    let mut kw: Option<(KindId, FieldId)> = None;
    let mut out = Vec::new();
    for w in body {
        let Write::Insert { kind, key, fields, on_conflict } = w else { return None };
        if reads_inline(key) {
            return None;
        }
        let mut fs = Vec::new();
        for (fid, v) in fields {
            match joined(v) {
                Some((k, w, f)) => {
                    if kw.is_some_and(|x| x != (k, w)) {
                        return None;
                    }
                    kw = Some((k, w));
                    fs.push((*fid, Val::slot(0, f)));
                }
                None if reads_inline(v) => return None,
                None => fs.push((*fid, shift_val_slots(v.clone(), 1))),
            }
        }
        out.push(Write::Insert { kind: *kind, key: shift_val_slots(key.clone(), 1), fields: fs, on_conflict: on_conflict.clone() });
    }
    let (k, w) = kw?;
    Some((k, w, out))
}

/// Rewrites each deed's joined inserts into `Write::Each` with `joins` (their `perRow` locks are
/// owned by `lockplan`); returns `deed i: kind perRow read z [w]` per rewrite.
pub fn apply(design: &mut Design, shared: &SharedIds, ix: &Index) -> Vec<String> {
    let name = |k: KindId| shared.kinds.iter().find(|(_, x)| **x == k).map(|(n, _)| n.clone());
    let mut done = Vec::new();
    for di in 0..design.deeds.len() {
        let (ins, other) = crate::export::per_row::written_kinds(&design.deeds[di]);
        for wi in 0..design.deeds[di].writes.len() {
            let d = &design.deeds[di];
            let Write::Each { items: Items::Source { s: ReadSource::Top { read: z } }, joins, cond: None, body } = &d.writes[wi] else { continue };
            let z: ReadId = *z;
            if !joins.is_empty() {
                continue;
            }
            let Some((k, w, body)) = as_join(body) else { continue };
            let Some(kn) = name(k) else { continue };
            if ins.contains(&k) || other.contains(&k) || !ix.row_held.contains(&kn) {
                continue;
            }
            // read z kept by a lock of the deed on its kind, listed before the new one
            let Some(read) = d.reads.get(z as usize) else { continue };
            if !d.protections.pessimistic.iter().any(|c| c.kind == read.kind && matches!(&c.owner, ClaimOwner::Values { vals } if !vals.is_empty())) {
                continue;
            }
            let Some(kind) = design.kinds.iter().find(|x| x.kind == k) else { continue };
            if !kind.groupings.iter().any(|g| matches!(g, GroupingSpec::ByKey)) {
                continue;
            }
            let d = &mut design.deeds[di];
            d.writes[wi] = Write::Each { items: Items::Source { s: ReadSource::Top { read: z } }, joins: vec![Join { source: ReadSource::Query { q: Box::new(Query::Scan { kind: k, when: None }) }, on: vec![(-1, Val::slot(0, w))] }], cond: None, body };
            done.push(format!("deed {di}: {kn} perRow read {z} [{w}]"));
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copied_field_of_the_rows_record_becomes_a_join() {
        let os = Val::OrderStatistic {
            source: ReadSource::Query { q: Box::new(Query::Scan { kind: 3, when: Some(Box::new(Pred::Cmp { l: Box::new(Val::slot(0, -1)), op: CmpOp::Eq, r: Box::new(Val::slot(1, 2)) })) }) },
            op: OrderStatisticOp::Nth { index: Box::new(Val::Const { n: 0 }) },
            field: Some(1),
        };
        let ins = Write::Insert { kind: 1, key: Val::slot(0, -1), fields: vec![(0, Val::slot(0, 0)), (1, Val::input(0)), (3, os)], on_conflict: mithaq_ir::InsertConflict::Refuse };
        let (k, w, body) = as_join(&[ins]).expect("a join");
        assert_eq!((k, w), (3, 2));
        assert_eq!(body, vec![Write::Insert { kind: 1, key: Val::slot(1, -1), fields: vec![(0, Val::slot(1, 0)), (1, Val::input(0)), (3, Val::slot(0, 1))], on_conflict: mithaq_ir::InsertConflict::Refuse }]);
    }
}
