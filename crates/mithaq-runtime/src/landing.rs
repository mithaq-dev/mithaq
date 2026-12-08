//! A request's landing from the trace: the path the concrete run took (found by its tape among the
//! checker's traced paths), its expressions given the request's values and the rows fetched
//! (`fill`): the model the symbolic run of the same request makes, without running it. Then
//! compiled once per landing shape (`Template`): the landing rendered with stand-in values, its
//! parameters bound per request from the same expressions.

use crate::fast::{eval, map_atom, map_deep, map_sel, Inputs};
use crate::Memory;
use mithaq::*; use mithaq::inspect::*;
use std::collections::HashMap;
use std::rc::Rc;

/// What the expressions are filled from.
pub struct Env<'a> {
    pub ins: &'a Inputs,
    pub snap: &'a CSnap,
    pub named: &'a [(String, Value)],
    /// The first value not found, for the fallback's reason.
    pub why: std::cell::RefCell<Option<String>>,
    /// The concrete run's writes (a computed number of inserts: their records).
    pub concrete: &'a [W],
    /// Filling a list written (a fold named twice: the later value, the one as written).
    pub written: std::cell::Cell<bool>,
    /// The rows of each selection found, by its signature (one request's).
    pub memo: std::cell::RefCell<HashMap<String, Vec<RecVals>>>,
    /// The trace's selections, each one id however many questions name it (`Paths::ids`).
    pub ids: &'a HashMap<usize, u32>,
    /// Each `each`'s body by its place (`Paths::bodies`).
    pub bodies: &'a HashMap<String, Vec<Branch>>,
    /// Each selection filled once per request, and its rows.
    pub filled: std::cell::RefCell<HashMap<u32, (Option<SelRef>, Option<Vec<RecVals>>)>>,
    /// Filling a loop's question or write for one record (1) or item (2): a site read once per
    /// record has no one figure (`snap.aggs` holds one instance's).
    pub per_record: std::cell::Cell<u8>,
}

/// `Env::per_record` set while it lives.
pub struct PerRecord<'e>(&'e std::cell::Cell<u8>, u8);
impl Drop for PerRecord<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

pub fn rows_value(info: &KindInfo, rows: &[RecVals]) -> Value {
    Value::List(rows.iter().map(|r| Value::List(info.fields.iter().map(|(f, _)| r.get(*f).cloned().unwrap_or(Value::Null)).collect())).collect())
}

pub fn keys_value(info: &KindInfo, rows: &[RecVals]) -> Value {
    Value::List(rows.iter().map(|r| Value::List(info.key.iter().map(|f| r.get(*f).cloned().unwrap_or(Value::Null)).collect())).collect())
}

impl Env<'_> {
    /// Per record until the guard drops.
    pub fn per_record(&self, items: bool) -> PerRecord<'_> {
        let old = self.per_record.replace(if items { 2 } else { 1 });
        PerRecord(&self.per_record, old)
    }

    /// The rows a selection (its outside values filled) holds: read by its signature, or drawn
    /// from its site's rows (the plan fetched the site's one instance; a narrowing filters them).
    pub fn rows_of(&self, sel: &SelRef) -> Option<Vec<RecVals>> {
        let sig = sel_sig(sel);
        if let Some(r) = self.memo.borrow().get(&sig) {
            return Some(r.clone());
        }
        let rows = if let Some(r) = self.snap.sels.get(&sig) {
            (**r).clone()
        } else {
            let base = sel.site.split('+').next().unwrap_or(&sel.site);
            let (rows, _) = self.snap.sites.get(base)?;
            let mut mem = Memory::default();
            mem.recs.insert(sel.kind.clone(), (**rows).clone());
            // a record joined to each (`follow`): as the reads hold it by its key; one not read
            // leaves the rows unknown
            if joins(sel) {
                for (kind, key) in joined_keys(sel, rows)? {
                    let info = kind_info(&kind)?;
                    let kv: Vec<Value> = info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).map(|(_, v)| v.clone()).unwrap_or(Value::Null)).collect();
                    if let Some(r) = self.snap.recs.get(&(info.name, kv))?.clone() {
                        mem.recs.entry(kind).or_default().push(r);
                    }
                }
            }
            mem.select(sel)
        };
        self.memo.borrow_mut().insert(sig, rows.clone());
        Some(rows)
    }

    fn named(&self, name: &str) -> Option<Value> {
        let mut vs = self.named.iter().filter(|(n, _)| n == name).map(|(_, v)| v);
        let first = vs.next()?;
        let mut last = first;
        let mut same = true;
        for v in vs {
            same &= v == first;
            last = v;
        }
        // a fold named twice with two values (the ledger before and after this request's own
        // writes, `as_written`): a list written is the later; anything else, the first
        Some(if same || !self.written.get() { first.clone() } else { last.clone() })
    }

    /// The expression as the symbolic run of this request makes it: inputs as literals, every read
    /// value given, a picked record by its key. `None` where a value cannot be found.
    pub fn fill(&self, e: &Expr) -> Option<Expr> {
        let bad = std::cell::Cell::new(false);
        let out = map_deep(e, &mut |x| self.fill_one(x, &bad));
        (!bad.get()).then_some(out)
    }

    fn fill_one(&self, x: &Expr, bad: &std::cell::Cell<bool>) -> Option<Expr> {
        let fail = || {
            bad.set(true);
            let mut w = self.why.borrow_mut();
            if w.is_none() {
                *w = Some(format!("{x:?}").chars().take(300).collect());
            }
            Some(Expr::Lit(Value::Null))
        };
        match x {
            // a record of a loop over rows (one per record at request time): not a path's value
            Expr::Field { src: Src::Elem { .. }, .. } => fail(),
            Expr::Input(n) if n == "as read" => None,
            Expr::Input(n) => match self.ins.get(n) {
                Some(v) => Some(Expr::Lit(v)),
                None => fail(),
            },
            Expr::Field { src: Src::Rec { kind, key }, field, val: None } => {
                let key: Option<Vec<(String, Expr)>> = key.iter().map(|(c, e)| self.fill(e).map(|e| (c.clone(), e))).collect();
                let Some(key) = key else { return fail() };
                let src = Src::Rec { kind: kind.clone(), key: key.clone() };
                let probe = Expr::Field { src: Src::Rec { kind: kind.clone(), key }, field: field.clone(), val: None };
                match eval(&probe, self.ins, self.snap) {
                    Some(v) => Some(Expr::Field { src, field: field.clone(), val: Some(v) }),
                    None => fail(),
                }
            }
            Expr::Field { src: Src::Aggregate { sel, order }, field, val: None } => {
                let Some((sel, rows)) = self.sel_rows(sel) else { return fail() };
                let Some(r) = picked(&sel.kind, &rows, order) else { return fail() };
                let val = Some(r.get(field).cloned().unwrap_or(Value::Null));
                // Mirror `Sel::pick`: an ordered or limited pick keeps `Src::Aggregate` so the
                // landing locks and re-checks which record won.
                if order.is_some() || sel.is_ordered_or_limited() {
                    Some(Expr::Field { src: Src::Aggregate { sel: Box::new(sel), order: order.clone() }, field: field.clone(), val })
                } else {
                    let info = kind_info(&sel.kind)?;
                    let key = info.key.iter().map(|k| (k.to_string(), Expr::Lit(r.get(*k).cloned().unwrap_or(Value::Null)))).collect();
                    Some(Expr::Field { src: Src::Rec { kind: sel.kind.clone(), key }, field: field.clone(), val })
                }
            }
            Expr::Agg { sel: tsel, op, field, val: None } => {
                let Some(sel) = self.fill_sel(tsel) else { return fail() };
                // in a loop, a selection naming the record (its value given: `elem_as_rec`), or any
                // in an item loop, is read once per record: not the site's one figure
                let one = match self.per_record.get() {
                    0 => true,
                    1 => !names_value(tsel),
                    _ => false,
                };
                if let Some(v) = one.then(|| crate::fast::figure(&sel, *op, field.as_deref(), self.snap)).flatten() {
                    return Some(Expr::Agg { sel: Box::new(sel), op: *op, field: field.clone(), val: Some(v) });
                }
                if field.as_deref().is_some_and(|f| mithaq::inspect::fig(f).is_some()) {
                    return fail();
                }
                let Some((_, rows)) = self.sel_rows(tsel) else { return fail() };
                let info = kind_info(&sel.kind)?;
                let nums = || rows.iter().filter_map(|r| field.as_deref().and_then(|c| r.get(c)).and_then(|v| v.as_int()));
                let v = match op {
                    AggOp::Count => Value::Int(rows.len() as i64),
                    AggOp::Sum => Value::Int(nums().sum()),
                    AggOp::Max => nums().max().map(Value::Int).unwrap_or(Value::Null),
                    AggOp::Min => nums().min().map(Value::Int).unwrap_or(Value::Null),
                    AggOp::Records => rows_value(info, &rows),
                    AggOp::Keys => keys_value(info, &rows),
                };
                Some(Expr::Agg { sel: Box::new(sel), op: *op, field: field.clone(), val: Some(v) })
            }
            // a hatch over a selection's own record (inside its predicate): the call stays
            Expr::Call { args, .. } if args.iter().any(|a| has_elem(a)) => {
                let args: Vec<Expr> = args.iter().map(|a| map_deep(a, &mut |y| match y {
                    Expr::Field { src: Src::Elem { .. }, .. } => Some(y.clone()),
                    other => self.fill_one(other, bad),
                })).collect();
                let Expr::Call { name, val, f, .. } = x else { unreachable!() };
                Some(Expr::Call { name: name.clone(), args, val: val.clone(), f: *f })
            }
            // a request list's length: a number at request time
            Expr::Call { name, args, val: None, f: None } if name == "len" && args.len() == 1 => match self.fill(&args[0]).and_then(|a| a.val()) {
                Some(Value::List(items)) => Some(Expr::Lit(Value::Int(items.len() as i64))),
                _ => fail(),
            },
            Expr::Call { name, args, val: None, f } => {
                let args: Option<Vec<Expr>> = args.iter().map(|a| self.fill(a)).collect();
                let Some(args) = args else { return fail() };
                let v = match f {
                    Some(g) => {
                        let vs: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
                        vs.map(|vs| (g.0)(&vs))
                    }
                    None => self.named(name),
                };
                match v {
                    Some(v) => Some(Expr::Call { name: name.clone(), args, val: Some(v), f: *f }),
                    None => fail(),
                }
            }
            _ => None,
        }
    }

    /// A selection with its outside values given (its own record's fields stay).
    pub fn fill_sel(&self, s: &SelRef) -> Option<SelRef> {
        let id = self.ids.get(&(s as *const SelRef as usize)).copied();
        if let Some(id) = id {
            if let Some((f, _)) = self.filled.borrow().get(&id) {
                return f.clone();
            }
        }
        let f = self.fill_sel_once(s);
        if let Some(id) = id {
            self.filled.borrow_mut().insert(id, (f.clone(), None));
        }
        f
    }

    /// The rows of a trace's selection (filled once per request).
    pub(crate) fn sel_rows(&self, s: &SelRef) -> Option<(SelRef, Vec<RecVals>)> {
        let id = self.ids.get(&(s as *const SelRef as usize)).copied();
        if let Some(id) = id {
            if let Some((Some(f), Some(r))) = self.filled.borrow().get(&id) {
                return Some((f.clone(), r.clone()));
            }
        }
        let f = self.fill_sel(s)?;
        let r = self.rows_of(&f)?;
        if let Some(id) = id {
            self.filled.borrow_mut().insert(id, (Some(f.clone()), Some(r.clone())));
        }
        Some((f, r))
    }

    fn fill_sel_once(&self, s: &SelRef) -> Option<SelRef> {
        let bad = std::cell::Cell::new(false);
        let d = s.depth;
        let out = map_sel(s, &mut |x| match x {
            Expr::Field { src: Src::Elem { .. }, .. } => Some(x.clone()),
            // a record keyed by the selection's own (a join): the selection's, kept
            Expr::Field { src: Src::Rec { key, .. }, .. } if key.iter().any(|(_, k)| k.mentions_elem(d)) => Some(x.clone()),
            other => self.fill_one(other, &bad),
        });
        (!bad.get()).then_some(out)
    }

    pub fn fill_atom(&self, a: &Atom) -> Option<Atom> {
        if let Atom::Cmp { l, op, r: Expr::Input(n) } = a {
            if n == "as read" {
                self.written.set(true);
                let l = self.fill(l);
                self.written.set(false);
                let l = l?;
                let v = l.val()?;
                return Some(Atom::Cmp { l, op: *op, r: Expr::Lit(v) });
            }
        }
        if let Atom::NonEmpty(s) = a {
            return self.fill_sel(s).map(Atom::NonEmpty);
        }
        let bad = std::cell::Cell::new(false);
        let out = map_atom(a, &mut |x| self.fill_one(x, &bad));
        (!bad.get()).then_some(out)
    }

    /// A filled question's answer over the reads (a selection's records, a record by its key, else
    /// its values').
    pub fn answer(&self, a: &Atom) -> Option<usize> {
        match a {
            Atom::NonEmpty(s) => Some(if self.rows_of(s)?.is_empty() { 1 } else { 0 }),
            Atom::Exists { kind, key } => {
                let info = kind_info(kind)?;
                let kv: Option<Vec<Value>> = info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).and_then(|(_, e)| e.val())).collect();
                Some(if self.snap.recs.get(&(info.name, kv?))?.is_some() { 0 } else { 1 })
            }
            a => a.eval(),
        }
    }

    /// A value the request decides without a read (a patch's keep, clear or set): its branch.
    fn resolve(&self, e: &Expr) -> Expr {
        match e {
            Expr::If { test, then, els } if test.exprs().iter().all(|x| !has_leaf(x)) => match self.fill_atom(test).and_then(|a| a.eval()) {
                Some(0) => self.resolve(then),
                Some(_) => self.resolve(els),
                None => e.clone(),
            },
            o => o.clone(),
        }
    }

    fn fill_write(&self, w: &Write) -> Option<Option<Write>> {
        let fs = |v: &[(String, Expr)]| -> Option<Vec<(String, Expr)>> { v.iter().map(|(c, e)| self.fill(e).map(|e| (c.clone(), e))).collect() };
        Some(Some(match w {
            Write::Insert { kind, fields, same, on } => Write::Insert { kind: kind.clone(), fields: fs(fields)?, same: *same, on: on.clone() },
            Write::Set { kind, key, sets, if_absent } => {
                // a patch that keeps writes nothing to its field; a set of keeps only, nothing
                let sets: Vec<(String, Expr)> = sets.iter().map(|(c, e)| (c.clone(), self.resolve(e))).filter(|(_, e)| *e != Expr::Old).collect();
                if sets.is_empty() && if_absent.is_none() {
                    return Some(None);
                }
                Write::Set { kind: kind.clone(), key: fs(key)?, sets: fs(&sets)?, if_absent: match if_absent {
                    Some(r) => Some(fs(r)?),
                    None => None,
                } }
            }
            Write::Delete { kind, key, if_present } => Write::Delete { kind: kind.clone(), key: fs(key)?, if_present: *if_present },
            Write::DeleteWhere { sel } => Write::DeleteWhere { sel: self.fill_sel(sel)? },
            Write::Message { kind, fields } => Write::Message { kind: kind.clone(), fields: fs(fields)? },
            Write::Take { kind, among, used, share, refuses, taken, fields, part } => Write::Take {
                kind: kind.clone(),
                among: fs(among)?,
                used: used.clone(),
                share: share.clone(),
                refuses: refuses.clone(),
                taken: taken.clone(),
                fields: fs(fields)?,
                part: part.clone(),
            },
            // a computed number of writes, or writes per record: per request, not per path
            _ => return None,
        }))
    }

    /// An insert of a computed list's item: the item's values as the concrete run wrote them (the
    /// list is a hatch's or a fold's, its items literals), every other value filled.
    fn item_insert(&self, kind: &str, fields: &[(String, Expr)], got: &Write) -> Option<Write> {
        let Write::Insert { fields: cf, same, on, .. } = got else { return None };
        let mut out = Vec::with_capacity(fields.len());
        for (c, e) in fields {
            let item = has_item(e);
            let v = if item { cf.iter().find(|(f, _)| f == c)?.1.clone() } else { self.fill(e)? };
            out.push((c.clone(), v));
        }
        Some(Write::Insert { kind: kind.to_string(), fields: out, same: *same, on: on.clone() })
    }
}

