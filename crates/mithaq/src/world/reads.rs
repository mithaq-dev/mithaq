use super::*;
// ---------------------------------------------------------------- reads

pub trait Query {
    type Out;
    #[track_caller]
    fn run(self) -> Self::Out;
    /// Executes this query attributing any recorded trace location to `at`.
    fn run_at(self, at: &'static Location<'static>) -> Self::Out
    where
        Self: Sized,
    {
        here(at);
        self.run()
    }
}

/// The read of one record by its key.
pub struct ByKey<K: Kind> {
    pub(super) key: Vec<(String, Expr)>,
    pub(super) written: bool,
    pub(super) _p: PhantomData<K>,
}

#[allow(missing_docs)]
pub fn by_key<K: Kind>(k: impl IntoKey<K>) -> ByKey<K> {
    register(K::INFO);
    ByKey { key: k.key(), written: false, _p: PhantomData }
}

impl<K: Kind> ByKey<K> {
    /// Writes of one record land in program order. An earlier insert or delete of the record, or a
    /// write over a selection of its kind, is a fault: read the record as read, or write it once.
    pub fn as_written(mut self) -> Self {
        self.written = true;
        self
    }
}

/// `rr` as the request's writes so far leave it (`ByKey::as_written`).
pub(super) fn as_written_rec(info: &'static KindInfo, key: &[(String, Expr)], rr: RecRef) -> RecRef {
    if mode() == Mode::Trace {
        note_read(ReadRef::Written { kind: info.name.into(), key: key.to_vec() });
    }
    let writes = writes_so_far();
    let col = |k: &[(String, Expr)], c: &str| k.iter().find(|(f, _)| f == c).map(|(_, e)| e.clone()).unwrap_or(Expr::Lit(Value::Null));
    // Some(true): the same record; Some(false): another; None: a test decides (while tracing)
    let same = |k: &[(String, Expr)]| -> Option<bool> {
        let (a, b): (Vec<Expr>, Vec<Expr>) = info.key.iter().map(|c| (col(key, c), col(k, c))).unzip();
        match (a.iter().map(|e| e.val()).collect::<Option<Vec<_>>>(), b.iter().map(|e| e.val()).collect::<Option<Vec<_>>>()) {
            (Some(x), Some(y)) => Some(x == y),
            _ if a == b => Some(true),
            _ => None,
        }
    };
    let concrete = cc::concrete();
    let mut vals: Option<HashMap<String, Value>> = (concrete).then(|| rr.vals.as_ref().map(|v| (**v).clone()).unwrap_or_default());
    let mut over: Vec<(String, Expr)> = vec![];
    for w in writes.iter().filter(|w| w.write.kind() == info.name && !matches!(w.step, Step::Outbox { .. })) {
        let fault = |what: &str| -> ! { panic!("fault: {} is read as written by key after {what} of it by this request (read it as read, or write it once)", info.name) };
        match &w.write {
            Write::Set { key: k, sets, .. } => {
                let hit = same(k);
                if hit == Some(false) {
                    continue;
                }
                for (f, e) in sets {
                    if let Some(v) = vals.as_mut() {
                        let old = v.get(f).cloned().unwrap_or(Value::Null);
                        let new = e.map(&|x| (*x == Expr::Old).then(|| Expr::Lit(old.clone()))).val().unwrap_or(Value::Null);
                        v.insert(f.clone(), new);
                        continue;
                    }
                    let cur = over.iter().find(|(n, _)| n == f).map(|(_, e)| e.clone()).unwrap_or_else(|| rr.field(f));
                    let set = e.map(&|x| (*x == Expr::Old).then(|| cur.clone()));
                    let new = match hit {
                        Some(_) => set,
                        // the same record where every key column is equal
                        None => info.key.iter().rev().fold(set, |then, c| Expr::If { test: Box::new(Atom::Cmp { l: col(key, c), op: CmpOp::Eq, r: col(k, c) }), then: Box::new(then), els: Box::new(cur.clone()) }),
                    };
                    over.retain(|(n, _)| n != f);
                    over.push((f.clone(), new));
                }
            }
            Write::Insert { fields, .. } => {
                if same(fields) == Some(true) {
                    fault("an insert")
                }
            }
            Write::Delete { key: k, .. } => {
                if same(k) == Some(true) {
                    fault("a delete")
                }
            }
            Write::Message { .. } => {}
            other => fault(&format!("a {} over a selection", other.op())),
        }
    }
    match vals {
        Some(v) => cc::rec(Rc::new(v)),
        None if over.is_empty() => rr,
        None => RecRef { over: Some(Rc::new(over)), ..rr },
    }
}

impl<K: Kind> Query for ByKey<K> {
    type Out = Option<K::Rec>;
    fn run(self) -> Option<K::Rec> {
        let name = K::INFO.name;
        if cc::concrete() {
            let k = known_key(&self.key).unwrap_or_else(|| panic!("fault: a key unknown at request time ({name})"));
            let kv = CSnap::key_vals(K::INFO, &k);
            return match cc::snap(|s| s.recs.get(&(name, kv)).cloned()) {
                Some(Some(v)) => {
                    cc::tape(0);
                    Some(K::Rec::from_ref(if self.written { as_written_rec(K::INFO, &self.key, cc::rec(v)) } else { cc::rec(v) }))
                }
                Some(None) => {
                    cc::tape(1);
                    None
                }
                None => {
                    miss(Miss::Rec { kind: name.into(), key: k });
                    cc::tape(1);
                    None
                }
            };
        }
        if mode() == Mode::Trace {
            note_read(ReadRef::Key { kind: name.into(), key: self.key.clone() });
        }
        let atom = Atom::Exists { kind: name.into(), key: self.key.clone() };
        let mut vals = None;
        let known = match (mode(), known_key(&self.key)) {
            (Mode::Real, Some(k)) => match SNAP.with(|s| s.borrow().recs.get(&(name.to_string(), key_text(&k))).cloned()) {
                Some(Some(v)) => {
                    vals = Some(v);
                    Some(0)
                }
                Some(None) => Some(1),
                None => {
                    miss(Miss::Rec { kind: name.into(), key: k });
                    None
                }
            },
            (Mode::Real, None) => {
                derived_miss(name, &self.key);
                None
            }
            _ => None,
        };
        if ask(atom, known) != 0 {
            return None;
        }
        let rr = RecRef { src: Src::Rec { kind: name.into(), key: self.key.clone() }, vals, over: None };
        Some(K::Rec::from_ref(if self.written { as_written_rec(K::INFO, &self.key, rr) } else { rr }))
    }
}

