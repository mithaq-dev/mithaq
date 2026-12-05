//! (moved from `mithaq_runtime::f2`) The Postgres adapter's read plan: per deed, the reads its
//! traced paths make, as shaped statements bound to the request's values by name; the rows merged
//! into the concrete run's snapshot.

use crate::conn::{Param, Shaped, Stmt, P, PT};
use mithaq_runtime::cx::Cx;
use mithaq_runtime::fast::{eval, map_deep, map_sel, put_rec, rows_for, Inputs};
use mithaq_runtime::Memory;
use mithaq::*; use mithaq::inspect::*;
use crate::sql::{self, Part};
use mithaq_planner::Compiled;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;


pub const PG_EPOCH_US: i64 = 946_684_800_000_000;
pub const PG_EPOCH_DAYS: i64 = 10_957;
pub const DAY_US: i64 = 86_400_000_000;

// ---------------------------------------------------------------- values as parameters

/// A value as the parameter of type `ty` carries it.
pub fn to_p(ty: PT, v: &Value) -> Result<P, String> {
    Ok(match (ty, v) {
        (_, Value::Null) => P::Null,
        (PT::Uuid, Value::Text(s)) => P::Uuid(crate::conn::parse_uuid(s)?),
        (PT::Ts, Value::Int(us)) => P::Ts(us - PG_EPOCH_US),
        (PT::Date, Value::Int(us)) => P::Date((us.div_euclid(DAY_US) - PG_EPOCH_DAYS) as i32),
        (PT::I8, Value::Int(i)) => P::I8(*i),
        (PT::Text, Value::Text(s)) => P::Text(s.clone()),
        (PT::Text, Value::Int(i)) => P::Text(i.to_string()),
        (PT::Text, Value::Bool(b)) => P::Text(b.to_string()),
        (PT::Bool, Value::Bool(b)) => P::Bool(*b),
        (PT::UuidA | PT::TsA | PT::DateA | PT::I8A | PT::TextA, Value::List(items)) => {
            let e = match ty {
                PT::UuidA => PT::Uuid,
                PT::TsA => PT::Ts,
                PT::DateA => PT::Date,
                PT::I8A => PT::I8,
                _ => PT::Text,
            };
            P::Arr(items.iter().map(|x| to_p(e, x)).collect::<Result<_, _>>()?)
        }
        (t, v) => return Err(format!("a {v:?} for a {t:?} parameter")),
    })
}

/// A value as its literal's text (shown; an array's text in a landing function).
pub fn raw_of(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Text(t) => Some(t.clone()),
        Value::Int(i) => Some(i.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::List(_) => Some(sql::lit(v).trim_matches('\'').replace("''", "'")),
    }
}

// ---------------------------------------------------------------- the read plan

/// One read of the plan.
pub struct PlanRead {
    pub what: What,
    pub shape: Shaped,
    /// Per parameter: the request's value it takes (else the shape's own constant).
    pub binds: Vec<Option<(String, PT)>>,
}