/// Does `e` name an item of a list (`list[*]`: a computed list's or the request's)?
pub fn has_item(e: &Expr) -> bool {
    let mut found = false;
    map_deep(e, &mut |x| {
        if let Expr::Input(n) = x {
            found |= n.contains("[*]");
        }
        None
    });
    found
}

/// Does `e` hold a value read (not only the request's)?
pub fn has_leaf(e: &Expr) -> bool {
    let mut l = Vec::new();
    e.leaves(&mut l);
    !l.is_empty()
}

/// Does `e` name a selection's own record (not one inside a selection it aggregates or picks from)?
pub fn has_elem(e: &Expr) -> bool {
    match e {
        Expr::Field { src: Src::Elem { .. }, .. } => true,
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().any(|(_, k)| has_elem(k)),
        Expr::Bin { l, r, .. } => has_elem(l) || has_elem(r),
        Expr::Call { args, .. } => args.iter().any(has_elem),
        Expr::If { test, then, els } => test.exprs().into_iter().any(has_elem) || has_elem(then) || has_elem(els),
        _ => false,
    }
}

/// The record a pick picks from a selection's rows, as Mithaq's read does and the kernel's pick is
/// (`mithaq::inspect::aggregate_of`): `one` none of two or more; a tie broken by the key.
pub fn picked(kind: &str, rows: &[RecVals], order: &Option<(String, bool)>) -> Option<RecVals> {
    let key = kind_info(kind).map(|i| i.key).unwrap_or(&[]);
    aggregate_of(rows, key, order.as_ref().map(|(c, d)| (c.as_str(), *d)))
}

/// Does the selection's predicate read a record keyed by its own (a join)?
pub fn joins(s: &SelRef) -> bool {
    let mut j = false;
    for l in s.all_lits() {
        map_atom(&l.atom, &mut |x| {
            if let Expr::Field { src: Src::Rec { key, .. }, .. } = x {
                j |= key.iter().any(|(_, k)| k.mentions_elem(s.depth));
            }
            None
        });
    }
    j
}

fn body<'a>(env: &'a Env, at: &str, own: &'a [Branch]) -> &'a [Branch] {
    if own.is_empty() {
        env.bodies.get(at).map(|b| &b[..]).unwrap_or(own)
    } else {
        own
    }
}

/// An `each`'s records, each with the body's path it takes: the one whose questions, asked of the
/// record, answer as the path does (`None`: a record no path is known to take, or a question not
/// answered from the reads).
fn each_plan(env: &Env, sel: &SelRef, branches: &[Branch]) -> Option<Vec<(RecVals, usize)>> {
    if branches.is_empty() {
        return None;
    }
    let info = kind_info(&sel.kind)?;
    let (_, rows) = env.sel_rows(sel)?;
    let mut out = Vec::with_capacity(rows.len());
    let _pr = env.per_record(false);
    for r in rows {
        let mut taken = None;
        'b: for (bi, b) in branches.iter().enumerate() {
            for q in &b.asked {
                let atom = env.fill_atom(&atom_up(&subst_elem(&q.atom, sel.depth, info, &r), sel.depth))?;
                if env.answer(&atom)? != q.answer {
                    continue 'b;
                }
            }
            taken = Some(bi);
            break;
        }
        out.push((r, taken?));
    }
    Some(out)
}

/// The keys of the records a joined selection reads for each of `rows` (`None`: a key not given by
/// the row's own fields).
fn joined_keys(sel: &SelRef, rows: &[RecVals]) -> Option<Vec<(String, Vec<(String, Value)>)>> {
    let mut out = Vec::new();
    let mut ok = true;
    for r in rows {
        for l in sel.all_lits() {
            map_atom(&l.atom, &mut |x| {
                if let Expr::Field { src: Src::Rec { kind, key }, .. } = x {
                    if key.iter().any(|(_, k)| k.mentions_elem(sel.depth)) {
                        let own = |e: &Expr| match e {
                            Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == sel.depth => Some(Expr::Lit(r.get(field).cloned().unwrap_or(Value::Null))),
                            _ => None,
                        };
                        let k: Option<Vec<(String, Value)>> = key.iter().map(|(c, e)| e.map(&own).val().map(|v| (c.clone(), v))).collect();
                        match k {
                            Some(k) => out.push((kind.clone(), k)),
                            None => ok = false,
                        }
                    }
                }
                None
            });
        }
    }
    ok.then_some(out)
}

