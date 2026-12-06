//! The model: what the tracer records. Plain data.
//!
//! An `Expr` is a value as the decision computed it; an `Atom` is a question the decision asked of
//! the world, its answer picking the path.

use serde::{Deserialize, Serialize};

/// A plain runtime value used by `#[opaque]` / `#[fold]` bodies and concrete evaluation.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Value {
    /// SQL `NULL` / absent optional value.
    Null,
    /// Boolean value.
    Bool(bool),
    /// 64-bit signed integer.
    Int(i64),
    /// UTF-8 text string.
    Text(String),
    /// Homogeneous list of values.
    List(Vec<Value>),
}

impl Value {
    /// Returns the integer if this value is `Value::Int`.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    /// Returns the boolean if this value is `Value::Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[allow(missing_docs)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[allow(missing_docs)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[allow(missing_docs)]
pub enum AggOp {
    Count,
    Sum,
    Max,
    Min,
    /// Every record of the selection with every field, as read: the input of a fold
    /// (`Sel::fold`). Its value is the list of records, each the list of the kind's fields in order.
    Records,
    /// The keys of the selection's records, as read: which records an `each` or an
    /// `insert_all` ranges over. Its value is the list of keys, each the list of the key's fields.
    Keys,
}

/// An opaque function's function. Two calls are the same call by name and arguments; the pointer is not
/// compared (its address may differ between codegen units).
#[derive(Clone, Copy)]
#[allow(missing_docs)]
pub struct CallFn(pub fn(&[Value]) -> Value);
impl PartialEq for CallFn {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl std::fmt::Debug for CallFn {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("fn")
    }
}

/// Where a stored field comes from.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Src {
    /// The record of `kind` under this key.
    Rec { kind: String, key: Vec<(String, Expr)> },
    /// "Each record" of a selection (or the record a guarantee is about).
    Elem { kind: String, depth: u32 },
    /// The one record a selection picks (`one()`, `first_by(..)`).
    Aggregate { sel: Box<SelRef>, order: Option<(String, bool)> },
}

/// A selection: the records of `kind` whose predicate holds, in disjunctive form; optionally in an
/// order and limited to the first `limit`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct SelRef {
    pub kind: String,
    pub depth: u32,
    pub site: String,
    pub pred: Vec<Vec<Lit>>,
    pub order: Vec<(String, bool)>,
    pub limit: Option<Expr>,
    /// Drawn from these records only (a limited selection, filtered after its limit:
    /// `board.limit(10).filter(..)`), not from every record of the kind. Same kind, same element.
    pub within: Option<Box<SelRef>>,
    /// The fields its lock is keyed by, where the deed named them: a selection read through
    /// `world.lock(K::all_of(&owner))` is locked by the granule field alone, whatever else its
    /// predicate pins (a filter narrows what is read, not what is locked). Empty: its equality
    /// fields.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lock_by: Vec<String>,
}

