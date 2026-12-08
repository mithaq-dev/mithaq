//! The carry service's value rewrite: a value a lock names that the deed read (`fact r f`, an
//! ordered pick's field, an aggregate) carried into a fresh input, with its `cmp carried eq <input>`
//! premise and its dependent entry (`lockplan::ir::Carry`).

use mithaq_ir::{
    visit::{walk_atom, Visit},
    AggregateOp, Atom, CmpOp, Deed, FieldId, OrderStatisticOp, PickOp, Pred, Premise, ReadId,
    ReadSource, Staged, Val,
};

use crate::export::env::STAGED_CODE;

/// The first input id above every one the deed names.
pub(crate) fn next_input(deed: &Deed) -> FieldId {
    struct MaxInput(Option<FieldId>);
    impl Visit for MaxInput {
        fn visit_atom(&mut self, atom: &Atom) {
            if let Atom::Input { field } = atom {
                self.0 = Some(self.0.map_or(*field, |m| m.max(*field)));
            }
            walk_atom(self, atom);
        }
    }
    let mut m = MaxInput(None);
    m.visit_deed(deed);
    m.0.map_or(0, |x| x + 1)
}

/// Canonical call-only check (`mithaq_ir::call_only_val`).
pub(crate) fn call_only(v: &Val) -> bool {
    mithaq_ir::call_only_val(v)
}

/// A value Lean carries for a read (`Meaning.dependentValue`, `Locking.lean:861`'s `carried_value`):
/// `fact r f`, `orderStatistic (top r) (nth (const n)) (some f)`, `aggregate (top r) op (some f)`.
/// The first is a fact, the others an op over the read's records; `sumJoined` is never pinned.
fn fact_form(v: &Val, nreads: usize) -> Option<(ReadId, FieldId, Option<PickOp>)> {
    let early = |r: ReadId| (r as usize) < nreads;
    match v {
        Val::Atom { a: Atom::Fact { read, field } } if early(*read) => Some((*read, *field, None)),
        Val::OrderStatistic { source: ReadSource::Top { read }, op: op @ OrderStatisticOp::Nth { index }, field: Some(f) }
            if early(*read) && matches!(**index, Val::Const { .. }) =>
        {
            Some((*read, *f, Some(PickOp::Order(op.clone()))))
        }
        Val::Aggregate { source: ReadSource::Top { read }, op, field: Some(f) }
            if early(*read) && !matches!(op, AggregateOp::SumJoined { .. }) =>
        {
            Some((*read, *f, Some(PickOp::Aggregate(op.clone()))))
        }
        // the key of a record an ordered pick found (field -1, the entry's field form)
        Val::OrderStatistic { source: ReadSource::Top { read }, op: op @ OrderStatisticOp::Nth { index }, field: None }
            if early(*read) && matches!(**index, Val::Const { .. }) =>
        {
            Some((*read, -1, Some(PickOp::Order(op.clone()))))
        }
        _ => None,
    }
}

/// The value a dependent entry carries as the deed's writes and reads name it: a picked record's
/// key (field -1) is `orderStatistic(r, nth i)` there, its field form (`dependent_value`) in the
/// entry's pin.
pub(crate) fn source_form(s: &Staged) -> Val {
    match (&s.pick, s.field, &s.source) {
        (Some(PickOp::Order(op)), -1, None) => Val::OrderStatistic { source: ReadSource::Top { read: s.read }, op: op.clone(), field: None },
        _ => mithaq_ir::dependent_value(s),
    }
}

/// The key `v` as the call names it: an existing dependent entry's carried value is its input, a
/// value still naming a read is carried into a fresh input (entry + pin), and the rest recurses.
pub(crate) fn rewrite(v: &mut Val, staged: &mut Vec<Staged>, premises: &mut Vec<Premise>, nreads: usize, next: &mut FieldId, made: &mut Vec<String>) {
    if let Some(i) = staged.iter().find(|s| mithaq_ir::dependent_value(s) == *v || source_form(s) == *v).map(|s| s.input) {
        *v = Val::input(i);
        return;
    }
    if let Some((read, field, pick)) = fact_form(v, nreads) {
        let i = *next;
        *next += 1;
        let carried = v.clone();
        let entry = Staged { input: i, read, field, pick, source: None };
        // the pin names the entry's own form (a picked record's key: its field -1)
        premises.push(Premise { holds: Pred::cmp(mithaq_ir::dependent_value(&entry), CmpOp::Eq, Val::input(i)), code: STAGED_CODE });
        staged.push(entry);
        made.push(format!("input {i} = {}", shape(&carried)));
        *v = Val::input(i);
        return;
    }
    match v {
        Val::Bin { l, r, .. } => {
            rewrite(l, staged, premises, nreads, next, made);
            rewrite(r, staged, premises, nreads, next, made);
        }
        Val::Ite { t, f, .. } => {
            rewrite(t, staged, premises, nreads, next, made);
            rewrite(f, staged, premises, nreads, next, made);
        }
        Val::Apply { args, .. } => args.iter_mut().for_each(|a| rewrite(a, staged, premises, nreads, next, made)),
        Val::InList { v, .. } | Val::Among { v, .. } => rewrite(v, staged, premises, nreads, next, made),
        _ => {}
    }
}

/// A value as one line (`atom fact r.f`, `orderStatistic top r nth 0 f`): the report's shape.
pub fn shape(v: &Val) -> String {
    match v {
        Val::Const { n } => format!("{n}"),
        Val::Atom { a: Atom::Input { field } } => format!("in{field}"),
        Val::Atom { a: Atom::Fact { read, field } } => format!("fact(r{read}).{field}"),
        Val::Atom { a } => format!("{a:?}"),
        Val::Bin { op, l, r } => format!("({} {op:?} {})", shape(l), shape(r)),
        Val::OrderStatistic { source: ReadSource::Top { read }, op, field } => {
            format!("ordStat(top r{read} {op:?} f{})", field.map_or("null".into(), |f| f.to_string()))
        }
        Val::Aggregate { source: ReadSource::Top { read }, op, field } => {
            format!("aggregate(top r{read} {op:?} f{})", field.map_or("null".into(), |f| f.to_string()))
        }
        other => format!("{other:?}").split_whitespace().next().unwrap_or("?").to_string(),
    }
}
