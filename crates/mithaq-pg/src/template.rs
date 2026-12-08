//! (moved from `mithaq_runtime::landing`) A landing compiled for one path and one order of its
//! values: the landing function, and where each of its call's values comes from.

use mithaq_runtime::landing::*;
use mithaq::*; use mithaq::inspect::*;
use crate::sql::{self, Protect};
use mithaq_runtime::cx::Cx;
use std::collections::HashMap;
use std::sync::Arc;

/// A landing compiled for one path and one order of its values: the function (made once), and
/// where each of its call's values comes from (a slot of the model, encoded for its array).
pub struct Template {
    pub name: String,
    pub create: String,
    pub rechecks: Vec<String>,
    pub owed: usize,
    pub sql: String,
    /// The function answers bells to ring after its commit.
    pub bells: bool,
    /// Per argument array, per position: the slot it binds (a list: its place), or a constant
    /// the planner writes (`LIMIT 1`, a separator).
    binds: [Vec<Bind>; 6],
    /// The value classes rendered as their own values: a representative slot each, and its value.
    pub pins: Vec<(usize, Value)>,
    /// Group lists bound by a stand-in another list had too (each item the stand-in of a key both
    /// equal): a request binds the template only where each pair holds equal lists.
    alike: Vec<(usize, usize)>,
}

#[derive(Clone, Debug)]
enum Bind {
    Slot(usize),
    Const(crate::conn::P),
    /// The text of an owed record's key or fields (`mithaq_outbox`), the `n`th the landing writes.
    Owed(usize),
    /// An array the planner makes of several values (a column of records inserted at once).
    Arr(Vec<Option<ArrItem>>),
    /// A value the planner computes from two slots.
    Derived(BinOp, usize, usize),
    /// A group's list (one slot, any length), written as an array of this type.
    List(usize, Ty),
}

/// A group's list as an array literal's text (`{a,b}`), each item as `ty` writes it.
fn list_text(ty: Ty, v: &Value) -> Option<String> {
    let Value::List(items) = v else { return None };
    let e: Option<Vec<String>> = items.iter().map(|x| crate::sql::array_elem(ty, x)).collect();
    Some(format!("{{{}}}", e?.join(",")))
}

/// An array literal's item: a slot (and the type it is written in), or a value of two slots.
#[derive(Clone, Debug)]
enum ArrItem {
    Slot(usize, Ty),
    Derived(BinOp, usize, usize, Ty),
}

const ITEM_TYS: [Ty; 7] = [Ty::Key, Ty::Text, Ty::Int, Ty::Instant, Ty::Date, Ty::Bool, Ty::Duration];

/// An array literal's items, each the slot whose stand-in it is (or two slots' value, found the
/// same in the second stand-ins' rendering `pc`).
fn array_of(p: &crate::conn::P, pc: Option<&crate::conn::P>, slots: &Slots, stand: &dyn Fn(usize) -> Value, alt: &dyn Fn(usize) -> Value, reps: &[usize]) -> Option<Vec<Option<ArrItem>>> {
    let crate::conn::P::Text(t) = p else { return None };
    let items = crate::conn::array_items(t).ok()?;
    let other = match pc {
        Some(crate::conn::P::Text(tc)) => Some(crate::conn::array_items(tc).ok()?),
        _ => None,
    };
    if other.as_ref().is_some_and(|o| o.len() != items.len()) {
        return None;
    }
    let text = |ty: Ty, v: &Value| crate::sql::array_elem(ty, v).map(|e| e.trim_matches('"').to_string());
    let mut out = Vec::with_capacity(items.len());
    for (n, it) in items.into_iter().enumerate() {
        match it {
            None => out.push(None),
            Some(x) => {
                let mut found = None;
                'slots: for i in 0..slots.vals.len() {
                    if slots.lists[i].is_some() {
                        continue;
                    }
                    let v = stand(i);
                    for ty in ITEM_TYS {
                        if text(ty, &v).as_deref() == Some(x.as_str()) {
                            found = Some(ArrItem::Slot(i, ty));
                            break 'slots;
                        }
                    }
                }
                if found.is_none() {
                    let xc = other.as_ref().and_then(|o| o[n].clone())?;
                    for ty in [Ty::Int, Ty::Instant, Ty::Date] {
                        if let Some((op, i, j)) = recipe(reps, stand, alt, &|a, b| text(ty, a).as_deref() == Some(x.as_str()) && text(ty, b).as_deref() == Some(xc.as_str())) {
                            found = Some(ArrItem::Derived(op, i, j, ty));
                            break;
                        }
                    }
                }
                out.push(Some(found?));
            }
        }
    }
    Some(out)
}