/// The read of the records of `K` a predicate accepts; traced when it is built.
pub struct Select<K: Kind> {
    sel: SelRef,
    /// A concrete run: the records the plan fetched for this site, in their order
    fast: Option<(Rc<Vec<RecVals>>, Vec<(String, bool)>)>,
    agg: Option<Rc<Vec<(String, Value)>>>,
    _p: PhantomData<K>,
}

#[track_caller]
#[allow(missing_docs)]
pub fn select<K: Kind>(pred: impl Fn(&K::Rec) -> bool) -> Select<K> {
    select_at::<K>(Location::caller(), pred)
}

pub(crate) fn select_at<K: Kind>(loc: &'static Location<'static>, pred: impl Fn(&K::Rec) -> bool) -> Select<K> {
    register(K::INFO);
    let site = loc_text(loc);
    if cc::concrete() {
        // the site's one instance, fetched by the plan: its records, no tracing
        if let Some(fast) = cc::snap(|s| s.sites.get(&site).cloned()) {
            let sel = SelRef { kind: K::INFO.name.into(), depth: 0, site, pred: vec![vec![]], order: vec![], limit: None, within: None, lock_by: vec![] };
            return Select { sel, fast: Some(fast), agg: None, _p: PhantomData };
        }
        if let Some(agg) = cc::snap(|s| s.aggs.get(&site).cloned()) {
            let sel = SelRef { kind: K::INFO.name.into(), depth: 0, site, pred: vec![vec![]], order: vec![], limit: None, within: None, lock_by: vec![] };
            return Select { sel, fast: None, agg: Some(agg), _p: PhantomData };
        }
        // else which selection this is: its predicate traced alone, the values it names known
        let depth = next_depth();
        let sel = cc::with_mode(Mode::Trace, || trace_pred::<K>(depth, site, &pred, vec![vec![]]));
        return Select { sel, fast: None, agg: None, _p: PhantomData };
    }
    let depth = next_depth();
    Select { sel: trace_pred::<K>(depth, site, &pred, vec![vec![]]), fast: None, agg: None, _p: PhantomData }
}

impl<K: Kind> Select<K> {
    /// The same read, its lock keyed by `fields` alone (`SelRef::lock_by`).
    pub(crate) fn locked_by(mut self, fields: &[&str]) -> Self {
        self.sel.lock_by = fields.iter().map(|f| f.to_string()).collect();
        self
    }
}

impl<K: Kind> Query for Select<K> {
    type Out = Sel<K>;
    fn run(self) -> Sel<K> {
        match (self.fast, self.agg) {
            (Some((rows, ord)), _) => Sel { sel: self.sel, rows: Some((*rows).clone()), read: None, ord, agg: None, written: false, _p: PhantomData },
            (None, Some(agg)) => Sel { sel: self.sel, rows: None, read: None, ord: vec![], agg: Some(agg), written: false, _p: PhantomData },
            (None, None) => Sel::make(self.sel),
        }
    }
}

fn trace_pred<K: Kind>(depth: u32, site: String, pred: &dyn Fn(&K::Rec) -> bool, base: Vec<Vec<Lit>>) -> SelRef {
    let _t = crate::trace::Prof::new(0);
    let elem = || K::Rec::from_ref(RecRef { src: Src::Elem { kind: K::INFO.name.into(), depth }, vals: None, over: None });
    let ex = binder(K::INFO.name, depth, &site, || with_depth(depth, || explore(Tracing::Paths, MAX_RUNS, &|_| true, || pred(&elem()))), |ex| {
        let p: Vec<Vec<Lit>> = ex.runs.iter().filter(|r| r.out == Ok(true)).map(|r| r.asked.iter().filter(|a| !a.real).map(|a| Lit { atom: a.atom.clone(), answer: a.answer }).collect()).collect();
        format!("the selection where {}", brief_pred(&p))
    });
    // a record of another kind at the selection's own depth (a loop's over `records`): told from
    // its own by kind only
    if mode() == Mode::Trace {
        // Propagate `ReadRef::Records` recorded inside the predicate closure (e.g., an outer
        // selection scanned via `.any(...)` inside `.filter(...)`) so the read planner fetches its
        // rows instead of figures-only.
        for r in &ex.runs {
            for rd in &r.reads {
                if matches!(rd, ReadRef::Records(_)) {
                    note_read(rd.clone());
                }
            }
        }
        let other = std::cell::RefCell::new(None);
        for r in ex.runs.iter().filter(|r| r.out == Ok(true)) {
            for q in r.asked.iter().filter(|a| !a.real) {
                q.atom.map(&|x| {
                    if let Expr::Field { src: Src::Elem { kind, depth: d }, .. } = x {
                        if *d == depth && kind != K::INFO.name {
                            other.borrow_mut().get_or_insert(kind.clone());
                        }
                    }
                    None
                });
            }
        }
        if let Some(k) = other.into_inner() {
            note_binding(format!("{site}: {} at depth {depth} names a record of {k} at its own depth", K::INFO.name));
        }
    }
    let mut alts = Vec::new();
    for r in ex.runs {
        if r.out == Ok(true) {
            let lits: Vec<Lit> = r.asked.into_iter().filter(|a| !a.real).map(|a| Lit { atom: a.atom, answer: a.answer }).collect();
            for b in &base {
                let mut l = b.clone();
                l.extend(lits.iter().cloned());
                alts.push(l);
            }
        }
    }
    SelRef { kind: K::INFO.name.into(), depth, site, pred: alts, order: vec![], limit: None, within: None, lock_by: vec![] }
}

/// A figure over an expression (`sum_of`, `count_where`), by its name
/// (`sum_of@file:line:col`): what the read plan renders as one aggregated column.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub enum Fig {
    SumOf { depth: u32, expr: Expr },
    CountWhere { depth: u32, alts: Vec<Vec<Lit>> },
}