/// What a question is asked once per item of: a loop's record (`Src::Elem`, by depth and kind,
/// outside any selection's own) or a request list's item (`list[*]..`).
#[derive(Clone, PartialEq, Debug)]
pub enum Loop {
    Elem(u32, String),
    Items(String),
}

/// The loop a question names (the lowest depth where there are several; a record's before a request
/// list's item).
pub fn loop_of(a: &Atom) -> Option<Loop> {
    let mut found: Vec<(u32, String)> = Vec::new();
    map_atom(a, &mut |x| {
        if let Expr::Field { src: Src::Elem { depth, kind }, .. } = x {
            found.push((*depth, kind.clone()));
        }
        None
    });
    found.sort();
    // a record a substitution reaches (not a selection's own: same depth and kind)
    let blank: RecVals = Default::default();
    if let Some((d, k)) = found.into_iter().find(|(d, k)| *d != u32::MAX && a.mentions_elem(*d) && kind_info(k).is_some_and(|i| subst_elem(a, *d, i, &blank) != *a)) {
        return Some(Loop::Elem(d, k));
    }
    let mut out = Vec::new();
    atom_items(a, &mut out);
    out.sort();
    out.into_iter().next().map(Loop::Items)
}

/// The request lists whose item a value names (`list[*]..`); a list's membership (`x =
/// ANY(list[*].f)`) is one question of the whole list, not one per item.
pub fn items(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Input(n) => {
            if let Some((l, _)) = n.split_once("[*]") {
                out.push(l.to_string());
            }
        }
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().for_each(|(_, k)| items(k, out)),
        Expr::Bin { l, r, .. } => {
            items(l, out);
            items(r, out)
        }
        Expr::Call { args, .. } => args.iter().for_each(|x| items(x, out)),
        Expr::If { test, then, els } => {
            atom_items(test, out);
            items(then, out);
            items(els, out)
        }
        Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => sel_items(sel, out),
        _ => {}
    }
}
pub fn sel_items(s: &SelRef, out: &mut Vec<String>) {
    for l in s.all_lits() {
        atom_items(&l.atom, out);
    }
}
pub fn atom_items(a: &Atom, out: &mut Vec<String>) {
    match a {
        Atom::In { e, .. } => items(e, out),
        Atom::NonEmpty(s) => sel_items(s, out),
        a => a.exprs().into_iter().for_each(|x| items(x, out)),
    }
}

/// The question with a request list's item `k` given: each `list[*]..` its value.
pub fn subst_item(a: &Atom, list: &str, k: usize, ins: &Inputs) -> Atom {
    map_atom(a, &mut |x| item_value(x, list, k, ins))
}

fn item_value(x: &Expr, list: &str, k: usize, ins: &Inputs) -> Option<Expr> {
    match x {
        Expr::Input(n) if n.split_once("[*]").is_some_and(|(l, _)| l == list) => match ins.item_list(n) {
            Value::List(xs) => Some(Expr::Lit(xs.get(k).cloned().unwrap_or(Value::Null))),
            _ => None,
        },
        _ => None,
    }
}

/// How many items a request list has (its fields' lists, the longest).
pub fn list_len(ins: &Inputs, list: &str) -> usize {
    ins.1.iter().filter(|(n, _)| n.split_once("[*]").is_some_and(|(l, _)| l == list)).map(|(_, v)| match v {
        Value::List(xs) => xs.len(),
        _ => 0,
    }).max().unwrap_or(0)
}

/// The request list whose item a single write's values name.
fn write_list(w: &Write) -> Option<String> {
    let mut out = Vec::new();
    let mut e = |x: &Expr| items(x, &mut out);
    match w {
        Write::Insert { fields, .. } | Write::Message { fields, .. } => fields.iter().for_each(|(_, x)| e(x)),
        Write::Set { key, sets, if_absent, .. } => key.iter().chain(sets).chain(if_absent.iter().flatten()).for_each(|(_, x)| e(x)),
        Write::Delete { key, .. } => key.iter().for_each(|(_, x)| e(x)),
        Write::Take { among, fields, .. } => among.iter().chain(fields).for_each(|(_, x)| e(x)),
        Write::DeleteWhere { sel } => sel_items(sel, &mut out),
        _ => {}
    }
    out.sort();
    out.into_iter().next()
}

/// A single write with `f` applied to each of its values.
fn map_write(w: &Write, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Write {
    let mut fs = |v: &[(String, Expr)]| -> Vec<(String, Expr)> { v.iter().map(|(c, x)| (c.clone(), map_deep(x, f))).collect() };
    match w {
        Write::Insert { kind, fields, same, on } => Write::Insert { kind: kind.clone(), fields: fs(fields), same: *same, on: on.clone() },
        Write::Message { kind, fields } => Write::Message { kind: kind.clone(), fields: fs(fields) },
        Write::Set { kind, key, sets, if_absent } => Write::Set { kind: kind.clone(), key: fs(key), sets: fs(sets), if_absent: if_absent.as_ref().map(|r| fs(r)) },
        Write::Delete { kind, key, if_present } => Write::Delete { kind: kind.clone(), key: fs(key), if_present: *if_present },
        Write::Take { kind, among, used, share, refuses, taken, fields, part } => Write::Take { kind: kind.clone(), among: fs(among), used: used.clone(), share: share.clone(), refuses: refuses.clone(), taken: taken.clone(), fields: fs(fields), part: part.clone() },
        Write::DeleteWhere { sel } => Write::DeleteWhere { sel: map_sel(sel, f) },
        o => o.clone(),
    }
}

/// The records a loop at `depth` ranges over: the path's read of that selection (the stand-in's
/// site, `ReadRef::Elems`), filled and its rows found as the run reads them.
pub fn loop_rows(p: &PathModel, env: &Env, depth: u32, kind: &str) -> Option<Vec<RecVals>> {
    let site = p.reads.iter().find_map(|r| match r {
        ReadRef::Elems(k, d, s) if *d == depth && k == kind => Some(s.clone()),
        _ => None,
    })?;
    let base = |s: &SelRef| s.site.split('+').next().unwrap_or(&s.site).to_string();
    let mut sels = p.reads.iter().filter_map(|r| match r {
        ReadRef::Sel(s) if s.depth == depth && s.kind == kind && base(s) == site => Some(s),
        _ => None,
    });
    // the last read of it (a narrowing's, `filter`, is read after its base)
    let s = sels.next_back()?;
    let f = env.fill_sel(s)?;
    env.rows_of(&f)
}

/// The question with the loop's record at `depth` given as the run holds it: a record by its key,
/// each field its value (`world::rec_key`); a selection of its kind at that depth keeps its own.
/// Inside an `each` or a closure no selection sits at the loop's depth (the tracer's check,
/// `trace::binder`); a loop over `rows` at the deed's level shares it with every selection read
/// there, told apart by kind.
pub fn subst_elem(a: &Atom, depth: u32, info: &KindInfo, r: &RecVals) -> Atom {
    match a {
        Atom::NonEmpty(s) if s.depth == depth && s.kind == info.name => a.clone(),
        a => map_atom(a, &mut elem_as_rec(depth, info, r)),
    }
}

/// An `each` body's question or write as the run makes it: the tracer runs the body one level
/// deeper (`with_depth`), the at the level of the call, so every selection below `depth` (and its
/// own record) one level up. So does an `insert_all`/`replace_all` closure.
pub fn up_one(depth: u32) -> impl FnMut(&Expr) -> Option<Expr> {
    fn sel_up(s: &SelRef, depth: u32) -> SelRef {
        let mut o = map_sel(s, &mut up_one(depth));
        if s.depth > depth {
            o.depth = s.depth - 1;
        }
        o.within = s.within.as_ref().map(|w| Box::new(sel_up(w, depth)));
        o
    }
    move |x| match x {
        Expr::Field { src: Src::Elem { depth: d, kind }, field, val } if *d > depth && *d != u32::MAX => Some(Expr::Field { src: Src::Elem { depth: d - 1, kind: kind.clone() }, field: field.clone(), val: val.clone() }),
        Expr::Field { src: Src::Aggregate { sel, order }, field, val } => Some(Expr::Field { src: Src::Aggregate { sel: Box::new(sel_up(sel, depth)), order: order.clone() }, field: field.clone(), val: val.clone() }),
        Expr::Agg { sel, op, field, val } => Some(Expr::Agg { sel: Box::new(sel_up(sel, depth)), op: *op, field: field.clone(), val: val.clone() }),
        _ => None,
    }
}

/// `up_one` of a question.
pub fn atom_up(a: &Atom, depth: u32) -> Atom {
    match a {
        Atom::NonEmpty(s) => {
            let e = up_one(depth)(&Expr::Agg { sel: Box::new(s.clone()), op: AggOp::Count, field: None, val: None });
            match e {
                Some(Expr::Agg { sel, .. }) => Atom::NonEmpty(*sel),
                _ => a.clone(),
            }
        }
        a => map_atom(a, &mut up_one(depth)),
    }
}

/// Does the selection name a field whose value is given (a loop's record, `elem_as_rec`: the
/// trace's fields have none)?
fn names_value(s: &SelRef) -> bool {
    let mut found = false;
    for l in s.all_lits() {
        map_atom(&l.atom, &mut |x| {
            found |= matches!(x, Expr::Field { val: Some(_), .. });
            None
        });
    }
    found
}

/// `subst_elem` of a closure's expression (`insert_all`, `replace_all`), then `up_one`.
pub fn subst_elem_expr(e: &Expr, depth: u32, info: &KindInfo, r: &RecVals) -> Expr {
    map_deep(&map_deep(e, &mut elem_as_rec(depth, info, r)), &mut up_one(depth))
}

fn elem_as_rec<'a>(depth: u32, info: &KindInfo, r: &'a RecVals) -> impl FnMut(&Expr) -> Option<Expr> + 'a {
    let key: Vec<(String, Expr)> = info.key.iter().map(|c| (c.to_string(), Expr::Lit(r.get(*c).cloned().unwrap_or(Value::Null)))).collect();
    let name = info.name;
    // the loop's record by its depth and kind; a selection at its depth binds its own record there
    // (`subst_elem`'s note)
    move |x| match x {
        Expr::Field { src: Src::Elem { depth: d, kind }, field, .. } if *d == depth && kind == name => {
            Some(Expr::Field { src: Src::Rec { kind: kind.clone(), key: key.clone() }, field: field.clone(), val: Some(r.get(field).cloned().unwrap_or(Value::Null)) })
        }
        Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } if sel.depth == depth && sel.kind == name => Some(x.clone()),
        _ => None,
    }
}