/// A value as the landing function's array `g` carries it (`conn::GROUPS`).
fn enc(g: usize, v: &Value) -> Option<crate::conn::P> {
    use crate::conn::P;
    use crate::reads::{DAY_US, PG_EPOCH_DAYS, PG_EPOCH_US};
    Some(match (g, v) {
        (_, Value::Null) => P::Null,
        (0, Value::Text(t)) => P::Uuid(crate::conn::parse_uuid(t).ok()?),
        (1, Value::Int(us)) => P::Ts(us - PG_EPOCH_US),
        (2, Value::Int(us)) => P::Date((us.div_euclid(DAY_US) - PG_EPOCH_DAYS) as i32),
        (3, Value::Int(i)) => P::I8(*i),
        (4, Value::Text(t)) => P::Text(t.clone()),
        (4, Value::Int(i)) => P::Text(i.to_string()),
        (4, l @ Value::List(_)) => P::Text(crate::reads::raw_of(l)?),
        (5, Value::Bool(b)) => P::Bool(*b),
        _ => return None,
    })
}

impl Template {
    /// Compile: the landing rendered with the stand-ins of `real`'s value order; kept only if
    /// binding `real`'s own values gives exactly the landing rendered from them.
    ///
    /// Where the landing's shape depends on some numbers' values, those numbers keep their own
    /// values ("pinned", by value class): the fewest such classes found by trying (all numbers
    /// pinned, then each let go where the landing still renders the same).
    pub fn compile(build: &dyn Fn(&Model, HashMap<usize, Value>) -> Result<crate::sql::Landing, String>, real: &Model, owed: &[String]) -> Result<Template, String> {
        const SHAPE: &str = "its shape depends on its values beyond their order";
        let none = std::collections::BTreeSet::new();
        match Self::compile_pinned(build, real, owed, &none) {
            Err(e) if e == SHAPE && true => {}
            r => return r,
        }
        let (slots, _, _) = slots_of(real, None);
        let classes = slots.classes();
        let mut pins: std::collections::BTreeSet<(Tag, u32)> = classes.iter().enumerate().filter(|(i, (t, _))| *t == Tag::Int && slots.lists[*i].is_none()).map(|(_, c)| *c).collect();
        let mut best = Self::compile_pinned(build, real, owed, &pins)?;
        for c in pins.clone() {
            pins.remove(&c);
            match Self::compile_pinned(build, real, owed, &pins) {
                Ok(t) => best = t,
                Err(_) => {
                    pins.insert(c);
                }
            }
        }
        Ok(best)
    }