/// Registers a named figure (`sum_of@..` or `count_where@..`) in the active registry.
pub fn register_fig(name: impl Into<String>, fig: Fig) {
    crate::registry::active_registry().insert_fig(name.into(), fig);
}

/// The figure a name stands for (`Expr::Agg`'s field `sum_of@..`, `count_where@..`).
pub fn fig(name: &str) -> Option<Fig> {
    crate::registry::active_registry().fig(name)
}

/// An atom over the selection's record and known values only.
pub fn sel_ready(atom: &Atom, depth: u32) -> bool {
    fn ok(e: &Expr, depth: u32) -> bool {
        match e {
            Expr::Lit(_) => true,
            Expr::Field { src: Src::Elem { depth: d, .. }, .. } => *d == depth,
            Expr::Bin { l, r, .. } => ok(l, depth) && ok(r, depth),
            Expr::Call { args, f: Some(_), .. } => args.iter().all(|a| ok(a, depth)),
            Expr::If { test, then, els } => test.exprs().into_iter().all(|e| ok(e, depth)) && ok(then, depth) && ok(els, depth),
            other => other.val().is_some(),
        }
    }
    match atom {
        Atom::Exists { .. } | Atom::NonEmpty(_) => false,
        a => a.exprs().into_iter().all(|e| ok(e, depth)),
    }
}

/// Can a keeper compute this value from what it stores, in the same round as the reads
/// it depends on? Known values, fields of records (by key or picked from a selection), aggregates;
/// fields of the element of one selection being read (`via`).
pub fn derivable(e: &Expr, via: &mut Option<SelRef>) -> bool {
    if e.val().is_some() {
        return true;
    }
    match e {
        Expr::Lit(_) => true,
        Expr::Input(_) | Expr::Old => false,
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().all(|(_, k)| derivable(k, via)),
        Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => {
            sel.all_lits().iter().all(|l| l.atom.exprs().iter().all(|x| x.mentions_elem(sel.depth) || derivable(x, via)))
        }
        Expr::Field { src: Src::Elem { depth, kind }, .. } => match PENDING.with(|p| p.borrow().get(&(*depth, kind.clone())).cloned()) {
            Some(s) if via.as_ref().is_none_or(|v| v.depth == *depth && v.kind == *kind) => {
                *via = Some(s);
                true
            }
            _ => false,
        },
        Expr::Bin { l, r, .. } => derivable(l, via) && derivable(r, via),
        Expr::Call { .. } => false,
        Expr::If { test, then, els } => test.exprs().into_iter().all(|e| derivable(e, via)) && derivable(then, via) && derivable(els, via),
    }
}

/// A field of another selection's element at the same depth (request-time `each` does not
/// deepen): not this selection's own element, and not fetchable in this round.
fn foreign_elem(e: &Expr, sel: &SelRef) -> bool {
    match e {
        Expr::Field { src: Src::Elem { kind, depth }, .. } => *depth == sel.depth && *kind != sel.kind,
        Expr::Field { src: Src::Rec { key, .. }, .. } => key.iter().any(|(_, k)| foreign_elem(k, sel)),
        Expr::Bin { l, r, .. } => foreign_elem(l, sel) || foreign_elem(r, sel),
        Expr::Call { args, .. } => args.iter().any(|a| foreign_elem(a, sel)),
        Expr::If { test, then, els } => test.exprs().into_iter().any(|e| foreign_elem(e, sel)) || foreign_elem(then, sel) || foreign_elem(els, sel),
        _ => false,
    }
}

pub(super) fn derived_miss(kind: &str, key: &[(String, Expr)]) {
    let mut via = None;
    if key.iter().all(|(_, e)| derivable(e, &mut via)) {
        miss(Miss::Derived { kind: kind.into(), key: key.to_vec(), via });
    }
}

/// A selection: the records of `K` its predicate accepts.
pub struct Sel<K: Kind> {
    /// Underlying selection descriptor.
    pub sel: SelRef,
    pub(super) rows: Option<Vec<RecVals>>,
    /// The records as read, where `as_written` changed `records`: what the commit holds.
    pub(super) read: Option<Vec<RecVals>>,
    /// A concrete run: the order the records are in.
    ord: Vec<(String, bool)>,
    /// A concrete run over a site the plan fetched only the figures of.
    agg: Option<Rc<Vec<(String, Value)>>>,
    /// While tracing: made by `as_written` (a fold over it is read as written).
    pub(super) written: bool,
    _p: PhantomData<K>,
}

impl<K: Kind> Clone for Sel<K> {
    fn clone(&self) -> Self {
        Sel { sel: self.sel.clone(), rows: self.rows.clone(), read: self.read.clone(), ord: self.ord.clone(), agg: self.agg.clone(), written: self.written, _p: PhantomData }
    }
}

/// Two stored values in the order a pick uses: numbers by value, texts by their bytes (the
/// commit's SQL orders a text key `COLLATE "C"`), anything else by its printed form.
fn cmp_stored(a: Option<&Value>, b: Option<&Value>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
        (Some(Value::Text(x)), Some(Value::Text(y))) => x.as_bytes().cmp(y.as_bytes()),
        _ => format!("{a:?}").cmp(&format!("{b:?}")),
    }
}

/// The record a pick picks from `records`, as the kernel's: `one()` (no order) the
/// one record, none where there are none or more than one; `first_by(f)` / `last_by(f)` the first or
/// the last by `f`, a tie broken by the key, smallest first (`read::comes_before`,
/// `meaning::comes_after`), so the read, the commit's re-check and the compiled fill pick the same.
pub fn aggregate_of(rows: &[RecVals], key: &[&str], order: Option<(&str, bool)>) -> Option<RecVals> {
    let Some((c, desc)) = order else {
        return if rows.len() == 1 { rows.first().cloned() } else { None };
    };
    rows.iter()
        .min_by(|a, b| {
            let o = cmp_stored(a.get(c), b.get(c));
            let o = if desc { o.reverse() } else { o };
            o.then_with(|| key.iter().map(|k| cmp_stored(a.get(*k), b.get(*k))).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal))
        })
        .cloned()
}