/// Why a path's model could not be made from the trace (the landing then falls back).
pub fn fill_path(p: &PathModel, env: &Env) -> Result<(Vec<Asked>, Vec<LockRef>, Vec<W>), String> {
    fill_path_o(p, env).map(|(m, _)| m)
}

/// `fill_path`, and for each question filled the trace's question it is (`None`: one of a loop's,
/// asked per record or item: its answer is its own).
pub fn fill_path_o(p: &PathModel, env: &Env) -> Result<((Vec<Asked>, Vec<LockRef>, Vec<W>), Vec<Option<usize>>), String> {
    let mut origin: Vec<Option<usize>> = Vec::with_capacity(p.asked.len());
    // each `each`: its records, and the body's path each takes (by its questions' answers over the
    // record)
    let mut eaches: HashMap<usize, Vec<(RecVals, usize)>> = HashMap::new();
    if let Outcome::Done { writes } = &p.outcome {
        for (k, w) in writes.iter().enumerate() {
            if let Write::Each { sel, branches } = &w.write {
                let branches = body(env, &w.at, branches);
                eaches.insert(k, each_plan(env, sel, branches).ok_or_else(|| format!("a each ({})", w.at))?);
            }
        }
    }
    let mut asked: Vec<Asked> = Vec::with_capacity(p.asked.len());
    let fill_q = |a: &Asked, atom: &Atom| env.fill_atom(atom).ok_or_else(|| format!("a question's values ({}): {}", a.at, env.why.borrow().clone().unwrap_or_default()));
    let mut i = 0;
    while i < p.asked.len() {
        let a = &p.asked[i];
        // a question over a loop's record (an answer read per record): asked once per record, in
        // the order (the run of questions from the first to the last that names the record, record
        // by record); a question asked again is the first, its label added (`ask`)
        if let Some(lp) = loop_of(&a.atom) {
            let last = (i..p.asked.len()).take_while(|j| loop_of(&p.asked[*j].atom).is_none_or(|x| x == lp)).filter(|j| loop_of(&p.asked[*j].atom).is_some()).last().unwrap_or(i);
            let n = match &lp {
                Loop::Elem(d, kind) => loop_rows(p, env, *d, kind).ok_or_else(|| format!("a question's values ({}): the records of a loop", a.at))?.len(),
                Loop::Items(list) => list_len(env.ins, list),
            };
            let rows = match &lp {
                Loop::Elem(d, kind) => loop_rows(p, env, *d, kind).unwrap_or_default(),
                Loop::Items(_) => vec![],
            };
            let _pr = env.per_record(matches!(lp, Loop::Items(_)));
            for k in 0..n {
                for q in &p.asked[i..=last] {
                    let at = match &lp {
                        Loop::Elem(d, kind) => subst_elem(&q.atom, *d, kind_info(kind).ok_or("a kind")?, &rows[k]),
                        Loop::Items(list) => subst_item(&q.atom, list, k, env.ins),
                    };
                    let atom = fill_q(q, &at)?;
                    match asked.iter_mut().find(|x| x.atom == atom) {
                        Some(x) => {
                            if x.label != q.label && !x.also.contains(&q.label) {
                                x.also.push(q.label.clone());
                            }
                        }
                        // its answer for this record ('s: the question asked of it)
                        None => {
                            asked.push(Asked { answer: env.answer(&atom).unwrap_or(q.answer), atom, label: q.label.clone(), real: true, at: q.at.clone(), also: q.also.clone() });
                            origin.push(None);
                        }
                    }
                }
            }
            i = last + 1;
            continue;
        }
        let atom = fill_q(a, &a.atom)?;
        asked.push(Asked { atom, answer: a.answer, label: a.label.clone(), real: true, at: a.at.clone(), also: a.also.clone() });
        origin.push(Some(i));
        i += 1;
        // an `each`'s source (its records, noted as it starts): then its body's questions, record
        // by record, as the run asks them
        if let (Some(lb), Outcome::Done { writes }) = (a.label.as_deref(), &p.outcome) {
            for (k, w) in writes.iter().enumerate() {
                let Write::Each { sel, branches } = &w.write else { continue };
                let branches = body(env, &w.at, branches);
                if !(w.at.starts_with(&format!("{}:", a.at)) && lb == format!("{}the records of {} at {} ranged over", mithaq::inspect::SOURCE, sel.kind, sel.site)) {
                    continue;
                }
                let info = kind_info(&sel.kind).ok_or("a kind")?;
                let _pr = env.per_record(false);
                for (r, b) in eaches.get(&k).into_iter().flatten() {
                    for q in &branches[*b].asked {
                        let atom = fill_q(q, &atom_up(&subst_elem(&q.atom, sel.depth, info, r), sel.depth))?;
                        match asked.iter_mut().find(|x| x.atom == atom) {
                            Some(x) => {
                                if x.label != q.label && !x.also.contains(&q.label) {
                                    x.also.push(q.label.clone());
                                }
                            }
                            None => {
                            asked.push(Asked { answer: env.answer(&atom).unwrap_or(q.answer), atom, label: q.label.clone(), real: true, at: q.at.clone(), also: q.also.clone() });
                            origin.push(None);
                        }
                        }
                    }
                }
                eaches.remove(&k);
            }
        }
    }
    // an each whose body asks something, its source not found: where asks them is not known
    if let Outcome::Done { writes } = &p.outcome {
        for (k, plan) in &eaches {
            if let Write::Each { branches, .. } = &writes[*k].write {
                let branches = body(env, &writes[*k].at, branches);
                if plan.iter().any(|(_, b)| !branches[*b].asked.is_empty()) {
                    return Err(format!("a each whose records are not noted where it starts ({})", writes[*k].at));
                }
            }
        }
    }
    let mut claims = Vec::with_capacity(p.locks.len());
    for c in &p.locks {
        let key: Option<Vec<(String, Expr)>> = c.key.iter().map(|(k, e)| env.fill(e).map(|e| (k.clone(), e))).collect();
        claims.push(LockRef { kind: c.kind.clone(), key: key.ok_or("a claim's key")?, shared: c.shared, group: c.group, at: c.at.clone() });
    }
    let Outcome::Done { writes } = &p.outcome else { return Err("a path that writes nothing".into()) };
    let mut ws: Vec<W> = Vec::with_capacity(writes.len());
    // the trace's writes, each as many as the concrete run made at its site (`at`: where each
    // trace write begins among the filled ones, for the marks that name them)
    let mut at: Vec<usize> = Vec::with_capacity(writes.len());
    let mut cur = 0;
    let con = env.concrete;
    let same_site = |i: usize, w: &W| con.get(i).is_some_and(|c| c.site == w.site);
    for w in writes {
        at.push(ws.len());
        let nw = |write: Write| W { write, site: w.site.clone(), at: w.at.clone(), step: w.step.clone(), mark_of: w.mark_of };
        match &w.write {
            Write::ReplaceAll { sel, kind, over: Over::List(_), fields } => {
                let d = env.fill_sel(sel).ok_or_else(|| format!("a replace_all's records ({})", w.at))?;
                ws.push(nw(Write::DeleteWhere { sel: d }));
                if same_site(cur, w) && matches!(con[cur].write, Write::DeleteWhere { .. }) {
                    cur += 1;
                }
                while same_site(cur, w) && matches!(&con[cur].write, Write::Insert { kind: k, .. } if k == kind) {
                    ws.push(nw(env.item_insert(kind, fields, &con[cur].write).ok_or_else(|| format!("an item of a replace_all ({})", w.at))?));
                    cur += 1;
                }
            }
            // a selection's records replaced by one per record of another (the `replace_all`: the
            // delete, then the inserts in the source's rows' order)
            Write::ReplaceAll { sel, kind, over: Over::Sel(src), fields } => {
                let d = env.fill_sel(sel).ok_or_else(|| format!("a replace_all's records ({})", w.at))?;
                ws.push(nw(Write::DeleteWhere { sel: d }));
                cur += 1;
                let (_, rows) = env.sel_rows(src).ok_or_else(|| format!("a replace_all's source ({})", w.at))?;
                let info = kind_info(&src.kind).ok_or("a kind")?;
                let _pr = env.per_record(false);
                for r in &rows {
                    let fs: Option<Vec<(String, Expr)>> = fields.iter().map(|(c, e)| env.fill(&subst_elem_expr(e, src.depth, info, r)).map(|e| (c.clone(), e))).collect();
                    ws.push(nw(Write::Insert { kind: kind.clone(), fields: fs.ok_or_else(|| format!("a record of a replace_all ({})", w.at))?, same: false, on: vec![] }));
                    cur += 1;
                }
            }
            // an `each`: per record, the writes of the body's path it takes
            Write::Each { sel, branches } => {
                let branches = body(env, &w.at, branches);
                let info = kind_info(&sel.kind).ok_or("a kind")?;
                let (_, rows) = env.sel_rows(sel).ok_or_else(|| format!("a each ({})", w.at))?;
                let plan = each_plan(env, sel, branches).ok_or_else(|| format!("a each ({})", w.at))?;
                debug_assert_eq!(plan.len(), rows.len());
                let _pr = env.per_record(false);
                for (r, b) in &plan {
                    for bw in &branches[*b].writes {
                        if bw.mark_of.is_some() || matches!(bw.step, Step::Outbox { mark: Some(_), .. }) {
                            return Err(format!("a mark in a each ({})", bw.at));
                        }
                        let one = map_write(&map_write(&bw.write, &mut elem_as_rec(sel.depth, info, r)), &mut up_one(sel.depth));
                        match env.fill_write(&one).ok_or_else(|| format!("a {} in a each ({})", one.op(), bw.at))? {
                            Some(write) => {
                                ws.push(W { write, site: bw.site.clone(), at: bw.at.clone(), step: bw.step.clone(), mark_of: None });
                                cur += 1;
                            }
                            None => {}
                        }
                    }
                }
            }
            // one insert per record of a selection, in its rows' order (the `insert_all`)
            Write::InsertAll { kind, over: Over::Sel(sel), fields } => {
                let (_, rows) = env.sel_rows(sel).ok_or_else(|| format!("an insert_all's records ({})", w.at))?;
                let info = kind_info(&sel.kind).ok_or("a kind")?;
                let _pr = env.per_record(false);
                for r in &rows {
                    let fs: Option<Vec<(String, Expr)>> = fields.iter().map(|(c, e)| env.fill(&subst_elem_expr(e, sel.depth, info, r)).map(|e| (c.clone(), e))).collect();
                    ws.push(nw(Write::Insert { kind: kind.clone(), fields: fs.ok_or_else(|| format!("a record of an insert_all ({})", w.at))?, same: false, on: vec![] }));
                    cur += 1;
                }
            }
            Write::InsertAll { kind, over: Over::List(_), fields } => {
                while same_site(cur, w) && matches!(&con[cur].write, Write::Insert { kind: k, .. } if k == kind) {
                    ws.push(nw(env.item_insert(kind, fields, &con[cur].write).ok_or_else(|| format!("an item of an insert_all ({})", w.at))?));
                    cur += 1;
                }
            }
            // a write per item of a request list (`for item in list`): one per item, each with its
            // item's values, where the concrete run wrote one per item at the site
            other if write_list(other).is_some() => {
                let list = write_list(other).unwrap_or_default();
                let n = list_len(env.ins, &list);
                let made = (cur..con.len()).take_while(|i| same_site(*i, w)).count();
                if made != n {
                    return Err(format!("a {} per item, not one for each ({})", other.op(), w.at));
                }
                let _pr = env.per_record(true);
                for k in 0..n {
                    let one = map_write(other, &mut |x| item_value(x, &list, k, env.ins));
                    if let Some(write) = env.fill_write(&one).ok_or_else(|| format!("a {} ({})", other.op(), w.at))? {
                        ws.push(nw(write));
                        cur += 1;
                    }
                }
            }
            other => match env.fill_write(other).ok_or_else(|| format!("a {} ({})", other.op(), w.at))? {
                Some(write) => {
                    ws.push(nw(write));
                    cur += 1;
                }
                None => {}
            },
        }
    }
    // the marks and owed steps name writes by place: placed again
    let place = |i: usize| at.get(i).copied().unwrap_or(i);
    for w in ws.iter_mut() {
        w.mark_of = w.mark_of.map(place);
        if let Step::Outbox { mark: Some(m), .. } = &mut w.step {
            *m = place(*m);
        }
    }
    Ok(((asked, claims, ws), origin))
}

