//! Payload merging across collapsed branches and absent-slot pairing.

use std::collections::{BTreeMap, BTreeSet};

use mithaq_ir::{Pred, Val};

use super::collapse::{dnf_to_pred, simplify_dnf};

/// A payload slot value prior to [`pair_absent_slots`], where an omitted slot is represented
/// explicitly as [`PayloadVal::Absent`] instead of an integer sentinel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PayloadVal {
    Present(Val),
    Absent,
    Ite {
        cond: Box<Pred>,
        t: Box<PayloadVal>,
        f: Box<PayloadVal>,
    },
}

/// Merges payload columns across a collapsed group of paths using [`PayloadVal::Ite`] where a
/// column varies across paths.
pub fn merge_payloads(
    paths: &[(Vec<Pred>, Vec<PayloadVal>)],
    domains: &BTreeMap<Val, BTreeSet<i64>>,
) -> Vec<PayloadVal> {
    let max_len = paths.iter().map(|(_, p)| p.len()).max().unwrap_or(0);
    if max_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_len);
    for col in 0..max_len {
        let mut by_val: Vec<(PayloadVal, Vec<Vec<Pred>>)> = Vec::new();
        for (cs, pay) in paths {
            // a path without this slot leaves it absent
            let v = pay.get(col).cloned().unwrap_or(PayloadVal::Absent);
            if let Some((_, conds)) = by_val.iter_mut().find(|(prev, _)| *prev == v) {
                conds.push(cs.clone());
            } else {
                by_val.push((v, vec![cs.clone()]));
            }
        }
        if by_val.len() == 1 {
            out.push(by_val.into_iter().next().unwrap().0);
        } else {
            // Put the most common value as the final `else` branch for compactness.
            by_val.sort_by_key(|(_, cs)| cs.len());
            let mut it = by_val.into_iter().rev();
            let (default_val, _) = it.next().unwrap();
            let mut acc = default_val;
            for (val, conds) in it {
                let simp = simplify_dnf(&conds, domains);
                let pred = dnf_to_pred(&simp);
                acc = PayloadVal::Ite {
                    cond: Box::new(pred),
                    t: Box::new(val),
                    f: Box::new(acc),
                };
            }
            out.push(acc);
        }
    }
    out
}

fn has_absent_val(v: &Val, opt: &crate::export::guard::Optional) -> bool {
    match v {
        Val::Ite { t, f, .. } => has_absent_val(t, opt) || has_absent_val(f, opt),
        // a field that may be absent, answered: absent when not held
        Val::Atom { a: mithaq_ir::Atom::Fact { read, field } } => opt.contains(&(*read, *field)),
        // (3J) the first row's field of a top read, as its `fact`
        v => crate::export::guard::first_row(v).is_some_and(|a| opt.contains(&a)),
    }
}

fn has_absent(v: &PayloadVal, opt: &crate::export::guard::Optional) -> bool {
    match v {
        PayloadVal::Absent => true,
        PayloadVal::Ite { t, f, .. } => has_absent(t, opt) || has_absent(f, opt),
        PayloadVal::Present(val) => has_absent_val(val, opt),
    }
}

pub fn guarded_value(v: &Val, opt: &crate::export::guard::Optional) -> Val {
    match v {
        Val::Atom { a: a @ mithaq_ir::Atom::Fact { read, field } } if opt.contains(&(*read, *field)) => Val::Ite {
            cond: Box::new(mithaq_ir::Pred::Holds { a: *a }),
            t: Box::new(v.clone()),
            f: Box::new(Val::constant(0)),
        },
        Val::Ite { cond, t, f } => Val::Ite { cond: cond.clone(), t: Box::new(guarded_value(t, opt)), f: Box::new(guarded_value(f, opt)) },
        o if crate::export::guard::first_row(o).is_some_and(|a| opt.contains(&a)) => {
            let (read, field) = crate::export::guard::first_row(o).unwrap();
            Val::Ite { cond: Box::new(mithaq_ir::Pred::Holds { a: mithaq_ir::Atom::Fact { read, field } }), t: Box::new(o.clone()), f: Box::new(Val::constant(0)) }
        }
        o => o.clone(),
    }
}

