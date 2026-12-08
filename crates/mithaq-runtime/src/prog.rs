//! The landing's values without the model.
//!
//! Here each traced path is compiled once into a program: one register per distinct value the fill
//! would compute (a request value, a field of a record read by its key, a record picked from a
//! selection, a selection's figure, a hatch's value,..; equal expressions share one register), and
//! the order those values take as slots. A request runs the program over the concrete run (its
//! reads, its named values, its writes) and gets the slots as register numbers: the compiled
//! landing is picked by them and bound from them. Nothing of the model is built.
//!
//! The program is `fill_path` followed by `collect_slots`, construct by construct (each function
//! below names the arm it mirrors). Where a path holds a construct it does not mirror, it is not
//! compiled and the path keeps the fill. Every time a landing is compiled for a path, the program's
//! slots for that request are compared with the model's (a difference drops the program for that
//! path, for good);

use crate::fast::Inputs;
use crate::landing::{has_elem, has_item, has_leaf, Env, SlotSrc, Tag};
use mithaq::*; use mithaq::inspect::*;
use std::collections::HashMap;

type R = u32;

thread_local! { pub static ROWS_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

/// A question's answer over registers (`Atom::eval` of the filled question).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum A {
    Cmp(CmpOp, R, R),
    Truth(R),
    Variant(R, Vec<String>),
    Null(R),
    In(R, R),
    Unknown,
}

/// One register: how its value is found. `None` is "not found" (the fill fails where a slot needs it).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Op {
    Nothing,
    Const(Value),
    Input(String),
    /// A fold's or a computed list's value, by name (`Env::named`; the later one inside a source
    /// "as read").
    Named(String, bool),
    /// A record's field by its key's values (`f2::eval`, `Src::Rec`).
    Rec { kind: &'static str, key: Vec<(String, R)>, field: String },
    /// The first record of a selection's rows, in an order (`fill_one`, `Src::Aggregate`): one field.
    Pick { sel: u32, order: Option<(String, bool)>, field: String },
    /// A selection's figure, or its rows' (`fill_one`, `Expr::Agg`).
    Agg { sel: u32, op: AggOp, field: Option<String> },
    Call { f: u32, args: Vec<R> },
    /// A request list's length.
    Len(R),
    Bin(BinOp, R, R),
    /// A question's answer, as a number.
    Ask(A),
    If(R, R, R),
}

/// A value of a selection's predicate for one record (`Atom::map` of the record's fields, then
/// `val()`): the record's own field, or a register (a value of the request or of another read).
#[derive(Clone, Debug)]
enum RX {
    Nothing,
    Reg(R),
    Elem(String),
    Bin(BinOp, Box<RX>, Box<RX>),
    /// A hatch over the record's fields (`Expr::map` computes its value from its arguments').
    Call(Option<u32>, Vec<RX>, Option<Value>),
    If(Box<RA>, Box<RX>, Box<RX>),
}

#[derive(Clone, Debug)]
enum RA {
    Cmp(CmpOp, RX, RX),
    Truth(RX),
    Variant(RX, Vec<String>),
    Null(RX),
    In(RX, RX),
    Unknown,
}

/// A selection's records drawn from its site's rows (`Memory::select` of the filled selection).
#[derive(Clone, Debug)]
struct SP {
    alts: Vec<Vec<(RA, usize)>>,
    within: Option<Box<SP>>,
    order: Vec<(String, bool)>,
    limit: Option<R>,
}

#[derive(Clone, Copy, Debug)]
enum Em {
    /// A slot: the value must be found (else the fill fails); a list is its length and its items.
    Slot(R),
    /// A value that must be found, with no slot (a request list whose length is the slot).
    Check(R),
}

/// A written field: its value's own slot (none where it names the value it replaces), then its
/// expression's slots.
#[derive(Clone, Debug)]
struct FieldEm {
    name: String,
    /// The filled expression's value (an owed record's text shows it), and whether it is a slot of
    /// its own (not where it names the value it replaces).
    val: R,
    slot: bool,
    /// `old + r` / `max(old, r)`: `r`'s value, a slot of its own (`landing::old_operand`)
    oper: Option<R>,
    em: Vec<Em>,
}

/// A set's field, resolved by the request's values where its test reads nothing (`Env::resolve`).
#[derive(Clone, Debug)]
enum RNode {
    Leaf { old: bool, f: FieldEm },
    If { t: R, then: Box<RNode>, els: Box<RNode>, keep: FieldEm },
}

/// How an owed write's record is shown (`landing::owed_texts`).
#[derive(Clone, Debug)]
enum OwedP {
    No,
    Insert { kind: String },
    Delete { key: Vec<(String, R)> },
    Other,
}

#[derive(Clone, Debug)]
enum WP {
    Fixed { site: Option<String>, em: Vec<Em>, fields: Vec<FieldEm>, owed: OwedP },
    Set { site: Option<String>, key: Vec<(String, Vec<Em>, R)>, sets: Vec<(String, RNode)>, if_absent: Option<Vec<FieldEm>>, owed: bool },
    /// An `insert_all` or `replace_all` over a computed list: one insert per item the concrete run
    /// wrote at the site.
    Items { site: Option<String>, kind: String, delete: Option<Vec<Em>>, fields: Vec<ItemF>, owed: bool },
}

#[derive(Clone, Debug)]
enum ItemF {
    /// The item's own value, as the concrete run wrote it.
    Item(String),
    Expr(FieldEm),
}

/// A path's program.
pub struct Prog {
    ops: Vec<Op>,
    calls: Vec<CallFn>,
    /// The selections whose rows a register reads (a copy of the trace's), and the "as read" flag
    /// their first fill had.
    sels: Vec<(SelRef, bool)>,
    /// Each selection's test of a record, where it can be stated over registers.
    tests: Vec<Option<SP>>,
    asked: Vec<Em>,
    claims: Vec<Em>,
    writes: Vec<WP>,
}

// ---------------------------------------------------------------- compiling

struct C<'t> {
    ops: Vec<Op>,
    intern: HashMap<Op, R>,
    calls: Vec<CallFn>,
    call_ix: HashMap<usize, u32>,
    sels: Vec<(SelRef, bool)>,
    tests: Vec<Option<SP>>,
    sel_ix: HashMap<String, u32>,
    /// `Env::fill_sel`'s memory: a selection's slots by its id, and the flag of its first fill.
    memo: HashMap<u32, (Result<Vec<Em>, String>, bool)>,
    ids: &'t HashMap<usize, u32>,
    written: bool,
}

type Res<T> = Result<T, String>;