/// The traced paths by their tapes (a path the tape does not name: no compiled landing).
pub struct Paths {
    pub by_tape: HashMap<Vec<u8>, usize>,
    /// Every selection a path's questions and writes name, by its address in the trace: one id
    /// per selection (its signature), so a request fills and reads each once.
    pub ids: HashMap<usize, u32>,
    /// Each `each`'s body by its place: the tracer explores a site's body once, so a later path's
    /// `each` there holds none.
    pub bodies: HashMap<String, Vec<Branch>>,
}

impl Paths {
    pub fn of(paths: &[PathModel]) -> Paths {
        let mut by_tape = HashMap::new();
        for (i, p) in paths.iter().enumerate() {
            by_tape.entry(p.tape.clone()).or_insert(i);
        }
        let mut sigs: HashMap<String, u32> = HashMap::new();
        let mut ids = HashMap::new();
        fn e<'p>(x: &'p Expr, out: &mut Vec<&'p SelRef>) {
            match x {
                Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => out.push(sel),
                Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().for_each(|(_, k)| e(k, out)),
                Expr::Bin { l, r, .. } => {
                    e(l, out);
                    e(r, out)
                }
                Expr::Call { args, .. } => args.iter().for_each(|x| e(x, out)),
                Expr::If { test, then, els } => {
                    a(test, out);
                    e(then, out);
                    e(els, out)
                }
                _ => {}
            }
        }
        fn a<'p>(x: &'p Atom, out: &mut Vec<&'p SelRef>) {
            match x {
                Atom::NonEmpty(s) => out.push(s),
                x => x.exprs().into_iter().for_each(|y| e(y, out)),
            }
        }
        for p in paths {
            let mut found: Vec<&SelRef> = Vec::new();
            for q in &p.asked {
                a(&q.atom, &mut found);
            }
            if let Outcome::Done { writes } = &p.outcome {
                for w in writes {
                    match &w.write {
                        Write::Insert { fields, .. } | Write::Message { fields, .. } => fields.iter().for_each(|(_, x)| e(x, &mut found)),
                        Write::Set { key, sets, if_absent, .. } => key.iter().chain(sets).chain(if_absent.iter().flatten()).for_each(|(_, x)| e(x, &mut found)),
                        Write::DeleteWhere { sel } | Write::ReplaceAll { sel, .. } => found.push(sel),
                        _ => {}
                    }
                }
            }
            for sel in found {
                let n = sigs.len() as u32;
                let id = *sigs.entry(format!("{}@{}", sel_sig(sel), sel.site)).or_insert(n);
                ids.insert(sel as *const SelRef as usize, id);
            }
        }
        let mut bodies: HashMap<String, Vec<Branch>> = HashMap::new();
        fn walk(ws: &[W], out: &mut HashMap<String, Vec<Branch>>) {
            for w in ws {
                if let Write::Each { branches, .. } = &w.write {
                    if !branches.is_empty() {
                        out.entry(w.at.clone()).or_insert_with(|| branches.clone());
                    }
                    for b in branches {
                        walk(&b.writes, out);
                    }
                }
            }
        }
        for p in paths {
            if let Outcome::Done { writes } = &p.outcome {
                walk(writes, &mut bodies);
            }
        }
        Paths { by_tape, ids, bodies }
    }
}

#[allow(dead_code)]
fn _unused(_: Rc<()>) {}

// ---------------------------------------------------------------- compiled landings

/// The kinds of value a slot holds (a uuid's text apart from other text: it renders as `::uuid`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Tag {
    Null,
    False,
    True,
    Int,
    Uuid,
    Text,
    /// An enum's label the planner also writes on its own (a variant's name): kept as it is.
    Label(u32),
    /// A group's list of values (`each`), one slot whatever its length.
    List,
}

thread_local! {
    /// The labels of the deed being compiled or bound.
    pub static LABELS: std::cell::RefCell<std::sync::Arc<Vec<String>>> = std::cell::RefCell::new(Default::default());
}

pub fn is_uuid(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 36 && b.iter().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() })
}

pub fn tag(v: &Value) -> Tag {
    if let Value::Text(t) = v {
        if let Some(i) = LABELS.with(|l| l.borrow().iter().position(|x| x == t)) {
            return Tag::Label(i as u32);
        }
    }
    match v {
        Value::Null => Tag::Null,
        Value::Bool(false) => Tag::False,
        Value::Bool(true) => Tag::True,
        Value::Int(_) => Tag::Int,
        Value::Text(t) if is_uuid(t) => Tag::Uuid,
        Value::Text(_) => Tag::Text,
        Value::List(_) => Tag::List,
    }
}

pub fn tag_no(t: Tag) -> u32 {
    match t {
        Tag::Null => 0,
        Tag::False => 1,
        Tag::True => 2,
        Tag::Int => 3,
        Tag::Uuid => 4,
        Tag::Text => 5,
        Tag::List => 6,
        Tag::Label(i) => 100 + i,
    }
}

// Two midnights far past any real instant, low enough that a sum of three stand-ins does not
// overflow; the stand-ins of ranks `r` spaced by `r*M + r*r` days, so every sum and every
// difference of two of them is a different number (a value the planner computes from two slots is
// found by it: `Bind::Derived`), in each of two spacings (a recipe must hold in both).
pub const DAY_US: i64 = 86_400_000_000;
pub const BASE_A: i64 = 23_148_148 * DAY_US;
pub const BASE_B: i64 = 25_000_000 * DAY_US;

/// The stand-in for the value of rank `r` among values of its kind: sorts as the values do.
pub fn stand_in(t: Tag, r: u32) -> Value {
    stand_in_v(t, r, false)
}

pub fn stand_in_v(t: Tag, r: u32, alt: bool) -> Value {
    let r64 = r as i64;
    match t {
        Tag::Null => Value::Null,
        Tag::False => Value::Bool(false),
        Tag::True => Value::Bool(true),
        Tag::Int if !alt => Value::Int(BASE_A + (r64 * 10_007 + r64 * r64) * DAY_US),
        Tag::Int => Value::Int(BASE_B + (r64 * 10_009 + 3 * r64 * r64) * DAY_US),
        Tag::Uuid => Value::Text(format!("ffffffff-ffff-4fff-bfff-{r:012x}")),
        Tag::Text => Value::Text(format!("\u{1}s{r:06}\u{1}")),
        Tag::Label(i) => Value::Text(LABELS.with(|l| l.borrow().get(i as usize).cloned().unwrap_or_default())),
        Tag::List => Value::List(vec![]),
    }
}

/// A value the planner computes from two slots (`a + b`, `a - b`), as it does.
pub fn derived(op: BinOp, a: &Value, b: &Value) -> Option<Value> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(Value::Int(match op {
            BinOp::Add => x.checked_add(*y)?,
            _ => x.checked_sub(*y)?,
        })),
        _ => None,
    }
}

/// The one recipe `slot op slot` that gives `want_a` under the first stand-ins and `want_b` under
/// the second (`reps`: one slot per number's rank); `None` where none does, or more than one.
pub fn recipe(reps: &[usize], sa: &dyn Fn(usize) -> Value, sb: &dyn Fn(usize) -> Value, hit: &dyn Fn(&Value, &Value) -> bool) -> Option<(BinOp, usize, usize)> {
    let mut found: Vec<(BinOp, usize, usize)> = Vec::new();
    for (x, &i) in reps.iter().enumerate() {
        for (y, &j) in reps.iter().enumerate() {
            for op in [BinOp::Add, BinOp::Sub] {
                if op == BinOp::Add && y < x {
                    continue;
                }
                if let (Some(a), Some(b)) = (derived(op, &sa(i), &sa(j)), derived(op, &sb(i), &sb(j))) {
                    if hit(&a, &b) {
                        found.push((op, i, j));
                    }
                }
            }
        }
    }
    (found.len() == 1).then(|| found[0])
}

/// A model's values, every leaf in order: what a compiled landing is keyed and bound by.
#[derive(Default)]
pub struct Slots {
    pub vals: Vec<Value>,
    /// A list's place: its length (its items follow it).
    pub lists: Vec<Option<usize>>,
}

/// Where a compiled landing's values are read from: a model's slots, or a path program's registers
/// (`prog::PSlots`), without the model.
pub trait SlotSrc {
    fn n(&self) -> usize;
    fn scalar(&self, i: usize) -> &Value;
    fn list_len(&self, i: usize) -> Option<usize>;
    /// The value at `i` (a list rebuilt from its items); and the next place.
    fn value_at(&self, i: usize) -> (Value, usize) {
        match self.list_len(i) {
            Some(n) => {
                let mut j = i + 1;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    let (v, next) = self.value_at(j);
                    items.push(v);
                    j = next;
                }
                (Value::List(items), j)
            }
            None => (self.scalar(i).clone(), i + 1),
        }
    }
}

