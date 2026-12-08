//! Deeds run as plain Rust at request time.
//!
//! The tracer stays at build time (here: startup, from the checker's traces). A request is:
//!
//! 1. **the read plan**: per deed, the reads keyed by the request (and those keyed by earlier
//!    reads, by subquery), compiled once from every traced path's reads into shaped statements
//!    whose parameters are the request's values by name; sent in one round trip;
//! 2. **one concrete run** of the deed (`mithaq::inspect::run_concrete`) on the rows fetched: plain
//!    values, its answers on a tape; a read the plan did not fetch is a miss: fetched, and the deed
//!    run again (the round is counted);
//! 3. **the landing**: the compiled landing of the path the tape names, its values bound from the
//!    run (`landing.rs`); a path with no compiled landing falls back to the landing build for this
//!    request (counted in `Stats::fallback`).

use crate::cx::{self as pgm, Cx, Stats};
use crate::store::{as_send_rec, to_send_rec, SendCSnap, SendSnapshot, Store};
use crate::Memory;
use mithaq::*; use mithaq::inspect::*;
use mithaq_planner::Compiled;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Requests held between their reads and their landing, by deed: the next request of the deed
    /// on this thread signals `reached` once it has read and decided, and lands when `go` is
    /// signalled. Used once, then gone.
    static PAUSES: std::cell::RefCell<HashMap<String, (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>> = Default::default();
}

/// Hold the next request of `deed` on this thread before its landing, so a race test can force an
/// order: `(reached, go)`.
#[cfg(any(test, feature = "test-hooks"))]
pub fn pause_before_landing(deed: &str) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
    let p = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    PAUSES.with(|m| m.borrow_mut().insert(deed.to_string(), p.clone()));
    p
}

/// Holds a request of `deed` here if a test asked for it ([`pause_before_landing`]): the request
/// has read and decided, and has not started its landing.
#[cfg(any(test, feature = "test-hooks"))]
pub async fn hold_before_landing(deed: &str) {
    if let Some((reached, go)) = PAUSES.with(|m| m.borrow_mut().remove(deed)) {
        reached.notify_one();
        go.notified().await;
    }
}

/// Upper cap on per-plan compiled template caches so dynamic workloads cannot grow memory
/// unboundedly.
const MAX_PLAN_TEMPLATES: usize = 2048;

fn bounded_insert<K: Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, k: K, v: V) {
    if m.len() >= MAX_PLAN_TEMPLATES && !m.contains_key(&k) {
        m.clear();
    }
    m.insert(k, v);
}