impl<K: Kind> Sel<K> {
    /// While tracing: this selection's records are used one by one.
    pub(super) fn uses_rows(&self) {
        if self.agg.is_some() {
            panic!("fault: the plan fetched the figures of {} only, not its records", self.sel.site);
        }
        if mode() == Mode::Trace {
            let base = self.sel.site.split('+').next().unwrap_or(&self.sel.site).to_string();
            // (scan-diag) the records of a selection with no limit are all needed: noted apart
            if self.sel.limit.is_none() {
                note_read(ReadRef::Records(format!("{base}#all")));
            }
            note_read(ReadRef::Records(base));
        }
    }

    fn make(sel: SelRef) -> Self {
        let _t = crate::trace::Prof::new(3);
        if mode() == Mode::Trace {
            note_read(ReadRef::Sel(sel.clone()));
        }
        if cc::concrete() {
            // found by its signature; a miss runs on with no records (the run is dropped)
            let got = cc::snap(|s| s.sels.get(&sel_sig(&sel)).cloned());
            let rows = match got {
                Some(r) => (*r).clone(),
                None => {
                    if sel.all_lits().iter().all(|l| sel_ready(&l.atom, sel.depth)) {
                        miss(Miss::Sel { sel: sel.clone() });
                    } else {
                        miss(Miss::SelDerived { sel: sel.clone() });
                    }
                    vec![]
                }
            };
            let ord = sel.order.clone();
            return Sel { sel, rows: Some(rows), read: None, ord, agg: None, written: false, _p: PhantomData };
        }
        let mut rows = None;
        let foreign = sel.all_lits().iter().any(|l| l.atom.exprs().iter().any(|e| foreign_elem(e, &sel)));
        let fetched = if mode() == Mode::Real && !foreign { SNAP.with(|s| s.borrow().sels.get(&sel_sig(&sel)).cloned()) } else { None };
        if let Some(r) = fetched {
            rows = Some(r);
        } else if let (Mode::Real, None, Some(agg)) = (mode(), &sel.limit, SNAP.with(|s| s.borrow().aggs.get(&sel.site).cloned())) {
            // a site the plan fetched the figures of: counted from them
            return Sel { sel, rows: None, read: None, ord: vec![], agg: Some(agg), written: false, _p: PhantomData };
        } else if mode() == Mode::Real && !foreign && sel.all_lits().iter().all(|l| sel_ready(&l.atom, sel.depth)) {
            miss(Miss::Sel { sel: sel.clone() });
        } else if mode() == Mode::Real && !foreign && sel.all_lits().iter().all(|l| l.atom.exprs().iter().all(|e| e.mentions_elem(sel.depth) || derivable(e, &mut None))) {
            miss(Miss::SelDerived { sel: sel.clone() });
        }
        Sel { sel, rows, read: None, ord: vec![], agg: None, written: false, _p: PhantomData }
    }

    /// Restricts this selection to records matching `pred`.
    #[track_caller]
    pub fn filter(&self, pred: impl Fn(&K::Rec) -> bool) -> Sel<K> {
        self.filter_at(Location::caller(), pred)
    }

    pub(crate) fn filter_at(&self, loc: &'static Location<'static>, pred: impl Fn(&K::Rec) -> bool) -> Sel<K> {
        self.uses_rows();
        if cc::concrete() {
            // the records read that the test accepts, tested on their values
            let rows = self.rows.as_ref().map(|r| cc::quietly(|| r.iter().filter(|v| pred(&K::Rec::from_ref(cc::rec((*v).clone())))).cloned().collect()));
            return Sel { sel: self.sel.clone(), rows, read: None, ord: self.ord.clone(), agg: None, written: false, _p: PhantomData };
        }
        let site = format!("{}+{}", self.sel.site, loc_text(loc));
        // narrowed where a record at its depth is live (a loop's body, a predicate): its own record
        // one level below, so a field of the loop's record stays the loop's
        let now = crate::trace::depth();
        let me = if now >= self.sel.depth { self.sel.shifted(self.sel.depth, now + 1 - self.sel.depth) } else { self.sel.clone() };
        // at request time, a selection read narrowed by a test of its records' own values is those
        // records the test accepts: no read of its own (the same selection, the same questions;
        // only where its records come from changes)
        if mode() == Mode::Real && self.sel.limit.is_none() && self.read.is_none() {
            if let Some(rows) = &self.rows {
                let mut s = trace_pred::<K>(me.depth, site.clone(), &pred, me.pred.clone());
                s.order = me.order.clone();
                s.within = me.within.clone();
                s.lock_by = me.lock_by.clone();
                let test = trace_pred::<K>(me.depth, site.clone(), &pred, vec![vec![]]);
                if let Some(kept) = narrowed(&test, rows) {
                    return Sel { sel: s, rows: Some(kept), read: None, ord: vec![], agg: None, written: false, _p: PhantomData };
                }
            }
        }
        if self.sel.limit.is_some() {
            // a filter after a limit: the limited records first, then the filter
            // (`board.limit(10).filter(..)`: the best ten, then those of them it accepts)
            let mut s = trace_pred::<K>(me.depth, site, &pred, vec![vec![]]);
            s.order = me.order.clone();
            s.within = Some(Box::new(me));
            return Sel::make(s);
        }
        let mut s = trace_pred::<K>(me.depth, site, &pred, me.pred.clone());
        s.order = me.order;
        s.limit = me.limit;
        s.within = me.within;
        s.lock_by = me.lock_by;
        Sel::make(s)
    }