    /// A request's values fit this template: its pinned classes hold the same values (and, its
    /// lists that stood in alike hold equal values).
    pub fn fits<S: SlotSrc + ?Sized>(&self, slots: &S) -> bool {
        let pinned = self.pins.iter().all(|(i, v)| *i < slots.n() && slots.scalar(*i) == v);
        let differ: Vec<&(usize, usize)> = self.alike.iter().filter(|(a, b)| !(*a < slots.n() && *b < slots.n() && slots.scalar(*a) == slots.scalar(*b))).collect();
        // a request the check refuses here is one the old binding would have bound
        if pinned && !differ.is_empty() {
            ALIKE_DIFFER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        pinned && differ.is_empty()
    }

    fn compile_pinned(build: &dyn Fn(&Model, HashMap<usize, Value>) -> Result<crate::sql::Landing, String>, real: &Model, owed: &[String], pinned: &std::collections::BTreeSet<(Tag, u32)>) -> Result<Template, String> {
        let (slots, _, _) = slots_of(real, None);
        let classes = slots.classes();
        // a group's list: its items' stand-ins (`stand_ins`)
        let is_pin = |i: usize| pinned.contains(&classes[i]);
        let (sa, sb) = (stand_ins(&slots, &is_pin, false, false, false), stand_ins(&slots, &is_pin, true, false, false));
        let stand = |i: usize| -> Value { sa[i].clone() };
        let alt = |i: usize| -> Value { sb[i].clone() };
        let mut pins: Vec<(usize, Value)> = Vec::new();
        for c in pinned {
            if let Some(i) = classes.iter().position(|x| x == c) {
                pins.push((i, slots.vals[i].clone()));
            }
        }
        let (_, standing, written) = slots_of(real, Some(&stand));
        let wmap = written_by_address(&standing, &written);
        let a = build(real, HashMap::new()).map_err(|e| format!("landing: {e}"))?;
        let b = build(&standing, wmap)?;
        let fa = crate::conn::LandingFn::new(&a.declare, &a.body)?;
        let fb = crate::conn::LandingFn::new(&b.declare, &b.body)?;
        // the same landing under the second stand-ins (a value two slots give is found in both
        // renderings)
        let (_, standing_c, written_c) = slots_of(real, Some(&alt));
        let fc = build(&standing_c, written_by_address(&standing_c, &written_c)).ok().and_then(|c| crate::conn::LandingFn::new(&c.declare, &c.body).ok()).filter(|c| c.name == fb.name);
        // one slot per number's rank
        let mut reps: Vec<usize> = Vec::new();
        let mut seen_rank = std::collections::HashSet::new();
        for (i, (t, r)) in classes.iter().enumerate() {
            if *t == Tag::Int && slots.lists[i].is_none() && seen_rank.insert(*r) {
                reps.push(i);
            }
        }
        // a model with groups: the same landing with one more record in each group
        if fa.name == fb.name && slots.vals.iter().zip(&slots.lists).any(|(v, l)| l.is_none() && matches!(v, Value::List(_))) {
            let sx = stand_ins(&slots, &is_pin, false, true, false);
            let (_, standing_x, written_x) = slots_of(real, Some(&|i: usize| sx[i].clone()));
            let fx = build(&standing_x, written_by_address(&standing_x, &written_x)).and_then(|x| crate::conn::LandingFn::new(&x.declare, &x.body));
            if fx.as_ref().map(|x| &x.name) != Ok(&fb.name) {
                return Err("its shape depends on its groups' lengths".into());
            }
        }
        if fa.name != fb.name {
            return Err("its shape depends on its values beyond their order".into());
        }
        // each stand-in's slot: the first slot of its class (equal values share a stand-in)
        let mut binds: [Vec<Bind>; 6] = Default::default();
        for g in 0..6 {
            if fa.args[g].len() != fb.args[g].len() {
                return Err("its values' arrays differ".into());
            }
            for (k, p) in fb.args[g].iter().enumerate() {
                // a group's list, whole
                if let (4, crate::conn::P::Text(t)) = (g, p) {
                    let hit = (0..slots.vals.len()).filter(|&i| slots.lists[i].is_none() && matches!(slots.vals[i], Value::List(_))).find_map(|i| ITEM_TYS.iter().find(|ty| list_text(**ty, &stand(i)).as_deref() == Some(t.as_str())).map(|ty| (i, *ty)));
                    if let Some((i, ty)) = hit {
                        binds[g].push(Bind::List(i, ty));
                        continue;
                    }
                }
                let slot = (0..slots.vals.len()).find(|&i| enc(g, &slots.value_at(i, &stand).0).as_ref() == Some(p));
                match slot {
                    Some(i) => binds[g].push(Bind::Slot(i)),
                    None if fa.args[g][k] == *p => binds[g].push(Bind::Const(p.clone())),
                    None if g == 4 && matches!(p, crate::conn::P::Text(t) if t.starts_with('{')) && array_of(p, fc.as_ref().map(|c| &c.args[g][k]), &slots, &stand, &alt, &reps).is_some() => {
                        binds[g].push(Bind::Arr(array_of(p, fc.as_ref().map(|c| &c.args[g][k]), &slots, &stand, &alt, &reps).unwrap_or_default()));
                    }
                    None if matches!(g, 1..=3) && fc.is_some() && recipe(&reps, &stand, &alt, &|x, y| enc(g, x).as_ref() == Some(p) && fc.as_ref().is_some_and(|c| enc(g, y).as_ref() == Some(&c.args[g][k]))).is_some() => {
                        let (op, i, j) = recipe(&reps, &stand, &alt, &|x, y| enc(g, x).as_ref() == Some(p) && fc.as_ref().is_some_and(|c| enc(g, y).as_ref() == Some(&c.args[g][k]))).expect("found above");
                        binds[g].push(Bind::Derived(op, i, j));
                    }
                    None if g == 4 && owed.iter().any(|o| fa.args[g][k] == crate::conn::P::Text(o.clone())) => {
                        let j = owed.iter().position(|o| fa.args[g][k] == crate::conn::P::Text(o.clone())).unwrap_or(0);
                        binds[g].push(Bind::Owed(j));
                    }
                    None => {
                        return Err(format!("a value with no slot ({p:?})"));
                    }
                }
            }
        }
        // a list bound where another list's stand-in is the same: that equality is part of the
        // template (checked per request in `fits`)
        let mut alike = Vec::new();
        for b in binds.iter().flatten().filter(|_| true) {
            if let Bind::List(i, ty) = b {
                let t = list_text(*ty, &stand(*i));
                for j in (0..slots.vals.len()).filter(|&j| j != *i && slots.lists[j].is_none() && matches!(slots.vals[j], Value::List(_))) {
                    if t.is_some() && list_text(*ty, &stand(j)) == t && !alike.contains(&(*i, j)) {
                        alike.push((*i, j));
                    }
                }
            }
        }
        let t = Template { name: fb.name.clone(), create: fb.create.clone(), bells: fb.bells, rechecks: b.rechecks.clone(), owed: b.owed.len(), sql: b.sql.clone(), binds, pins, alike };
        // the proof by its own request: bound, the landing rendered from its values
        let args = t.bind(&slots, owed).ok_or("a value it cannot bind")?;
        if args != fa.args {
            return Err("bound, it does not give the landing rendered from the values".into());
        }
        Ok(t)
    }

    pub fn bind<S: SlotSrc + ?Sized>(&self, slots: &S, owed: &[String]) -> Option<[Vec<crate::conn::P>; 6]> {
        if !self.fits(slots) {
            return None;
        }
        let mut out: [Vec<crate::conn::P>; 6] = Default::default();
        for g in 0..6 {
            for b in &self.binds[g] {
                match b {
                    Bind::Const(p) => out[g].push(p.clone()),
                    Bind::Owed(j) => out[g].push(crate::conn::P::Text(owed.get(*j)?.clone())),
                    Bind::Arr(items) => {
                        let mut parts = Vec::with_capacity(items.len());
                        for it in items {
                            parts.push(match it {
                                None => "NULL".to_string(),
                                Some(ArrItem::Slot(s, ty)) => {
                                    if *s >= slots.n() {
                                        return None;
                                    }
                                    crate::sql::array_elem(*ty, slots.scalar(*s))?
                                }
                                Some(ArrItem::Derived(op, i, j, ty)) => {
                                    if *i >= slots.n() || *j >= slots.n() {
                                        return None;
                                    }
                                    crate::sql::array_elem(*ty, &derived(*op, slots.scalar(*i), slots.scalar(*j))?)?
                                }
                            });
                        }
                        out[g].push(crate::conn::P::Text(format!("{{{}}}", parts.join(","))));
                    }
                    Bind::Derived(op, i, j) => {
                        if *i >= slots.n() || *j >= slots.n() {
                            return None;
                        }
                        out[g].push(enc(g, &derived(*op, slots.scalar(*i), slots.scalar(*j))?)?);
                    }
                    Bind::Slot(s) => {
                        if *s >= slots.n() {
                            return None;
                        }
                        out[g].push(enc(g, &SlotSrc::value_at(slots, *s).0)?);
                    }
                    Bind::List(s, ty) => {
                        if *s >= slots.n() {
                            return None;
                        }
                        out[g].push(crate::conn::P::Text(list_text(*ty, slots.scalar(*s))?));
                    }
                }
            }
        }
        Some(out)
    }
}

/// Compile a landing for the model's path and the order of its values (`Err`: the landing itself
/// cannot be built; `None`: its shape depends on its values beyond their order).
pub fn template(cx: &Cx, deed: &str, m: &Model) -> Result<Option<Arc<Template>>, String> {
    // A declared scan that reads a request value: the standing model has no slot to stand in for
    // it, and substituting the request's own value would bind it as a constant of every request. So
    // no compiled landing: built per request. the same for a declared `value` read: its landing
    // re-reads the aggregate under the request's own values
    if cx.sets.get(deed).is_some_and(|s| s.iter().any(|(sel, _)| sql::sel_reads_input(sel)))
        || cx.value_reads.get(deed).is_some_and(|s| s.iter().any(|(sel, ..)| sql::sel_reads_input(sel)))
    {
        return Ok(None);
    }
    // (`&[]` values: no scan here reads one, or the check above would have returned)
    let pg_arena = crate::pg_arena(&cx.dep);
    let build = |x: &Model, w: HashMap<usize, Value>| sql::with_written_values(w, || sql::landing(&cx.ix, &cx.dep, deed, pg_arena, &cx.guarantees, &x.0, cx.sets.get(deed).map(|v| v.as_slice()).unwrap_or(&[]), cx.value_reads.get(deed).map(|v| v.as_slice()).unwrap_or(&[]), &[], &x.1, &x.2, Protect::Planned, &|_, _| false));
    match Template::compile(&build, m, &owed_texts(m, &cx.dep)) {
        Ok(t) => {
            let g = if m.2.iter().any(|w| sql::is_group(&w.write)) { "grouped " } else { "" };
            let mut compiled = COMPILED.lock().unwrap_or_else(|e| e.into_inner());
            if compiled.len() >= MAX_COMPILED_DEEDS && !compiled.contains_key(deed) {
                compiled.pop_first();
            }
            let set = compiled.entry(deed.to_string()).or_default();
            let entry = format!("{g}{}", t.name);
            if set.len() >= MAX_COMPILED_PER_DEED && !set.contains(&entry) {
                set.pop_first();
            }
            set.insert(entry);
            Ok(Some(Arc::new(t)))
        }
        Err(e) if e.starts_with("landing:") => Err(format!("its {e}")),
        Err(_) => Ok(None),
    }
}

const MAX_COMPILED_DEEDS: usize = 1024;
const MAX_COMPILED_PER_DEED: usize = 512;

/// The landing functions compiled, per deed (distinct shapes), for the reports' count.
pub static COMPILED: std::sync::Mutex<std::collections::BTreeMap<String, std::collections::BTreeSet<String>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

pub static ALIKE_DIFFER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