#[allow(missing_docs)]
impl SelRef {
    /// The same selection made `by` levels deeper: every record and selection at
    /// `from` or below moves down (a selection narrowed inside a loop whose record sits at its
    /// depth takes a depth of its own; records above `from` stay).
    pub fn shifted(&self, from: u32, by: u32) -> SelRef {
        fn e(x: &Expr, from: u32, by: u32) -> Expr {
            match x {
                Expr::Field { src: Src::Elem { kind, depth }, field, val } if *depth >= from && *depth != u32::MAX => Expr::Field { src: Src::Elem { kind: kind.clone(), depth: depth + by }, field: field.clone(), val: val.clone() },
                Expr::Field { src: Src::Rec { kind, key }, field, val } => Expr::Field { src: Src::Rec { kind: kind.clone(), key: key.iter().map(|(c, k)| (c.clone(), e(k, from, by))).collect() }, field: field.clone(), val: val.clone() },
                Expr::Field { src: Src::Aggregate { sel, order }, field, val } => Expr::Field { src: Src::Aggregate { sel: Box::new(sel.shifted(from, by)), order: order.clone() }, field: field.clone(), val: val.clone() },
                Expr::Agg { sel, op, field, val } => Expr::Agg { sel: Box::new(sel.shifted(from, by)), op: *op, field: field.clone(), val: val.clone() },
                Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(e(l, from, by)), r: Box::new(e(r, from, by)) },
                Expr::Call { name, args, val, f } => Expr::Call { name: name.clone(), args: args.iter().map(|a| e(a, from, by)).collect(), val: val.clone(), f: *f },
                Expr::If { test, then, els } => Expr::If { test: Box::new(a(test, from, by)), then: Box::new(e(then, from, by)), els: Box::new(e(els, from, by)) },
                o => o.clone(),
            }
        }
        fn a(x: &Atom, from: u32, by: u32) -> Atom {
            match x {
                Atom::NonEmpty(s) => Atom::NonEmpty(s.shifted(from, by)),
                Atom::Exists { kind, key } => Atom::Exists { kind: kind.clone(), key: key.iter().map(|(c, k)| (c.clone(), e(k, from, by))).collect() },
                o => o.map(&|x| matches!(x, Expr::Field { .. } | Expr::Agg { .. }).then(|| e(x, from, by))),
            }
        }
        let mut o = self.clone();
        if o.depth >= from {
            o.depth += by;
        }
        for l in o.pred.iter_mut().flatten() {
            l.atom = a(&l.atom, from, by);
        }
        o.limit = self.limit.as_ref().map(|l| e(l, from, by));
        o.within = self.within.as_ref().map(|w| Box::new(w.shifted(from, by)));
        o
    }
    /// The selection the records are first drawn from: the innermost `within`, or this
    /// one. Every record of this selection is one of its records, and a write that cannot change
    /// its records cannot change this selection's.
    pub fn base(&self) -> &SelRef {
        match &self.within {
            Some(w) => w.base(),
            None => self,
        }
    }
    /// Every literal of this selection's predicates, its `within`'s included.
    pub fn all_lits(&self) -> Vec<&Lit> {
        let mut out: Vec<&Lit> = self.pred.iter().flatten().collect();
        if let Some(w) = &self.within {
            out.extend(w.all_lits());
        }
        out
    }
    /// Does a `.one()` pick over this selection depend on its ordering, limit, or
    /// `within` cut (rather than matching a single record by unique key)?
    pub fn is_ordered_or_limited(&self) -> bool {
        !self.order.is_empty() || self.limit.is_some() || self.within.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct Lit {
    pub atom: Atom,
    pub answer: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Expr {
    Lit(Value),
    Input(String),
    Field {
        src: Src,
        field: String,
        #[serde(skip)]
        val: Option<Value>,
    },
    Agg {
        sel: Box<SelRef>,
        op: AggOp,
        field: Option<String>,
        #[serde(skip)]
        val: Option<Value>,
    },
    Bin { op: BinOp, l: Box<Expr>, r: Box<Expr> },
    /// A function the tracer does not look into (the opaque function).
    Call {
        name: String,
        args: Vec<Expr>,
        #[serde(skip)]
        val: Option<Value>,
        /// The function, so a keeper can apply it to a record's fields (a function of a field in a
        /// selection).
        #[serde(skip)]
        f: Option<CallFn>,
    },
    /// The value the written field holds when the write commits (`set_with`).
    Old,
    /// One of two values, by the answer a question would get, without asking it: the
    /// value is `then` where the test's answer is 0 (true), else `els` (`Few<bool>::select`).
    If { test: Box<Atom>, then: Box<Expr>, els: Box<Expr> },
}

/// Two values combined, as the run (`Expr::val`) and the program (`mithaq_runtime::prog`) both
/// compute it: one meaning in Mithaq.
#[allow(missing_docs)]
pub fn bin_val(op: BinOp, a: Value, b: Value) -> Option<Value> {
    match (a, b) {
        (Value::Int(a), Value::Int(b)) => Some(Value::Int(match op {
            BinOp::Add => a.checked_add(b)?,
            BinOp::Sub => a.checked_sub(b)?,
            BinOp::Mul => a.checked_mul(b)?,
            BinOp::Div => a.checked_div(b)?,
            BinOp::Min => a.min(b),
            BinOp::Max => a.max(b),
        })),
        (Value::Null, x) | (x, Value::Null) if matches!(op, BinOp::Min | BinOp::Max) => Some(x),
        (Value::Null, _) | (_, Value::Null) => Some(Value::Null),
        _ => None,
    }
}

#[allow(missing_docs)]
impl Expr {
    /// The value, when every leaf has one (at request time); `None` while tracing.
    pub fn val(&self) -> Option<Value> {
        match self {
            Expr::Lit(v) => Some(v.clone()),
            Expr::Input(_) | Expr::Old => None,
            Expr::Field { val, .. } | Expr::Agg { val, .. } | Expr::Call { val, .. } => val.clone(),
            Expr::Bin { op, l, r } => bin_val(*op, l.val()?, r.val()?),
            Expr::If { test, then, els } => match test.eval()? {
                0 => then.val(),
                _ => els.val(),
            },
        }
    }

    /// The first opaque function it calls, if any.
    pub fn opaque_call(&self) -> Option<String> {
        match self {
            Expr::Call { name, .. } => Some(name.clone()),
            Expr::Lit(_) | Expr::Input(_) | Expr::Old | Expr::Agg { .. } => None,
            Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().find_map(|(_, k)| k.opaque_call()),
            Expr::Field { .. } => None,
            Expr::Bin { l, r, .. } => l.opaque_call().or_else(|| r.opaque_call()),
            Expr::If { test, then, els } => test.exprs().iter().find_map(|x| x.opaque_call()).or_else(|| then.opaque_call()).or_else(|| els.opaque_call()),
        }
    }

    /// Does it read the value the field holds (`set_with`)?
    pub fn has_old(&self) -> bool {
        match self {
            Expr::Old => true,
            Expr::Lit(_) | Expr::Input(_) | Expr::Field { .. } | Expr::Agg { .. } => false,
            Expr::Bin { l, r, .. } => l.has_old() || r.has_old(),
            Expr::Call { args, .. } => args.iter().any(|a| a.has_old()),
            Expr::If { test, then, els } => test.exprs().iter().any(|x| x.has_old()) || then.has_old() || els.has_old(),
        }
    }

    /// Every stored leaf of this expression (fields, aggregates).
    pub fn leaves<'a>(&'a self, out: &mut Vec<&'a Expr>) {
        match self {
            Expr::Lit(_) | Expr::Input(_) | Expr::Old => {}
            Expr::Field { .. } | Expr::Agg { .. } => out.push(self),
            Expr::Bin { l, r, .. } => {
                l.leaves(out);
                r.leaves(out);
            }
            Expr::Call { args, .. } => {
                for a in args {
                    a.leaves(out)
                }
            }
            Expr::If { test, then, els } => {
                for e in test.exprs() {
                    e.leaves(out)
                }
                then.leaves(out);
                els.leaves(out);
            }
        }
    }

    /// A relative write in the one form every store commits: `old + r`, `max(old, r)`,
    /// `min(old, r)` with `r` free of `old`, or a test's branches each so. `old - v` is `old + (0 - v)`
    /// (`old - 1`: `old + -1`), `(old + a) + b` is `old + (a + b)`, `v + old` is `old + v`,
    /// `max(v, old)` is `max(old, v)`. Any other form is kept as written; the checker names its line
    /// (`mithaq_planner::checks::relative_writes`).
    pub fn canon_old(self) -> Expr {
        fn terms(e: &Expr, plus: bool, out: &mut Vec<(bool, Expr)>) {
            match e {
                Expr::Bin { op: BinOp::Add, l, r } if e.mentions_old() => {
                    terms(l, plus, out);
                    terms(r, plus, out);
                }
                Expr::Bin { op: BinOp::Sub, l, r } if e.mentions_old() => {
                    terms(l, plus, out);
                    terms(r, !plus, out);
                }
                e => out.push((plus, e.clone())),
            }
        }
        let bin = |op, l: Expr, r: Expr| Expr::Bin { op, l: Box::new(l), r: Box::new(r) };
        match self {
            Expr::If { test, then, els } => Expr::If { test, then: Box::new(then.canon_old()), els: Box::new(els.canon_old()) },
            Expr::Bin { op: op @ (BinOp::Max | BinOp::Min), l, r } if *r == Expr::Old && !l.mentions_old() => Expr::Bin { op, l: r, r: l },
            Expr::Bin { op: BinOp::Add, ref l, ref r } if **l == Expr::Old && !r.mentions_old() => self,
            e @ Expr::Bin { op: BinOp::Add | BinOp::Sub, .. } if e.mentions_old() => {
                let mut ts = Vec::new();
                terms(&e, true, &mut ts);
                let olds: Vec<&(bool, Expr)> = ts.iter().filter(|(_, t)| t.mentions_old()).collect();
                if olds.len() != 1 || *olds[0] != (true, Expr::Old) {
                    return e;
                }
                let rest = ts.into_iter().filter(|(_, t)| !t.mentions_old()).fold(None, |acc, (plus, t)| {
                    Some(match (acc, plus, t) {
                        (None, true, t) => t,
                        (None, false, Expr::Lit(Value::Int(n))) if n != i64::MIN => Expr::Lit(Value::Int(-n)),
                        (None, false, t) => bin(BinOp::Sub, Expr::Lit(Value::Int(0)), t),
                        (Some(a), p, t) => bin(if p { BinOp::Add } else { BinOp::Sub }, a, t),
                    })
                });
                match rest {
                    Some(r) => bin(BinOp::Add, Expr::Old, r),
                    None => Expr::Old,
                }
            }
            e => e,
        }
    }

    /// A form `canon_old` gives that every store commits (see there).
    pub fn commits_relative(&self) -> bool {
        match self {
            e if !e.has_old() => true,
            Expr::Old => true,
            Expr::Bin { op: BinOp::Add | BinOp::Max | BinOp::Min, l, r } => **l == Expr::Old && !r.mentions_old(),
            Expr::If { test, then, els } => test.exprs().iter().all(|x| !x.has_old()) && then.commits_relative() && els.commits_relative(),
            _ => false,
        }
    }

    /// The value the written field holds is part of it (`set_with`).
    pub fn mentions_old(&self) -> bool {
        match self {
            Expr::Old => true,
            Expr::Bin { l, r, .. } => l.mentions_old() || r.mentions_old(),
            Expr::If { then, els, .. } => then.mentions_old() || els.mentions_old(),
            Expr::Call { args, .. } => args.iter().any(|a| a.mentions_old()),
            _ => false,
        }
    }

    pub fn mentions_elem(&self, depth: u32) -> bool {
        match self {
            Expr::Field { src: Src::Elem { depth: d, .. }, .. } => *d == depth,
            Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().any(|(_, e)| e.mentions_elem(depth)),
            Expr::Bin { l, r, .. } => l.mentions_elem(depth) || r.mentions_elem(depth),
            Expr::Call { args, .. } => args.iter().any(|a| a.mentions_elem(depth)),
            Expr::If { test, then, els } => test.exprs().iter().any(|e| e.mentions_elem(depth)) || then.mentions_elem(depth) || els.mentions_elem(depth),
            // a record picked from, or a count over, a selection whose predicate names the element
            // (`pin_of(a)` inside `answers.filter(|a|..)`): its value depends on it too (a
            // selection at the same depth names its own record there: it shadows)
            Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => sel.depth != depth && sel.all_lits().iter().any(|l| l.atom.mentions_elem(depth)),
            _ => false,
        }
    }

    /// This expression with `with` in place of every expression `f` picks.
    pub fn map(&self, f: &dyn Fn(&Expr) -> Option<Expr>) -> Expr {
        if let Some(e) = f(self) {
            return e;
        }
        match self {
            Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(l.map(f)), r: Box::new(r.map(f)) },
            Expr::Call { name, args, val, f: g } => {
                let args: Vec<Expr> = args.iter().map(|a| a.map(f)).collect();
                let val = val.clone().or_else(|| {
                    let vs: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
                    Some((g.as_ref()?.0)(&vs?))
                });
                Expr::Call { name: name.clone(), args, val, f: *g }
            }
            Expr::Field { src: Src::Rec { kind, key }, field, val } => Expr::Field {
                src: Src::Rec { kind: kind.clone(), key: key.iter().map(|(c, e)| (c.clone(), e.map(f))).collect() },
                field: field.clone(),
                val: val.clone(),
            },
            Expr::If { test, then, els } => Expr::If { test: Box::new(test.map(f)), then: Box::new(then.map(f)), els: Box::new(els.map(f)) },
            o => o.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Atom {
    /// `l op r`; answer 0 = true.
    Cmp { l: Expr, op: CmpOp, r: Expr },
    /// A yes/no value; answer 0 = true.
    Truth(Expr),
    /// Which one of these the value is; answer = index.
    Variant { e: Expr, of: Vec<String> },
    /// The value is absent; answer 0 = absent.
    Null(Expr),
    /// The record with this key exists; answer 0 = exists.
    Exists { kind: String, key: Vec<(String, Expr)> },
    /// The selection has a record; answer 0 = it has.
    NonEmpty(SelRef),
    /// The value is one of the list's; answer 0 = it is.
    In { e: Expr, list: Expr },
}

#[allow(missing_docs)]
impl Atom {
    pub fn arity(&self) -> usize {
        match self {
            Atom::Variant { of, .. } => of.len(),
            _ => 2,
        }
    }

    /// The atom's value depends on the element at `depth` (directly, or through a
    /// selection nested in it).
    pub fn mentions_elem(&self, depth: u32) -> bool {
        match self {
            Atom::NonEmpty(sel) => sel.depth != depth && sel.all_lits().iter().any(|l| l.atom.mentions_elem(depth)),
            a => a.exprs().iter().any(|e| e.mentions_elem(depth)),
        }
    }

    pub fn exprs(&self) -> Vec<&Expr> {
        match self {
            Atom::Cmp { l, r, .. } => vec![l, r],
            Atom::Truth(x) | Atom::Null(x) | Atom::Variant { e: x, .. } => vec![x],
            Atom::In { e, list } => vec![e, list],
            Atom::Exists { key, .. } => key.iter().map(|(_, e)| e).collect(),
            Atom::NonEmpty(_) => vec![],
        }
    }

    pub fn map(&self, f: &dyn Fn(&Expr) -> Option<Expr>) -> Atom {
        match self {
            Atom::Cmp { l, op, r } => Atom::Cmp { l: l.map(f), op: *op, r: r.map(f) },
            Atom::Truth(e) => Atom::Truth(e.map(f)),
            Atom::Null(e) => Atom::Null(e.map(f)),
            Atom::Variant { e, of } => Atom::Variant { e: e.map(f), of: of.clone() },
            Atom::In { e, list } => Atom::In { e: e.map(f), list: list.map(f) },
            Atom::Exists { kind, key } => Atom::Exists { kind: kind.clone(), key: key.iter().map(|(c, e)| (c.clone(), e.map(f))).collect() },
            Atom::NonEmpty(s) => Atom::NonEmpty(s.clone()),
        }
    }

    /// The answer, when it can be computed from known values.
    pub fn eval(&self) -> Option<usize> {
        let yes = |b: bool| if b { 0 } else { 1 };
        match self {
            Atom::Cmp { l, op, r } => {
                let (l, r) = (l.val()?, r.val()?);
                let ord = match (&l, &r) {
                    (Value::Int(a), Value::Int(b)) => a.cmp(b),
                    (Value::Text(a), Value::Text(b)) => a.cmp(b),
                    (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
                    (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
                    (Value::Null, _) | (_, Value::Null) => return Some(yes(matches!(op, CmpOp::Ne))),
                    _ => return None,
                };
                use std::cmp::Ordering::*;
                Some(yes(match op {
                    CmpOp::Eq => ord == Equal,
                    CmpOp::Ne => ord != Equal,
                    CmpOp::Lt => ord == Less,
                    CmpOp::Le => ord != Greater,
                    CmpOp::Gt => ord == Greater,
                    CmpOp::Ge => ord != Less,
                }))
            }
            Atom::Truth(e) => Some(yes(e.val()?.as_bool()?)),
            Atom::Variant { e, of } => match e.val()? {
                Value::Text(t) => of.iter().position(|v| *v == t),
                _ => None,
            },
            Atom::Null(e) => match e.val() {
                Some(v) => Some(yes(v == Value::Null)),
                None => match e {
                    Expr::Input(n)
                        if !n.ends_with('?')
                            && !n.contains("[*]")
                            && !n.starts_with(crate::world::UNSET) =>
                    {
                        Some(yes(false))
                    }
                    _ => None,
                },
            },
            Atom::In { e, list } => match (e.val()?, list.val()?) {
                (v, Value::List(items)) => Some(yes(items.contains(&v))),
                _ => None,
            },
            Atom::Exists { .. } | Atom::NonEmpty(_) => None,
        }
    }
}

/// A question asked on a path, with its answer and where the decision asked it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct Asked {
    pub atom: Atom,
    pub answer: usize,
    pub label: Option<String>,
    /// Answered from known values (request time), not chosen by the tracer.
    #[serde(skip)]
    pub real: bool,
    pub at: String,
    /// The other preconditions (or `None`: code outside any precondition) that asked the same
    /// question again on this path: the decision depends on it through each of them.
    #[serde(skip)]
    pub also: Vec<Option<String>>,
}

#[allow(missing_docs)]
impl Asked {
    /// Every precondition the decision depends on this question through (`None`: outside any precondition).
    pub fn preconditions(&self) -> impl Iterator<Item = Option<&str>> {
        std::iter::once(self.label.as_deref()).chain(self.also.iter().map(|l| l.as_deref()))
    }
}

/// One write, in the kernel's forms (`world/state.rs`, `Write`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Write {
    /// `Insert` (refused over a present key) or `InsertOrSame` (`same`).
    /// `on`: with `same`, the unique key the record is the same on (the deployment
    /// declares it; empty: the primary key, every field compared). A record already holding the
    /// key's values makes the insert nothing (`ON CONFLICT (on..) DO NOTHING`).
    Insert { kind: String, fields: Vec<(String, Expr)>, same: bool, on: Vec<String> },
    /// `Set` of each field (a value, or a function of the value it holds, `Expr::Old`); where the
    /// record is absent, refused (`IfAbsent::Refuse`) or the given record inserted (`IfAbsent::Insert`).
    Set { kind: String, key: Vec<(String, Expr)>, sets: Vec<(String, Expr)>, if_absent: Option<Vec<(String, Expr)>> },
    /// `Delete`, refused when absent or ignored (`DeleteIfAbsent::Ignore`, `if_present`).
    Delete { kind: String, key: Vec<(String, Expr)>, if_present: bool },
    /// Delete every record of a selection (a `replace_all` at request time).
    DeleteWhere { sel: SelRef },
    /// A computed number of inserts: one per item of a list or record of a selection.
    InsertAll { kind: String, over: Over, fields: Vec<(String, Expr)> },
    /// Delete the selection's records and insert the computed ones, as one write.
    ReplaceAll { sel: SelRef, kind: String, over: Over, fields: Vec<(String, Expr)> },
    /// Writes per record of a selection; each branch is a path through the closure.
    Each { sel: SelRef, branches: Vec<Branch> },
    /// A message to an outside reader, sent by the arena's keeper after the deciding message
    /// commits and only if it commits: it changes no record.
    Message { kind: String, fields: Vec<(String, Expr)> },
    /// The `Pool` feature's take (kernel `SetOneOf`,/): the store picks one record of `kind`
    /// holding `among` with room (`used < share`), raises its `used` by one, and inserts the
    /// `Taken` record (`taken`, `fields`) carrying the part it picked (`part`: the taken's field,
    /// the pool's key field it copies). No part with room: refused `refuses`.
    Take { kind: String, among: Vec<(String, Expr)>, used: String, share: String, refuses: String, taken: String, fields: Vec<(String, Expr)>, part: Vec<(String, String)> },
}

/// What an `insert_all` ranges over.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Over {
    List(Expr),
    Sel(SelRef),
}

#[allow(missing_docs)]
impl Write {
    pub fn kind(&self) -> &str {
        match self {
            Write::Insert { kind, .. } | Write::Set { kind, .. } | Write::Delete { kind, .. } | Write::InsertAll { kind, .. } | Write::ReplaceAll { kind, .. } | Write::Message { kind, .. } => kind,
            Write::DeleteWhere { sel } | Write::Each { sel, .. } => &sel.kind,
            Write::Take { kind, .. } => kind,
        }
    }
    pub fn op(&self) -> &'static str {
        match self {
            Write::Insert { same: false, .. } => "insert",
            Write::Insert { same: true, on, .. } if on.len() == 1 && on[0] == crate::world::UNIQUE_KEY => "insert_or_nothing",
            Write::Insert { same: true, .. } => "insert_or_same",
            Write::Set { if_absent: None, .. } => "set",
            Write::Set { if_absent: Some(_), .. } => "upsert",
            Write::Delete { if_present: false, .. } => "delete",
            Write::Delete { if_present: true, .. } => "delete_if_present",
            Write::DeleteWhere { .. } => "delete_where",
            Write::InsertAll { .. } => "insert_all",
            Write::ReplaceAll { .. } => "replace_all",
            Write::Each { .. } => "each",
            Write::Message { .. } => "send",
            Write::Take { .. } => "take",
        }
    }
    /// The fields it writes (`*` for a whole record).
    pub fn fields(&self) -> Vec<String> {
        match self {
            Write::Set { sets, if_absent, .. } => {
                let mut f: Vec<String> = sets.iter().map(|(c, _)| c.clone()).collect();
                if if_absent.is_some() {
                    f.push("*".into())
                }
                f
            }
            Write::Each { .. } | Write::Message { .. } => vec![],
            Write::Take { used, .. } => vec![used.clone()],
            _ => vec!["*".into()],
        }
    }
}

/// Which message of the effect carries a write.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Step {
    /// The deciding message (a mark is one of its writes).
    Deciding,
    /// A message sent before the deciding message.
    Before,
    /// After the mark, owed: committed later by its ending. `party`: what the effect
    /// declares of the outside party it calls (kernel `observed`).
    Outbox { mark: Option<usize>, endings: Vec<Ending>, party: Party },
}

