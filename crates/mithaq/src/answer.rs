//! A deed's answer, traced (as corrected): each field of the answer type (`#[derive(Answer)]`) is
//! known as a function of what the run read. On a path that writes, every read an answer field
//! comes from is noted as a read the decision depends on ("as read"), so the planner protects it as
//! it protects a written value, unless the deed declares the field a snapshot (`#[tolerate(answer =
//! [Answer::field,..], because = "..")]`). A path that writes nothing commits nothing: its answer
//! is the one moment its reads were.

#![allow(missing_docs)]

use crate::model::*;
use crate::trace::{mode, Mode};
use crate::values::FieldValue;
use crate::world::FromRef;

/// The labels of an answer field's reads start with this (`answer Checked.amount`).
pub const ANSWER: &str = "answer ";

/// A value an answer holds: its fields' expressions by name (`Checked.amount`) and where each
/// field is declared.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be returned as a deed's `Answer`",
    label = "add `#[derive(Answer)]` to `{Self}` (or return `()`, a kit value, a `List`, or a tuple)"
)]
pub trait AnswerValue {
    fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>);
    /// The case an answer is: its variant's name for an `#[derive(Answer)]` enum, else `ok`.
    fn case(&self) -> &'static str {
        "ok"
    }
}

/// A kit value is one field: its expression.
#[macro_export]
#[doc(hidden)]
macro_rules! answer_as_column {
    ($($t:ty $(, $g:ident $(: $b:path)?)*);* $(;)?) => {$(
        impl<$($g $(: $b)?),*> $crate::__private::AnswerValue for $t {
            fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, $crate::__private::Expr)>) {
                out.push((name.to_string(), at.to_string(), $crate::__private::FieldValue::expr(self)));
            }
        }
    )*};
}
answer_as_column!(
    crate::values::Int; crate::values::Instant; crate::values::Date; crate::values::Duration; crate::values::Text; crate::values::Raw; bool; crate::values::PatchState;
    crate::values::Key<K, P>, K, P; crate::values::Few<T>, T: FieldValue; crate::values::Opaque<T>, T: crate::values::Plain<'static>;
    crate::values::List<T>, T: crate::values::Item; crate::values::Patch<T>, T: crate::values::Stored; crate::values::Sum<E>, E: crate::values::SumOf;
);
/// `None` answers nothing: the tracer asked whether it is there, a question of the decision.
impl<T: AnswerValue> AnswerValue for Option<T> {
    fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
        if let Some(x) = self {
            x.answer_values(name, at, out)
        }
    }
}
impl<T: AnswerValue> AnswerValue for Vec<T> {
    fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
        for x in self {
            x.answer_values(name, at, out);
        }
    }
}
/// A selection-backed answer list: notes the selection's membership
/// (`AggOp::Keys`, even when zero records matched) as well as every item's fields.
impl<T: AnswerValue> AnswerValue for crate::world::RecordList<T> {
    fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
        if let Some(keys) = &self.keys {
            out.push((name.to_string(), at.to_string(), keys.clone()));
        }
        for x in &self.items {
            x.answer_values(name, at, out);
        }
    }
}
impl AnswerValue for () {
    fn answer_values(&self, _: &str, _: &str, _: &mut Vec<(String, String, Expr)>) {}
}
macro_rules! tuple {
    ($($t:ident $i:tt),*) => {
        impl<$($t: AnswerValue),*> AnswerValue for ($($t,)*) {
            fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
                $(self.$i.answer_values(&format!("{name}.{}", $i), at, out);)*
            }
        }
    };
}
tuple!(A 0, B 1);
tuple!(A 0, B 1, C 2);
tuple!(A 0, B 1, C 2, D 3);

/// `answer = [Checked::amount]`: a field `#[derive(Answer)]` declares (its associated const).
#[derive(Clone, Copy, Debug)]
pub struct AnswerField(pub &'static str);

/// The reads a value is computed from, each one unit the commit can hold as read: a field or an
/// aggregate outside an opaque function, an opaque function with all its inputs. A literal, an input and `Old` read
/// nothing. (`mithaq_planner::value_questions` gives a written value's units the same way.)
pub fn value_units(e: &Expr) -> Vec<&Expr> {
    fn units<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
        match e {
            Expr::Lit(_) | Expr::Input(_) | Expr::Old => {}
            Expr::Field { .. } | Expr::Agg { .. } => out.push(e),
            Expr::Call { .. } => {
                let mut l = Vec::new();
                e.leaves(&mut l);
                if !l.is_empty() {
                    out.push(e)
                }
            }
            Expr::Bin { l, r, .. } => {
                units(l, out);
                units(r, out)
            }
            Expr::If { test, then, els } => {
                for x in test.exprs() {
                    units(x, out)
                }
                units(then, out);
                units(els, out)
            }
        }
    }
    let mut out = Vec::new();
    units(e, &mut out);
    out
}

/// At the end of a decision that answered `a`: on a path that writes (on every path), each read an
/// answer field comes from, as a question the decision depends on.
pub(crate) fn note_answer<A: AnswerValue>(a: &A, deed_file: &str) {
    let all = true;
    let writing = crate::trace::writes_so_far_any();
    if mode() == Mode::Concrete || (!all && !writing) {
        return;
    }
    let mut vals = Vec::new();
    a.answer_values("", deed_file, &mut vals);
    for (name, at, e) in vals {
        let name = if name.is_empty() { "the answer".to_string() } else { name };
        let mut us = value_units(&e);
        // a field that reads nothing (an input, a literal, a fresh key, an enum's variant) is
        // stated as itself; `Old` stays the landing's
        let itself = us.is_empty() && !matches!(e, Expr::Old);
        if all && itself {
            us.push(&e);
        }
        for u in us {
            let r = match u.val() {
                Some(v) => Expr::Lit(v),
                // at request time, a read not fetched yet: the run misses it and runs again
                None if mode() == Mode::Real => continue,
                None => Expr::Input("as read".into()),
            };
            let atom = Atom::Cmp { l: u.clone(), op: CmpOp::Eq, r };
            // what noted (a writing path's answer reads) stays a question the planner protects; the
            // rest is the export's alone, so the plan is the same
            if writing && !itself {
                crate::trace::note_also(atom, format!("{ANSWER}{name} ({at})"), at.clone());
            } else {
                crate::trace::note_answered(atom, format!("{ANSWER}{name} ({at})"), at.clone());
            }
        }
    }
}


/// Where an answer's field is declared, as the trace names a line.
pub fn answer_at(file: &str, line: u32) -> String {
    let f = file.rsplit_once("src/").map(|(_, r)| r).unwrap_or(file);
    format!("{f}:{line}")
}

/// A record read (`#[kind]`'s `XRec`): each of its kind's fields.
pub fn answer_record<R: FromRef>(r: &R, kind: &crate::world::KindInfo, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
    let base = if name.is_empty() { kind.name } else { name };
    for (f, _) in kind.fields {
        out.push((format!("{base}.{f}"), at.to_string(), r.rec_ref().field(f)));
    }
}