impl SlotSrc for Slots {
    fn n(&self) -> usize {
        self.vals.len()
    }
    fn scalar(&self, i: usize) -> &Value {
        &self.vals[i]
    }
    fn list_len(&self, i: usize) -> Option<usize> {
        self.lists.get(i).copied().flatten()
    }
}

impl Slots {
    /// The value at `i` (a list rebuilt from its items), each scalar given by `f`; and the next place.
    pub fn value_at(&self, i: usize, f: &dyn Fn(usize) -> Value) -> (Value, usize) {
        match self.lists.get(i).copied().flatten() {
            Some(n) => {
                let mut j = i + 1;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    let (v, next) = self.value_at(j, f);
                    items.push(v);
                    j = next;
                }
                (Value::List(items), j)
            }
            None => (f(i), i + 1),
        }
    }

    /// Each scalar's kind and rank among the values of its kind (equal values, equal rank).
    pub fn classes(&self) -> Vec<(Tag, u32)> {
        // one sort by kind and value: equal values one rank, ranks in their order
        let tags: Vec<Tag> = self.vals.iter().map(tag).collect();
        let mut idx: Vec<usize> = (0..self.vals.len()).collect();
        let cmp = |a: &usize, b: &usize| {
            tags[*a].cmp(&tags[*b]).then_with(|| match (&self.vals[*a], &self.vals[*b]) {
                (Value::Int(x), Value::Int(y)) => x.cmp(y),
                (Value::Text(x), Value::Text(y)) => x.cmp(y),
                (Value::List(x), Value::List(y)) => format!("{x:?}").cmp(&format!("{y:?}")),
                _ => std::cmp::Ordering::Equal,
            })
        };
        idx.sort_by(cmp);
        let mut out = vec![(Tag::Null, 0u32); self.vals.len()];
        let mut r = 0u32;
        for (k, &i) in idx.iter().enumerate() {
            if k > 0 {
                let j = idx[k - 1];
                if tags[j] != tags[i] {
                    r = 0;
                } else if cmp(&j, &i) != std::cmp::Ordering::Equal {
                    r += 1;
                }
            }
            out[i] = (tags[i], r);
        }
        out
    }

    pub fn key(&self) -> Vec<u32> {
        self.classes().into_iter().flat_map(|(t, r)| match t {
            Tag::Label(i) => [100 + i, r],
            t => [tag_no(t), r],
        }).collect()
    }
}

/// Walk a value of the model: its slot recorded, and (`stand`) the stand-in put in its place.
pub fn val_slot(v: &Value, slots: &mut Slots, stand: Option<&dyn Fn(usize) -> Value>) -> Value {
    match v {
        Value::List(items) => {
            // a list's length shapes the statement (in the key); its items are values like any other
            slots.vals.push(Value::Int(-(items.len() as i64) - 1));
            slots.lists.push(Some(items.len()));
            Value::List(items.iter().map(|i| val_slot(i, slots, stand)).collect())
        }
        v => {
            let i = slots.vals.len();
            slots.vals.push(v.clone());
            slots.lists.push(None);
            match stand {
                Some(f) => f(i),
                None => v.clone(),
            }
        }
    }
}

/// A value's slot: a group's list (`each`) one slot of its own, any other value as `val_slot` takes
/// it.
fn slot_of(e: &Expr, v: &Value, slots: &mut Slots, stand: Option<&dyn Fn(usize) -> Value>) -> Value {
    if !is_each(e) {
        return val_slot(v, slots, stand);
    }
    let i = slots.vals.len();
    slots.vals.push(v.clone());
    slots.lists.push(None);
    match stand {
        Some(f) => f(i),
        None => v.clone(),
    }
}

pub fn expr_slots(e: &Expr, slots: &mut Slots, stand: Option<&dyn Fn(usize) -> Value>) -> Expr {
    match e {
        Expr::Lit(v) => Expr::Lit(val_slot(v, slots, stand)),
        Expr::Call { name, args, val: Some(v), f } if name == EACH => Expr::Call { name: name.clone(), args: args.clone(), val: Some(slot_of(e, v, slots, stand)), f: *f },
        Expr::Call { name, args, val, f } if name == EACH_LEN => Expr::Call { name: name.clone(), args: args.iter().map(|a| expr_slots(a, slots, stand)).collect(), val: val.clone(), f: *f },
        Expr::Field { src, field, val } => {
            let src = match src {
                Src::Rec { kind, key } => Src::Rec { kind: kind.clone(), key: key.iter().map(|(c, k)| (c.clone(), expr_slots(k, slots, stand))).collect() },
                Src::Aggregate { sel, order } => Src::Aggregate { sel: Box::new(sel_slots(sel, slots, stand)), order: order.clone() },
                o => o.clone(),
            };
            Expr::Field { src, field: field.clone(), val: val.as_ref().map(|v| val_slot(v, slots, stand)) }
        }
        Expr::Agg { sel, op, field, val } => Expr::Agg { sel: Box::new(sel_slots(sel, slots, stand)), op: *op, field: field.clone(), val: val.as_ref().map(|v| val_slot(v, slots, stand)) },
        Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(expr_slots(l, slots, stand)), r: Box::new(expr_slots(r, slots, stand)) },
        Expr::Call { name, args, val, f } => Expr::Call { name: name.clone(), args: args.iter().map(|a| expr_slots(a, slots, stand)).collect(), val: val.as_ref().map(|v| val_slot(v, slots, stand)), f: *f },
        Expr::If { test, then, els } => Expr::If { test: Box::new(atom_slots(test, slots, stand)), then: Box::new(expr_slots(then, slots, stand)), els: Box::new(expr_slots(els, slots, stand)) },
        o => o.clone(),
    }
}

pub fn sel_slots(s: &SelRef, slots: &mut Slots, stand: Option<&dyn Fn(usize) -> Value>) -> SelRef {
    let mut out = s.clone();
    for l in out.pred.iter_mut().flatten() {
        l.atom = atom_slots(&l.atom, slots, stand);
    }
    out.limit = s.limit.as_ref().map(|l| expr_slots(l, slots, stand));
    out.within = s.within.as_ref().map(|w| Box::new(sel_slots(w, slots, stand)));
    out
}

pub fn atom_slots(a: &Atom, slots: &mut Slots, stand: Option<&dyn Fn(usize) -> Value>) -> Atom {
    match a {
        Atom::Cmp { l, op, r } => Atom::Cmp { l: expr_slots(l, slots, stand), op: *op, r: expr_slots(r, slots, stand) },
        Atom::Truth(e) => Atom::Truth(expr_slots(e, slots, stand)),
        Atom::Null(e) => Atom::Null(expr_slots(e, slots, stand)),
        Atom::Variant { e, of } => Atom::Variant { e: expr_slots(e, slots, stand), of: of.clone() },
        Atom::In { e, list } => Atom::In { e: expr_slots(e, slots, stand), list: expr_slots(list, slots, stand) },
        Atom::Exists { kind, key } => Atom::Exists { kind: kind.clone(), key: key.iter().map(|(c, k)| (c.clone(), expr_slots(k, slots, stand))).collect() },
        Atom::NonEmpty(s) => Atom::NonEmpty(sel_slots(s, slots, stand)),
    }
}

pub type Model = (Vec<Asked>, Vec<LockRef>, Vec<W>);

pub fn write_slots(w: &Write, slots: &mut Slots, stand: Option<&dyn Fn(usize) -> Value>, written: &mut Vec<Option<Value>>) -> Write {
    let fs = |v: &[(String, Expr)], slots: &mut Slots, written: &mut Vec<Option<Value>>| -> Vec<(String, Expr)> {
        v.iter()
            .map(|(c, e)| {
                // the written value itself, a slot of its own (rendered as one literal); where it
                // names the value it replaces (`old + r`, `max(old, r)`): `r`'s value
                let wv = match old_operand(e) {
                    Some(r) => r.val().map(|v| slot_of(r, &v, slots, stand)),
                    None if e.mentions_old() => None,
                    None => e.val().map(|v| slot_of(e, &v, slots, stand)),
                };
                written.push(wv);
                (c.clone(), expr_slots(e, slots, stand))
            })
            .collect()
    };
    match w {
        Write::Insert { kind, fields, same, on } => Write::Insert { kind: kind.clone(), fields: fs(fields, slots, written), same: *same, on: on.clone() },
        Write::Set { kind, key, sets, if_absent } => {
            let key = key.iter().map(|(c, k)| (c.clone(), expr_slots(k, slots, stand))).collect();
            let sets = fs(sets, slots, written);
            let if_absent = if_absent.as_ref().map(|r| fs(r, slots, written));
            Write::Set { kind: kind.clone(), key, sets, if_absent }
        }
        Write::Delete { kind, key, if_present } => Write::Delete { kind: kind.clone(), key: key.iter().map(|(c, k)| (c.clone(), expr_slots(k, slots, stand))).collect(), if_present: *if_present },
        Write::DeleteWhere { sel } => Write::DeleteWhere { sel: sel_slots(sel, slots, stand) },
        Write::Message { kind, fields } => Write::Message { kind: kind.clone(), fields: fs(fields, slots, written) },
        Write::Take { kind, among, used, share, refuses, taken, fields, part } => {
            let among = among.iter().map(|(c, k)| (c.clone(), expr_slots(k, slots, stand))).collect();
            Write::Take { kind: kind.clone(), among, used: used.clone(), share: share.clone(), refuses: refuses.clone(), taken: taken.clone(), fields: fs(fields, slots, written), part: part.clone() }
        }
        o => o.clone(),
    }
}

/// A set that names the value it replaces by a function the keeper computes (`old + r`, `max(old,
/// r)`): `r`, whose value is a written value of its own (a slot, rendered through the written
/// values: equal to an upsert's inserted value where it is that value).
pub fn old_operand(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::Bin { op: BinOp::Add | BinOp::Max | BinOp::Min, l, r } if **l == Expr::Old && !r.mentions_old() => Some(r),
        _ => None,
    }
}