/// What an outbox entry at an outside party declares (kernel `effect/observed.rs`): its
/// absent form (`observed::AbsentForm`, no default), the party's at-most-once per key
/// (`Assumption::AtMostOncePerKey`), and the lease its mark is (a lock on the home record).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct Party {
    pub absent: Option<Absent>,
    pub at_most_once: bool,
    pub lease_us: Option<i64>,
    /// Empty where written by the `Written` builder alone.
    pub saga: &'static str,
    pub open: &'static [&'static str],
    pub undetermined: Option<(&'static str, i64)>,
}

/// The kernel's `observed::AbsentForm`: what an observer does on finding no act at the
/// party. A tombstone or a deadline may compensate on absent; drive forward never does.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Absent {
    /// Record a tombstone when the remote act is absent.
    Tombstone,
    /// Wait until the deadline (in microseconds) before compensating.
    Deadline(i64),
    /// Drive forward on absent; never compensates.
    DriveForward,
}

/// How a compensated effect ends (`effect/ending.rs`): a completion or a compensation, by a deed,
/// within a bound in microseconds.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct Ending {
    pub completion: bool,
    pub deed: String,
    pub within_us: i64,
    /// An ending by observation (kernel `observed::decides_as_ending`): the deed reads
    /// the party's record and records the outcome; a compensation so is taken only on a definite
    /// rejection or a partial outcome (`observed::drives_forward`). No bound of its own.
    pub observed: bool,
}