    /// 0.2's `.order_by(K::f)` / `.desc()`: in field `name`'s order.
    pub(crate) fn order_by_name(&self, name: &'static str, desc: bool) -> Sel<K> {
        let mut s = self.sel.clone();
        s.order.push((name.into(), desc));
        if cc::concrete() {
            return self.ordered(s);
        }
        Sel::make(s)
    }
    /// 0.2's `.desc()`: flips the most recent `order_by` direction to descending.
    pub(crate) fn desc_last(&self) -> Sel<K> {
        let mut s = self.sel.clone();
        if let Some(last) = s.order.last_mut() {
            last.1 = true;
        }
        if cc::concrete() {
            return self.ordered(s);
        }
        Sel::make(s)
    }
    /// In this field's order (rising), then any earlier order's.
    pub fn order_by<T>(&self, f: Field<K, T>) -> Sel<K> {
        let mut s = self.sel.clone();
        s.order.push((f.name.into(), false));
        if cc::concrete() {
            return self.ordered(s);
        }
        Sel::make(s)
    }
    /// Orders the selected records descending by field `f`.
    pub fn order_by_desc<T>(&self, f: Field<K, T>) -> Sel<K> {
        let mut s = self.sel.clone();
        s.order.push((f.name.into(), true));
        if cc::concrete() {
            return self.ordered(s);
        }
        Sel::make(s)
    }
    /// A concrete run: the records put in the selection's order, unless they are in it
    /// already (fetched so: the keeper's order, its collation's).
    fn ordered(&self, s: SelRef) -> Sel<K> {
        let mut rows = self.rows.clone();
        let ord = if self.ord.starts_with(&s.order) {
            self.ord.clone()
        } else {
            if let Some(r) = rows.as_mut() {
                cc::sort_rows(r, &s.order);
            }
            s.order.clone()
        };
        Sel { sel: s, rows, read: None, ord, agg: self.agg.clone(), written: false, _p: PhantomData }
    }
    /// The first `n` records only.
    pub fn limit(&self, n: impl Into<Int>) -> Sel<K> {
        // (scan-diag) cutting the records is not a use of all of them: the cut selection's uses are
        if self.agg.is_some() {
            panic!("fault: the plan fetched the figures of {} only, not its records", self.sel.site);
        }
        let mut s = self.sel.clone();
        s.limit = Some(n.into().0);
        if cc::concrete() {
            let n = cc::lit_of(s.limit.as_ref().expect("a limit")).as_int().unwrap_or(0).max(0) as usize;
            let rows = self.rows.as_ref().map(|r| r.iter().take(n).cloned().collect());
            return Sel { sel: s, rows, read: None, ord: self.ord.clone(), agg: None, written: false, _p: PhantomData };
        }
        Sel::make(s)
    }