/// The request's values by the names their stand-ins have.
pub struct Inputs(pub HashMap<&'static str, Value>, pub HashMap<String, Value>);

impl Inputs {
    pub fn of<R: RawRequest>(req: &R) -> Inputs {
        let m: HashMap<&'static str, Value> = req.inputs().into_iter().map(|(n, e)| (n, e.val().unwrap_or(Value::Null))).collect();
        // each list's values per item, apart: bound to a read plan's arrays only (an item's value
        // in the trace is one item's, never the list)
        let items: HashMap<String, Value> = req.items().into_iter().collect();
        Inputs(m, items)
    }
    /// A list's values per item (`name[*]`, `name[*].field`): an empty list has none of its fields'
    /// names: none.
    pub fn item_list(&self, n: &str) -> Value {
        self.1.get(n).cloned().unwrap_or(Value::List(vec![]))
    }
    /// `name`, `name?`, a patch's `name.state` / `name.value`.
    pub fn get(&self, n: &str) -> Option<Value> {
        if let Some(v) = self.0.get(n) {
            return Some(v.clone());
        }
        for (suffix, i) in [(".state", 0), (".value", 1)] {
            if let Some(base) = n.strip_suffix(suffix) {
                if let Some(Value::List(v)) = self.0.get(base) {
                    return v.get(i).cloned();
                }
            }
        }
        None
    }
}

/// A deed's plan at request time: the store's reads (`Store::Reads`), the traced paths by their
/// tapes, each path's program, and the landings compiled for them.
pub struct Plan<S: Store> {
    /// The store's read plan.
    pub reads: S::Reads,
    /// The traced paths by their tapes.
    pub paths: Option<crate::landing::Paths>,
    /// The compiled landings, by path and the order of its values (`None`: its shape depends on
    /// its values beyond their order: built per request).
    pub templates: std::sync::Mutex<HashMap<(usize, Vec<u32>), Option<Arc<S::Landing>>>>,
    /// The enum labels the deed's questions name (`Atom::Variant`): values kept as they are in a
    /// compiled landing (the planner writes them on its own too).
    pub labels: Arc<Vec<String>>,
    /// Each path's program, and the landings compiled by the program's keys.
    pub progs: std::sync::Mutex<HashMap<usize, Option<Arc<crate::prog::Prog>>>>,
    pub ptemplates: std::sync::Mutex<HashMap<(usize, Vec<u32>), Option<Arc<S::Landing>>>>,
    /// The landings compiled from symbolic runs' models, by the model with stand-ins.
    pub stemplates: std::sync::Mutex<HashMap<String, Option<Arc<S::Landing>>>>,
    /// The places of the writes a loop makes (`landing::loop_sites`): grouped.
    pub loops: std::collections::BTreeSet<String>,
    pub trace_seen: std::sync::Mutex<std::collections::HashSet<usize>>,
    pub trace_bad: std::sync::Mutex<HashMap<usize, String>>,
}

/// The enum labels a deed's questions name (`Atom::Variant`), sorted, once each.
pub fn labels_of(c: &Compiled) -> Vec<String> {
    let mut labels: Vec<String> = Vec::new();
    for p in &c.paths {
        for a in &p.asked {
            let mut stack = vec![a.atom.clone()];
            while let Some(at) = stack.pop() {
                match &at {
                    Atom::Variant { of, .. } => labels.extend(of.iter().cloned()),
                    Atom::NonEmpty(s) => stack.extend(s.all_lits().iter().map(|l| l.atom.clone())),
                    _ => {}
                }
                for e in at.exprs() {
                    if let Expr::Agg { sel, .. } | Expr::Field { src: Src::Aggregate { sel, .. }, .. } = e {
                        stack.extend(sel.all_lits().iter().map(|l| l.atom.clone()));
                    }
                }
            }
        }
        for r in &p.reads {
            if let ReadRef::Sel(s) = r {
                for l in s.all_lits() {
                    if let Atom::Variant { of, .. } = &l.atom {
                        labels.extend(of.iter().cloned());
                    }
                }
            }
        }
    }
    labels.sort();
    labels.dedup();
    labels
}

/// `Expr::map` reaching into the selections an expression names (aggregates, picks, nested
/// questions) and into records' keys.
pub fn map_deep(e: &Expr, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Expr {
    if let Some(x) = f(e) {
        return x;
    }
    match e {
        Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(map_deep(l, f)), r: Box::new(map_deep(r, f)) },
        Expr::Call { name, args, val, f: g } => Expr::Call { name: name.clone(), args: args.iter().map(|a| map_deep(a, f)).collect(), val: val.clone(), f: *g },
        Expr::Field { src, field, val } => Expr::Field { src: map_src(src, f), field: field.clone(), val: val.clone() },
        Expr::Agg { sel, op, field, val } => Expr::Agg { sel: Box::new(map_sel(sel, f)), op: *op, field: field.clone(), val: val.clone() },
        Expr::If { test, then, els } => Expr::If { test: Box::new(map_atom(test, f)), then: Box::new(map_deep(then, f)), els: Box::new(map_deep(els, f)) },
        o => o.clone(),
    }
}

pub fn map_src(s: &Src, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Src {
    match s {
        Src::Rec { kind, key } => Src::Rec { kind: kind.clone(), key: key.iter().map(|(c, e)| (c.clone(), map_deep(e, f))).collect() },
        Src::Aggregate { sel, order } => Src::Aggregate { sel: Box::new(map_sel(sel, f)), order: order.clone() },
        o => o.clone(),
    }
}

pub fn map_atom(a: &Atom, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Atom {
    match a {
        Atom::Cmp { l, op, r } => Atom::Cmp { l: map_deep(l, f), op: *op, r: map_deep(r, f) },
        Atom::Truth(e) => Atom::Truth(map_deep(e, f)),
        Atom::Null(e) => Atom::Null(map_deep(e, f)),
        Atom::Variant { e, of } => Atom::Variant { e: map_deep(e, f), of: of.clone() },
        Atom::In { e, list } => Atom::In { e: map_deep(e, f), list: map_deep(list, f) },
        Atom::Exists { kind, key } => Atom::Exists { kind: kind.clone(), key: key.iter().map(|(c, e)| (c.clone(), map_deep(e, f))).collect() },
        Atom::NonEmpty(s) => Atom::NonEmpty(map_sel(s, f)),
    }
}

pub fn map_sel(s: &SelRef, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> SelRef {
    let mut out = s.clone();
    for l in out.pred.iter_mut().flatten() {
        l.atom = map_atom(&l.atom, f);
    }
    out.limit = s.limit.as_ref().map(|l| map_deep(l, f));
    out.within = s.within.as_ref().map(|w| Box::new(map_sel(w, f)));
    out
}

/// The deed's compiled plan (made on first use, from the checker's traces).
pub(crate) fn plan_of<S: Store>(cx: &Cx, name: &str) -> Option<(Arc<Compiled>, Arc<Plan<S>>)> {
    let c = cx.plans.get(name)?.compiled.clone()?;
    let p = c
        .plan
        .get_or_init(|| {
            let reads = S::compile_reads(&c, cx);
            let p: Plan<S> = Plan { reads, paths: (!c.truncated).then(|| crate::landing::Paths::of(&c.paths)), templates: Default::default(), labels: Arc::new(labels_of(&c)), progs: Default::default(), ptemplates: Default::default(), stemplates: Default::default(), loops: crate::landing::loop_sites(&c.paths), trace_seen: Default::default(), trace_bad: Default::default() };
            Arc::new(p)
        })
        .clone()
        .downcast::<Plan<S>>()
        .ok()?;
    Some((c, p))
}

// ---------------------------------------------------------------- the rows fetched

/// A value of the trace's expression over the request's values and the rows fetched (a key read
/// from other records): `None` where it needs what is not fetched.
pub fn eval(e: &Expr, ins: &Inputs, snap: &CSnap) -> Option<Value> {
    match e {
        Expr::Lit(v) => Some(v.clone()),
        Expr::Input(n) => ins.get(n),
        Expr::Field { src: Src::Rec { kind, key }, field, .. } => {
            let info = kind_info(kind)?;
            let kv: Option<Vec<Value>> = info.key.iter().map(|c| key.iter().find(|(f, _)| f == c).and_then(|(_, e)| eval(e, ins, snap))).collect();
            let r = snap.recs.get(&(info.name, kv?))?.as_ref()?;
            Some(r.get(field).cloned().unwrap_or(Value::Null))
        }
        Expr::Field { src: Src::Aggregate { sel, order }, field, .. } => {
            let rows = rows_for(sel, ins, snap)?;
            Some(crate::landing::picked(&sel.kind, &rows, order)?.get(field).cloned().unwrap_or(Value::Null))
        }
        Expr::Agg { sel, op: op @ (AggOp::Count | AggOp::Sum | AggOp::Max | AggOp::Min), field, .. } => {
            if let Some(v) = figure(sel, *op, field.as_deref(), snap) {
                return Some(v);
            }
            // a figure over an expression is the store's: no rows to compute it from here
            if field.as_deref().is_some_and(|f| mithaq::inspect::fig(f).is_some()) {
                return None;
            }
            let rows = rows_for(sel, ins, snap)?;
            let nums = || rows.iter().filter_map(|r| field.as_deref().and_then(|c| r.get(c)).and_then(|v| v.as_int()));
            Some(match op {
                AggOp::Count => Value::Int(rows.len() as i64),
                AggOp::Sum => Value::Int(nums().sum()),
                AggOp::Max => nums().max().map(Value::Int).unwrap_or(Value::Null),
                _ => nums().min().map(Value::Int).unwrap_or(Value::Null),
            })
        }
        Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(Expr::Lit(eval(l, ins, snap)?)), r: Box::new(Expr::Lit(eval(r, ins, snap)?)) }.val(),
        Expr::Call { args, f: Some(f), .. } => {
            let vs: Option<Vec<Value>> = args.iter().map(|a| eval(a, ins, snap)).collect();
            Some((f.0)(&vs?))
        }
        _ => None,
    }
}

/// A selection's figure the plan fetched (its site only counted or summed).
pub fn figure(sel: &SelRef, op: AggOp, field: Option<&str>, snap: &CSnap) -> Option<Value> {
    if sel.site.contains('+') || sel.limit.is_some() {
        return None;
    }
    let figs = snap.aggs.get(&sel.site)?;
    let name = match (op, field) {
        // a figure over an expression: by its own name
        (_, Some(f)) if mithaq::inspect::fig(f).is_some() => f.to_string(),
        (AggOp::Count, _) => "count".to_string(),
        (AggOp::Sum, Some(f)) => format!("sum:{f}"),
        (AggOp::Max, Some(f)) => format!("max:{f}"),
        (AggOp::Min, Some(f)) => format!("min:{f}"),
        _ => return None,
    };
    figs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone())
}

/// The rows of a selection named in the trace (its values known): by its signature, or drawn
/// from its site's rows.
pub fn rows_for(sel: &SelRef, ins: &Inputs, snap: &CSnap) -> Option<Vec<RecVals>> {
    let d = sel.depth;
    let mut bad = false;
    let s = map_sel(sel, &mut |x| {
        if x.mentions_elem(d) || matches!(x, Expr::Lit(_)) {
            return None;
        }
        match eval(x, ins, snap) {
            Some(v) => Some(Expr::Lit(v)),
            None => {
                bad = true;
                None
            }
        }
    });
    if bad {
        return None;
    }
    let mut base = s.clone();
    base.order.clear();
    base.limit = None;
    let got = snap.sels.get(&sel_sig(&s)).or_else(|| snap.sels.get(&sel_sig(&base))).map(|r| (**r).clone());
    let from = match got {
        Some(r) => r,
        None => (*snap.sites.get(s.site.split('+').next().unwrap_or(&s.site))?.0).clone(),
    };
    let mut mem = Memory::default();
    mem.recs.insert(s.kind.clone(), from);
    Some(mem.select(&s))
}

pub fn put_rec(snap: &mut CSnap, kind: &'static KindInfo, r: &RecVals) {
    let kv: Vec<Value> = kind.key.iter().map(|c| r.get(*c).cloned().unwrap_or(Value::Null)).collect();
    snap.recs.insert((kind.name, kv), Some(r.clone()));
}

/// A miss of another keeper (the fakes), served into the rows fetched.
fn fake_miss_send(mem: &Memory, snap: &mut SendCSnap, m: &Miss) {
    match m {
        Miss::Rec { kind, key } => {
            if let Some(info) = kind_info(kind) {
                snap.recs.insert((info.name, CSnap::key_vals(info, key)), mem.find(kind, key).as_ref().map(to_send_rec));
            }
        }
        Miss::Sel { sel } | Miss::SelDerived { sel } => {
            let rows: Vec<_> = mem.select(sel).iter().map(to_send_rec).collect();
            if let Some(info) = kind_info(&sel.kind) {
                for r in &rows {
                    snap.put_rec(info, r);
                }
            }
            snap.sels.insert(sel_sig(sel), Arc::new(rows));
        }
        _ => {}
    }
}

/// The rows fetched, as the snapshot keys them (the fallback's symbolic run).
fn as_snapshot(c: &CSnap) -> Snapshot {
    let mut s = Snapshot::default();
    for ((kind, kv), v) in &c.recs {
        if let Some(info) = kind_info(kind) {
            let pairs: Vec<(String, Value)> = info.key.iter().map(|k| k.to_string()).zip(kv.iter().cloned()).collect();
            s.recs.insert((kind.to_string(), key_text(&pairs)), v.clone());
        }
    }
    for (sig, rows) in &c.sels {
        s.sels.insert(sig.clone(), (**rows).clone());
    }
    // the figures too: the symbolic run reads a figure site as the concrete one did
    for (site, figs) in &c.aggs {
        s.aggs.insert(site.clone(), figs.clone());
    }
    s
}

// ---------------------------------------------------------------- one request

fn norm_write(w: &Write) -> String {
    let v = |e: &Expr| e.val().map(|v| format!("{v:?}")).unwrap_or_else(|| "?".into());
    match w {
        Write::Insert { kind, fields, same, .. } => format!("insert{} {kind} {}", if *same { "_or_same" } else { "" }, fields.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(",")),
        Write::Set { kind, key, sets, if_absent } => format!(
            "set {kind} [{}] {} {}",
            key.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(","),
            sets.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(","),
            if_absent.as_ref().map(|r| r.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(",")).unwrap_or_default()
        ),
        Write::Delete { kind, key, if_present } => format!("delete{} {kind} {}", if *if_present { "_if_present" } else { "" }, key.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(",")),
        Write::DeleteWhere { sel } => format!("delete_where {}", sel.kind),
        Write::Take { kind, among, taken, fields, .. } => format!("take {kind} [{}] {taken} {}", among.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(","), fields.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(",")),
        Write::Message { kind, fields } => format!("send {kind} {}", fields.iter().map(|(f, e)| format!("{f}={}", v(e))).collect::<Vec<_>>().join(",")),
        o => o.op().to_string(),
    }
}

fn writes_text(writes: &[W]) -> String {
    let mut ws: Vec<String> = writes.iter().filter(|w| !matches!(w.write, Write::Each { .. })).map(|w| format!("{} {}", matches!(w.step, Step::Outbox { .. }), norm_write(&w.write))).collect();
    ws.sort();
    ws.join(" ; ")
}

/// A miss in an outside store (its adapter's records), or a selection of its records this store filters: read
/// into the snapshot.
async fn other_keeper<S: Store>(cx: &Cx, conn: &mut S, a: &str, m: &Miss, s: &mut SendCSnap, st: &mut Stats) -> Result<(), String> {
    if let Miss::Sel { sel } | Miss::SelDerived { sel } = m {
        if pgm::reads_another_keeper(sel) {
            return conn.cross(cx, a, sel, s, st).await;
        }
    }
    let adapter = cx.outside.get(a)?;
    if let Miss::Rec { kind, key } = m {
        let found = adapter.read(kind, key, cx.now()).await?;
        if let Some(info) = kind_info(kind) {
            s.recs.insert((info.name, CSnap::key_vals(info, key)), found.map(as_send_rec));
        }
        return Ok(());
    }
    let mem = adapter.records(cx.now()).await?;
    fake_miss_send(&mem, s, m);
    Ok(())
}

/// Run one request of `D` under `Planned`, as plain Rust (see the module's head).
pub async fn execute<D: Deed, S: Store>(cx: &Cx, conn: &mut S, req: &D::Req) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
    execute_with::<D, S, crate::cx::DirectReq<'_, D>, crate::cx::TypedOutcome>(cx, conn, &crate::cx::DirectReq(req)).await
}

/// Run one request of `D` under `Planned` using a custom request source `Q` and outcome mode `M`.
pub async fn execute_with<D: Deed, S: Store, Q: crate::cx::ReqSource<D>, M: crate::cx::OutcomeMode<D>>(
    cx: &Cx,
    conn: &mut S,
    req: &Q,
) -> (Stats, Option<Result<M::Ok, M::Err>>) {
    // a request outside its type is refused at the boundary (in `cx::execute`, the entry of every
    // strategy and engine)
    let Some((compiled, plan)) = plan_of::<S>(cx, D::NAME) else {
        return conn.engine_with::<D, Q, M>(cx, req, pgm::Strategy::Planned).await;
    };
    let start = conn.trips();
    let start_prep = conn.prepares();
    let t_req = std::time::Instant::now();
    let mut db_us: u64 = 0;
    let mut st = Stats { concrete: true, ..Default::default() };
    let decides_in = D::In::NAME;
    let ins = req.with_req(Inputs::of);
    let mut answer: Option<Result<M::Ok, M::Err>> = None;
    // a hot key: the locking form from the start (the engine's, its keys locked first)
    if conn.starts_locked(D::NAME, &ins) {
        let (mut st2, a) = conn.engine_with::<D, Q, M>(cx, req, pgm::Strategy::Planned).await;
        st2.hot = true;
        st2.concrete = true;
        st2.trips = conn.trips() - start;
        st2.prepares = conn.prepares() - start_prep;
        st2.rust_us = (t_req.elapsed().as_micros() as u64).saturating_sub(db_us);
        return (st2, a);
    }
    'attempt: for attempt in 0..pgm::MAX_TRIES {
        st.retries = attempt;
        st.reads.clear();
        st.round_stmts.clear();
        if attempt >= 1 {
            // after a conflict: the engine, which takes the landing's locks before reading again (a
            // plain re-read can see the same state while the other landing is still in flight) the
            // conflicts these attempts met travel with the retry: the engine starts its stats with
            // them, so a `lock timeout` already waited out is not waited out a third time
            let prior = st.conflicts.clone();
            let (mut st2, a) = conn.retry_with::<D, Q, M>(cx, req, &prior).await;
            st2.fallback = Some(format!("after {attempt} conflicts: {}", st.conflicts.join(", ")));
            st2.retries += attempt;
            st2.concrete = true;
            st2.trips = conn.trips() - start;
            st2.prepares = conn.prepares() - start_prep;
            st2.rust_us = (t_req.elapsed().as_micros() as u64).saturating_sub(db_us);
            return (st2, a);
        }
        let mut snap = SendCSnap::default();
        if let Err(e) = conn.read_plan(&plan.reads, &ins, &mut snap, &mut st, &mut db_us).await {
            st.fault = Some(e);
            break;
        }
        // the concrete run; each miss fetched and the deed run again
        let mut rounds = 0;
        // the store's misses fetched so far (each later round reads them again, with the plan's, in
        // its own snapshot), and the other keepers' (read again after it)
        let mut fetched: Vec<Miss> = Vec::new();
        let mut others: Vec<(String, Miss)> = Vec::new();
        let r = loop {
            let step = {
                let csnap = Rc::new(snap.to_csnap());
                let t = std::time::Instant::now();
                let r = req.with_req(|r| run_concrete::<D>(r, csnap.clone()));
                pgm::tick(&mut st, "decide", t);
                st.runs += 1;
                // a declared `value` read's rows, read in this trip's own snapshot even where the
                // decision did not read them (or where the plan fetched only their figure): check
                // BEFORE `r.misses.is_empty` so a round satisfied by `plan.reads` still fetches the
                // rows into `_ar` inside one `REPEATABLE READ` snapshot.
                let mut missing_val = Vec::new();
                for (sel, _, _) in cx.value_reads.get(D::NAME).map(|v| v.as_slice()).unwrap_or(&[]) {
                    let mut sel = sel.clone();
                    let f = |e: &mithaq::inspect::Expr| ins.0.iter().find(|(n, _)| *e == mithaq::inspect::Expr::Input(n.to_string())).map(|(_, v)| mithaq::inspect::Expr::Lit(v.clone()));
                    for l in sel.pred.iter_mut().flatten() {
                        l.atom = l.atom.map(&f);
                    }
                    if !csnap.sels.contains_key(&mithaq::inspect::sel_sig(&sel)) {
                        let m = Miss::Sel { sel };
                        if !missing_val.contains(&m) {
                            missing_val.push(m);
                        }
                    }
                }
                if r.misses.is_empty() && missing_val.is_empty() {
                    let mapped_out: Result<Result<M::Ok, M::Err>, String> = r.out.map(|res| match res {
                        Ok(a) => Ok(M::ok(a)),
                        Err(e) => Err(M::err(e)),
                    });
                    Ok(ConcreteRun {
                        out: mapped_out,
                        misses: r.misses,
                        writes: r.writes,
                        locks: r.locks,
                        named: r.named,
                        tape: r.tape,
                        subtape: r.subtape,
                    })
                } else if rounds + 1 > 16 {
                    Err(Err(format!("reads that never resolve: {:?}", r.misses.iter().map(pgm::miss_kind).collect::<Vec<_>>())))
                } else {
                    // every read of this round: the look-ahead over the rows fetched so far (the paths the
                    // concrete run did not take, and those its missing read cut short)
                    let mut misses = r.misses;
                    if !misses.is_empty() {
                        let t = std::time::Instant::now();
                        let (ahead, _, n) = req.with_req(|r| misses_ahead::<D>(r, as_snapshot(&csnap), 64, None));
                        st.runs += n as u64;
                        for m in ahead {
                            // a form of a site the plan fetched is drawn from the site's rows (the concrete
                            // run's `select`, the symbolic run's misses): no read of its own
                            if let Miss::Sel { sel } | Miss::SelDerived { sel } = &m {
                                if csnap.sites.contains_key(sel.site.split('+').next().unwrap_or(&sel.site)) {
                                    continue;
                                }
                            }
                            if !misses.contains(&m) {
                                misses.push(m);
                            }
                        }
                        pgm::tick(&mut st, "ahead", t);
                    }
                    Err(Ok((misses, missing_val)))
                }
            };
            let (misses, missing_val) = match step {
                Ok(r) => break r,
                Err(Err(fault)) => {
                    st.fault = Some(fault);
                    break 'attempt;
                }
                Err(Ok(pair)) => {
                    rounds += 1;
                    pair
                }
            };
            let primary = pgm::primary_arena(&cx.dep);
            let mut ours = Vec::new();
            for m in misses {
                let a = cx.dep.arena_of(pgm::miss_kind(&m));
                if a == primary {
                    ours.push(m);
                    continue;
                }
                if let Err(e) = other_keeper(cx, conn, &a, &m, &mut snap, &mut st).await {
                    st.fault = Some(e);
                    break 'attempt;
                }
                others.push((a, m));
            }
            for m in missing_val {
                if !ours.contains(&m) {
                    ours.push(m);
                }
            }
            if ours.is_empty() {
                continue;
            }
            let again = Some((&plan.reads, &ins, &fetched[..]));
            if let Err(e) = conn.fetch(cx, &ours, again, &mut snap, &mut st, &mut db_us).await {
                st.fault = Some(e);
                break 'attempt;
            }
            if again.is_some() {
                // the store's records rebuilt from this round: the other keepers' read again
                for (a, m) in &others {
                    if let Err(e) = other_keeper(cx, conn, a, m, &mut snap, &mut st).await {
                        st.fault = Some(e);
                        break 'attempt;
                    }
                }
            }
            fetched.extend(ours);
        };
        conn.end_reads().await;
        let out = match r.out {
            Err(panic) => {
                st.fault = Some(panic);
                break;
            }
            Ok(Err(rej)) => {
                st.outcome = format!("refused {}", M::rej_code(&rej));
                answer = Some(Err(rej));
                break;
            }
            Ok(Ok(a)) => a,
        };
        let primary = pgm::primary_arena(&cx.dep);
        if decides_in != primary {
            let read = |kind: &str, key: &[(String, Value)]| {
                let info = kind_info(kind)?;
                snap.recs.get(&(info.name, CSnap::key_vals(info, key))).cloned().flatten().map(|r| r.iter().map(|(f, v)| (f.clone(), v.clone())).collect())
            };
            match pgm::land_fake(cx, decides_in, &r.writes, &read).await {
                Ok(()) => {
                    st.outcome = "ok".into();
                    answer = Some(Ok(out));
                }
                // the keeper's check refused the record: the deed's refusal
                Err(e) => match e.strip_prefix("clause:").and_then(|c| crate::clause_refusal::<D::Rejection>(&cx.guarantees, c)) {
                    Some(rej) => {
                        st.outcome = format!("refused {}", rej.code());
                        answer = Some(Err(M::err(rej)));
                    }
                    None => st.fault = Some(format!("{decides_in}: {e}")),
                },
            }
            break;
        }
        if !r.writes.iter().any(|w| !matches!(w.write, Write::Each { .. })) {
            st.outcome = "ok".into();
            answer = Some(Ok(out));
            break;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        hold_before_landing(D::NAME).await;
        // the landing: the traced path the tape names; its values from the path's program (`prog`),
        // the model built only on a landing's first sight; else the build, from the same request's
        // symbolic run over the same rows the tracer checked: on a path's first use, and on a
        // sample of requests, the path's prediction filled with this request's values against the
        // concrete run; a path whose trace differs lands through the slow path, this request and
        // every later one
        let traced: Result<Traced<S>, String> = {
            let csnap = snap.to_csnap();
            let mut trace_bad: Option<String> = None;
            if let Some((i, paths)) = plan.paths.as_ref().and_then(|ps| ps.by_tape.get(&r.tape).map(|i| (*i, ps))) {
                // (the guard dropped before the else: an `if let`'s temporaries live through its else)
                let bad = plan.trace_bad.lock().unwrap_or_else(|e| e.into_inner()).get(&i).cloned();
                if let Some(why) = bad {
                    trace_bad = Some(why);
                } else if trace_due(&plan, i) {
                    let t0 = std::time::Instant::now();
                    let env = crate::landing::Env { ins: &ins, snap: &csnap, named: &r.named, why: Default::default(), concrete: &r.writes, written: Default::default(), memo: Default::default(), ids: &paths.ids, bodies: &paths.bodies, filled: Default::default(), per_record: Default::default() };
                    crate::landing::LABELS.with(|l| *l.borrow_mut() = plan.labels.clone());
                    st.trace_checked = true;
                    if let Some(d) = trace_differs(&compiled.paths[i], &env, &r.locks, &r.writes) {
                        let line = format!("TRACE DIFFERS {} path {i}: {d}; values: {}", D::NAME, values_text(&ins));
                        eprintln!("{line}");
                        plan.trace_bad.lock().unwrap_or_else(|e| e.into_inner()).insert(i, d.clone());
                        st.trace_diff = Some(line);
                        trace_bad = Some(d);
                    }
                    *st.prof.entry("trace:check").or_default() += t0.elapsed().as_micros() as u64;
                }
            }
            let t = std::time::Instant::now();
            let mut prof: Vec<(&'static str, u64)> = Vec::new();
            let traced: Result<Traced<S>, String> = (|| {
                if let Some(d) = &trace_bad {
                    return Err(format!("the trace of this path differs from a concrete run ({d}): the slow path"));
                }
                let paths = plan.paths.as_ref().ok_or("the trace was cut short")?;
                let i = *paths.by_tape.get(&r.tape).ok_or("a path the trace does not know")?;
                let p = &compiled.paths[i];
                let env = crate::landing::Env { ins: &ins, snap: &csnap, named: &r.named, why: Default::default(), concrete: &r.writes, written: Default::default(), memo: Default::default(), ids: &paths.ids, bodies: &paths.bodies, filled: Default::default(), per_record: Default::default() };
                crate::landing::LABELS.with(|l| *l.borrow_mut() = plan.labels.clone());
                let owed_of = |m: &crate::landing::Model| crate::landing::owed_texts(m, &cx.dep);
                let model = |prof: &mut Vec<(&'static str, u64)>| -> Result<crate::landing::Model, String> {
                    let t0 = std::time::Instant::now();
                    let m = crate::landing::fill_path(p, &env)?;
                    prof.push(("fill:model", t0.elapsed().as_micros() as u64));
                    let sites = |ws: &[W]| ws.iter().filter(|w| !matches!(w.write, Write::Each { .. })).map(|w| w.site.clone()).collect::<Vec<_>>();
                    if sites(&m.2) != sites(&r.writes) {
                        return Err("its writes are per item or per record".to_string());
                    }
                    Ok(m)
                };
                // When the path has dynamic loop/bulk writes (`InsertAll`, `ReplaceAll`, `Each`,
                // or per-item loops) AND the concrete run produced at least one insert/set/delete,
                // route through `group_model` below so 1, 2, ..., N rows all share ONE
                // array-parameterized `unnest(...)` landing function (required for
                // `Connect::no_ddl()` and avoids per-cardinality template bloat).
                let path_has_loop = !plan.loops.is_empty()
                    && matches!(&p.outcome, Outcome::Done { writes } if writes.iter().any(|w| {
                        matches!(
                            w.write,
                            Write::Each { .. } | Write::InsertAll { .. } | Write::ReplaceAll { .. }
                        ) || plan.loops.contains(&w.at)
                    }));
                let has_loop_write = path_has_loop
                    && r.writes.iter().any(|w| {
                        matches!(
                            w.write,
                            Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. }
                        )
                    });
                // the program's slots
                let t0 = std::time::Instant::now();
                let prog = (!has_loop_write).then(|| plan.prog(i, p, &paths.ids, &cx.dep)).flatten();
                crate::prog::ROWS_NS.with(|c| c.set(0));
                let ps = prog.as_ref().and_then(|g| g.run(&env, &r.writes));
                prof.push(("fill:prog", t0.elapsed().as_micros() as u64));
                prof.push(("fill:prog:rows", crate::prog::ROWS_NS.with(|c| c.get()) / 1000));
                if let Some(ps) = ps {
                    let t0 = std::time::Instant::now();
                    let key = (i, ps.key());
                    prof.push(("fill:key", t0.elapsed().as_micros() as u64));
                    let known = plan.ptemplates.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
                    if let Some(Some(tpl)) = &known {
                        let t0 = std::time::Instant::now();
                        let args = S::bind(tpl, &ps, &ps.owed);
                        prof.push(("fill:bind", t0.elapsed().as_micros() as u64));
                        if args.is_some() {
                            return Ok(Traced { model: None, tpl: Some(tpl.clone()), args, prog: true });
                        }
                    }
                    // first sight of this landing: the model, the program checked against it
                    let m = model(&mut prof)?;
                    let slots = crate::landing::collect_slots(&m);
                    let n = slots.vals.len() * 2;
                    let same = slots.vals == ps.values() && slots.key()[..] == key.1[..n] && owed_of(&m) == ps.owed;
                    if same {
                        let tpl = match known {
                            Some(t) if t.as_ref().is_none_or(|t| S::fits(t, &ps)) => t,
                            _ => {
                                let t = S::compile_landing(cx, D::NAME, &m)?;
                                bounded_insert(&mut plan.ptemplates.lock().unwrap_or_else(|e| e.into_inner()), key, t.clone());
                                t
                            }
                        };
                        let args = tpl.as_ref().and_then(|t| S::bind(t, &ps, &ps.owed));
                        return Ok(Traced { model: Some(m), tpl, args, prog: true });
                    }
                    // the program is not the fill here: dropped for this path, for good
                    plan.drop_prog(i);
                }
                // The way: the model, its slots
                let m = model(&mut prof)?;
                // a loop's writes grouped first, as the symbolic run's landing is: one landing for any
                // number of records, compiled once per grouped model
                if let Some(g) = crate::landing::group_model(&m, &plan.loops) {
                    let (gs, _, _) = crate::landing::slots_of(&g, None);
                    let key = crate::landing::model_key(&g, &gs);
                    let known = plan.stemplates.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
                    let tpl = match known {
                        Some(t) if t.as_ref().is_none_or(|t| S::fits(t, &gs)) => Ok(t),
                        _ => S::compile_landing(cx, D::NAME, &g).inspect(|t| {
                            bounded_insert(&mut plan.stemplates.lock().unwrap_or_else(|e| e.into_inner()), key, t.clone());
                        }),
                    };
                    if let Ok(Some(tpl)) = tpl {
                        if let Some(args) = S::bind(&tpl, &gs, &owed_of(&g)) {
                            return Ok(Traced { model: Some(g), tpl: Some(tpl), args: Some(args), prog: false });
                        }
                    }
                }
                let t0 = std::time::Instant::now();
                let slots = crate::landing::collect_slots(&m);
                let key = (i, slots.key());
                prof.push(("fill:key", t0.elapsed().as_micros() as u64));
                let known = plan.templates.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
                let tpl = match known {
                    Some(t) if t.as_ref().is_none_or(|t| S::fits(t, &slots)) => t,
                    _ => {
                        let t = S::compile_landing(cx, D::NAME, &m)?;
                        bounded_insert(&mut plan.templates.lock().unwrap_or_else(|e| e.into_inner()), key, t.clone());
                        t
                    }
                };
                let args = tpl.as_ref().and_then(|t| S::bind(t, &slots, &owed_of(&m)));
                Ok(Traced { model: Some(m), tpl, args, prog: false })
            })();
            for (k, v) in prof {
                *st.prof.entry(k).or_default() += v;
            }
            pgm::tick(&mut st, "fill", t);
            traced
        };
        let t = std::time::Instant::now();
        let symbolic: Option<RealRun<Result<(), &'static str>>> = if traced.is_err() {
            let mut ts = snap.to_send_snapshot();
            let mut real = None;
            let mut held_tried = false;
            let mut before_held: Option<SendSnapshot> = None;
            for _ in 0..8 {
                let outcome = {
                    let sym_snap = ts.to_snapshot();
                    let rr = req.with_req(|r| run_real::<D>(r, sym_snap.clone()));
                    st.runs += 1;
                    if rr.misses.is_empty() {
                        let mapped_out = rr.out.map(|res| match res {
                            Ok(_) => Ok(()),
                            Err(e) => Err(e.code()),
                        });
                        Ok(RealRun {
                            out: mapped_out,
                            asked: rr.asked,
                            answered: rr.answered,
                            misses: rr.misses,
                            locks: rr.locks,
                            writes: rr.writes,
                            tape: rr.tape,
                        })
                    } else {
                        // a selection the plan fetched by its site: those rows, as reads them
                        let mut served = false;
                        for m in &rr.misses {
                            if let Miss::Sel { sel } | Miss::SelDerived { sel } = m {
                                let base = sel.site.split('+').next().unwrap_or(&sel.site);
                                if let Some((rows, _)) = snap.sites.get(base) {
                                    let mut mem = Memory::default();
                                    mem.recs.insert(sel.kind.clone(), rows.iter().map(crate::store::from_send_rec).collect());
                                    ts.sels.insert(sel_sig(sel), mem.select(sel).iter().map(to_send_rec).collect());
                                    served = true;
                                }
                            }
                        }
                        if !served && !held_tried {
                            held_tried = true;
                            let mem = Memory::of_snapshot(&sym_snap);
                            let got: Option<Vec<(String, Vec<crate::store::SendRec>)>> = rr.misses.iter().map(|m| match m {
                                Miss::Sel { sel } | Miss::SelDerived { sel } => mem.select_deep(sel).map(|rows| (sel_sig(sel), rows.iter().map(to_send_rec).collect())),
                                _ => None,
                            }).collect();
                            if let Some(got) = got {
                                before_held = Some(ts.clone());
                                ts.sels.extend(got);
                                served = true;
                            }
                        }
                        Err((served, rr.misses))
                    }
                };
                match outcome {
                    Ok(rr) => {
                        if let Some(b) = before_held.take() {
                            if !(matches!(&rr.out, Ok(Ok(_))) && writes_text(&rr.writes) == writes_text(&r.writes)) {
                                ts = b;
                                continue;
                            }
                            *st.prof.entry("symbolic:held").or_default() += 1;
                        }
                        real = Some(rr);
                        break;
                    }
                    Err((true, _)) => continue,
                    Err((false, misses)) => {
                        // what the plan did not fetch as reads it (its figures only, a selection by
                        // another signature): the statements, one more round
                        if !conn.fetch_symbolic(cx, D::NAME, &misses, &mut ts).await {
                            break;
                        }
                    }
                }
            }
            real
        } else {
            None
        };
        // the model's parts, where the landing is built here (no compiled landing): the trace's, or
        // the symbolic run's
        let model: Option<(&Vec<Asked>, &Vec<LockRef>, &Vec<W>)> = match (&traced, &symbolic) {
            (Ok(tr), _) => tr.model.as_ref().map(|m| (&m.0, &m.1, &m.2)),
            (Err(why), Some(real)) => {
                st.fallback = Some(why.clone());
                Some((&real.asked, &real.locks, &real.writes))
            }
            (Err(_), None) => {
                // reads the symbolic run names otherwise: the engine, for this request
                let (mut st2, a) = conn.engine_with::<D, Q, M>(cx, req, pgm::Strategy::Planned).await;
                st2.fallback = Some(format!("the engine ({})", traced.err().unwrap_or_default()));
                st2.concrete = true;
                st2.runs += st.runs;
                st2.trips = conn.trips() - start;
                st2.prepares = conn.prepares() - start_prep;
                st2.rust_us = (t_req.elapsed().as_micros() as u64).saturating_sub(db_us);
                return (st2, a);
            }
        };
        if let Some(real) = &symbolic {
            let c_out = format!("ok {}", writes_text(&r.writes));
            let r_out = match &real.out {
                Ok(Ok(())) => format!("ok {}", writes_text(&real.writes)),
                Ok(Err(code)) => format!("refused {code}"),
                Err(p) => format!("fault {p}"),
            };
            if c_out != r_out {
                st.mismatch = Some(format!("concrete: {c_out}\n  symbolic: {r_out}"));
            }
        }
        // the compiled landing, its values bound; else the landing built for this request
        let mut bound_fn = match &traced {
            Ok(Traced { tpl: Some(tpl), args: Some(args), .. }) => Some((args.clone(), tpl.clone())),
            _ => None,
        };
        st.filled = matches!(&traced, Ok(Traced { prog: false, .. }));
        // a path the trace's fill does not give: the symbolic run's model, its landing compiled
        // once per model with stand-in values (its structure and its values' order)
        if let (Err(_), Some(real), None) = (&traced, &symbolic, &bound_fn) {
            let t0 = std::time::Instant::now();
            let plain: crate::landing::Model = (real.asked.clone(), real.locks.clone(), real.writes.clone());
            crate::landing::LABELS.with(|l| *l.borrow_mut() = plan.labels.clone());
            // the loops' writes grouped first (one landing for any number of records); the model as
            // it is where the grouped one has no compiled landing
            let grouped = crate::landing::group_model(&plain, &plan.loops);
            for m in grouped.iter().chain(std::iter::once(&plain)) {
            let (slots, _, _) = crate::landing::slots_of(m, None);
            let key = crate::landing::model_key(m, &slots);
            let known = plan.stemplates.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
            let tpl = match known {
                Some(t) if t.as_ref().is_none_or(|t| S::fits(t, &slots)) => Ok(t),
                _ => S::compile_landing(cx, D::NAME, m).inspect(|t| {
                    bounded_insert(&mut plan.stemplates.lock().unwrap_or_else(|e| e.into_inner()), key, t.clone());
                }),
            };
            if let Ok(Some(tpl)) = tpl {
                if let Some(args) = S::bind(&tpl, &slots, &crate::landing::owed_texts(m, &cx.dep)) {
                    st.symbolic = st.fallback.take();
                    bound_fn = Some((args, tpl));
                    if grouped.as_ref().is_some_and(|g| std::ptr::eq(g, m)) {
                        st.symbolic = st.symbolic.take().map(|s| format!("{s}; its loops grouped"));
                    }
                    break;
                }
            }
            }
            *st.prof.entry("symbolic:compiled").or_default() += t0.elapsed().as_micros() as u64;
        }
        let (f, sql_text, owed) = match bound_fn {
            Some((f, tpl)) => {
                let (rechecks, text, owed) = S::landing_info(&tpl);
                st.rechecks = rechecks;
                (Some(f), text, owed)
            }
            None => {
                if traced.is_ok() {
                    st.fallback = Some("no compiled landing for its values' shape: built for this request".into());
                }
                let Some((asked, claims, writes)) = model else {
                    st.fault = Some("a landing with neither a compiled form nor a model (a defect)".into());
                    break;
                };
                let grouped_fallback = if plan.loops.is_empty() {
                    None
                } else {
                    crate::landing::group_model(
                        &(asked.clone(), claims.clone(), writes.clone()),
                        &plan.loops,
                    )
                };
                let built = match grouped_fallback
                    .as_ref()
                    .and_then(|g| S::build_landing(cx, D::NAME, (&g.0, &g.1, &g.2)).ok())
                {
                    Some(b) => b,
                    None => match S::build_landing(cx, D::NAME, (asked, claims, writes)) {
                        Ok(b) => b,
                        Err(e) => {
                            st.fault = Some(e);
                            break;
                        }
                    },
                };
                st.rechecks = built.rechecks;
                (built.call, built.text, built.owed)
            }
        };
        pgm::tick(&mut st, "landing", t);
        st.owed = owed;
        st.landing = Some(sql_text.clone());
        let t_db = std::time::Instant::now();
        let landed = match &f {
            None => Ok(()),
            Some(f) => {
                st.landing_fn = Some(S::shown(f));
                // a keyed request's answer, stored in the landing's transaction
                if let Some(k) = conn.key().cloned() {
                    conn.carry_answer(M::row_of_with(req, &k, &out));
                }
                conn.land(f).await
            }
        };
        db_us += t_db.elapsed().as_micros() as u64;
        match landed {
            Ok(()) => {
                st.outcome = if owed == 0 { "ok".into() } else { "pending".into() };
                answer = Some(Ok(out));
                break;
            }
            Err(e) => {
                if e.retry {
                    // a lock wait ended by its deadline twice: named, not retried
                    if e.conflict == "lock timeout" && st.conflicts.iter().any(|c| c == "lock timeout") {
                        st.conflicts.push(e.conflict);
                        let msg = format!("lockTimeout: a lock wait ended by its deadline twice ({})", e.text);
                        st.fault_detail = Some(match e.detail {
                            Some(mut d) => {
                                d.kind = crate::app::FaultKind::Capacity;
                                d.message = msg.clone();
                                d
                            }
                            None => crate::app::FaultDetail {
                                kind: crate::app::FaultKind::Capacity,
                                sqlstate: Some("55P03".into()),
                                constraint: None,
                                during_commit: true,
                                message: msg.clone(),
                            },
                        });
                        st.fault = Some(msg);
                        break;
                    }
                    st.conflicts.push(e.conflict);
                    continue;
                }
                if let Some(c) = &e.clause {
                    match crate::clause_refusal::<D::Rejection>(&cx.guarantees, c) {
                        Some(rej) => {
                            st.outcome = format!("refused {c} (clause)");
                            answer = Some(Err(M::err(rej)));
                        }
                        None if D::Rejection::VARIANTS.contains(&c.as_str()) => {
                            st.conflicts.push(format!("clause:{c}"));
                            continue;
                        }
                        None => st.fault = Some(format!("the clause refused with {c}, which the deed lacks")),
                    }
                    break;
                }
                let msg = format!("landing: {}", e.text);
                if let Some(mut d) = e.detail {
                    d.message = msg.clone();
                    st.fault_detail = Some(d);
                }
                st.fault = Some(msg);
                break;
            }
        }
    }
    if st.outcome.is_empty() && st.fault.is_none() {
        st.fault = Some(format!("gave up after {} tries", pgm::MAX_TRIES));
    }
    st.trips = conn.trips() - start;
    st.prepares = conn.prepares() - start_prep;
    st.rust_us = (t_req.elapsed().as_micros() as u64).saturating_sub(db_us);
    (st, answer)
}