impl C<'_> {
    fn c(&mut self, op: Op) -> R {
        if let Some(r) = self.intern.get(&op) {
            return *r;
        }
        let r = self.ops.len() as R;
        self.ops.push(op.clone());
        self.intern.insert(op, r);
        r
    }

    fn callfn(&mut self, g: &CallFn) -> u32 {
        let a = g.0 as usize;
        if let Some(i) = self.call_ix.get(&a) {
            return *i;
        }
        let i = self.calls.len() as u32;
        self.calls.push(*g);
        self.call_ix.insert(a, i);
        i
    }

    fn id(&self, s: &SelRef) -> Option<u32> {
        self.ids.get(&(s as *const SelRef as usize)).copied()
    }

    /// The register file's selection for `s` (its rows read through `Env::sel_rows`).
    fn sel_index(&mut self, s: &SelRef) -> u32 {
        let flag = self.id(s).and_then(|id| self.memo.get(&id).map(|m| m.1)).unwrap_or(self.written);
        let key = format!("{}@{}#{flag}", sel_sig(s), s.site);
        if let Some(i) = self.sel_ix.get(&key) {
            return *i;
        }
        let i = self.sels.len() as u32;
        self.sels.push((s.clone(), flag));
        self.tests.push(None);
        self.sel_ix.insert(key, i);
        let old = self.written;
        self.written = flag;
        let t = self.sp(s).ok();
        self.written = old;
        self.tests[i as usize] = t;
        i
    }

    /// The selection's test of a record over registers (`accepts_joined` of the filled selection;
    /// a filled selection has no record keyed by its own, so nothing is joined).
    fn sp(&mut self, s: &SelRef) -> Res<SP> {
        let d = s.depth;
        let mut alts = Vec::new();
        for alt in &s.pred {
            let mut v = Vec::new();
            for l in alt {
                v.push((self.ra(&l.atom, d)?, l.answer));
            }
            alts.push(v);
        }
        let within = match &s.within {
            Some(w) => Some(Box::new(self.sp(w)?)),
            None => None,
        };
        let limit = match &s.limit {
            Some(l) => Some(self.vl(l)?),
            None => None,
        };
        Ok(SP { alts, within, order: s.order.clone(), limit })
    }

    fn ra(&mut self, a: &Atom, d: u32) -> Res<RA> {
        Ok(match a {
            Atom::Cmp { l, op, r } => RA::Cmp(*op, self.rx(l, d)?, self.rx(r, d)?),
            Atom::Truth(e) => RA::Truth(self.rx(e, d)?),
            Atom::Null(e) => RA::Null(self.rx(e, d)?),
            Atom::Variant { e, of } => RA::Variant(self.rx(e, d)?, of.clone()),
            Atom::In { e, list } => RA::In(self.rx(e, d)?, self.rx(list, d)?),
            Atom::Exists { .. } | Atom::NonEmpty(_) => RA::Unknown,
        })
    }

    /// A filled predicate's value for a record: the trace's expression, its outside values as
    /// registers (`vl`), the record's own fields as they are.
    fn rx(&mut self, e: &Expr, d: u32) -> Res<RX> {
        Ok(match e {
            Expr::Field { src: Src::Elem { depth, .. }, field, val } => {
                if *depth == d {
                    RX::Elem(field.clone())
                } else {
                    match val {
                        Some(v) => RX::Reg(self.c(Op::Const(v.clone()))),
                        None => RX::Nothing,
                    }
                }
            }
            Expr::Call { args, val, f, .. } if args.iter().any(has_elem) => {
                let a = args.iter().map(|x| self.rx(x, d)).collect::<Res<Vec<_>>>()?;
                let g = f.as_ref().map(|g| self.callfn(g));
                RX::Call(g, a, val.clone())
            }
            Expr::Bin { op, l, r } => RX::Bin(*op, Box::new(self.rx(l, d)?), Box::new(self.rx(r, d)?)),
            Expr::If { test, then, els } => RX::If(Box::new(self.ra(test, d)?), Box::new(self.rx(then, d)?), Box::new(self.rx(els, d)?)),
            Expr::Field { src: Src::Rec { key, .. }, .. } if key.iter().any(|(_, k)| has_elem(k)) => return Err("a record keyed by the selection's own".into()),
            other => RX::Reg(self.vl(other)?),
        })
    }

    /// `Env::fill_sel`: the selection's slots, filled once per id.
    fn fill_sel(&mut self, s: &SelRef) -> Res<Vec<Em>> {
        let id = self.id(s);
        if let Some(id) = id {
            if let Some((r, _)) = self.memo.get(&id) {
                return r.clone();
            }
        }
        let mut out = Vec::new();
        let r = self.sel_plain(s, true, &mut out).map(|_| out);
        if let Some(id) = id {
            self.memo.insert(id, (r.clone(), self.written));
        }
        r
    }

    /// `map_sel` with the fill (`sel` true: a selection's own record kept, `Env::fill_sel_once`),
    /// then `collect_slots`' `sl`.
    fn sel_plain(&mut self, s: &SelRef, sel: bool, out: &mut Vec<Em>) -> Res<()> {
        for l in s.pred.iter().flatten() {
            self.atom_map(&l.atom, sel, out)?;
        }
        if let Some(l) = &s.limit {
            self.ex(l, sel, out)?;
        }
        if let Some(w) = &s.within {
            self.sel_plain(w, sel, out)?;
        }
        Ok(())
    }

    /// `map_atom` with the fill, then `collect_slots`' `a`.
    fn atom_map(&mut self, a: &Atom, sel: bool, out: &mut Vec<Em>) -> Res<()> {
        match a {
            Atom::Cmp { l, r, .. } => {
                self.ex(l, sel, out)?;
                self.ex(r, sel, out)
            }
            Atom::Truth(e) | Atom::Null(e) | Atom::Variant { e, .. } => self.ex(e, sel, out),
            Atom::In { e, list } => {
                self.ex(e, sel, out)?;
                self.ex(list, sel, out)
            }
            Atom::Exists { key, .. } => {
                for (_, k) in key {
                    self.ex(k, sel, out)?;
                }
                Ok(())
            }
            Atom::NonEmpty(s) => self.sel_plain(s, sel, out),
        }
    }

    /// `Env::fill_atom`, then `collect_slots`' `a`.
    fn fill_atom(&mut self, a: &Atom, out: &mut Vec<Em>) -> Res<()> {
        if let Atom::Cmp { l, r: Expr::Input(n), .. } = a {
            if n == "as read" {
                let old = self.written;
                self.written = true;
                let r = self.ex(l, false, out).and_then(|_| self.vl(l));
                self.written = old;
                out.push(Em::Slot(r?));
                return Ok(());
            }
        }
        if let Atom::NonEmpty(s) = a {
            let em = self.fill_sel(s)?;
            out.extend(em);
            return Ok(());
        }
        self.atom_map(a, false, out)
    }

    /// `map_deep(e, fill_one)` (`sel`: a selection's own record kept), then `collect_slots`' `e`.
    fn ex(&mut self, e: &Expr, sel: bool, out: &mut Vec<Em>) -> Res<()> {
        match e {
            Expr::Field { src: Src::Elem { .. }, val, .. } if sel => {
                if let Some(v) = val {
                    let r = self.c(Op::Const(v.clone()));
                    out.push(Em::Slot(r));
                }
                Ok(())
            }
            Expr::Field { src: Src::Elem { .. }, .. } => Err("a record of a loop over rows".into()),
            Expr::Input(n) if n == "as read" => Ok(()),
            Expr::Input(n) => {
                let r = self.c(Op::Input(n.clone()));
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Field { src: Src::Rec { kind, key }, field, val: None } => {
                for (_, k) in key {
                    self.ex(k, false, out)?;
                }
                let r = self.rec(kind, key, field)?;
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Field { src: Src::Aggregate { sel: s, order }, field, val: None } => {
                // the selection filled (its values found), then its rows
                let em = self.fill_sel(s)?;
                if order.is_some() || s.is_ordered_or_limited() {
                    // Ordered or limited pick keeps `Src::Aggregate`: selection slots stay slots,
                    // followed by the picked field's value.
                    out.extend(em);
                    let si = self.sel_index(s);
                    let r = self.c(Op::Pick { sel: si, order: order.clone(), field: field.clone() });
                    out.push(Em::Slot(r));
                    return Ok(());
                }
                out.extend(em.into_iter().map(|x| match x {
                    Em::Slot(r) => Em::Check(r),
                    o => o,
                }));
                let si = self.sel_index(s);
                let info = kind_info(&s.kind).ok_or("a kind")?;
                for k in info.key {
                    let r = self.c(Op::Pick { sel: si, order: order.clone(), field: k.to_string() });
                    out.push(Em::Slot(r));
                }
                let r = self.c(Op::Pick { sel: si, order: order.clone(), field: field.clone() });
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Agg { sel: s, op, field, val: None } => {
                let em = self.fill_sel(s)?;
                out.extend(em);
                let si = self.sel_index(s);
                let r = self.c(Op::Agg { sel: si, op: *op, field: field.clone() });
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Call { args, val, .. } if args.iter().any(has_elem) => {
                for a in args {
                    self.ex(a, true, out)?;
                }
                if let Some(v) = val {
                    let r = self.c(Op::Const(v.clone()));
                    out.push(Em::Slot(r));
                }
                Ok(())
            }
            Expr::Call { name, args, val: None, f: None } if name == "len" && args.len() == 1 => {
                let mut chk = Vec::new();
                self.ex(&args[0], false, &mut chk)?;
                out.extend(chk.into_iter().map(|x| match x {
                    Em::Slot(r) => Em::Check(r),
                    o => o,
                }));
                let v = self.vl(&args[0])?;
                let r = self.c(Op::Len(v));
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Call { name, args, val: None, f } => {
                for a in args {
                    self.ex(a, false, out)?;
                }
                let op = match f {
                    Some(g) => {
                        let vs = args.iter().map(|a| self.vl(a)).collect::<Res<Vec<R>>>()?;
                        Op::Call { f: self.callfn(g), args: vs }
                    }
                    None => Op::Named(name.clone(), self.written),
                };
                let r = self.c(op);
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Lit(v) => {
                let r = self.c(Op::Const(v.clone()));
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Bin { l, r, .. } => {
                self.ex(l, sel, out)?;
                self.ex(r, sel, out)
            }
            Expr::If { test, then, els } => {
                self.atom_map(test, sel, out)?;
                self.ex(then, sel, out)?;
                self.ex(els, sel, out)
            }
            Expr::Old => Ok(()),
            Expr::Call { args, val: Some(v), .. } => {
                for a in args {
                    self.ex(a, sel, out)?;
                }
                let r = self.c(Op::Const(v.clone()));
                out.push(Em::Slot(r));
                Ok(())
            }
            Expr::Field { .. } | Expr::Agg { .. } => Err("a value the trace already gives".into()),
        }
    }

    fn rec(&mut self, kind: &str, key: &[(String, Expr)], field: &str) -> Res<R> {
        let info = kind_info(kind).ok_or("a kind")?;
        let mut ks = Vec::with_capacity(key.len());
        for (c, k) in key {
            ks.push((c.clone(), self.ev(k)?));
        }
        Ok(self.c(Op::Rec { kind: info.name, key: ks, field: field.to_string() }))
    }

    /// `f2::eval` of the filled expression (a key's value).
    fn ev(&mut self, e: &Expr) -> Res<R> {
        match e {
            Expr::Lit(v) => Ok(self.c(Op::Const(v.clone()))),
            Expr::Input(n) if n != "as read" => Ok(self.c(Op::Input(n.clone()))),
            Expr::Field { src: Src::Rec { kind, key }, field, val: None } => self.rec(kind, key, field),
            Expr::Field { src: Src::Aggregate { sel: s, order }, field, val: None } => {
                let si = self.sel_index(s);
                if order.is_some() || s.is_ordered_or_limited() {
                    return Ok(self.c(Op::Pick { sel: si, order: order.clone(), field: field.clone() }));
                }
                let info = kind_info(&s.kind).ok_or("a kind")?;
                let mut ks = Vec::new();
                for k in info.key {
                    ks.push((k.to_string(), self.c(Op::Pick { sel: si, order: order.clone(), field: k.to_string() })));
                }
                Ok(self.c(Op::Rec { kind: info.name, key: ks, field: field.clone() }))
            }
            Expr::Bin { op, l, r } => {
                let (l, r) = (self.ev(l)?, self.ev(r)?);
                Ok(self.c(Op::Bin(*op, l, r)))
            }
            Expr::Call { args, f: Some(g), .. } if !args.iter().any(has_elem) => {
                let vs = args.iter().map(|a| self.ev(a)).collect::<Res<Vec<R>>>()?;
                let f = self.callfn(g);
                Ok(self.c(Op::Call { f, args: vs }))
            }
            _ => Err("a key the program does not evaluate".into()),
        }
    }

    /// The filled expression's `val()`.
    fn vl(&mut self, e: &Expr) -> Res<R> {
        Ok(match e {
            Expr::Lit(v) => self.c(Op::Const(v.clone())),
            Expr::Input(n) if n == "as read" => self.c(Op::Nothing),
            Expr::Input(n) => self.c(Op::Input(n.clone())),
            Expr::Field { src: Src::Elem { .. }, val, .. } => self.c(val.clone().map(Op::Const).unwrap_or(Op::Nothing)),
            Expr::Field { src: Src::Rec { kind, key }, field, val: None } => self.rec(kind, key, field)?,
            Expr::Field { src: Src::Aggregate { sel: s, order }, field, val: None } => {
                let si = self.sel_index(s);
                self.c(Op::Pick { sel: si, order: order.clone(), field: field.clone() })
            }
            Expr::Agg { sel: s, op, field, val: None } => {
                let si = self.sel_index(s);
                self.c(Op::Agg { sel: si, op: *op, field: field.clone() })
            }
            Expr::Call { args, val, .. } if args.iter().any(has_elem) => self.c(val.clone().map(Op::Const).unwrap_or(Op::Nothing)),
            Expr::Call { name, args, val: None, f: None } if name == "len" && args.len() == 1 => {
                let v = self.vl(&args[0])?;
                self.c(Op::Len(v))
            }
            Expr::Call { name, args, val: None, f } => match f {
                Some(g) => {
                    let vs = args.iter().map(|a| self.vl(a)).collect::<Res<Vec<R>>>()?;
                    let f = self.callfn(g);
                    self.c(Op::Call { f, args: vs })
                }
                None => self.c(Op::Named(name.clone(), self.written)),
            },
            Expr::Call { val: Some(v), .. } => self.c(Op::Const(v.clone())),
            Expr::Bin { op, l, r } => {
                let (l, r) = (self.vl(l)?, self.vl(r)?);
                self.c(Op::Bin(*op, l, r))
            }
            Expr::If { test, then, els } => {
                let t = self.ask(test)?;
                let (a, b) = (self.vl(then)?, self.vl(els)?);
                self.c(Op::If(t, a, b))
            }
            Expr::Old => self.c(Op::Nothing),
            Expr::Field { .. } | Expr::Agg { .. } => return Err("a value the trace already gives".into()),
        })
    }

    /// `Atom::eval` of the filled question.
    fn ask(&mut self, a: &Atom) -> Res<R> {
        let x = match a {
            Atom::Cmp { l, op, r } => A::Cmp(*op, self.vl(l)?, self.vl(r)?),
            Atom::Truth(e) => A::Truth(self.vl(e)?),
            Atom::Null(e) => A::Null(self.vl(e)?),
            Atom::Variant { e, of } => A::Variant(self.vl(e)?, of.clone()),
            Atom::In { e, list } => A::In(self.vl(e)?, self.vl(list)?),
            Atom::Exists { .. } | Atom::NonEmpty(_) => A::Unknown,
        };
        Ok(self.c(Op::Ask(x)))
    }

    /// `fs` of `fill_write`, and its slots in `collect_slots`.
    fn field(&mut self, name: &str, e: &Expr) -> Res<FieldEm> {
        let mut em = Vec::new();
        self.ex(e, false, &mut em)?;
        let val = self.vl(e)?;
        let oper = match crate::landing::old_operand(e) {
            Some(r) => Some(self.vl(r)?),
            None => None,
        };
        Ok(FieldEm { name: name.to_string(), val, slot: !e.mentions_old(), oper, em })
    }

    /// `Env::resolve`, each branch filled.
    fn rnode(&mut self, name: &str, e: &Expr) -> Res<RNode> {
        if let Expr::If { test, then, els } = e {
            if test.exprs().iter().all(|x| !has_leaf(x)) {
                if matches!(**test, Atom::NonEmpty(_) | Atom::Exists { .. }) || test.exprs().iter().any(|x| has_if(x)) {
                    return Err("a set's test the program does not resolve".into());
                }
                let t = self.ask(test)?;
                let then = Box::new(self.rnode(name, then)?);
                let els = Box::new(self.rnode(name, els)?);
                let keep = self.field(name, e)?;
                return Ok(RNode::If { t, then, els, keep });
            }
        }
        Ok(RNode::Leaf { old: *e == Expr::Old, f: self.field(name, e)? })
    }
}

fn has_if(e: &Expr) -> bool {
    match e {
        Expr::If { .. } => true,
        Expr::Bin { l, r, .. } => has_if(l) || has_if(r),
        Expr::Call { args, .. } => args.iter().any(has_if),
        _ => false,
    }
}

impl Prog {
    /// Compile a path (`landing::fill_path`'s order: questions, claims, writes). `Err`: a construct
    /// the program does not mirror (the path keeps the fill).
    pub fn compile(p: &PathModel, ids: &HashMap<usize, u32>, dep: &mithaq_planner::Deployment) -> Result<Prog, String> {
        let mut c = C { ops: Vec::new(), intern: HashMap::new(), calls: Vec::new(), call_ix: HashMap::new(), sels: Vec::new(), tests: Vec::new(), sel_ix: HashMap::new(), memo: HashMap::new(), ids, written: false };
        let mut asked = Vec::new();
        for a in &p.asked {
            c.fill_atom(&a.atom, &mut asked)?;
        }
        let mut claims = Vec::new();
        for cl in &p.locks {
            for (_, e) in &cl.key {
                c.ex(e, false, &mut claims)?;
            }
        }
        let Outcome::Done { writes } = &p.outcome else { return Err("a path that writes nothing".into()) };
        let primary = crate::cx::primary_arena(dep);
        let mut wps = Vec::new();
        for w in writes {
            let owed = dep.arena_of(w.write.kind()) != primary || matches!(w.step, Step::Outbox { .. } | Step::Before);
            let item_fields = |c: &mut C, fields: &[(String, Expr)]| -> Res<Vec<ItemF>> { fields.iter().map(|(n, e)| if has_item(e) { Ok(ItemF::Item(n.clone())) } else { c.field(n, e).map(ItemF::Expr) }).collect() };
            wps.push(match &w.write {
                Write::ReplaceAll { sel, kind, over: Over::List(_), fields } => {
                    let d = c.fill_sel(sel)?;
                    let fields = item_fields(&mut c, fields)?;
                    WP::Items { site: w.site.clone(), kind: kind.clone(), delete: Some(d), fields, owed }
                }
                Write::InsertAll { kind, over: Over::List(_), fields } => {
                    let fields = item_fields(&mut c, fields)?;
                    WP::Items { site: w.site.clone(), kind: kind.clone(), delete: None, fields, owed }
                }
                Write::Insert { kind, fields, .. } => {
                    let fs = fields.iter().map(|(n, e)| c.field(n, e)).collect::<Res<Vec<_>>>()?;
                    WP::Fixed { site: w.site.clone(), em: vec![], fields: fs, owed: if owed { OwedP::Insert { kind: kind.clone() } } else { OwedP::No } }
                }
                Write::Message { fields, .. } => {
                    let fs = fields.iter().map(|(n, e)| c.field(n, e)).collect::<Res<Vec<_>>>()?;
                    WP::Fixed { site: w.site.clone(), em: vec![], fields: fs, owed: if owed { OwedP::Other } else { OwedP::No } }
                }
                Write::Set { key, sets, if_absent, .. } => {
                    // `resolve` comes first (its tests filled), then the key, the sets, the record
                    let rn = sets.iter().map(|(n, e)| c.rnode(n, e).map(|r| (n.clone(), r))).collect::<Res<Vec<_>>>()?;
                    let mut ks = Vec::new();
                    for (n, e) in key {
                        let mut em = Vec::new();
                        c.ex(e, false, &mut em)?;
                        ks.push((n.clone(), em, c.vl(e)?));
                    }
                    let ia = match if_absent {
                        Some(r) => Some(r.iter().map(|(n, e)| c.field(n, e)).collect::<Res<Vec<_>>>()?),
                        None => None,
                    };
                    WP::Set { site: w.site.clone(), key: ks, sets: rn, if_absent: ia, owed }
                }
                Write::Delete { key, .. } => {
                    let mut em = Vec::new();
                    let mut kv = Vec::new();
                    for (n, e) in key {
                        c.ex(e, false, &mut em)?;
                        kv.push((n.clone(), c.vl(e)?));
                    }
                    WP::Fixed { site: w.site.clone(), em, fields: vec![], owed: if owed { OwedP::Delete { key: kv } } else { OwedP::No } }
                }
                // a take: its pool's key values, then the taken record's fields
                Write::Take { among, fields, .. } => {
                    let mut em = Vec::new();
                    for (_, e) in among {
                        c.ex(e, false, &mut em)?;
                    }
                    let fs = fields.iter().map(|(n, e)| c.field(n, e)).collect::<Res<Vec<_>>>()?;
                    WP::Fixed { site: w.site.clone(), em, fields: fs, owed: if owed { OwedP::Other } else { OwedP::No } }
                }
                Write::DeleteWhere { sel } => {
                    let em = c.fill_sel(sel)?;
                    WP::Fixed { site: w.site.clone(), em, fields: vec![], owed: if owed { OwedP::Other } else { OwedP::No } }
                }
                other => return Err(format!("a {} ({})", other.op(), w.at)),
            });
        }
        Ok(Prog { ops: c.ops, calls: c.calls, sels: c.sels, tests: c.tests, asked, claims, writes: wps })
    }
}

// ---------------------------------------------------------------- running

/// A request's slots, as registers (the compiled landing's values, `landing::SlotSrc`).
pub struct PSlots {
    vals: Vec<Option<Value>>,
    pub idx: Vec<R>,
    lists: Vec<Option<u32>>,
    /// What the request's structure decided beyond its slots (a set's field kept or not, an item
    /// count): part of the key.
    shape: Vec<u32>,
    pub owed: Vec<String>,
}

impl SlotSrc for PSlots {
    fn n(&self) -> usize {
        self.idx.len()
    }
    fn scalar(&self, i: usize) -> &Value {
        self.vals[self.idx[i] as usize].as_ref().expect("a slot holds a value")
    }
    fn list_len(&self, i: usize) -> Option<usize> {
        self.lists[i].map(|n| n as usize)
    }
}

impl PSlots {
    /// The slots' values (`Slots::vals`), for the check against the model.
    pub fn values(&self) -> Vec<Value> {
        (0..self.idx.len()).map(|i| self.scalar(i).clone()).collect()
    }

    /// `Slots::key` over the slots, from the distinct registers they name; then the shape.
    pub fn key(&self) -> Vec<u32> {
        let mut seen = vec![false; self.vals.len()];
        let mut regs: Vec<R> = Vec::new();
        for &r in &self.idx {
            if !seen[r as usize] {
                seen[r as usize] = true;
                regs.push(r);
            }
        }
        let tags: Vec<Tag> = regs.iter().map(|r| crate::landing::tag(self.vals[*r as usize].as_ref().unwrap_or(&Value::Null))).collect();
        let mut order: Vec<usize> = (0..regs.len()).collect();
        let val = |i: usize| self.vals[regs[i] as usize].as_ref();
        let cmp = |a: &usize, b: &usize| {
            tags[*a].cmp(&tags[*b]).then_with(|| match (val(*a), val(*b)) {
                (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
                (Some(Value::Text(x)), Some(Value::Text(y))) => x.cmp(y),
                _ => std::cmp::Ordering::Equal,
            })
        };
        order.sort_by(cmp);
        let mut class: Vec<(Tag, u32)> = vec![(Tag::Null, 0); self.vals.len()];
        let mut rank = 0u32;
        for (k, &i) in order.iter().enumerate() {
            if k > 0 {
                let j = order[k - 1];
                if tags[j] != tags[i] {
                    rank = 0;
                } else if cmp(&j, &i) != std::cmp::Ordering::Equal {
                    rank += 1;
                }
            }
            class[regs[i] as usize] = (tags[i], rank);
        }
        let mut key = Vec::with_capacity(self.idx.len() * 2 + self.shape.len() + 1);
        for &r in &self.idx {
            let (t, rk) = class[r as usize];
            key.push(match t {
                Tag::Label(i) => 100 + i,
                t => crate::landing::tag_no(t),
            });
            key.push(rk);
        }
        key.push(u32::MAX);
        key.extend(&self.shape);
        key
    }
}

struct Ev<'a, 'e> {
    p: &'a Prog,
    env: &'a Env<'e>,
    vals: Vec<Option<Value>>,
    done: Vec<bool>,
    rows: HashMap<u32, Option<Vec<RecVals>>>,
    first: HashMap<(u32, Option<(String, bool)>), Option<RecVals>>,
    expanded: HashMap<R, Vec<(R, Option<u32>)>>,
    out: PSlots,
}

fn yes(b: bool) -> usize {
    if b { 0 } else { 1 }
}

/// `Atom::eval`'s arms, on values.
fn eval_cmp(op: CmpOp, l: &Value, r: &Value) -> Option<usize> {
    let ord = match (l, r) {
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

fn eval_truth(v: &Value) -> Option<usize> {
    Some(yes(v.as_bool()?))
}

fn eval_variant(v: &Value, of: &[String]) -> Option<usize> {
    match v {
        Value::Text(t) => of.iter().position(|x| x == t),
        _ => None,
    }
}

fn eval_in(e: &Value, l: &Value) -> Option<usize> {
    match l {
        Value::List(items) => Some(yes(items.contains(e))),
        _ => None,
    }
}

impl Ev<'_, '_> {
    fn get(&mut self, r: R) -> Option<Value> {
        self.force(r);
        self.vals[r as usize].clone()
    }

    fn force(&mut self, r: R) {
        let i = r as usize;
        if self.done[i] {
            return;
        }
        let p = self.p;
        let v = match &p.ops[i] {
            Op::Nothing => None,
            Op::Const(v) => Some(v.clone()),
            Op::Input(n) => self.env.ins.get(n),
            Op::Named(n, written) => {
                let mut vs = self.env.named.iter().filter(|(x, _)| x == n).map(|(_, v)| v);
                match vs.next() {
                    None => None,
                    Some(first) => {
                        let mut last = first;
                        let mut same = true;
                        for v in vs {
                            same &= v == first;
                            last = v;
                        }
                        Some(if same || !written { first.clone() } else { last.clone() })
                    }
                }
            }
            Op::Rec { kind, key, field } => (|| {
                let info = kind_info(kind)?;
                let mut kv = Vec::with_capacity(info.key.len());
                for c in info.key {
                    let r = key.iter().find(|(f, _)| f == c)?.1;
                    kv.push(self.get(r)?);
                }
                let rec = self.env.snap.recs.get(&(info.name, kv))?.as_ref()?;
                Some(rec.get(field.as_str()).cloned().unwrap_or(Value::Null))
            })(),
            Op::Pick { sel, order, field } => self.first(*sel, order).map(|r| r.get(field.as_str()).cloned().unwrap_or(Value::Null)),
            Op::Agg { sel, op, field } => (|| {
                let s = &p.sels[*sel as usize].0;
                if let Some(v) = crate::fast::figure(s, *op, field.as_deref(), self.env.snap) {
                    return Some(v);
                }
                if field.as_deref().is_some_and(|f| mithaq::inspect::fig(f).is_some()) {
                    return None;
                }
                let rows = self.rows(*sel)?;
                let info = kind_info(&s.kind)?;
                let nums = || rows.iter().filter_map(|r| field.as_deref().and_then(|c| r.get(c)).and_then(|v| v.as_int()));
                Some(match op {
                    AggOp::Count => Value::Int(rows.len() as i64),
                    AggOp::Sum => Value::Int(nums().sum()),
                    AggOp::Max => nums().max().map(Value::Int).unwrap_or(Value::Null),
                    AggOp::Min => nums().min().map(Value::Int).unwrap_or(Value::Null),
                    AggOp::Records => crate::landing::rows_value(info, &rows),
                    AggOp::Keys => crate::landing::keys_value(info, &rows),
                })
            })(),
            Op::Call { f, args } => (|| {
                let mut vs = Vec::with_capacity(args.len());
                for a in args {
                    vs.push(self.get(*a)?);
                }
                Some((p.calls[*f as usize].0)(&vs))
            })(),
            Op::Len(a) => match self.get(*a) {
                Some(Value::List(items)) => Some(Value::Int(items.len() as i64)),
                _ => None,
            },
            Op::Bin(op, a, b) => match (self.get(*a), self.get(*b)) {
                (Some(x), Some(y)) => mithaq::inspect::bin_val(*op, x, y),
                _ => None,
            },
            Op::Ask(a) => self.ask(a).map(|x| Value::Int(x as i64)),
            Op::If(t, a, b) => match self.get(*t) {
                Some(Value::Int(0)) => self.get(*a),
                Some(_) => self.get(*b),
                None => None,
            },
        };
        self.vals[i] = v;
        self.done[i] = true;
    }

    /// `Atom::eval` over the values (a missing value answers nothing).
    fn ask(&mut self, a: &A) -> Option<usize> {
        match a {
            A::Cmp(op, l, r) => {
                let (l, r) = (self.get(*l)?, self.get(*r)?);
                eval_cmp(*op, &l, &r)
            }
            A::Truth(e) => eval_truth(&self.get(*e)?),
            A::Null(e) => Some(yes(self.get(*e)? == Value::Null)),
            A::Variant(e, of) => eval_variant(&self.get(*e)?, of),
            A::In(e, l) => {
                let (e, l) = (self.get(*e)?, self.get(*l)?);
                eval_in(&e, &l)
            }
            A::Unknown => None,
        }
    }

    fn rows(&mut self, sel: u32) -> Option<Vec<RecVals>> {
        if let Some(r) = self.rows.get(&sel) {
            return r.clone();
        }
        let p = self.p;
        // its site's rows, tested here (no selection fetched by its signature: `rows_of` reads
        // those first, and only the fill names them)
        let s = &p.sels[sel as usize].0;
        // (a signature begins with its kind: `sel_sig`)
        let none_of_its_kind = || self.env.snap.sels.keys().all(|k| !(k.starts_with(s.kind.as_str()) && k.as_bytes().get(s.kind.len()) == Some(&b'|')));
        if let (Some(sp), true) = (&p.tests[sel as usize], none_of_its_kind()) {
            let t0 = std::time::Instant::now();
            let base = s.site.split('+').next().unwrap_or(&s.site);
            let r = self.env.snap.sites.get(base).map(|(rows, _)| self.select(sp, rows));
            ROWS_NS.with(|c| c.set(c.get() + t0.elapsed().as_nanos() as u64));
            self.rows.insert(sel, r.clone());
            return r;
        }
        let (s, flag) = &self.p.sels[sel as usize];
        self.env.written.set(*flag);
        let t0 = std::time::Instant::now();
        let r = self.env.sel_rows(s).map(|(_, rows)| rows);
        ROWS_NS.with(|c| c.set(c.get() + t0.elapsed().as_nanos() as u64));
        self.env.written.set(false);
        self.rows.insert(sel, r.clone());
        r
    }

    /// `Memory::select`: drawn from `within`'s records, tested, ordered, limited.
    fn select(&mut self, sp: &SP, from: &[RecVals]) -> Vec<RecVals> {
        let pool: Vec<RecVals> = match &sp.within {
            Some(w) => self.select(w, from),
            None => from.to_vec(),
        };
        let mut rows: Vec<RecVals> = pool.into_iter().filter(|r| sp.alts.iter().any(|alt| alt.iter().all(|(a, ans)| self.ra(a, r) == Some(*ans)))).collect();
        for (f, desc) in sp.order.iter().rev() {
            rows.sort_by(|a, b| {
                let o = match (a.get(f), b.get(f)) {
                    (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
                    (x, y) => format!("{x:?}").cmp(&format!("{y:?}")),
                };
                if *desc { o.reverse() } else { o }
            });
        }
        if let Some(n) = sp.limit.and_then(|l| self.get(l)).and_then(|v| v.as_int()) {
            rows.truncate(n.max(0) as usize);
        }
        rows
    }

    fn rx(&mut self, x: &RX, row: &RecVals) -> Option<Value> {
        match x {
            RX::Nothing => None,
            RX::Reg(r) => self.get(*r),
            RX::Elem(f) => Some(row.get(f.as_str()).cloned().unwrap_or(Value::Null)),
            RX::Bin(op, a, b) => match (self.rx(a, row), self.rx(b, row)) {
                (Some(a), Some(b)) => mithaq::inspect::bin_val(*op, a, b),
                _ => None,
            },
            RX::Call(g, args, val) => {
                if val.is_some() {
                    return val.clone();
                }
                let g = (*g)?;
                let mut vs = Vec::with_capacity(args.len());
                for a in args {
                    vs.push(self.rx(a, row)?);
                }
                Some((self.p.calls[g as usize].0)(&vs))
            }
            RX::If(t, a, b) => match self.ra(t, row) {
                Some(0) => self.rx(a, row),
                Some(_) => self.rx(b, row),
                None => None,
            },
        }
    }

    fn ra(&mut self, a: &RA, row: &RecVals) -> Option<usize> {
        match a {
            RA::Cmp(op, l, r) => {
                let (l, r) = (self.rx(l, row)?, self.rx(r, row)?);
                eval_cmp(*op, &l, &r)
            }
            RA::Truth(e) => eval_truth(&self.rx(e, row)?),
            RA::Null(e) => Some(yes(self.rx(e, row)? == Value::Null)),
            RA::Variant(e, of) => eval_variant(&self.rx(e, row)?, of),
            RA::In(e, l) => {
                let (e, l) = (self.rx(e, row)?, self.rx(l, row)?);
                eval_in(&e, &l)
            }
            RA::Unknown => None,
        }
    }

    fn first(&mut self, sel: u32, order: &Option<(String, bool)>) -> Option<RecVals> {
        let k = (sel, order.clone());
        if let Some(r) = self.first.get(&k) {
            return r.clone();
        }
        let kind = self.p.sels[sel as usize].0.kind.clone();
        let r = self.rows(sel).and_then(|rows| crate::landing::picked(&kind, &rows, order));
        self.first.insert(k, r.clone());
        r
    }

    fn fresh(&mut self, v: Value) -> R {
        self.vals.push(Some(v));
        self.done.push(true);
        (self.vals.len() - 1) as R
    }

    /// Push register `r`'s value as slots (a list: its length, then its items).
    fn push(&mut self, r: R) {
        if !matches!(self.vals[r as usize], Some(Value::List(_))) {
            self.out.idx.push(r);
            self.out.lists.push(None);
            return;
        }
        if let Some(e) = self.expanded.get(&r) {
            for (x, l) in e.clone() {
                self.out.idx.push(x);
                self.out.lists.push(l);
            }
            return;
        }
        let v = self.vals[r as usize].clone();
        let mut seq = Vec::new();
        match v {
            Some(Value::List(items)) => self.expand(&Value::List(items), &mut seq),
            _ => seq.push((r, None)),
        }
        for (x, l) in &seq {
            self.out.idx.push(*x);
            self.out.lists.push(*l);
        }
        self.expanded.insert(r, seq);
    }

    fn expand(&mut self, v: &Value, seq: &mut Vec<(R, Option<u32>)>) {
        match v {
            Value::List(items) => {
                let m = self.fresh(Value::Int(-(items.len() as i64) - 1));
                seq.push((m, Some(items.len() as u32)));
                for i in items {
                    self.expand(i, seq);
                }
            }
            x => {
                let r = self.fresh(x.clone());
                seq.push((r, None));
            }
        }
    }

    fn emit(&mut self, em: &[Em]) -> bool {
        for e in em {
            match *e {
                Em::Slot(r) => {
                    self.force(r);
                    if self.vals[r as usize].is_none() {
                        return false;
                    }
                    self.push(r);
                }
                Em::Check(r) => {
                    self.force(r);
                    if self.vals[r as usize].is_none() {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// A written field's slots; its value for the owed text.
    fn field(&mut self, f: &FieldEm) -> Option<Option<Value>> {
        self.force(f.val);
        let wv = self.vals[f.val as usize].clone();
        if f.slot && wv.is_some() {
            self.push(f.val);
        }
        if let Some(o) = f.oper {
            self.force(o);
            if self.vals[o as usize].is_some() {
                self.push(o);
            }
        }
        self.emit(&f.em).then_some(wv)
    }

    fn resolve<'n>(&mut self, n: &'n RNode) -> &'n RNode {
        match n {
            RNode::Leaf { .. } => n,
            RNode::If { t, then, els, .. } => {
                let pick = self.get(*t);
                match pick {
                    Some(Value::Int(0)) => {
                        self.out.shape.push(0);
                        self.resolve(then)
                    }
                    Some(_) => {
                        self.out.shape.push(1);
                        self.resolve(els)
                    }
                    None => {
                        self.out.shape.push(2);
                        n
                    }
                }
            }
        }
    }
}

impl Prog {
    /// The program written out: its registers, then its slots by register (a run of one register
    /// as `rN×k`), each write's.
    pub fn show(&self) -> String {
        let mut out = String::new();
        for (i, op) in self.ops.iter().enumerate() {
            let t = match op {
                Op::Rec { kind, key, field } => format!("{kind}.{field} by key {}", key.iter().map(|(c, r)| format!("{c}=r{r}")).collect::<Vec<_>>().join(", ")),
                Op::Pick { sel, order, field } => format!("first of selection s{sel}{} .{field}", order.as_ref().map(|(c, d)| format!(" by {c}{}", if *d { " desc" } else { "" })).unwrap_or_default()),
                Op::Agg { sel, op, field } => format!("{op:?}{} of selection s{sel}", field.as_ref().map(|f| format!("({f})")).unwrap_or_default()),
                Op::Call { f, args } => format!("hatch#{f}({})", args.iter().map(|r| format!("r{r}")).collect::<Vec<_>>().join(", ")),
                Op::Const(v) => format!("{v:?}").chars().take(60).collect(),
                o => format!("{o:?}").chars().take(100).collect(),
            };
            out += &format!("  r{i} = {t}\n");
        }
        for (i, (s, _)) in self.sels.iter().enumerate() {
            out += &format!("  s{i} = {} at {}{}\n", s.kind, s.site, if self.tests[i].is_some() { " (tested over its site's rows)" } else { "" });
        }
        let runs = |em: &[Em]| -> String {
            let mut v: Vec<(String, usize)> = Vec::new();
            for e in em {
                let t = match e {
                    Em::Slot(r) => format!("r{r}"),
                    Em::Check(r) => format!("?r{r}"),
                };
                match v.last_mut() {
                    Some((x, n)) if *x == t => *n += 1,
                    _ => v.push((t, 1)),
                }
            }
            v.iter().map(|(t, n)| if *n > 1 { format!("{t}×{n}") } else { t.clone() }).collect::<Vec<_>>().join(" ")
        };
        out += &format!("  questions' slots ({}): {}\n", self.asked.len(), runs(&self.asked).chars().take(600).collect::<String>());
        for w in &self.writes {
            out += &match w {
                WP::Fixed { site, em, fields, .. } => format!("  write {}: {} | fields {}\n", site.clone().unwrap_or_default(), runs(em), fields.iter().map(|f| format!("{}=r{}{} {}", f.name, f.val, if f.slot { "" } else { "(no slot)" }, runs(&f.em))).collect::<Vec<_>>().join("; ")),
                WP::Set { site, sets, .. } => format!("  set {}: {} fields\n", site.clone().unwrap_or_default(), sets.len()),
                WP::Items { site, kind, delete, .. } => format!("  {} {kind} per item {}\n", if delete.is_some() { "replace_all" } else { "insert_all" }, site.clone().unwrap_or_default()),
            };
        }
        out
    }

    pub fn n_ops(&self) -> usize {
        self.ops.len()
    }
    pub fn n_sels(&self) -> usize {
        self.sels.len()
    }

    /// Run over a request: its slots, or `None` where the fill fails (the path's fill then
    /// gives the reason).
    pub fn run(&self, env: &Env, concrete: &[W]) -> Option<PSlots> {
        let n = self.ops.len();
        let mut ev = Ev { p: self, env, vals: vec![None; n], done: vec![false; n], rows: HashMap::new(), first: HashMap::new(), expanded: HashMap::new(), out: PSlots { vals: vec![], idx: Vec::with_capacity(1024), lists: Vec::with_capacity(1024), shape: vec![], owed: vec![] } };
        if !ev.emit(&self.asked) || !ev.emit(&self.claims) {
            return None;
        }
        let mut cur = 0usize;
        let mut sites: Vec<&Option<String>> = Vec::new();
        let same_site = |i: usize, s: &Option<String>| concrete.get(i).is_some_and(|c| c.site == *s);
        let text = |v: &[(String, Value)]| crate::landing::vals_text(v);
        for w in &self.writes {
            match w {
                WP::Fixed { site, em, fields, owed } => {
                    if !ev.emit(em) {
                        return None;
                    }
                    let mut fv = Vec::new();
                    for f in fields {
                        let v = ev.field(f)?;
                        if let Some(v) = v {
                            fv.push((f.name.clone(), v));
                        }
                    }
                    match owed {
                        OwedP::No => {}
                        OwedP::Insert { kind } => {
                            let key: Vec<(String, Value)> = kind_info(kind).map(|i| fv.iter().filter(|(f, _)| i.key.contains(&f.as_str())).cloned().collect()).unwrap_or_default();
                            ev.out.owed.push(text(&key));
                            ev.out.owed.push(text(&fv));
                        }
                        OwedP::Delete { key } => {
                            let mut kv = Vec::new();
                            for (k, r) in key {
                                if let Some(v) = ev.get(*r) {
                                    kv.push((k.clone(), v));
                                }
                            }
                            ev.out.owed.push(text(&kv));
                            ev.out.owed.push(text(&[]));
                        }
                        OwedP::Other => {
                            ev.out.owed.push(text(&[]));
                            ev.out.owed.push(text(&[]));
                        }
                    }
                    cur += 1;
                    sites.push(site);
                }
                WP::Set { site, key, sets, if_absent, owed } => {
                    let mut kept: Vec<&RNode> = Vec::new();
                    for (_, rn) in sets {
                        let r = ev.resolve(rn);
                        if !matches!(r, RNode::Leaf { old: true, .. }) {
                            kept.push(r);
                        }
                    }
                    if kept.is_empty() && if_absent.is_none() {
                        ev.out.shape.push(9);
                        continue;
                    }
                    ev.out.shape.push(8);
                    let mut kv = Vec::new();
                    for (k, em, r) in key {
                        if !ev.emit(em) {
                            return None;
                        }
                        if *owed {
                            if let Some(v) = ev.get(*r) {
                                kv.push((k.clone(), v));
                            }
                        }
                    }
                    let mut sv = Vec::new();
                    for rn in kept {
                        let f = match rn {
                            RNode::Leaf { f, .. } => f,
                            RNode::If { keep, .. } => keep,
                        };
                        if let Some(v) = ev.field(f)? {
                            sv.push((f.name.clone(), v));
                        }
                    }
                    if let Some(ia) = if_absent {
                        for f in ia {
                            ev.field(f)?;
                        }
                    }
                    if *owed {
                        ev.out.owed.push(text(&kv));
                        ev.out.owed.push(text(&sv));
                    }
                    cur += 1;
                    sites.push(site);
                }
                WP::Items { site, kind, delete, fields, owed } => {
                    if let Some(d) = delete {
                        if !ev.emit(d) {
                            return None;
                        }
                        sites.push(site);
                        if *owed {
                            ev.out.owed.push(text(&[]));
                            ev.out.owed.push(text(&[]));
                        }
                        if same_site(cur, site) && matches!(concrete[cur].write, Write::DeleteWhere { .. }) {
                            cur += 1;
                        }
                    }
                    let mut count = 0;
                    while same_site(cur, site) && matches!(&concrete[cur].write, Write::Insert { kind: k, .. } if k == kind) {
                        let Write::Insert { fields: cf, .. } = &concrete[cur].write else { unreachable!() };
                        let mut fv = Vec::new();
                        for f in fields {
                            match f {
                                ItemF::Item(n) => {
                                    // the concrete run's value: a literal (its own slot, then itself)
                                    let Expr::Lit(v) = &cf.iter().find(|(c, _)| c == n)?.1 else { return None };
                                    let r = ev.fresh(v.clone());
                                    ev.push(r);
                                    ev.push(r);
                                    fv.push((n.clone(), v.clone()));
                                }
                                ItemF::Expr(f) => {
                                    if let Some(v) = ev.field(f)? {
                                        fv.push((f.name.clone(), v));
                                    }
                                }
                            }
                        }
                        if *owed {
                            let key: Vec<(String, Value)> = kind_info(kind).map(|i| fv.iter().filter(|(f, _)| i.key.contains(&f.as_str())).cloned().collect()).unwrap_or_default();
                            ev.out.owed.push(text(&key));
                            ev.out.owed.push(text(&fv));
                        }
                        cur += 1;
                        count += 1;
                        sites.push(site);
                    }
                    ev.out.shape.push(count);
                }
            }
        }
        // the path's writes, as many as the concrete run's at each site
        let theirs = concrete.iter().filter(|w| !matches!(w.write, Write::Each { .. })).map(|w| &w.site);
        if !sites.iter().copied().eq(theirs) {
            return None;
        }
        let mut out = ev.out;
        out.vals = ev.vals;
        Some(out)
    }
}

#[allow(dead_code)]
fn _unused(_: &Inputs) {}