fn guarded_payload(v: &PayloadVal, opt: &crate::export::guard::Optional) -> Val {
    match v {
        PayloadVal::Absent => Val::constant(0),
        PayloadVal::Present(val) => guarded_value(val, opt),
        PayloadVal::Ite { cond, t, f } => Val::Ite {
            cond: cond.clone(),
            t: Box::new(guarded_payload(t, opt)),
            f: Box::new(guarded_payload(f, opt)),
        },
    }
}

/// A slot's value, an absent leaf written 0 (its `holds` slot tells it apart).
pub fn absent_as_zero(v: &PayloadVal) -> Val {
    match v {
        PayloadVal::Absent => Val::constant(0),
        PayloadVal::Present(val) => val.clone(),
        PayloadVal::Ite { cond, t, f } => Val::Ite {
            cond: cond.clone(),
            t: Box::new(absent_as_zero(t)),
            f: Box::new(absent_as_zero(f)),
        },
    }
}

fn holds_of_val(v: &Val) -> Val {
    match v {
        Val::Ite { cond, t, f } => {
            let (t, f) = (holds_of_val(t), holds_of_val(f));
            if t == f {
                t
            } else {
                Val::Ite { cond: cond.clone(), t: Box::new(t), f: Box::new(f) }
            }
        }
        Val::Atom { a } => Val::Holds { a: *a },
        o if crate::export::guard::first_row(o).is_some() => {
            let (read, field) = crate::export::guard::first_row(o).unwrap();
            Val::Holds { a: mithaq_ir::Atom::Fact { read, field } }
        }
        _ => Val::constant(1),
    }
}

/// A slot's `holds`: 0 where absent, `holds(a)` for a read atom (itself possibly absent), else 1.
fn holds_of(v: &PayloadVal) -> Val {
    match v {
        PayloadVal::Absent => Val::constant(0),
        PayloadVal::Present(val) => holds_of_val(val),
        PayloadVal::Ite { cond, t, f } => {
            let (t, f) = (holds_of(t), holds_of(f));
            if t == f {
                t
            } else {
                Val::Ite { cond: cond.clone(), t: Box::new(t), f: Box::new(f) }
            }
        }
    }
}

/// Absent is absent: every payload position some branch may leave out keeps its value slot (absent
/// written 0) and gets a `holds` slot (the pair), appended after the branch's own slots in position
/// order, so declared positions (`PayloadDecl`) stay. Lowers [`PayloadVal`] lists into IR `Val`
/// payloads and gives the positions paired.
pub fn pair_absent_slots(
    own_raw: Vec<PayloadVal>,
    cases_raw: Vec<(mithaq_ir::DeedCase, Vec<PayloadVal>)>,
    opt: &crate::export::guard::Optional,
) -> (Vec<Val>, Vec<mithaq_ir::DeedCase>, Vec<usize>) {
    let mut paired: BTreeSet<usize> = BTreeSet::new();
    for p in std::iter::once(&own_raw).chain(cases_raw.iter().map(|(_, p)| p)) {
        paired.extend(p.iter().enumerate().filter(|(_, v)| has_absent(v, opt)).map(|(i, _)| i));
    }
    let lower = |raw: Vec<PayloadVal>| -> Vec<Val> {
        let holds: Vec<Val> = paired.iter().filter(|s| **s < raw.len()).map(|s| holds_of(&raw[*s])).collect();
        let mut out: Vec<Val> = raw
            .iter()
            .enumerate()
            .map(|(i, v)| if paired.contains(&i) { guarded_payload(v, opt) } else { absent_as_zero(v) })
            .collect();
        out.extend(holds);
        out
    };
    let own = lower(own_raw);
    let cases = cases_raw
        .into_iter()
        .map(|(mut c, raw)| {
            c.payload = lower(raw);
            c
        })
        .collect();
    (own, cases, paired.into_iter().collect())
}