    pub(super) fn agg(&self, op: AggOp, f: Option<&str>) -> Expr {
        if mode() == Mode::Trace {
            let base = self.sel.site.split('+').next().unwrap_or(&self.sel.site).to_string();
            let name = match (op, f) {
                (AggOp::Count, _) => Some("count".to_string()),
                (AggOp::Sum, Some(c)) => Some(format!("sum:{c}")),
                (AggOp::Max, Some(c)) => Some(format!("max:{c}")),
                (AggOp::Min, Some(c)) => Some(format!("min:{c}")),
                _ => None,
            };
            match name {
                Some(n) if self.sel.site == base && self.sel.limit.is_none() => note_read(ReadRef::Figure(base, n)),
                _ => {
                    if self.sel.limit.is_none() {
                        note_read(ReadRef::Records(format!("{base}#all")));
                    }
                    note_read(ReadRef::Records(base));
                }
            }
        }
        if let (Mode::Real, Some(a)) = (mode(), &self.agg) {
            // a symbolic run over a site fetched as its figures: the figure, as read
            let name = match (op, f) {
                (AggOp::Count, _) => Some("count".to_string()),
                (AggOp::Sum, Some(c)) => Some(format!("sum:{c}")),
                (AggOp::Max, Some(c)) => Some(format!("max:{c}")),
                (AggOp::Min, Some(c)) => Some(format!("min:{c}")),
                _ => None,
            };
            let val = name.and_then(|n| a.iter().find(|(x, _)| *x == n).map(|(_, v)| v.clone()));
            return Expr::Agg { sel: Box::new(self.sel.clone()), op, field: f.map(String::from), val };
        }
        if let (true, Some(a)) = (cc::concrete(), &self.agg) {
            let name = match (op, f) {
                (AggOp::Count, _) => "count".to_string(),
                (AggOp::Sum, Some(c)) => format!("sum:{c}"),
                (AggOp::Max, Some(c)) => format!("max:{c}"),
                (AggOp::Min, Some(c)) => format!("min:{c}"),
                _ => panic!("fault: the plan fetched this selection's figures only, not its records"),
            };
            return Expr::Lit(a.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone()).unwrap_or_else(|| panic!("fault: the plan did not fetch the figure {name}")));
        }
        if cc::concrete() && matches!(op, AggOp::Count | AggOp::Sum | AggOp::Max | AggOp::Min) {
            let rows = self.rows.as_deref().unwrap_or(&[]);
            let nums = || rows.iter().filter_map(|r| f.and_then(|c| r.get(c)).and_then(|v| v.as_int()));
            return Expr::Lit(match op {
                AggOp::Count => Value::Int(rows.len() as i64),
                AggOp::Sum => Value::Int(nums().sum()),
                AggOp::Max => nums().max().map(Value::Int).unwrap_or(Value::Null),
                _ => nums().min().map(Value::Int).unwrap_or(Value::Null),
            });
        }
        let val = self.rows.as_ref().map(|rows| {
            let nums: Vec<i64> = match f {
                Some(c) => rows.iter().filter_map(|r| r.get(c).and_then(|v| v.as_int())).collect(),
                None => vec![],
            };
            match op {
                AggOp::Count => Value::Int(rows.len() as i64),
                AggOp::Sum => Value::Int(nums.iter().sum()),
                AggOp::Max => nums.iter().max().map(|m| Value::Int(*m)).unwrap_or(Value::Null),
                AggOp::Min => nums.iter().min().map(|m| Value::Int(*m)).unwrap_or(Value::Null),
                // the records and keys as read (before this request's own writes): what the commit holds
                AggOp::Records => rows_value(K::INFO, self.read.as_ref().unwrap_or(rows)),
                AggOp::Keys => keys_value(K::INFO, self.read.as_ref().unwrap_or(rows)),
            }
        });
        Expr::Agg { sel: Box::new(self.sel.clone()), op, field: f.map(String::from), val }
    }

    /// A fold over the records read: `f` takes each record's values in turn, starting
    /// from `init`. At request time it runs over the records; while tracing the result is a stand-in
    /// whose value depends on every field of every record of the selection, so a precondition over it
    /// is held over the whole selection (the checker's "hold inputs": the records as read are
    /// compared in the commit, and every writer of the selection's records is a breaker). Name
    /// the result with `.value(..)` or `.list(..)`; fold more selections in with `.fold(..)`.
    #[track_caller]
    pub fn fold<A>(&self, init: A, f: impl Fn(A, &Record<K>) -> A) -> Folded<A> {
        self.uses_rows();
        let (acc, dry) = if mode() != Mode::Trace { (Some(init), None) } else { (None, Some(init)) };
        Folded { parts: vec![], written: vec![], rows: vec![], acc, dry }.fold(self, f)
    }

    /// While tracing, the selection itself. A fold over it is a function of the records read and
    /// the request's own writes, both fixed at the commit.
    pub fn as_written(&self) -> Sel<K> {
        self.uses_rows();
        let mut s = self.clone();
        if mode() == Mode::Trace {
            crate::trace::WRITTEN_SELS.with(|w| w.borrow_mut().insert(self.sel.site.clone()));
            s.written = true;
        }
        if let (Mode::Real | Mode::Concrete, Some(rows)) = (mode(), &self.rows) {
            s.rows = Some(overlay::<K>(&self.sel, rows.clone(), &writes_so_far()));
            s.read = Some(self.read.clone().unwrap_or_else(|| rows.clone()));
        }
        s
    }

    /// Returns the number of records in this selection.
    pub fn count(&self) -> Int {
        Int(self.agg(AggOp::Count, None))
    }

    /// The sum over the records of a value each gives, `f` written with the kit's
    /// traced values (fields, `follow`, arithmetic, `.select`, `is_in`, `and`, `or`, `is_null`):
    /// one value back, `COALESCE(sum(<f as SQL>), 0)`, a `follow` a correlated read. `f` asks
    /// nothing and calls no opaque function (else refused while tracing, its line named).
    #[track_caller]
    pub fn sum_of<V: Traced<Int>>(&self, f: impl Fn(&K::Rec) -> V) -> Int {
        let name = format!("sum_of@{}", loc_text(Location::caller()));
        self.figure(name, AggOp::Sum, &|r| Some(f(r).traced().0), &|_| true)
    }

    /// How many records pass `test` (traced as a selection's predicate is):
    /// `count(*) FILTER (WHERE <test as SQL>)`, one value back.
    #[track_caller]
    pub fn count_where(&self, test: impl Fn(&K::Rec) -> bool) -> Int {
        let name = format!("count_where@{}", loc_text(Location::caller()));
        self.figure(name, AggOp::Count, &|_| None, &test)
    }

    fn figure(&self, name: String, op: AggOp, val: &dyn Fn(&K::Rec) -> Option<Expr>, test: &dyn Fn(&K::Rec) -> bool) -> Int {
        let depth = self.sel.depth;
        let base = self.sel.site.split('+').next().unwrap_or(&self.sel.site).to_string();
        let total = |rows: Vec<K::Rec>, quiet: bool| -> Expr {
            let mut n: i64 = 0;
            for r in &rows {
                let one = || if op == AggOp::Count { Some(i64::from(test(r))) } else { val(r).and_then(|e| e.val()).map(|v| v.as_int().unwrap_or(0)) };
                match if quiet { cc::quietly(one) } else { one() } {
                    Some(x) => n += x,
                    None => return Expr::Agg { sel: Box::new(self.sel.clone()), op, field: Some(name.clone()), val: None },
                }
            }
            Expr::Agg { sel: Box::new(self.sel.clone()), op, field: Some(name.clone()), val: Some(Value::Int(n)) }
        };
        if let Some(a) = &self.agg {
            // fetched as a figure
            let v = a.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone()).unwrap_or_else(|| panic!("fault: the plan did not fetch the figure {name}"));
            return Int(if cc::concrete() { Expr::Lit(v) } else { Expr::Agg { sel: Box::new(self.sel.clone()), op, field: Some(name), val: Some(v) } });
        }
        match mode() {
            Mode::Trace => {
                let elem = || K::Rec::from_ref(RecRef { src: Src::Elem { kind: K::INFO.name.into(), depth }, vals: None, over: None });
                let fig = if op == AggOp::Count {
                    let alts = trace_pred::<K>(depth, self.sel.site.clone(), test, vec![vec![]]).pred;
                    // as `sum_of`: the store computes the count, so its test calls no opaque
                    // function
                    if let Some(h) = alts.iter().flatten().flat_map(|l| l.atom.exprs()).find_map(|e| e.opaque_call()) {
                        panic!("count_where at {}: its test calls opaque Rust (`{h}`), which the store cannot compute", name.trim_start_matches("count_where@"));
                    }
                    Fig::CountWhere { depth, alts }
                } else {
                    let at = name.trim_start_matches("sum_of@");
                    let ex = binder(K::INFO.name, depth, at, || with_depth(depth, || explore(Tracing::Paths, MAX_RUNS, &|_| true, || val(&elem()))), |ex| {
                        ex.runs.iter().map(|r| r.out.clone().ok().flatten().map(|e| brief(&e)).unwrap_or_default()).collect::<Vec<_>>().join(" | ")
                    });
                    let [run] = ex.runs.as_slice() else { panic!("sum_of at {at}: its value asks a question (use `.select`, `is_in`, `and`, `or`)") };
                    if !run.asked.is_empty() {
                        panic!("sum_of at {at}: its value asks a question (use `.select`, `is_in`, `and`, `or`)");
                    }
                    let e = run.out.clone().ok().flatten().expect("a value");
                    if let Some(h) = e.opaque_call() {
                        panic!("sum_of at {at}: its value calls opaque Rust (`{h}`), which the store cannot compute");
                    }
                    Fig::SumOf { depth, expr: e }
                };
                // one figure per name: two different ones at one line (a helper called twice) are refused
                let norm = |f: &Fig| match f {
                    Fig::SumOf { depth, .. } | Fig::CountWhere { depth, .. } => format!("{f:?}").replace(&format!("depth: {depth}"), "depth: _"),
                };
                if let Some(was) = crate::registry::active_registry().insert_fig(name.clone(), fig.clone()) {
                    if norm(&was) != norm(&fig) {
                        panic!("{name}: two different figures at one line (mark the helper that calls it #[track_caller])");
                    }
                }
                if self.sel.site == base && self.sel.limit.is_none() {
                    note_read(ReadRef::Figure(base, name.clone()));
                } else {
                    self.uses_rows();
                }
                Int(Expr::Agg { sel: Box::new(self.sel.clone()), op, field: Some(name), val: None })
            }
            _ if cc::concrete() => {
                self.uses_rows();
                let rows = self.rows.iter().flatten().map(|v| K::Rec::from_ref(cc::rec(v.clone()))).collect();
                match total(rows, true) {
                    Expr::Agg { val: Some(v), .. } => Int(Expr::Lit(v)),
                    _ => panic!("fault: {name}: no value at request time"),
                }
            }
            // a symbolic run: over the records read, or (not fetched yet) a value unknown this run
            _ => {
                let rows = self.records();
                if self.rows.is_none() {
                    return Int(Expr::Agg { sel: Box::new(self.sel.clone()), op, field: Some(name), val: None });
                }
                Int(total(rows, false))
            }
        }
    }
    /// Returns the sum of field `f` across this selection.
    pub fn sum<T: FieldValue>(&self, f: Field<K, T>) -> T {
        T::read(self.agg(AggOp::Sum, Some(f.name)))
    }
    /// The largest value of a field: none for no records (or none holding it). Lazy, like any
    /// few-valued value: `.get()` asks.
    pub fn max<T: Ordered>(&self, f: Field<K, T>) -> Few<Option<T::Base>> {
        Few::read(self.agg(AggOp::Max, Some(f.name)))
    }

    /// Returns `true` if at least one record matches this selection.
    #[track_caller]
    pub fn exists(&self) -> bool {
        self.exists_at(Location::caller())
    }

    pub(crate) fn exists_at(&self, loc: &'static Location<'static>) -> bool {
        if cc::concrete() {
            if let Some(a) = &self.agg {
                let n = a.iter().find(|(n, _)| n == "count").and_then(|(_, v)| v.as_int()).unwrap_or(0);
                return cc::tape(if n > 0 { 0 } else { 1 }) == 0;
            }
            return cc::tape(if self.rows.as_ref().is_some_and(|r| !r.is_empty()) { 0 } else { 1 }) == 0;
        }
        here(loc);
        let atom = Atom::NonEmpty(self.sel.clone());
        // or its count, where the plan fetched the figures
        let known = self.rows.as_ref().map(|r| if r.is_empty() { 1 } else { 0 }).or_else(|| self.agg.as_ref().map(|a| if a.iter().find(|(n, _)| n == "count").and_then(|(_, v)| v.as_int()).unwrap_or(0) > 0 { 0 } else { 1 }));
        ask(atom, known) == 0
    }
    /// Returns `true` if no record matches this selection.
    #[track_caller]
    pub fn is_empty(&self) -> bool {
        !self.exists_at(Location::caller())
    }
    /// Returns `true` if any record in this selection satisfies `pred`.
    #[track_caller]
    pub fn any(&self, pred: impl Fn(&K::Rec) -> bool) -> bool {
        let loc = Location::caller();
        self.filter_at(loc, pred).exists_at(loc)
    }
    pub(crate) fn any_at(&self, loc: &'static Location<'static>, pred: impl Fn(&K::Rec) -> bool) -> bool {
        self.filter_at(loc, pred).exists_at(loc)
    }

    pub(crate) fn pick_at(&self, loc: &'static Location<'static>, order: Option<(&str, bool)>) -> Option<K::Rec> {
        self.uses_rows();
        if !self.exists_at(loc) {
            return None;
        }
        let vals = self.rows.as_ref().and_then(|rows| {
            if order.is_none() && rows.len() > 1 {
                panic!("fault: a defect: one() found {} records of {} at {} (it is read by a unique key, at most one)", rows.len(), K::INFO.name, site_text(loc));
            }
            aggregate_of(rows, K::INFO.key, order)
        });
        if cc::concrete() {
            return Some(K::Rec::from_ref(vals.map(cc::rec).unwrap_or_else(cc::empty_rec)));
        }
        // An ordered or limited pick (`first_by`/`last_by`, or `.one` over a selection carrying
        // `order`/`limit`/`within`) depends on the selection and its order/limit, not only the
        // record picked: keep `Src::Pick` at run time so the planner locks and re-checks which
        // record won at the commit.
        let keep_pick = order.is_some() || self.sel.is_ordered_or_limited();
        let src = match (&vals, keep_pick) {
            (Some(v), false) => Src::Rec { kind: K::INFO.name.into(), key: rec_key(K::INFO, v) },
            _ => Src::Aggregate { sel: Box::new(self.sel.clone()), order: order.map(|(c, d)| (c.to_string(), d)) },
        };
        Some(K::Rec::from_ref(RecRef { src, vals, over: None }))
    }

    /// The writes made per record of this selection depend on which records it holds:
    /// named as a source ("as read"), protected like a precondition's read.
    pub(crate) fn note_ranged(&self, at: &str) {
        self.uses_rows();
        if cc::concrete() {
            return;
        }
        if mode() == Mode::Real && self.rows.is_none() {
            return; // not fetched yet: this run misses it and runs again
        }
        let keys = self.agg(AggOp::Keys, None);
        let r = keys.val().map(Expr::Lit).unwrap_or_else(|| Expr::Input("as read".into()));
        note_source(Atom::Cmp { l: keys, op: CmpOp::Eq, r }, format!("{SOURCE}the records of {} at {} ranged over", K::INFO.name, self.sel.site), at.to_string());
    }

    /// The one record (the selection is by a unique key), if any.
    #[track_caller]
    pub fn one(&self) -> Option<K::Rec> {
        self.pick_at(Location::caller(), None)
    }
    pub(crate) fn one_at(&self, loc: &'static Location<'static>) -> Option<K::Rec> {
        self.pick_at(loc, None)
    }
    /// Returns the last record when ordered ascending by field `f`.
    #[track_caller]
    pub fn last_by<T>(&self, f: Field<K, T>) -> Option<K::Rec> {
        self.pick_at(Location::caller(), Some((f.name, true)))
    }
    /// Returns the first record when ordered ascending by field `f`.
    #[track_caller]
    pub fn first_by<T>(&self, f: Field<K, T>) -> Option<K::Rec> {
        self.pick_at(Location::caller(), Some((f.name, false)))
    }

    /// The records, for an answer or a loop. While tracing: one stand-in, "each record".
    pub fn records(&self) -> Vec<K::Rec> {
        self.uses_rows();
        if cc::concrete() {
            return self.rows.iter().flatten().map(|v| K::Rec::from_ref(cc::rec(v.clone()))).collect();
        }
        if mode() == Mode::Trace {
            note_read(ReadRef::Elems(self.sel.kind.clone(), self.sel.depth, self.sel.site.split('+').next().unwrap_or(&self.sel.site).to_string()));
        }
        if self.rows.is_none() && mode() == Mode::Real {
            PENDING.with(|p| p.borrow_mut().insert((self.sel.depth, self.sel.kind.clone()), self.sel.clone()));
        }
        // at request time, the records listed are noted as read (the selection's membership,
        // `AggOp::Keys`): a decision that lands nothing, settled in a transaction, re-checks them
        // with its answer (mithaq-pg `settle_reads`), so a record that entered or left is a retry.
        // Never a question, never the export's (request time only).
        if mode() == Mode::Real && self.rows.is_some() {
            let keys = self.agg(AggOp::Keys, None);
            if let Some(v) = keys.val() {
                let at = self.sel.site.clone();
                crate::trace::note_answered(Atom::Cmp { l: keys, op: CmpOp::Eq, r: Expr::Lit(v) }, format!("{}the records of {} ({at})", crate::answer::ANSWER, self.sel.kind), at);
            }
        }
        match &self.rows {
            Some(rows) => rows.iter().map(|v| K::Rec::from_ref(RecRef { src: Src::Rec { kind: K::INFO.name.into(), key: rec_key(K::INFO, v) }, vals: Some(v.clone()), over: None })).collect(),
            None => vec![K::Rec::from_ref(RecRef { src: Src::Elem { kind: K::INFO.name.into(), depth: self.sel.depth }, vals: None, over: None })],
        }
    }

    /// Map each record of this selection into an answer list (`RecordList<T>`),
    /// retaining the selection's membership (`AggOp::Keys`) even when zero records match so that on a
    /// path that writes `note_answer` locks and re-tests which records the selection finds.
    pub fn map_records<T>(&self, mut f: impl FnMut(&K::Rec) -> T) -> RecordList<T> {
        let items = self.records().iter().map(&mut f).collect();
        let keys = if cc::concrete() || (mode() == Mode::Real && self.rows.is_none()) {
            None
        } else {
            Some(self.agg(AggOp::Keys, None))
        };
        RecordList { items, keys }
    }

    /// Something per record. Traced once per site on a stand-in record (a summary), at request
    /// time once per record.
    #[track_caller]
    pub fn each(&self, f: impl FnMut(&K::Rec)) {
        self.each_at(Location::caller(), f)
    }

    pub(crate) fn each_at(&self, loc: &'static Location<'static>, mut f: impl FnMut(&K::Rec)) {
        if cc::concrete() {
            // once per record; the body's answers on its own tape
            for r in self.records() {
                cc::in_body(|| f(&r));
            }
            return;
        }
        let site = loc_text(loc);
        self.note_ranged(&site);
        match mode() {
            Mode::Real | Mode::Concrete => {
                for r in self.records() {
                    crate::trace::real_body(|| f(&r))
                }
            }
            Mode::Trace => {
                if !EACH_SEEN.with(|e| e.borrow_mut().insert(site)) {
                    push_write(W { write: Write::Each { sel: self.sel.clone(), branches: vec![] }, site: None, at: site_text(loc), step: Step::Deciding, mark_of: None });
                    return;
                }
                let depth = self.sel.depth;
                let elem = || K::Rec::from_ref(RecRef { src: Src::Elem { kind: K::INFO.name.into(), depth }, vals: None, over: None });
                let at = site_text(loc);
                let ex = binder(K::INFO.name, depth, &at, || with_depth(depth, || explore(TRACING.with(|t| t.get()), MAX_RUNS, &|_| true, || f(&elem()))), |_| "an each's body".into());
                // the body's reads are the path's too (the read plan joins them in)
                for r in &ex.runs {
                    for rd in &r.reads {
                        note_read(rd.clone());
                    }
                }
                let branches = ex.runs.into_iter().map(|r| Branch { asked: r.asked, writes: r.writes }).collect();
                push_write(W { write: Write::Each { sel: self.sel.clone(), branches }, site: None, at: site_text(loc), step: Step::Deciding, mark_of: None });
            }
        }
    }

    /// Collects a single field from every record in this selection into a [`List`], preserving the
    /// selection's order and using `name` as the computed list's trace/IR name.
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Entry { #[key] pub id: Key<Entry>, pub position: Int, pub item_id: Int }
    /// # fn collect(current: &Sel<Entry>) -> List<Int> {
    /// let stored = current.order_by(Entry::position);
    /// let before = stored.collect_field("stored_items", Entry::item_id);
    /// # before
    /// # }
    /// # fn main() {}
    /// ```
    pub fn collect_field<T: Item + Stored<Held = T>>(&self, name: &str, f: Field<K, T>) -> List<T> {
        let args: Vec<Expr> = self.records().iter().map(|r| r.rec_ref().field(f.name)).collect();
        List::computed(name, &args, |v| v.to_vec())
    }
}

/// An answer list built from a selection (`Sel::map_records`): carries the
/// mapped items plus the selection's `AggOp::Keys` membership expression, so on a path that writes
/// `note_answer` re-tests which records the selection finds under its key lock (even when empty).
#[derive(Clone, Debug)]
pub struct RecordList<T> {
    /// The mapped answer items.
    pub items: Vec<T>,
    pub(crate) keys: Option<Expr>,
}

impl<T> RecordList<T> {
    /// Returns an empty [`RecordList`].
    pub fn empty() -> Self {
        RecordList { items: Vec::new(), keys: None }
    }
}

impl<T> Default for RecordList<T> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<T> std::ops::Deref for RecordList<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.items
    }
}

impl<T> IntoIterator for RecordList<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a RecordList<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