/// The model's slots alone, in `slots_of`'s order, nothing rebuilt.
pub fn collect_slots(m: &Model) -> Slots {
    fn v(x: &Value, s: &mut Slots) {
        match x {
            Value::List(items) => {
                s.vals.push(Value::Int(-(items.len() as i64) - 1));
                s.lists.push(Some(items.len()));
                for i in items {
                    v(i, s);
                }
            }
            x => {
                s.vals.push(x.clone());
                s.lists.push(None);
            }
        }
    }
    fn e(x: &Expr, s: &mut Slots) {
        match x {
            Expr::Lit(val) => v(val, s),
            Expr::Field { src, val, .. } => {
                match src {
                    Src::Rec { key, .. } => key.iter().for_each(|(_, k)| e(k, s)),
                    Src::Aggregate { sel, .. } => sl(sel, s),
                    _ => {}
                }
                if let Some(val) = val {
                    v(val, s)
                }
            }
            Expr::Agg { sel, val, .. } => {
                sl(sel, s);
                if let Some(val) = val {
                    v(val, s)
                }
            }
            Expr::Bin { l, r, .. } => {
                e(l, s);
                e(r, s)
            }
            Expr::Call { name, val: Some(val), .. } if name == EACH => {
                s.vals.push(val.clone());
                s.lists.push(None);
            }
            Expr::Call { name, args, .. } if name == EACH_LEN => args.iter().for_each(|a| e(a, s)),
            Expr::Call { args, val, .. } => {
                args.iter().for_each(|a| e(a, s));
                if let Some(val) = val {
                    v(val, s)
                }
            }
            Expr::If { test, then, els } => {
                a(test, s);
                e(then, s);
                e(els, s)
            }
            _ => {}
        }
    }
    fn sl(x: &SelRef, s: &mut Slots) {
        for l in x.pred.iter().flatten() {
            a(&l.atom, s);
        }
        if let Some(l) = &x.limit {
            e(l, s);
        }
        if let Some(w) = &x.within {
            sl(w, s);
        }
    }
    fn a(x: &Atom, s: &mut Slots) {
        match x {
            Atom::Cmp { l, r, .. } => {
                e(l, s);
                e(r, s)
            }
            Atom::Truth(x) | Atom::Null(x) | Atom::Variant { e: x, .. } => e(x, s),
            Atom::In { e: x, list } => {
                e(x, s);
                e(list, s)
            }
            Atom::Exists { key, .. } => key.iter().for_each(|(_, k)| e(k, s)),
            Atom::NonEmpty(sel) => sl(sel, s),
        }
    }
    let mut s = Slots::default();
    for x in &m.0 {
        a(&x.atom, &mut s);
    }
    for c in &m.1 {
        c.key.iter().for_each(|(_, k)| e(k, &mut s));
    }
    for w in &m.2 {
        let fs = |f: &[(String, Expr)], s: &mut Slots| {
            for (_, x) in f {
                let wv = match old_operand(x) {
                    Some(r) => r.val().map(|val| (is_each(r), val)),
                    None if x.mentions_old() => None,
                    None => x.val().map(|val| (is_each(x), val)),
                };
                match wv {
                    Some((true, val)) => {
                        s.vals.push(val);
                        s.lists.push(None);
                    }
                    Some((false, val)) => v(&val, s),
                    None => {}
                }
                e(x, s);
            }
        };
        match &w.write {
            Write::Insert { fields, .. } | Write::Message { fields, .. } => fs(fields, &mut s),
            Write::Set { key, sets, if_absent, .. } => {
                key.iter().for_each(|(_, k)| e(k, &mut s));
                fs(sets, &mut s);
                if let Some(r) = if_absent {
                    fs(r, &mut s);
                }
            }
            Write::Delete { key, .. } => key.iter().for_each(|(_, k)| e(k, &mut s)),
            Write::DeleteWhere { sel } => sl(sel, &mut s),
            Write::Take { among, fields, .. } => {
                among.iter().for_each(|(_, k)| e(k, &mut s));
                fs(fields, &mut s);
            }
            _ => {}
        }
    }
    s
}

/// The model's slots, and (`stand`) the model with stand-ins and its written values apart.
pub fn slots_of(m: &Model, stand: Option<&dyn Fn(usize) -> Value>) -> (Slots, Model, Vec<Option<Value>>) {
    let mut slots = Slots::default();
    let mut written = Vec::new();
    let asked = m.0.iter().map(|a| Asked { atom: atom_slots(&a.atom, &mut slots, stand), ..a.clone() }).collect();
    let claims = m.1.iter().map(|c| LockRef { key: c.key.iter().map(|(k, e)| (k.clone(), expr_slots(e, &mut slots, stand))).collect(), ..c.clone() }).collect();
    let writes = m.2.iter().map(|w| W { write: write_slots(&w.write, &mut slots, stand, &mut written), ..w.clone() }).collect();
    (slots, (asked, claims, writes), written)
}

/// A model's identity for its compiled landing: the model with each value replaced by the stand-in
/// of its kind and rank (`Template::compile`'s), written out. Two models with the same identity
/// render the same landing function, each bound with its own values.
pub fn model_key(m: &Model, slots: &Slots) -> String {
    // a group's list by its summary: the same key for any number of records
    let st = stand_ins(slots, &|_| false, false, false, true);
    let stand = |i: usize| -> Value { st[i].clone() };
    let (_, standing, written) = slots_of(m, Some(&stand));
    format!("{standing:?}|{written:?}")
}