/// A write as the decision made it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct W {
    pub write: Write,
    /// The site id (`part#n`) the macro gave the `world.write(..)` it came from; none for a write
    /// made outside every known site.
    pub site: Option<String>,
    pub at: String,
    pub step: Step,
    /// This write is the mark of the owed write at this index.
    pub mark_of: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct Branch {
    pub asked: Vec<Asked>,
    pub writes: Vec<W>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub enum Outcome {
    Done { writes: Vec<W> },
    Refused { code: String },
    Broken { message: String },
}

/// A lock sent before the reads it protects (`world/deed.rs`, `Lock`): a hold on one record's
/// group, shared or exclusive, asking nothing.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct LockRef {
    pub kind: String,
    pub key: Vec<(String, Expr)>,
    pub shared: bool,
    /// `true` for an explicit group lock (`world.lock(K::group(v))`), `false` for a key or unique
    /// record lock (`K::key(..)`, `K::by_<unique>(..)`) or whole-kind lock (`key.is_empty()`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group: bool,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs)]
pub struct PathModel {
    pub asked: Vec<Asked>,
    pub locks: Vec<LockRef>,
    pub outcome: Outcome,
    /// Every answer the decision got on this path, in order, a question asked again
    /// included: what a concrete run of the same path records (`mithaq::concrete`), so a request's
    /// path is found by its answers.
    #[serde(skip)]
    pub tape: Vec<u8>,
    /// Every read the path made, in order: what the read plan is compiled from.
    #[serde(skip)]
    pub reads: Vec<ReadRef>,
    /// The answer's values only the export states: never a question of the checker or the
    /// planner (`trace::Frame::answered`).
    #[serde(skip)]
    pub answered: Vec<Asked>,
}

/// A read a path made: one record by its key, or a selection.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub enum ReadRef {
    Key { kind: String, key: Vec<(String, Expr)> },
    Sel(SelRef),
    /// A selection's records used one by one (a loop, a fold, a record picked, a narrowing): its
    /// site's records are needed, not only their count or sum.
    Records(String),
    /// A selection's figure used (`count`, `sum:field`, `max:field`, `min:field`) at its site.
    Figure(String, String),
    /// A selection's records stood in by one stand-in (`records()`, an `insert_all` or `replace_all`
    /// source) at this kind and depth: a selection read at the same kind and depth while they
    /// stand in cannot be told from them in the trace.
    Elems(String, u32, String),
    Written { kind: String, key: Vec<(String, Expr)> },
}