fn trace_due<S: Store>(plan: &Plan<S>, i: usize) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static FIRST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let n = *N.get_or_init(|| std::env::var("MITHAQ_TRACE_SAMPLE").ok().and_then(|v| v.parse().ok()).unwrap_or(1000));
    let first = *FIRST.get_or_init(|| std::env::var("MITHAQ_TRACE_FIRST").as_deref() != Ok("0"));
    let new = plan.trace_seen.lock().unwrap_or_else(|e| e.into_inner()).insert(i);
    let k = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
    (first && new) || (n > 0 && k % n == 0)
}

fn values_text(ins: &Inputs) -> String {
    let mut v: Vec<String> = ins.0.iter().map(|(k, x)| format!("{k}={x:?}")).collect();
    v.sort();
    v.join(", ")
}

/// Where the path's prediction, filled with this request's values, differs from the concrete run: a
/// question it answers otherwise over the records it names (the reads), the writes, or the claims.
/// `None`: they agree (or the path cannot be filled: its landing is built otherwise, so nothing
/// rests on the prediction).
fn trace_differs(p: &PathModel, env: &crate::landing::Env, claims: &[LockRef], writes: &[W]) -> Option<String> {
    let Ok((m, origin)) = crate::landing::fill_path_o(p, env) else { return None };
    // a question asked per record or item is answered as its record is: not the trace's
    for (f, o) in m.0.iter().zip(&origin) {
        let Some(a) = o.map(|i| &p.asked[i]) else { continue };
        if let Some(x) = f.atom.eval() {
            if x != a.answer {
                return Some(format!("the question at {} answers {x}, the trace says {}", a.at, a.answer));
            }
        }
    }
    let (want, got) = (writes_text(&m.2), writes_text(writes));
    if want != got {
        return Some(format!("writes: the trace {want}; the concrete run {got}"));
    }
    // the claims sent before the reads (the concrete run records no reads: a read the trace names
    // wrongly shows in a question above, filled over the records it names)
    let claim = |c: &LockRef| {
        let mut ks: Vec<String> = c.key.iter().map(|(f, e)| format!("{f}={:?}", e.val())).collect();
        ks.sort();
        format!("{} {} [{}]", if c.shared { "shared" } else { "exclusive" }, c.kind, ks.join(","))
    };
    let (mut want, mut got): (Vec<String>, Vec<String>) = (m.1.iter().map(claim).collect(), claims.iter().map(claim).collect());
    want.sort();
    got.sort();
    if want != got {
        return Some(format!("claims: the trace {}; the concrete run {}", want.join("; "), got.join("; ")));
    }
    // the answer: the trace records only the reads an answer field comes from, not the field, so no
    // field is compared; the path's outcome is the concrete run's (found by its tape)
    None
}

struct Traced<S: Store> {
    model: Option<crate::landing::Model>,
    tpl: Option<Arc<S::Landing>>,
    args: Option<S::Call>,
    /// Its values are the path's program's (else the fill's model's).
    prog: bool,
}



impl<S: Store> Plan<S> {
    /// The program of path `i`, compiled on its first request.
    pub(crate) fn prog(&self, i: usize, p: &PathModel, ids: &HashMap<usize, u32>, dep: &mithaq_planner::Deployment) -> Option<Arc<crate::prog::Prog>> {
        if let Some(g) = self.progs.lock().unwrap_or_else(|e| e.into_inner()).get(&i) {
            return g.clone();
        }
        let g = match crate::prog::Prog::compile(p, ids, dep) {
            Ok(g) => Some(Arc::new(g)),
            Err(_) => None,
        };
        self.progs.lock().unwrap_or_else(|e| e.into_inner()).insert(i, g.clone());
        g
    }

    pub(crate) fn drop_prog(&self, i: usize) {
        self.progs.lock().unwrap_or_else(|e| e.into_inner()).insert(i, None);
    }
}