pub enum What {
    /// A record by a key of the request's values (symbolic: inputs).
    Rec { kind: &'static str, key: Vec<(String, Expr)> },
    /// A record by a key read from other records (a subquery): absent, known once those are.
    Derived { kind: &'static str, key: Vec<(String, Expr)> },
    /// A selection's one instance at its site: its rows, in the order fetched.
    Site { site: String, kind: &'static str, order: Vec<(String, bool)> },
    /// One of a site's instances (symbolic: inputs): its rows filed by its signature once its
    /// values are known (a concrete run finds it so).
    Inst { kind: &'static str, sel: SelRef },
    /// A site whose records are only counted or summed (the fewest columns): those figures.
    Figures { site: String, names: Vec<String> },
    /// Records keyed by each record of a site's rows (and the request's values).
    PerRec { kind: &'static str, site: String, parts: Vec<(String, PerPart)> },
    /// Records keyed by each item of a request list (and the request's values): one statement over
    /// the list's values as arrays; a key no record holds is known absent.
    PerItem { kind: &'static str, parts: Vec<(String, ItemPart)> },
    /// A selection with one instance per item of a request list (`x.f == item.g`): the union of the
    /// instances in one statement (`x.f = ANY(list)`), each item's instance filed by its signature
    /// once its rows are drawn from it.
    ItemSel { kind: &'static str, sel: SelRef },
    /// A selection whose test names a record of another selection the plan fetches
    /// (`pin_of(answer)`): every record any outer record's instance holds, in one statement (a
    /// semi-join over the outer selection's statement); each outer record's instance filed by its
    /// signature.
    RecSel { kind: &'static str, sel: SelRef, outer: SelRef },
    /// Records keyed through a record of another selection the plan fetches (directly or through a
    /// record picked per that record: the answer key of each answer's pin): one statement (`(key)
    /// IN (SELECT <key per outer record> FROM <outer>)`); absent per outer record where none.
    RecKey { kind: &'static str, key: Vec<(String, Expr)>, outer: SelRef },
}

/// The records of other selections an expression names (not those of the selections it picks from
/// or counts: their own records): `(kind, depth)`.
fn outer_elems(e: &Expr, own: &[u32], out: &mut std::collections::BTreeSet<(String, u32)>) {
    match e {
        Expr::Field { src: Src::Elem { kind, depth }, .. } => {
            if !own.contains(depth) {
                out.insert((kind.clone(), *depth));
            }
        }
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().for_each(|(_, k)| outer_elems(k, own, out)),
        Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => sel_outer(sel, own, out),
        Expr::Bin { l, r, .. } => {
            outer_elems(l, own, out);
            outer_elems(r, own, out);
        }
        Expr::Call { args, .. } => args.iter().for_each(|a| outer_elems(a, own, out)),
        Expr::If { test, then, els } => {
            atom_outer(test, own, out);
            outer_elems(then, own, out);
            outer_elems(els, own, out);
        }
        _ => {}
    }
}

fn atom_outer(a: &Atom, own: &[u32], out: &mut std::collections::BTreeSet<(String, u32)>) {
    match a {
        Atom::NonEmpty(s) => sel_outer(s, own, out),
        a => a.exprs().into_iter().for_each(|x| outer_elems(x, own, out)),
    }
}

fn sel_outer(sel: &SelRef, own: &[u32], out: &mut std::collections::BTreeSet<(String, u32)>) {
    let mut o = own.to_vec();
    o.push(sel.depth);
    for l in sel.all_lits() {
        atom_outer(&l.atom, &o, out);
    }
    if let Some(l) = &sel.limit {
        outer_elems(l, &o, out);
    }
}

/// Is the selection's test one a record's own fields (and values from outside it) answer, so the
/// rows fetched are tested in memory?
fn own_only(sel: &SelRef) -> bool {
    let d = sel.depth;
    let mut ok = true;
    for l in sel.all_lits() {
        match &l.atom {
            Atom::NonEmpty(sub) => ok &= !sub.all_lits().iter().any(|x| x.atom.exprs().iter().any(|e| e.mentions_elem(d))),
            a => {
                for e in a.exprs() {
                    map_deep(e, &mut |x| {
                        match x {
                            Expr::Field { src: Src::Rec { key, .. }, .. } if key.iter().any(|(_, k)| k.mentions_elem(d)) => ok = false,
                            Expr::Field { src: Src::Aggregate { sel: s2, .. }, .. } | Expr::Agg { sel: s2, .. } if s2.all_lits().iter().any(|x| x.atom.exprs().iter().any(|e| e.mentions_elem(d))) => ok = false,
                            _ => {}
                        }
                        None
                    });
                }
            }
        }
    }
    ok
}

/// `e` with the outer record's fields given (`Elem(depth).f` -> its value in `o`).
fn with_outer(e: &Expr, outer: &SelRef, o: &RecVals) -> Expr {
    map_deep(e, &mut |x| match x {
        Expr::Field { src: Src::Elem { depth: d, kind }, field, .. } if *d == outer.depth && *kind == outer.kind => Some(Expr::Lit(o.get(field.as_str()).cloned().unwrap_or(Value::Null))),
        _ => None,
    })
}

/// A selection whose only values per item are `own.field == list[*].x` tests: the same selection
/// with each such test widened to `own.field = ANY(list[*].x)` (every item's records), the lists'
/// element types noted.
fn widen_items(sel: &SelRef, lists: &mut HashMap<String, Ty>) -> Option<SelRef> {
    let d = sel.depth;
    let mut out = sel.clone();
    out.order.clear();
    out.limit = None;
    let mut any = false;
    for alt in out.pred.iter_mut() {
        for l in alt.iter_mut() {
            match &l.atom {
                Atom::Cmp { l: lhs @ Expr::Field { src: Src::Elem { depth, kind }, field, .. }, op: CmpOp::Eq, r: Expr::Input(n) } if *depth == d && n.contains("[*]") && l.answer == 0 => {
                    lists.insert(n.clone(), sql::ty_of(kind, field));
                    l.atom = Atom::In { e: lhs.clone(), list: Expr::Input(n.clone()) };
                    any = true;
                }
                a => {
                    if a.exprs().iter().any(|e| mentions_input_items(e)) {
                        return None;
                    }
                }
            }
        }
    }
    any.then_some(out)
}

/// A part of a key read per item: the list's values per item (by their name), or a value of the
/// request.
pub enum ItemPart {
    List(String),
    Expr(Expr),
}

/// `mithaq::world::derivable`, and a hatch Postgres runs too (`fold_name`, `key_after`) over values
/// it can derive.
fn derivable(e: &Expr) -> bool {
    if e.val().is_some() {
        return true;
    }
    match e {
        Expr::Lit(_) => true,
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().all(|(_, k)| derivable(k)),
        Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => sel.all_lits().iter().all(|l| l.atom.exprs().iter().all(|x| x.mentions_elem(sel.depth) || derivable(x))),
        Expr::Call { name, args, .. } if name == "fold_name" || name == "key_after" => args.iter().all(derivable),
        Expr::Bin { l, r, .. } => derivable(l) && derivable(r),
        Expr::If { test, then, els } => test.exprs().into_iter().all(derivable) && derivable(then) && derivable(els),
        _ => false,
    }
}

/// Stand-in values for the request's inputs while rendering: each one never a real value, so the
/// rendered statement's parameter that holds it is that input's.
struct Sentinels {
    tys: HashMap<String, Ty>,
    lists: HashMap<String, Ty>,
    given: HashMap<String, Value>,
    n: usize,
}

impl Sentinels {
    /// A stand-in for a list's values per item: one item, never a real value.
    fn item_list(&mut self, name: &str, ty: Ty) -> Option<Value> {
        if let Some(v) = self.given.get(name) {
            return Some(v.clone());
        }
        self.n += 1;
        let i = self.n;
        let one = match ty {
            Ty::Key => Value::Text(format!("ffffffff-ffff-4fff-bfff-{i:012x}")),
            Ty::Text | Ty::Enum | Ty::Raw => Value::Text(format!("\u{1}in{i}\u{1}")),
            Ty::Int => Value::Int(9_000_000_000_000_000_000 + i as i64),
            Ty::Instant => Value::Int(13_569_465_600_000_000 + i as i64),
            Ty::Date => Value::Int(13_569_465_600_000_000 + i as i64 * DAY_US),
            Ty::Bool | Ty::Duration => return None,
        };
        let v = Value::List(vec![one]);
        self.given.insert(name.to_string(), v.clone());
        Some(v)
    }

    fn get(&mut self, name: &str) -> Option<Value> {
        if let Some(v) = self.given.get(name) {
            return Some(v.clone());
        }
        if name.contains("[*]") {
            // a list's values per item, used whole (`x = ANY(list)`)
            let ty = *self.lists.get(name)?;
            return self.item_list(name, ty);
        }
        let base = name.trim_end_matches(".state").trim_end_matches(".value");
        let ty = if name.ends_with(".state") { Ty::Text } else { *self.tys.get(base)? };
        self.n += 1;
        let i = self.n;
        let one = |ty: Ty| -> Option<Value> {
            Some(match ty {
                Ty::Key => Value::Text(format!("ffffffff-ffff-4fff-bfff-{i:012x}")),
                Ty::Text | Ty::Enum | Ty::Raw => Value::Text(format!("\u{1}in{i}\u{1}")),
                Ty::Int | Ty::Duration => Value::Int(9_000_000_000_000_000_000 + i as i64),
                Ty::Instant => Value::Int(13_569_465_600_000_000 + i as i64),
                Ty::Date => Value::Int(13_569_465_600_000_000 + i as i64 * DAY_US),
                Ty::Bool => return None,
            })
        };
        let v = match self.lists.get(name) {
            Some(elem) => Value::List(vec![one(*elem)?]),
            None => one(ty)?,
        };
        self.given.insert(name.to_string(), v.clone());
        Some(v)
    }
}

/// Every input in `e` replaced by its stand-in; `None` where one has none (a value per item).
fn subst(e: &Expr, s: &mut Sentinels) -> Option<Expr> {
    let bad = std::cell::Cell::new(false);
    let s = std::cell::RefCell::new(s);
    let out = e.map(&|x| match x {
        Expr::Input(n) => match s.borrow_mut().get(n) {
            Some(v) => Some(Expr::Lit(v)),
            None => {
                bad.set(true);
                Some(x.clone())
            }
        },
        _ => None,
    });
    // `map` does not enter a selection nested in an aggregate or a picked record: substitute there too
    let out = map_deep(&out, &mut |x| match x {
        Expr::Input(n) => match s.borrow_mut().get(n) {
            Some(v) => Some(Expr::Lit(v)),
            None => {
                bad.set(true);
                None
            }
        },
        _ => None,
    });
    (!bad.get()).then_some(out)
}

/// Every expression of a selection's predicate (its nested selections' too).
fn sel_exprs(s: &SelRef, out: &mut Vec<Expr>) {
    for l in s.all_lits() {
        atom_exprs(&l.atom, out);
    }
}

fn atom_exprs(a: &Atom, out: &mut Vec<Expr>) {
    match a {
        Atom::NonEmpty(s) => sel_exprs(s, out),
        a => out.extend(a.exprs().into_iter().cloned()),
    }
}

/// The inputs a path compares an element against as a list (`x = ANY(list)`), with the element's type.
fn list_inputs(paths: &[PathModel]) -> HashMap<String, Ty> {
    let mut out = HashMap::new();
    fn walk_atom(a: &Atom, out: &mut HashMap<String, Ty>) {
        if let Atom::In { e, list: Expr::Input(n) } = a {
            out.insert(n.clone(), sql::ty_of_expr(e).unwrap_or(Ty::Text));
        }
        if let Atom::NonEmpty(s) = a {
            for l in s.all_lits() {
                walk_atom(&l.atom, out);
            }
        }
    }
    for p in paths {
        for a in &p.asked {
            walk_atom(&a.atom, &mut out);
        }
        for r in &p.reads {
            if let ReadRef::Sel(s) = r {
                for l in s.all_lits() {
                    walk_atom(&l.atom, &mut out);
                }
            }
        }
    }
    out
}

fn mentions_input_items(e: &Expr) -> bool {
    let mut bad = false;
    map_deep(e, &mut |x| {
        if let Expr::Input(n) = x {
            bad |= n.contains("[*]");
        }
        None
    });
    bad
}

/// Does `e` name an element of a selection other than `own` (a value per record of another read)?
fn names_elem(e: &Expr, own: Option<u32>) -> bool {
    let mut found = false;
    map_deep(e, &mut |x| {
        if let Expr::Field { src: Src::Elem { depth, .. }, .. } = x {
            if Some(*depth) != own {
                found = true;
            }
        }
        None
    });
    found
}

/// Does `e` name a record of a loop over a selection's records itself (not one inside a selection
/// it picks from or counts, which a subquery states)?
fn direct_elem(e: &Expr) -> bool {
    match e {
        Expr::Field { src: Src::Elem { .. }, .. } => true,
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().any(|(_, k)| direct_elem(k)),
        Expr::Bin { l, r, .. } => direct_elem(l) || direct_elem(r),
        Expr::Call { args, .. } => args.iter().any(direct_elem),
        _ => false,
    }
}

fn is_lit(e: &Expr) -> bool {
    matches!(e, Expr::Lit(_))
}

fn instance(s: &SelRef) -> String {
    let mut x = s.clone();
    x.order.clear();
    x.limit = None;
    x.site.clear();
    sel_sig(&x)
}

/// The read plan's statements, what they fetch, and what it leaves to a later round.
#[derive(Default)]
pub struct Reads {
    pub reads: Vec<PlanRead>,
    /// The sites the plan fetched (a concrete run reads them without tracing their predicate).
    pub sites: Vec<String>,
    /// What the plan leaves to a later round, and why (a key the deed computes, a value per item).
    pub later: Vec<String>,
}

/// Compile a deed's read plan from its traced paths.
pub fn compile(c: &Compiled, cx: &Cx) -> Reads {
    let mut plan = Reads::default();
    let keeper = match cx.dep.keeper("Records") {
        Some(k) => k,
        None => return plan,
    };
    let pg = sql::Pg::with_ix(keeper, &cx.ix);
    let mut sent = Sentinels { tys: c.inputs.iter().map(|(n, t)| (n.trim_end_matches('?').to_string(), *t)).chain(c.inputs.iter().map(|(n, t)| (n.to_string(), *t))).collect(), lists: list_inputs(&c.paths), given: HashMap::new(), n: 0 };
    // every read, once, in the order first made
    let mut rows_needed: std::collections::HashSet<String> = Default::default();
    let mut rows_all: std::collections::HashSet<String> = Default::default();
    // the figures each site's records are used for (`count`, `sum:field`, ..), as traced
    let mut figures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // sites read after records of their kind and depth stood in on the same path (not the
    // stand-ins' own site): the trace cannot tell the two apart there
    let mut beside: std::collections::HashSet<String> = Default::default();
    for p in &c.paths {
        let mut live: Vec<(String, u32, String)> = Vec::new();
        for r in &p.reads {
            match r {
                ReadRef::Elems(k, d, site) => live.push((k.clone(), *d, site.clone())),
                ReadRef::Sel(s) => {
                    let base = s.site.split('+').next().unwrap_or(&s.site);
                    if live.iter().any(|(k, d, site)| *k == s.kind && *d == s.depth && site != base) {
                        beside.insert(base.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    for p in &c.paths {
        for r in &p.reads {
            match r {
                ReadRef::Records(site) => {
                    // (scan-diag) `site#all`: the records of an unlimited form are used
                    match site.strip_suffix("#all") {
                        Some(b) => {
                            rows_all.insert(b.to_string());
                        }
                        None => {
                            rows_needed.insert(site.clone());
                        }
                    }
                }
                ReadRef::Figure(site, n) => {
                    let v = figures.entry(site.clone()).or_default();
                    if !v.contains(n) {
                        v.push(n.clone());
                    }
                }
                _ => {}
            }
        }
    }
    let mut keys: Vec<(String, Vec<(String, Expr)>)> = Vec::new();
    let mut sites: BTreeMap<String, Vec<SelRef>> = BTreeMap::new();
    let mut site_order: Vec<String> = Vec::new();
    let mut site_text: HashMap<String, String> = HashMap::new();
    for p in &c.paths {
        for r in &p.reads {
            match r {
                ReadRef::Key { kind, key } => {
                    if !keys.iter().any(|(k, x)| k == kind && x == key) {
                        keys.push((kind.clone(), key.clone()));
                    }
                }
                ReadRef::Sel(s) => {
                    if !site_order.contains(&s.site) {
                        site_order.push(s.site.clone());
                    }
                    let v = sites.entry(s.site.clone()).or_default();
                    if !v.contains(s) {
                        v.push(s.clone());
                    }
                }
                ReadRef::Records(_) | ReadRef::Figure(..) | ReadRef::Elems(..) | ReadRef::Written { .. } => {}
            }
        }
    }
    let add = |plan: &mut Reads, what: What, m: Miss, sent: &mut Sentinels| -> Result<(), String> {
        let parts = pg.fetch_parts(&m, None, false).ok_or("the planner cannot state it")?;
        let rows: Vec<&(Part, String)> = parts.iter().filter(|(p, _)| matches!(p, Part::Rows { .. })).collect();
        let [(Part::Rows { exact, .. }, text)] = rows.as_slice() else { return Err("not one statement".into()) };
        if !exact {
            return Err("a hatch Postgres cannot run is in its predicate".into());
        }
        let shape = crate::conn::shape(text)?;
        let mut binds = Vec::new();
        for prm in &shape.params {
            let mut found = None;
            for (name, v) in &sent.given {
                if to_p(prm.ty, v).is_ok_and(|p| p == prm.v) {
                    found = Some((name.clone(), prm.ty));
                    break;
                }
            }
            if found.is_none() && prm.raw.as_deref().is_some_and(|r| r.contains('\u{1}') || r.contains("ffffffff-ffff-4fff")) {
                return Err(format!("an input inside a value the statement computes ({:?})", prm.raw));
            }
            binds.push(found);
        }
        plan.reads.push(PlanRead { what, shape, binds });
        Ok(())
    };
    let mut per_rec: Vec<(String, Vec<(String, Expr)>)> = Vec::new();
    // keys and selections per record of another selection
    let mut rec_keys: Vec<(String, Vec<(String, Expr)>, std::collections::BTreeSet<(String, u32)>)> = Vec::new();
    let mut rec_sels: Vec<(String, SelRef)> = Vec::new();
    for (kind, key) in &keys {
        let Some(info) = kind_info(kind) else { continue };
        if cx.dep.arena_of(kind) != "Records" {
            plan.later.push(format!("{kind}: another keeper's records"));
            continue;
        }
        if key.iter().any(|(_, e)| mentions_input_items(e)) {
            // every item's record in one statement
            let r = (|| -> Result<(), String> {
                let mut parts: Vec<(String, ItemPart)> = Vec::new();
                let mut base: Option<String> = None;
                let mut lists: Vec<(String, String, String)> = Vec::new();
                let mut fixed: Vec<String> = Vec::new();
                for (c, e) in key {
                    let ty = sql::ty_of(kind, c);
                    let col = sql::native_col(ty, &format!("t.\"{c}\""));
                    match e {
                        Expr::Input(n) if n.contains("[*]") => {
                            let b = n.split("[*]").next().unwrap_or("").to_string();
                            if base.as_ref().is_some_and(|x| *x != b) {
                                return Err("keyed by two lists".into());
                            }
                            base = Some(b);
                            let v = sent.item_list(n, ty).ok_or("a list of a type with no array")?;
                            let Value::List(items) = &v else { return Err("a list".into()) };
                            let elems: Option<Vec<String>> = items.iter().map(|x| sql::array_elem(ty, x)).collect();
                            let arr = format!("{}::{}{}", sql::quote(&format!("{{{}}}", elems.ok_or("an array element")?.join(","))), sql::array_ty(ty), sql::arr_cast(kind, c));
                            lists.push((col, arr, n.clone()));
                            parts.push((c.clone(), ItemPart::List(n.clone())));
                        }
                        e if !mentions_input_items(e) && !names_elem(e, None) => {
                            let x = subst(e, &mut sent).ok_or("a key value with no stand-in")?;
                            let rhs = match x.val() {
                                Some(v) => sql::col_lit(kind, c, &v),
                                // a field of a record the request names: by subquery
                                None if derivable(&x) => format!("({})", pg.nexpr(&x, Some(ty), &sql::Ctx { elems: vec![], current: true }).ok_or("a key value the planner cannot state")?),
                                None => return Err("a key value the deed computes".into()),
                            };
                            fixed.push(format!("{col} = {rhs}"));
                            parts.push((c.clone(), ItemPart::Expr(e.clone())));
                        }
                        _ => return Err("a key computed per item".into()),
                    }
                }
                let cond = match lists.as_slice() {
                    [] => return Err("no list".into()),
                    [(col, arr, _)] => format!("{col} = ANY({arr})"),
                    many => format!("({}) IN (SELECT * FROM unnest({}))", many.iter().map(|x| x.0.clone()).collect::<Vec<_>>().join(", "), many.iter().map(|x| x.1.clone()).collect::<Vec<_>>().join(", ")),
                };
                let cols: Vec<String> = info.fields.iter().map(|(f, _)| sql::read_col(kind, f, &format!("t.\"{f}\""))).collect();
                let q = format!("SELECT {} FROM {} t WHERE {cond}{}", cols.join(", "), pg.table(kind), fixed.iter().map(|f| format!(" AND {f}")).collect::<String>());
                let shape = crate::conn::shape(&q)?;
                let mut binds = Vec::new();
                for prm in &shape.params {
                    let found = sent.given.iter().find(|(_, v)| to_p(prm.ty, v).is_ok_and(|p| p == prm.v)).map(|(n, _)| (n.clone(), prm.ty));
                    if found.is_none() {
                        return Err(format!("a parameter bound to no request value ({:?})", prm.raw));
                    }
                    binds.push(found);
                }
                plan.reads.push(PlanRead { what: What::PerItem { kind: info.name, parts }, shape, binds });
                Ok(())
            })();
            if let Err(e) = r {
                plan.later.push(format!("{kind} by a key per item: {e}"));
            }
            continue;
        }
        // the per-record read takes keys of the record's own fields and the request's values only;
        // a key through another record goes to the per-record join below
        let simple = key.iter().all(|(_, e)| matches!(e, Expr::Field { src: Src::Elem { .. }, .. }) || !names_elem(e, None));
        if key.iter().any(|(_, e)| direct_elem(e)) && (simple) {
            // per record of a selection read: after the sites, by subquery
            per_rec.push((kind.clone(), key.clone()));
            continue;
        }
        {
            // keyed through a record picked per record of another selection
            let mut outs = std::collections::BTreeSet::new();
            key.iter().for_each(|(_, e)| outer_elems(e, &[], &mut outs));
            if !outs.is_empty() {
                rec_keys.push((kind.clone(), key.clone(), outs));
                continue;
            }
        }
        let Some(k): Option<Vec<(String, Expr)>> = key.iter().map(|(c, e)| subst(e, &mut sent).map(|e| (c.clone(), e))).collect() else {
            plan.later.push(format!("{kind}: a key with no stand-in"));
            continue;
        };
        let r = if k.iter().all(|(_, e)| is_lit(e)) {
            let vals: Vec<(String, Value)> = k.iter().map(|(c, e)| (c.clone(), e.val().unwrap_or(Value::Null))).collect();
            add(&mut plan, What::Rec { kind: info.name, key: key.clone() }, Miss::Rec { kind: kind.clone(), key: vals }, &mut sent)
        } else if k.iter().all(|(_, e)| derivable(e)) {
            add(&mut plan, What::Derived { kind: info.name, key: key.clone() }, Miss::Derived { kind: kind.clone(), key: k, via: None }, &mut sent)
        } else {
            Err("a key the deed computes".into())
        };
        if let Err(e) = r {
            plan.later.push(format!("{kind}: {e}"));
        }
    }
    for site in &site_order {
        // a selection narrowed by a test (`base+line`): a concrete run tests the base's rows
        if site.contains('+') {
            continue;
        }
        let forms = &sites[site];
        let kind = &forms[0].kind;
        let Some(info) = kind_info(kind) else { continue };
        if cx.dep.arena_of(kind) != "Records" {
            plan.later.push(format!("{site}: another keeper's records"));
            continue;
        }
        // read while records of its kind and depth stand in: the trace cannot tell them apart
        if beside.contains(site.as_str()) {
            plan.later.push(format!("{site}: read beside stand-in records of its kind"));
            continue;
        }
        // one instance at this site, on every path: what a concrete run's select reads here
        let mut inst: Vec<String> = forms.iter().map(instance).collect();
        inst.sort();
        inst.dedup();
        if c.truncated {
            plan.later.push(format!("{site}: the trace was cut short"));
            continue;
        }
        if inst.len() != 1 {
            // several instances: each fetched (its base form), filed by its signature
            let mut done: Vec<String> = Vec::new();
            for f in forms {
                let key = instance(f);
                if done.contains(&key) || f.within.is_some() {
                    continue;
                }
                done.push(key);
                let mut base = f.clone();
                base.order.clear();
                base.limit = None;
                let mut ex = Vec::new();
                sel_exprs(&base, &mut ex);
                if ex.iter().any(|e| names_elem(e, Some(base.depth)) && !e.mentions_elem(base.depth)) {
                    plan.later.push(format!("{site}: an instance with a value per record"));
                    continue;
                }
                if ex.iter().any(mentions_input_items) {
                    // one instance per item: their union, each filed by its signature
                    let r = (|| -> Result<(), String> {
                        let w = widen_items(&base, &mut sent.lists).ok_or("a value per item the selection does not test for equality")?;
                        let mut bad = false;
                        let sb = map_sel(&w, &mut |x| match x {
                            Expr::Input(n) => match sent.get(n) {
                                Some(v) => Some(Expr::Lit(v)),
                                None => {
                                    bad = true;
                                    None
                                }
                            },
                            _ => None,
                        });
                        if bad || !sb.all_lits().iter().all(|l| mithaq::inspect::sel_ready(&l.atom, sb.depth)) {
                            return Err("an input with no stand-in".into());
                        }
                        add(&mut plan, What::ItemSel { kind: info.name, sel: base.clone() }, Miss::Sel { sel: sb }, &mut sent)
                    })();
                    if let Err(e) = r {
                        plan.later.push(format!("{site}: an instance per item: {e}"));
                    }
                    continue;
                }
                let mut bad = false;
                let sb = map_sel(&base, &mut |x| match x {
                    Expr::Input(n) => match sent.get(n) {
                        Some(v) => Some(Expr::Lit(v)),
                        None => {
                            bad = true;
                            None
                        }
                    },
                    _ => None,
                });
                if bad {
                    plan.later.push(format!("{site}: an instance's input with no stand-in"));
                    continue;
                }
                let m = if sb.all_lits().iter().all(|l| mithaq::inspect::sel_ready(&l.atom, sb.depth)) {
                    Miss::Sel { sel: sb }
                } else if sb.all_lits().iter().all(|l| l.atom.exprs().iter().all(|e| e.mentions_elem(sb.depth) || derivable(e))) {
                    Miss::SelDerived { sel: sb }
                } else {
                    plan.later.push(format!("{site}: an instance's values the deed computes"));
                    continue;
                };
                if let Err(e) = add(&mut plan, What::Inst { kind: info.name, sel: base }, m, &mut sent) {
                    plan.later.push(format!("{site}: {e}"));
                }
            }
            continue;
        }
        let mut exprs = Vec::new();
        for f in forms {
            sel_exprs(f, &mut exprs);
            exprs.extend(f.limit.clone());
        }
        let d = forms[0].depth;
        // a list's values per item used whole (`x = ANY(list)`) are one value
        let whole = |e: &Expr| matches!(e, Expr::Input(n) if sent.lists.contains_key(n.as_str()));
        if exprs.iter().any(|e| mentions_input_items(e) && !whole(e) || names_elem(e, Some(d)) && !e.mentions_elem(d)) || forms.iter().any(|f| f.within.is_some()) {
            // a test naming a record of another selection: per record, after the sites
            let mut outs = std::collections::BTreeSet::new();
            for f in forms {
                sel_outer(f, &[], &mut outs);
            }
            if outs.len() == 1 && !exprs.iter().any(mentions_input_items) && forms.iter().all(|f| f.within.is_none() && f.limit.is_none() && own_only(f)) {
                let mut f = forms[0].clone();
                f.order.clear();
                if forms.iter().all(|x| { let mut y = x.clone(); y.order.clear(); y == f }) {
                    rec_sels.push((site.clone(), f));
                    continue;
                }
            }
            plan.later.push(format!("{site}: a value per item or per record of another read"));
            continue;
        }
        // LIMIT n`, not every record the test admits
        let all_used = rows_all.contains(site.as_str()) || figures.contains_key(site.as_str());
        let steps_only = !all_used && forms.iter().any(|f| f.limit.is_some());
        let unlimited: Vec<&SelRef> = forms.iter().filter(|f| f.limit.is_none() && !steps_only).collect();
        let limited: Vec<&SelRef> = forms.iter().filter(|f| f.limit.is_some()).collect();
        let form = if !unlimited.is_empty() {
            let mut f = (*unlimited.iter().max_by_key(|f| f.order.len()).unwrap()).clone();
            if !unlimited.iter().all(|u| f.order.starts_with(&u.order)) {
                f.order.clear();
            }
            f
        } else {
            // the widest limit: the limited forms are one selection (one test, one order) whose
            // limits are one expression plus a number (`limit`, `limit + 1`): the one with the
            // largest number holds every other form's records as its first ones
            let split = |e: &Expr| -> (Expr, i64) {
                match e {
                    Expr::Bin { op: BinOp::Add, l, r } => match r.val().and_then(|v| v.as_int()) {
                        Some(c) => ((**l).clone(), c),
                        None => (e.clone(), 0),
                    },
                    _ => (e.clone(), 0),
                }
            };
            let bare = |f: &SelRef| SelRef { limit: None, ..f.clone() };
            let (base, _) = split(limited[0].limit.as_ref().expect("a limit"));
            let one = limited.iter().all(|f| bare(f) == bare(limited[0]) && split(f.limit.as_ref().expect("a limit")).0 == base);
            if !one {
                plan.later.push(format!("{site}: limited differently"));
                continue;
            }
            (*limited.iter().max_by_key(|f| split(f.limit.as_ref().expect("a limit")).1).unwrap()).clone()
        };
        let Some(s) = (|| {
            let mut bad = false;
            let s = map_sel(&form, &mut |x| match x {
                Expr::Input(n) => match sent.get(n) {
                    Some(v) => Some(Expr::Lit(v)),
                    None => {
                        bad = true;
                        None
                    }
                },
                _ => None,
            });
            (!bad).then_some(s)
        })() else {
            plan.later.push(format!("{site}: an input with no stand-in"));
            continue;
        };
        if s.limit.as_ref().is_some_and(|l| l.val().is_none()) {
            plan.later.push(format!("{site}: a limit the deed computes"));
            continue;
        }
        let m = if s.all_lits().iter().all(|l| mithaq::inspect::sel_ready(&l.atom, s.depth)) {
            Miss::Sel { sel: s.clone() }
        } else if s.all_lits().iter().all(|l| l.atom.exprs().iter().all(|e| e.mentions_elem(s.depth) || derivable(e))) {
            Miss::SelDerived { sel: s.clone() }
        } else {
            plan.later.push(format!("{site}: values the deed computes"));
            continue;
        };
        // only counted, summed or asked whether any: the figures, not the records
        let figs = figures.get(site.as_str()).cloned().unwrap_or_default();
        if !rows_needed.contains(site.as_str()) && s.limit.is_none() {
            let mut names = vec!["count".to_string()];
            let mut cols = vec!["count(*)::int8".to_string()];
            for n in &figs {
                // a figure over an expression
                if mithaq::inspect::fig(n).is_some() {
                    let Some(c) = pg.fig_col(n, "s", &sql::Ctx::default()) else { continue };
                    if !names.contains(n) {
                        names.push(n.clone());
                        cols.push(c);
                    }
                    continue;
                }
                let Some((op, f)) = n.split_once(':') else { continue };
                let c = match op {
                    "sum" => format!("COALESCE(sum(s.\"{f}\"), 0)::int8"),
                    "max" => format!("max(s.\"{f}\")"),
                    _ => format!("min(s.\"{f}\")"),
                };
                if !names.contains(n) {
                    names.push(n.clone());
                    cols.push(c);
                }
            }
            let r = (|| -> Result<(), String> {
                let parts = pg.fetch_parts(&m, None, false).ok_or("the planner cannot state it")?;
                let (_, text) = parts.iter().find(|(p, _)| matches!(p, Part::Rows { exact: true, .. })).ok_or("not exact")?;
                let from = text.find(" FROM ").ok_or("no FROM")?;
                let rest = &text[from..];
                let rest = rest.split(" ORDER BY ").next().unwrap_or(rest);
                let agg_text = format!("SELECT {}{rest}", cols.join(", "));
                let shape = crate::conn::shape(&agg_text)?;
                let mut binds = Vec::new();
                for prm in &shape.params {
                    let found = sent.given.iter().find(|(_, v)| to_p(prm.ty, v).is_ok_and(|p| p == prm.v)).map(|(n, _)| (n.clone(), prm.ty));
                    if found.is_none() && prm.raw.as_deref().is_some_and(|r| r.contains('\u{1}') || r.contains("ffffffff-ffff-4fff")) {
                        return Err("an input inside a computed value".into());
                    }
                    binds.push(found);
                }
                plan.reads.push(PlanRead { what: What::Figures { site: site.clone(), names: names.clone() }, shape, binds });
                Ok(())
            })();
            match r {
                Ok(()) => {
                    plan.sites.push(site.clone());
                    continue;
                }
                Err(e) => plan.later.push(format!("{site}: figures: {e}")),
            }
        }
        let text = pg.fetch_parts(&m, None, false).and_then(|p| p.into_iter().find(|(x, _)| matches!(x, Part::Rows { exact: true, .. })).map(|(_, t)| t));
        match add(&mut plan, What::Site { site: site.clone(), kind: info.name, order: s.order.clone() }, m, &mut sent) {
            Ok(()) => {
                plan.sites.push(site.clone());
                if let Some(t) = text {
                    site_text.insert(site.clone(), t);
                }
            }
            Err(e) => plan.later.push(format!("{site}: {e}")),
        }
    }
    // a record keyed by a field of each record of a site the plan fetched: every such record in one
    // statement (`(key) IN (SELECT field FROM <the site's statement>)`), filed by its key; a key no
    // record holds is known absent once the site's rows are in
    let mut elem_site: HashMap<(String, u32), String> = HashMap::new();
    for p in &c.paths {
        for r in &p.reads {
            if let ReadRef::Sel(s) = r {
                elem_site.entry((s.kind.clone(), s.depth)).or_insert_with(|| s.site.split('+').next().unwrap_or(&s.site).to_string());
            }
        }
    }
    for (kind, key) in &per_rec {
        let r = (|| -> Result<(), String> {
            let info = kind_info(kind).ok_or("a kind")?;
            let mut outer: Option<(String, u32)> = None;
            let mut parts: Vec<(String, PerPart)> = Vec::new();
            for (k, e) in key {
                match e {
                    Expr::Field { src: Src::Elem { kind: ok, depth }, field, .. } => {
                        if outer.as_ref().is_some_and(|o| *o != (ok.clone(), *depth)) {
                            return Err("keyed by records of two reads".into());
                        }
                        outer = Some((ok.clone(), *depth));
                        let ty_k = info.fields.iter().find(|(f, _)| f == k).map(|x| x.1);
                        let ty_f = kind_info(ok).and_then(|i| i.fields.iter().find(|(f, _)| f == field).map(|x| x.1));
                        if ty_k.is_none() || ty_k != ty_f {
                            return Err("a key field of another type than the record's".into());
                        }
                        parts.push((k.clone(), PerPart::Elem(field.clone())));
                    }
                    e if !names_elem(e, None) => parts.push((k.clone(), PerPart::Expr(e.clone()))),
                    _ => return Err("a key computed from another read's record".into()),
                }
            }
            let (ok, depth) = outer.ok_or("no record")?;
            let site = elem_site.get(&(ok.clone(), depth)).ok_or("the records' selection is not read")?.clone();
            let text = site_text.get(&site).ok_or("the records' selection is not fetched by its site")?;
            let from = text.find(" FROM ").ok_or("no FROM")?;
            let mut lhs = Vec::new();
            let mut rhs = Vec::new();
            for (k, p) in &parts {
                lhs.push(format!("t.\"{k}\""));
                match p {
                    PerPart::Elem(f) => rhs.push(format!("s.\"{f}\"")),
                    PerPart::Expr(e) => {
                        let v = subst(e, &mut sent).and_then(|x| x.val()).ok_or("a key value with no stand-in")?;
                        rhs.push(sql::col_lit(kind, k, &v));
                    }
                }
            }
            let cols: Vec<String> = info.fields.iter().map(|(f, _)| sql::read_col(kind, f, &format!("t.\"{f}\""))).collect();
            let q = format!("SELECT {} FROM {} t WHERE ({}) IN (SELECT {}{})", cols.join(", "), pg.table(kind), lhs.join(", "), rhs.join(", "), &text[from..]);
            let shape = crate::conn::shape(&q)?;
            let mut binds = Vec::new();
            for prm in &shape.params {
                let found = sent.given.iter().find(|(_, v)| to_p(prm.ty, v).is_ok_and(|p| p == prm.v)).map(|(n, _)| (n.clone(), prm.ty));
                if found.is_none() && prm.raw.as_deref().is_some_and(|r| r.contains('\u{1}') || r.contains("ffffffff-ffff-4fff")) {
                    return Err("an input inside a computed value".into());
                }
                binds.push(found);
            }
            plan.reads.push(PlanRead { what: What::PerRec { kind: info.name, site, parts }, shape, binds });
            Ok(())
        })();
        if let Err(e) = r {
            plan.later.push(format!("{kind} by a key per record: {e}"));
        }
    }
    // the reads a narrowing test makes per record of its selection (a concrete run tests each
    // record in memory): records keyed through it, and selections its test names
    {
        for p in &c.paths {
            for r in &p.reads {
                let ReadRef::Sel(n) = r else { continue };
                if !n.site.contains('+') {
                    continue;
                }
                let mut stack: Vec<Atom> = n.all_lits().iter().map(|l| l.atom.clone()).collect();
                while let Some(a) = stack.pop() {
                    match &a {
                        Atom::Exists { kind, key } => {
                            let mut outs = std::collections::BTreeSet::new();
                            key.iter().for_each(|(_, e)| outer_elems(e, &[], &mut outs));
                            if !outs.is_empty() && !rec_keys.iter().any(|(k, x, _)| k == kind && x == key) {
                                rec_keys.push((kind.clone(), key.clone(), outs));
                            }
                        }
                        Atom::NonEmpty(sub) => stack.extend(sub.all_lits().iter().map(|l| l.atom.clone())),
                        _ => {}
                    }
                }
            }
        }
    }
    // the outer selections: each (kind, depth) read at a site of its own (unnarrowed)
    let mut outer_of: HashMap<(String, u32), SelRef> = HashMap::new();
    for p in &c.paths {
        for r in &p.reads {
            if let ReadRef::Sel(s) = r {
                if !s.site.contains('+') {
                    outer_of.entry((s.kind.clone(), s.depth)).or_insert_with(|| {
                        let mut x = s.clone();
                        x.order.clear();
                        x.limit = None;
                        x
                    });
                }
            }
        }
    }
    let sentinel_sel = |sel: &SelRef, sent: &mut Sentinels| -> Option<SelRef> {
        let mut bad = false;
        let x = map_sel(sel, &mut |e| match e {
            Expr::Input(n) => match sent.get(n) {
                Some(v) => Some(Expr::Lit(v)),
                None => {
                    bad = true;
                    None
                }
            },
            _ => None,
        });
        (!bad).then_some(x)
    };
    let finish = |plan: &mut Reads, what: What, q: String, sent: &Sentinels| -> Result<(), String> {
        let shape = crate::conn::shape(&q)?;
        let mut binds = Vec::new();
        for prm in &shape.params {
            let found = sent.given.iter().find(|(_, v)| to_p(prm.ty, v).is_ok_and(|p| p == prm.v)).map(|(n, _)| (n.clone(), prm.ty));
            if found.is_none() && prm.raw.as_deref().is_some_and(|r| r.contains('\u{1}') || r.contains("ffffffff-ffff-4fff")) {
                return Err("an input inside a computed value".into());
            }
            binds.push(found);
        }
        plan.reads.push(PlanRead { what, shape, binds });
        Ok(())
    };
    let outer_source = |o: &SelRef, sent: &mut Sentinels| -> Result<String, String> {
        // the outer selection fetched by its site: that statement itself (its order and limit kept:
        // a page's records, not every record its test admits)
        if let Some(t) = site_text.get(&o.site) {
            return Ok(format!("FROM ({}) s WHERE true", t.trim_end_matches(';')));
        }
        let os = sentinel_sel(o, sent).ok_or("an outer input with no stand-in")?;
        let pred = pg.pred(&os, "s").ok_or("the outer selection's test")?;
        Ok(format!("FROM {} s WHERE {pred}", pg.table(&o.kind)))
    };
    for (site, sel) in &rec_sels {
        let r = (|| -> Result<(), String> {
            let info = kind_info(&sel.kind).ok_or("a kind")?;
            let mut outs = std::collections::BTreeSet::new();
            sel_outer(sel, &[], &mut outs);
            let (ok, od) = outs.iter().next().cloned().ok_or("no outer record")?;
            if od == sel.depth {
                return Err("the outer record at the selection's own depth".into());
            }
            let outer = outer_of.get(&(ok.clone(), od)).ok_or("the outer selection is not read")?.clone();
            let src = outer_source(&outer, &mut sent)?;
            let ss = sentinel_sel(sel, &mut sent).ok_or("an input with no stand-in")?;
            let inner = pg.pred_in(&ss, "t", &sql::Ctx { elems: vec![(od, "s".into())], current: false }).ok_or("the selection's test")?;
            let cols: Vec<String> = info.fields.iter().map(|(f, _)| sql::read_col(&sel.kind, f, &format!("t.\"{f}\""))).collect();
            let q = format!("SELECT {} FROM {} t WHERE EXISTS (SELECT 1 {src} AND ({inner}))", cols.join(", "), pg.table(&sel.kind));
            finish(&mut plan, What::RecSel { kind: info.name, sel: sel.clone(), outer }, q, &sent)
        })();
        if let Err(e) = r {
            plan.later.push(format!("{site}: per record of another read: {e}"));
        }
    }
    for (kind, key, outs) in &rec_keys {
        let r = (|| -> Result<(), String> {
            let info = kind_info(kind).ok_or("a kind")?;
            if outs.len() != 1 {
                return Err("keyed through records of two selections".into());
            }
            let (ok, od) = outs.iter().next().cloned().ok_or("no outer record")?;
            let outer = outer_of.get(&(ok.clone(), od)).ok_or("the outer selection is not read")?.clone();
            let src = outer_source(&outer, &mut sent)?;
            let ctx = sql::Ctx { elems: vec![(od, "s".into())], current: false };
            let mut lhs = Vec::new();
            let mut rhs = Vec::new();
            for (c, e) in key {
                let ty = sql::ty_of(kind, c);
                let x = subst(e, &mut sent).ok_or("a key part with no stand-in")?;
                lhs.push(sql::native_col(ty, &format!("t.\"{c}\"")));
                let r = match x.val() {
                    Some(v) if !matches!(x, Expr::Field { .. }) => sql::col_lit(kind, c, &v),
                    _ => pg.nexpr(&x, Some(ty), &ctx).ok_or("a key part the planner cannot state")?,
                };
                rhs.push(r);
            }
            let cols: Vec<String> = info.fields.iter().map(|(f, _)| sql::read_col(kind, f, &format!("t.\"{f}\""))).collect();
            let q = format!("SELECT {} FROM {} t WHERE ({}) IN (SELECT {} {src})", cols.join(", "), pg.table(kind), lhs.join(", "), rhs.join(", "));
            finish(&mut plan, What::RecKey { kind: info.name, key: key.clone(), outer }, q, &sent)
        })();
        if let Err(e) = r {
            plan.later.push(format!("{kind} by a key per record: {e}"));
        }
    }
    plan
}

/// A part of a key read per record: a field of the record, or a value of the request.
pub enum PerPart {
    Elem(String),
    Expr(Expr),
}

fn rec_of(kind: &str, row: &[Value]) -> Option<RecVals> {
    sql::record(kind, row).map(Rc::new)
}

/// The plan's statements, bound to the request's values.
pub fn bound(plan: &Reads, ins: &Inputs) -> Result<Vec<Stmt>, String> {
    plan.reads
        .iter()
        .map(|r| {
            // its text kept as shaped: the parts only where the statements are recorded
            let mut s = crate::conn::Shaped { parts: { r.shape.parts.clone() }, params: r.shape.params.clone(), sql: r.shape.sql.clone() };
            for (p, b) in s.params.iter_mut().zip(&r.binds) {
                if let Some((name, ty)) = b {
                    let v = if name.contains("[*]") { ins.item_list(name) } else { ins.get(name).ok_or_else(|| format!("no request value {name}"))? };
                    *p = Param { ty: *ty, v: to_p(*ty, &v)?, raw: raw_of(&v) };
                }
            }
            Ok(Stmt::Shaped(s))
        })
        .collect()
}

pub fn merge_plan(plan: &Reads, results: &[Vec<Vec<Value>>], ins: &Inputs, snap: &mut CSnap) {
    let mut pending: Vec<(&SelRef, Vec<RecVals>)> = Vec::new();
    for (r, rows) in plan.reads.iter().zip(results) {
        match &r.what {
            What::Rec { kind, key } => {
                let info = kind_info(kind).expect("a kind");
                let kv: Option<Vec<Value>> = info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).and_then(|(_, e)| eval(e, ins, &CSnap::default()))).collect();
                match rows.first().and_then(|row| rec_of(kind, row)) {
                    Some(rec) => put_rec(snap, info, &rec),
                    None => {
                        if let Some(kv) = kv {
                            snap.recs.insert((info.name, kv), None);
                        }
                    }
                }
            }
            What::Derived { kind, .. } => {
                let info = kind_info(kind).expect("a kind");
                for row in rows {
                    if let Some(rec) = rec_of(kind, row) {
                        put_rec(snap, info, &rec);
                    }
                }
            }
            What::Site { site, kind, order } => {
                let info = kind_info(kind).expect("a kind");
                let recs: Vec<RecVals> = rows.iter().filter_map(|row| rec_of(kind, row)).collect();
                for rec in &recs {
                    if !snap.recs.contains_key(&(info.name, info.key.iter().map(|c| rec.get(*c).cloned().unwrap_or(Value::Null)).collect())) {
                        put_rec(snap, info, rec);
                    }
                }
                snap.sites.insert(site.clone(), (Rc::new(recs), order.clone()));
            }
            What::Figures { site, names } => {
                let row = rows.first().cloned().unwrap_or_default();
                let figs: Vec<(String, Value)> = names.iter().cloned().zip(row.into_iter().chain(std::iter::repeat(Value::Null))).collect();
                snap.aggs.insert(site.clone(), Rc::new(figs));
            }
            What::PerRec { kind, site, parts } => {
                let info = kind_info(kind).expect("a kind");
                for row in rows {
                    if let Some(rec) = rec_of(kind, row) {
                        put_rec(snap, info, &rec);
                    }
                }
                if let Some((outer, _)) = snap.sites.get(site).cloned() {
                    for o in outer.iter() {
                        let kv: Option<Vec<Value>> = info
                            .key
                            .iter()
                            .map(|c| match parts.iter().find(|(k, _)| k == c).map(|x| &x.1)? {
                                PerPart::Elem(f) => Some(o.get(f.as_str()).cloned().unwrap_or(Value::Null)),
                                PerPart::Expr(e) => eval(e, ins, &CSnap::default()),
                            })
                            .collect();
                        if let Some(kv) = kv {
                            snap.recs.entry((info.name, kv)).or_insert(None);
                        }
                    }
                }
            }
            What::PerItem { kind, parts } => {
                let info = kind_info(kind).expect("a kind");
                for row in rows {
                    if let Some(rec) = rec_of(kind, row) {
                        put_rec(snap, info, &rec);
                    }
                }
                let lists: Vec<(&String, Vec<Value>)> = parts
                    .iter()
                    .filter_map(|(c, p)| match p {
                        ItemPart::List(n) => match ins.item_list(n) {
                            Value::List(v) => Some((c, v)),
                            _ => None,
                        },
                        ItemPart::Expr(_) => None,
                    })
                    .collect();
                let _ = lists;
            }
            What::ItemSel { .. } => {}
            What::RecSel { .. } => {}
            What::RecKey { kind, .. } => {
                let info = kind_info(kind).expect("a kind");
                for row in rows {
                    if let Some(rec) = rec_of(kind, row) {
                        put_rec(snap, info, &rec);
                    }
                }
            }
            What::Inst { kind, sel } => {
                let info = kind_info(kind).expect("a kind");
                let recs: Vec<RecVals> = rows.iter().filter_map(|row| rec_of(kind, row)).collect();
                for rec in &recs {
                    if !snap.recs.contains_key(&(info.name, info.key.iter().map(|c| rec.get(*c).cloned().unwrap_or(Value::Null)).collect())) {
                        put_rec(snap, info, rec);
                    }
                }
                pending.push((sel, recs));
            }
        }
    }
    // each item's instance: drawn from the union fetched
    for (r, rows) in plan.reads.iter().zip(results) {
        let What::ItemSel { kind, sel } = &r.what else { continue };
        let info = kind_info(kind).expect("a kind");
        let recs: Vec<RecVals> = rows.iter().filter_map(|row| rec_of(kind, row)).collect();
        for rec in &recs {
            if !snap.recs.contains_key(&(info.name, info.key.iter().map(|c| rec.get(*c).cloned().unwrap_or(Value::Null)).collect())) {
                put_rec(snap, info, rec);
            }
        }
        let mut n = 0;
        map_sel(sel, &mut |x| {
            if let Expr::Input(nm) = x {
                if nm.contains("[*]") {
                    if let Value::List(v) = ins.item_list(nm) {
                        n = n.max(v.len());
                    }
                }
            }
            None
        });
        let mut mem = Memory::default();
        mem.recs.insert(sel.kind.clone(), recs);
        for j in 0..n {
            let d = sel.depth;
            let mut bad = false;
            let inst = map_sel(sel, &mut |x| {
                if x.mentions_elem(d) || matches!(x, Expr::Lit(_)) {
                    return None;
                }
                match x {
                    Expr::Input(nm) if nm.contains("[*]") => match ins.item_list(nm) {
                        Value::List(v) => v.get(j).cloned().map(Expr::Lit),
                        _ => {
                            bad = true;
                            None
                        }
                    },
                    Expr::Input(_) | Expr::Field { .. } | Expr::Agg { .. } | Expr::Call { .. } | Expr::Bin { .. } => match eval(x, ins, snap) {
                        Some(v) => Some(Expr::Lit(v)),
                        None => {
                            bad = true;
                            None
                        }
                    },
                    _ => None,
                }
            });
            if !bad {
                let rows = mem.select(&inst);
                snap.sels.insert(sel_sig(&inst), Rc::new(rows));
            }
        }
    }
    for r in &plan.reads {
        if let What::PerItem { kind, parts } = &r.what {
                let info = kind_info(kind).expect("a kind");
                let lists: Vec<(&String, Vec<Value>)> = parts
                    .iter()
                    .filter_map(|(c, p)| match p {
                        ItemPart::List(n) => match ins.item_list(n) {
                            Value::List(v) => Some((c, v)),
                            _ => None,
                        },
                        ItemPart::Expr(_) => None,
                    })
                    .collect();
                let n = lists.first().map(|x| x.1.len()).unwrap_or(0);
                for j in 0..n {
                    let kv: Option<Vec<Value>> = info
                        .key
                        .iter()
                        .map(|c| match parts.iter().find(|(k, _)| k == c).map(|x| &x.1)? {
                            ItemPart::List(_) => lists.iter().find(|(k, _)| k.as_str() == *c).and_then(|(_, v)| v.get(j).cloned()),
                            ItemPart::Expr(e) => eval(e, ins, snap),
                        })
                        .collect();
                    if let Some(kv) = kv {
                        snap.recs.entry((info.name, kv)).or_insert(None);
                    }
                }
        }
    }
    // an instance's signature, once the records its values come from are in
    for (sel, recs) in pending {
        let d = sel.depth;
        let mut bad = false;
        let s = map_sel(sel, &mut |x| {
            if x.mentions_elem(d) || matches!(x, Expr::Lit(_)) {
                return None;
            }
            match x {
                Expr::Input(_) | Expr::Field { .. } | Expr::Agg { .. } | Expr::Call { .. } | Expr::Bin { .. } => match eval(x, ins, snap) {
                    Some(v) => Some(Expr::Lit(v)),
                    None => {
                        bad = true;
                        None
                    }
                },
                _ => None,
            }
        });
        if !bad {
            snap.sels.insert(sel_sig(&s), Rc::new(recs));
        }
    }
    for (r, rows) in plan.reads.iter().zip(results) {
        let What::RecSel { kind, sel, outer } = &r.what else { continue };
        let info = kind_info(kind).expect("a kind");
        let recs: Vec<RecVals> = rows.iter().filter_map(|row| rec_of(kind, row)).collect();
        for rec in &recs {
            if !snap.recs.contains_key(&(info.name, info.key.iter().map(|c| rec.get(*c).cloned().unwrap_or(Value::Null)).collect())) {
                put_rec(snap, info, rec);
            }
        }
        let Some(outs) = rows_for(outer, ins, snap) else { continue };
        let mut mem = Memory::default();
        mem.recs.insert(sel.kind.clone(), recs);
        let d = sel.depth;
        for o in &outs {
            let mut bad = false;
            let inst = map_sel(sel, &mut |x| {
                if let Expr::Field { src: Src::Elem { depth, kind: ek }, field, .. } = x {
                    if *depth == outer.depth && *ek == outer.kind {
                        return Some(Expr::Lit(o.get(field.as_str()).cloned().unwrap_or(Value::Null)));
                    }
                }
                if x.mentions_elem(d) || x.mentions_elem(outer.depth) || matches!(x, Expr::Lit(_)) {
                    return None;
                }
                match x {
                    Expr::Input(_) | Expr::Field { .. } | Expr::Agg { .. } | Expr::Call { .. } | Expr::Bin { .. } => match eval(x, ins, snap) {
                        Some(v) => Some(Expr::Lit(v)),
                        None => {
                            bad = true;
                            None
                        }
                    },
                    _ => None,
                }
            });
            if !bad {
                let got = mem.select(&inst);
                snap.sels.insert(sel_sig(&inst), Rc::new(got));
            }
        }
    }
    for r in &plan.reads {
        let What::RecKey { kind, key, outer } = &r.what else { continue };
        let info = kind_info(kind).expect("a kind");
        let Some(outs) = rows_for(outer, ins, snap) else { continue };
        for o in &outs {
            let kv: Option<Vec<Value>> = info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).and_then(|(_, e)| eval(&with_outer(e, outer, o), ins, snap))).collect();
            if let Some(kv) = kv {
                snap.recs.entry((info.name, kv)).or_insert(None);
            }
        }
    }
    // a record keyed by other records, absent: known absent once its key is known
    for r in &plan.reads {
        if let What::Derived { kind, key } = &r.what {
            let info = kind_info(kind).expect("a kind");
            let kv: Option<Vec<Value>> = info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).and_then(|(_, e)| eval(e, ins, snap))).collect();
            if let Some(kv) = kv {
                snap.recs.entry((info.name, kv)).or_insert(None);
            }
        }
    }
}

/// Merge a later round's fetch (the statements for a miss) into the rows fetched.
pub fn merge_miss(snap: &mut CSnap, m: &Miss, parts: &[(Part, String)], results: &[Vec<Vec<Value>>]) {
    for ((part, _), rows) in parts.iter().zip(results) {
        let Part::Rows { kind, exact } = part else { continue };
        let Some(info) = kind_info(kind) else { continue };
        let recs: Vec<RecVals> = rows.iter().filter_map(|r| rec_of(kind, r)).collect();
        match m {
            Miss::Rec { key, .. } => {
                let kv = CSnap::key_vals(info, key);
                snap.recs.insert((info.name, kv), recs.first().cloned());
            }
            Miss::Derived { .. } => {
                for r in &recs {
                    put_rec(snap, info, r);
                }
            }
            Miss::Sel { sel } | Miss::SelDerived { sel } => {
                let list = if *exact {
                    recs
                } else {
                    let mut mem = Memory::default();
                    mem.recs.insert(sel.kind.clone(), recs);
                    mem.select(sel)
                };
                for r in &list {
                    put_rec(snap, info, r);
                }
                snap.sels.insert(sel_sig(sel), Rc::new(list));
            }
        }
    }
}