/// The written values' expressions, by address, given their stand-ins (`sql::with_written_values`).
pub fn written_by_address(m: &Model, written: &[Option<Value>]) -> HashMap<usize, Value> {
    let mut out = HashMap::new();
    let mut i = 0;
    let mut take = |fs: &[(String, Expr)], out: &mut HashMap<usize, Value>| {
        for (_, e) in fs {
            if let Some(Some(v)) = written.get(i) {
                let at = old_operand(e).unwrap_or(e);
                out.insert(at as *const Expr as usize, v.clone());
            }
            i += 1;
        }
    };
    for w in &m.2 {
        match &w.write {
            Write::Insert { fields, .. } | Write::Message { fields, .. } | Write::Take { fields, .. } => take(fields, &mut out),
            Write::Set { sets, if_absent, .. } => {
                take(sets, &mut out);
                if let Some(r) = if_absent {
                    take(r, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

/// The texts the landing records owed work with, in its order (`mithaq_planner::sql::landing`'s).
pub fn owed_texts(m: &Model, dep: &mithaq_planner::Deployment) -> Vec<String> {
    let mut out = Vec::new();
    let vals = |v: &[(String, Expr)]| -> Vec<(String, Value)> { v.iter().filter_map(|(f, e)| e.val().map(|x| (f.clone(), x))).collect() };
    let primary = crate::cx::primary_arena(dep);
    for w in &m.2 {
        if dep.arena_of(w.write.kind()) == primary && !matches!(w.step, Step::Outbox { .. } | Step::Before) {
            continue;
        }
        let (key, fields) = match &w.write {
            Write::Insert { kind, fields, .. } => {
                let fs = vals(fields);
                let key = kind_info(kind).map(|i| fs.iter().filter(|(f, _)| i.key.contains(&f.as_str())).cloned().collect()).unwrap_or_default();
                (key, fs)
            }
            Write::Set { key, sets, .. } => (vals(key), vals(sets)),
            Write::Delete { key, .. } => (vals(key), vec![]),
            _ => (vec![], vec![]),
        };
        out.push(crate::landing::vals_text(&key));
        out.push(crate::landing::vals_text(&fields));
        // the mark's key (`mark_key`), where the step has a mark
        if let Step::Outbox { mark: Some(i), .. } = &w.step {
            if let Some(m) = m.2.get(*i).filter(|m| m.mark_of.is_some()) {
                let key = match &m.write {
                    Write::Insert { kind, fields, .. } => {
                        let fs = vals(fields);
                        kind_info(kind).map(|i| fs.into_iter().filter(|(f, _)| i.key.contains(&f.as_str())).collect()).unwrap_or_default()
                    }
                    Write::Set { key, .. } | Write::Delete { key, .. } => vals(key),
                    _ => vec![],
                };
                out.push(crate::landing::vals_text(&key));
            }
        }
    }
    out
}


/// An owed record's fields as text (`[["field", value], ..]`), as the landing records it.
pub fn vals_text(v: &[(String, Value)]) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

// ---------------------------------------------------------------- groups

/// A group's values (`each`): the values one column takes across the records a loop writes, one
/// slot whatever their number. The SQL writer renders it as one array.
pub const EACH: &str = "\u{1}each";
/// A request list's length, rendered as the array's (`cardinality`), no slot of its own.
pub const EACH_LEN: &str = "\u{1}each_len";

pub fn is_each(e: &Expr) -> bool {
    matches!(e, Expr::Call { name, .. } if name == EACH)
}

pub fn each_of(items: Vec<Value>) -> Expr {
    Expr::Call { name: EACH.into(), args: vec![], val: Some(Value::List(items)), f: None }
}

/// The writes a loop makes, by their place in the source (`W::at`): those of an `each` body, an
/// `insert_all`/`replace_all`, or a write naming a request list's item (`answers[*]`).
pub fn loop_sites(paths: &[PathModel]) -> std::collections::BTreeSet<String> {
    fn walk(ws: &[W], inside: bool, out: &mut std::collections::BTreeSet<String>) {
        for w in ws {
            let item = |fs: &[(String, Expr)]| fs.iter().any(|(_, e)| has_item(e));
            let per_item = match &w.write {
                Write::Each { branches, .. } => {
                    for b in branches {
                        walk(&b.writes, true, out);
                    }
                    false
                }
                Write::InsertAll { .. } | Write::ReplaceAll { .. } => true,
                Write::Insert { fields, .. } | Write::Message { fields, .. } => item(fields),
                Write::Set { key, sets, if_absent, .. } => item(key) || item(sets) || if_absent.as_deref().is_some_and(item),
                Write::Delete { key, .. } => item(key),
                Write::DeleteWhere { .. } => false,
                Write::Take { among, fields, .. } => item(among) || item(fields),
            };
            if inside || per_item {
                out.insert(w.at.clone());
            }
        }
    }
    let mut out: std::collections::BTreeSet<String> = Default::default();
    for p in paths {
        if let Outcome::Done { writes } = &p.outcome {
            walk(writes, false, &mut out);
        }
    }
    out
}

/// Two writes of one loop with the same shape: one kind and operation, the same fields named.
fn same_shape(a: &W, b: &W) -> bool {
    let names = |fs: &[(String, Expr)]| fs.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>();
    let old = |fs: &[(String, Expr)]| fs.iter().map(|(_, e)| old_operand(e).map(|_| std::mem::discriminant(e))).collect::<Vec<_>>();
    if a.at != b.at || a.site != b.site || !matches!(b.step, Step::Deciding) || b.mark_of.is_some() {
        return false;
    }
    match (&a.write, &b.write) {
        (Write::Insert { kind: k1, fields: f1, same: s1, on: o1 }, Write::Insert { kind: k2, fields: fast, same: s2, on: o2 }) => k1 == k2 && s1 == s2 && o1 == o2 && names(f1) == names(fast),
        (Write::Set { kind: k1, key: y1, sets: s1, if_absent: i1 }, Write::Set { kind: k2, key: y2, sets: s2, if_absent: i2 }) => {
            k1 == k2 && names(y1) == names(y2) && names(s1) == names(s2) && old(s1) == old(s2) && i1.as_deref().map(names) == i2.as_deref().map(names)
        }
        (Write::Delete { kind: k1, key: y1, if_present: p1 }, Write::Delete { kind: k2, key: y2, if_present: p2 }) => k1 == k2 && p1 == p2 && names(y1) == names(y2),
        _ => false,
    }
}

/// One column of a run: every item's value, as one group (`old + r`: `r`'s values).
fn column(es: &[&Expr]) -> Option<Expr> {
    match old_operand(es[0]) {
        Some(_) => {
            let Expr::Bin { op, .. } = es[0] else { return None };
            let rs: Option<Vec<Value>> = es.iter().map(|e| match e {
                Expr::Bin { op: o, .. } if o == op => old_operand(e).and_then(|r| r.val()),
                _ => None,
            }).collect();
            Some(Expr::Bin { op: *op, l: Box::new(Expr::Old), r: Box::new(each_of(rs?)) })
        }
        None if es.iter().any(|e| e.mentions_old()) => None,
        None => {
            let vs: Option<Vec<Value>> = es.iter().map(|e| e.val().filter(|v| !matches!(v, Value::List(_)))).collect();
            Some(each_of(vs?))
        }
    }
}

/// A run of writes of one loop as one write whose values are groups; `None` where a value is
/// not a value (unresolved), or two records share a key (one statement cannot write a record
/// twice: the loop's writes stay one by one).
fn merge_run(run: &[W]) -> Option<W> {
    let cols = |pick: &dyn Fn(&Write) -> &[(String, Expr)]| -> Option<Vec<(String, Expr)>> {
        let first = pick(&run[0].write);
        (0..first.len()).map(|c| Some((first[c].0.clone(), column(&run.iter().map(|w| &pick(&w.write)[c].1).collect::<Vec<_>>())?))).collect()
    };
    let key_of = |w: &Write| -> Vec<Option<Value>> {
        match w {
            Write::Set { key, .. } | Write::Delete { key, .. } => key.iter().map(|(_, e)| e.val()).collect(),
            Write::Insert { kind, fields, on, .. } => {
                let keys: Vec<String> = if on.is_empty() { kind_info(kind).map(|i| i.key.iter().map(|k| k.to_string()).collect()).unwrap_or_default() } else { on.clone() };
                keys.iter().map(|k| fields.iter().find(|(f, _)| f == k).and_then(|(_, e)| e.val())).collect()
            }
            _ => vec![],
        }
    };
    let mut seen = std::collections::HashSet::new();
    for w in run {
        let k = key_of(&w.write);
        if k.iter().any(|v| v.is_none()) || !seen.insert(format!("{k:?}")) {
            return None;
        }
    }
    let write = match &run[0].write {
        Write::Insert { kind, same, on, .. } => Write::Insert { kind: kind.clone(), fields: cols(&|w| match w { Write::Insert { fields, .. } => fields, _ => &[] })?, same: *same, on: on.clone() },
        Write::Set { kind, if_absent, .. } => Write::Set {
            kind: kind.clone(),
            key: cols(&|w| match w { Write::Set { key, .. } => key, _ => &[] })?,
            sets: cols(&|w| match w { Write::Set { sets, .. } => sets, _ => &[] })?,
            if_absent: match if_absent {
                Some(_) => Some(cols(&|w| match w { Write::Set { if_absent: Some(r), .. } => r, _ => &[] })?),
                None => None,
            },
        },
        Write::Delete { kind, if_present, .. } => Write::Delete { kind: kind.clone(), key: cols(&|w| match w { Write::Delete { key, .. } => key, _ => &[] })?, if_present: *if_present },
        _ => return None,
    };
    Some(W { write, ..run[0].clone() })
}

/// A request list in a question (`x IN list`, `len(list)`): its values one group.
fn each_lists(a: &Atom) -> Atom {
    fn flat(v: &Value) -> Option<Vec<Value>> {
        match v {
            Value::List(items) if items.iter().all(|i| !matches!(i, Value::List(_))) => Some(items.clone()),
            _ => None,
        }
    }
    map_atom(a, &mut |x| match x {
        Expr::Lit(v) => flat(v).map(each_of),
        Expr::Call { name, args, val, f: None } if name == "len" && args.len() == 1 => {
            let items = args[0].val().as_ref().and_then(flat)?;
            Some(Expr::Call { name: EACH_LEN.into(), args: vec![each_of(items)], val: val.clone(), f: None })
        }
        _ => None,
    })
}

/// The model with each loop's writes grouped: a run of writes one loop made (`loops`: their
/// places), one after another with one shape, as one write whose values are groups (each column's
/// values, one per record), and the request lists its questions name as groups too. The questions
/// the grouped values came from (`mithaq_planner::value_questions`) are kept as questions. `None`
/// where nothing is grouped. One landing then serves any number of records.
pub fn group_model(m: &Model, loops: &std::collections::BTreeSet<String>) -> Option<Model> {
    let ws = &m.2;
    let mut out: Vec<W> = Vec::with_capacity(ws.len());
    let mut place: Vec<usize> = Vec::with_capacity(ws.len());
    let mut asked = m.0.clone();
    let mut grouped = false;
    let mut i = 0;
    while i < ws.len() {
        let w = &ws[i];
        if loops.contains(&w.at) && matches!(w.step, Step::Deciding) && w.mark_of.is_none() && matches!(w.write, Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. }) {
            let mut j = i + 1;
            while j < ws.len() && same_shape(w, &ws[j]) {
                j += 1;
            }
            if let Some(g) = merge_run(&ws[i..j]) {
                for v in mithaq_planner::value_questions(&ws[i..j]) {
                    if !asked.iter().any(|a| a.atom == v.atom) {
                        asked.push(v);
                    }
                }
                place.extend(std::iter::repeat_n(out.len(), j - i));
                out.push(g);
                grouped = true;
                i = j;
                continue;
            }
        }
        place.push(out.len());
        out.push(w.clone());
        i += 1;
    }
    if !grouped {
        return None;
    }
    for w in out.iter_mut() {
        w.mark_of = w.mark_of.and_then(|k| place.get(k).copied());
        if let Step::Outbox { mark: Some(k), .. } = &mut w.step {
            *k = place.get(*k).copied().unwrap_or(*k);
        }
    }
    let asked = asked.iter().map(|a| Asked { atom: each_lists(&a.atom), ..a.clone() }).collect();
    Some((asked, m.1.clone(), out))
}


/// Each slot's stand-in: a scalar its class's (`pinned`: its own value); a group's list, each item
/// the stand-in of the key it equals among the scalars, else one of its own (a fresh rank per
/// value; flags, nothing and labels as they are). `extra`: one more fresh item in each list (to
/// check the landing's shape the same at another length). `summary`: a list as the set of the
/// scalars' stand-ins it holds and one mark for every other item (the same for any number of
/// records: the key a compiled landing is found by).
pub fn stand_ins(slots: &Slots, pinned: &dyn Fn(usize) -> bool, alt: bool, extra: bool, summary: bool) -> Vec<Value> {
    let classes = slots.classes();
    let mut out: Vec<Value> = (0..slots.vals.len())
        .map(|i| {
            let (t, r) = classes[i];
            if pinned(i) { slots.vals[i].clone() } else { stand_in_v(t, r, alt) }
        })
        .collect();
    let mut keys: HashMap<String, Value> = HashMap::new();
    for i in 0..slots.vals.len() {
        if slots.lists[i].is_none() && matches!(tag(&slots.vals[i]), Tag::Uuid | Tag::Int | Tag::Text) {
            keys.entry(format!("{:?}", slots.vals[i])).or_insert_with(|| out[i].clone());
        }
    }
    let mut fresh: HashMap<String, Value> = HashMap::new();
    let mut next: HashMap<Tag, u32> = HashMap::new();
    let new_item = |t: Tag, next: &mut HashMap<Tag, u32>| {
        let n = next.entry(t).or_insert(0);
        *n += 1;
        stand_in_v(t, 2000 + *n, alt)
    };
    for i in 0..slots.vals.len() {
        let Value::List(items) = &slots.vals[i] else { continue };
        if slots.lists[i].is_some() {
            continue;
        }
        let mut st: Vec<Value> = Vec::with_capacity(items.len() + 1);
        let mut marks = std::collections::BTreeSet::new();
        for it in items {
            let t = tag(it);
            let v = match t {
                Tag::Null | Tag::False | Tag::True | Tag::Label(_) | Tag::List => it.clone(),
                Tag::Uuid | Tag::Int | Tag::Text if keys.contains_key(&format!("{it:?}")) => {
                    let v = keys[&format!("{it:?}")].clone();
                    marks.insert(format!("{v:?}"));
                    st.push(v);
                    continue;
                }
                // equal values, one stand-in, across lists too: a group's set and the record it
                // inserts name the same values (`EXCLUDED`); a list bound by such a stand-in
                // carries the equality to every request it binds (`Template::fits`)
                _ => {
                    let k = format!("{it:?}");
                    match fresh.get(&k) {
                        Some(v) => v.clone(),
                        None => {
                            let v = new_item(t, &mut next);
                            fresh.insert(k, v.clone());
                            v
                        }
                    }
                }
            };
            marks.insert(format!("{:?}", if t == Tag::Uuid { Tag::Uuid } else { Tag::Text }));
            st.push(v);
        }
        if extra {
            // equal lists, one more item alike
            let k = format!("extra:{items:?}");
            st.push(match items.first().map(tag) {
                Some(t @ (Tag::Uuid | Tag::Int | Tag::Text)) => match fresh.get(&k) {
                    Some(v) => v.clone(),
                    None => {
                        let v = new_item(t, &mut next);
                        fresh.insert(k, v.clone());
                        v
                    }
                },
                Some(_) => items[0].clone(),
                None => Value::Null,
            });
        }
        out[i] = if summary { Value::List(marks.into_iter().map(Value::Text).collect()) } else { Value::List(st) };
    }
    out
}
