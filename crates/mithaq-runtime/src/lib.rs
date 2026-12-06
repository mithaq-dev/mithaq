//! The store-independent runtime of Mithaq: in-memory execution for fast unit tests and the
//! [`store::Store`] trait implemented by database adapters such as `mithaq-pg`.
//!
//! # Fast in-memory tests
//!
//! Every store declared with [`mithaq::store`] and [`mithaq::app!`] gains
//! [`InMemoryStore::in_memory`] (seeded with [`MemoryApp::with`] + [`Seed`] or [`MemoryApp::put`]):
//!
//! ```no_run
//! use mithaq::prelude::*;
//! use mithaq_runtime::{InMemoryStore as _, Seed};
//!
//! #[store(keeper = postgres)]
//! pub struct Shop;
//!
//! #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
//! pub struct CouponId(pub i64);
//!
//! #[kind(in = Shop, stored_as = "coupons")]
//! #[derive(Debug, Clone, PartialEq, Eq)]
//! pub struct Coupon {
//!     #[key]
//!     pub id: CouponId,
//!     pub cap: i64,
//!     pub used: i64,
//! }
//!
//! #[derive(Debug, PartialEq, Eq, Rejection)]
//! pub enum Refuse { NoCoupon, CouponSpent }
//!
//! #[derive(Request)]
//! pub struct UseCoupon { pub coupon: CouponId }
//!
//! #[deed]
//! pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
//!     let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
//!     world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
//!     world.update(c, |c| c.used += 1);
//!     Ok(())
//! }
//!
//! app! { pub Shop { kinds: [Coupon], deeds: [use_coupon] } }
//!
//! # async fn demo() {
//! let app = Shop::in_memory().with(
//!     Seed::new().put(Coupon { id: CouponId(7), cap: 1, used: 0 }),
//! );
//! assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await.unwrap(), Ok(()));
//! assert_eq!(
//!     app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await.unwrap(),
//!     Err(Refuse::CouponSpent),
//! );
//! # }
//! ```
//!
//! [`MemoryApp`] executes the exact same decision and commit-validation logic as Postgres, with
//! zero database setup. For concurrent/forced-order tests against real Postgres, use
//! `mithaq-pg`.

use mithaq::*; use mithaq::inspect::*;
use mithaq_planner::*;
use std::collections::BTreeMap;
use std::rc::Rc;

/// How the in-memory runner shows a landing in the deployment's store's language (set by that
/// store's adapter; none: not shown).
pub type RenderLanding = fn(&Ctx, &str, &str, &[Asked], &[LockRef], &[W]) -> String;
pub static RENDER_LANDING: std::sync::OnceLock<RenderLanding> = std::sync::OnceLock::new();

/// The records every in-memory keeper holds, by kind; and the owed work recorded.
#[derive(Default, Clone)]
pub struct Memory {
    pub recs: BTreeMap<String, Vec<RecVals>>,
    pub owed: Vec<String>,
    /// Messages sent to outside readers after a landing (`#[message]` kinds).
    pub sent: Vec<String>,
}

pub fn rec(pairs: &[(&str, Value)]) -> RecVals {
    Rc::new(pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
}

pub fn key_of(kind: &str, r: &RecVals) -> Vec<(String, Value)> {
    kind_info(kind).map(|i| i.key.iter().map(|k| (k.to_string(), r.get(*k).cloned().unwrap_or(Value::Null))).collect()).unwrap_or_default()
}

/// Does the record satisfy the selection's predicate?
pub fn accepts(sel: &SelRef, r: &RecVals) -> bool {
    let d = sel.depth;
    let sub = |e: &Expr| -> Option<Expr> {
        match e {
            Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == d => Some(Expr::Lit(r.get(field).cloned().unwrap_or(Value::Null))),
            _ => None,
        }
    };
    sel.pred.iter().any(|alt| alt.iter().all(|l| l.atom.map(&sub).eval() == Some(l.answer)))
}

impl Memory {
    /// `accepts`, where the predicate may also read a record named by a field of this one
    /// (`world.follow(User::by_key(&e.guest_id)).standing`): that record's field, as held.
    pub fn accepts_joined(&self, sel: &SelRef, r: &RecVals) -> bool {
        let d = sel.depth;
        let elem = |e: &Expr| -> Option<Expr> {
            match e {
                Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == d => Some(Expr::Lit(r.get(field).cloned().unwrap_or(Value::Null))),
                _ => None,
            }
        };
        let joined = |e: &Expr| -> Option<Expr> {
            match e {
                Expr::Field { src: Src::Rec { kind, key }, field, val: None } => {
                    let k: Option<Vec<(String, Value)>> = key.iter().map(|(c, x)| x.val().map(|v| (c.clone(), v))).collect();
                    let found = self.find(kind, &k?);
                    Some(Expr::Lit(found.and_then(|f| f.get(field).cloned()).unwrap_or(Value::Null)))
                }
                _ => None,
            }
        };
        sel.pred.iter().any(|alt| alt.iter().all(|l| l.atom.map(&elem).map(&joined).eval() == Some(l.answer)))
    }

    /// `select` where the predicate reads through its record to others held here (a record of
    /// another selection picked by it, a record keyed by that one's fields, a figure): each read
    /// from the records held. `None` where a read cannot be answered from them.
    pub fn select_deep(&self, sel: &SelRef) -> Option<Vec<RecVals>> {
        if sel.within.is_some() {
            return None;
        }
        let mut rows = Vec::new();
        for r in self.recs.get(&sel.kind).into_iter().flatten() {
            if self.accepts_deep(sel, r)? {
                rows.push(r.clone());
            }
        }
        for (f, desc) in sel.order.iter().rev() {
            rows.sort_by(|a, b| {
                let o = match (a.get(f), b.get(f)) {
                    (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
                    (x, y) => format!("{x:?}").cmp(&format!("{y:?}")),
                };
                if *desc { o.reverse() } else { o }
            });
        }
        if let Some(l) = &sel.limit {
            let n = self.resolve(l)?.val()?.as_int()?;
            rows.truncate(n.max(0) as usize);
        }
        Some(rows)
    }

    fn accepts_deep(&self, sel: &SelRef, r: &RecVals) -> Option<bool> {
        let d = sel.depth;
        for alt in &sel.pred {
            let mut all = true;
            for l in alt {
                let a = fast::map_atom(&l.atom, &mut |e| match e {
                    Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == d => Some(Expr::Lit(r.get(field).cloned().unwrap_or(Value::Null))),
                    _ => None,
                });
                let a = match &a {
                    Atom::NonEmpty(s) => Atom::Truth(Expr::Lit(Value::Bool(!self.select_deep(s)?.is_empty()))),
                    Atom::Exists { kind, key } => {
                        let k: Option<Vec<(String, Value)>> = key.iter().map(|(c, x)| self.resolve(x)?.val().map(|v| (c.clone(), v))).collect();
                        Atom::Truth(Expr::Lit(Value::Bool(self.find(kind, &k?).is_some())))
                    }
                    other => {
                        let bad = std::cell::Cell::new(false);
                        let out = fast::map_atom(other, &mut |x| match x {
                            Expr::Field { .. } | Expr::Agg { .. } if x.val().is_none() => match self.resolve(x) {
                                Some(v) => Some(v),
                                None => {
                                    bad.set(true);
                                    Some(x.clone())
                                }
                            },
                            _ => None,
                        });
                        if bad.get() {
                            return None;
                        }
                        out
                    }
                };
                if a.eval()? != l.answer {
                    all = false;
                    break;
                }
            }
            if all {
                return Some(true);
            }
        }
        Some(false)
    }

    /// A read named by an expression, as the records held answer it.
    fn resolve(&self, e: &Expr) -> Option<Expr> {
        if let Some(v) = e.val() {
            return Some(Expr::Lit(v));
        }
        let v = match e {
            Expr::Field { src: Src::Rec { kind, key }, field, .. } => {
                let k: Option<Vec<(String, Value)>> = key.iter().map(|(c, x)| self.resolve(x)?.val().map(|v| (c.clone(), v))).collect();
                self.find(kind, &k?).and_then(|r| r.get(field).cloned()).unwrap_or(Value::Null)
            }
            Expr::Field { src: Src::Aggregate { sel, order }, field, .. } => {
                let rows = self.select_deep(sel)?;
                crate::landing::picked(&sel.kind, &rows, order).and_then(|r| r.get(field).cloned()).unwrap_or(Value::Null)
            }
            Expr::Agg { sel, op: AggOp::Count, .. } => Value::Int(self.select_deep(sel)?.len() as i64),
            Expr::Bin { op, l, r } => Expr::Bin { op: *op, l: Box::new(self.resolve(l)?), r: Box::new(self.resolve(r)?) }.val()?,
            Expr::Call { args, f: Some(g), .. } => {
                let vs: Option<Vec<Value>> = args.iter().map(|a| self.resolve(a)?.val()).collect();
                (g.0)(&vs?)
            }
            _ => return None,
        };
        Some(Expr::Lit(v))
    }

    /// The records a symbolic run's snapshot holds, by kind (each once, by its key).
    pub fn of_snapshot(snap: &Snapshot) -> Memory {
        let mut m = Memory::default();
        let mut seen: std::collections::HashSet<(String, String)> = Default::default();
        let mut put = |m: &mut Memory, kind: &str, r: &RecVals| {
            if seen.insert((kind.to_string(), format!("{:?}", key_of(kind, r)))) {
                m.put(kind, r.clone());
            }
        };
        for ((kind, _), r) in &snap.recs {
            if let Some(r) = r {
                put(&mut m, kind, r);
            }
        }
        for (sig, rows) in &snap.sels {
            let kind = sig.split('|').next().unwrap_or_default();
            for r in rows {
                put(&mut m, kind, r);
            }
        }
        m
    }

    pub fn put(&mut self, kind: &str, r: RecVals) {
        self.recs.entry(kind.into()).or_default().push(r);
    }

    pub fn find(&self, kind: &str, key: &[(String, Value)]) -> Option<RecVals> {
        self.recs.get(kind)?.iter().find(|r| key_of(kind, r) == key).cloned()
    }

    pub fn select(&self, sel: &SelRef) -> Vec<RecVals> {
        // a selection within a limited one draws from that one's records only
        let from: Vec<RecVals> = match &sel.within {
            Some(w) => self.select(w),
            None => self.recs.get(&sel.kind).into_iter().flatten().cloned().collect(),
        };
        let mut rows: Vec<RecVals> = from.into_iter().filter(|r| self.accepts_joined(sel, r)).collect();
        for (f, desc) in sel.order.iter().rev() {
            rows.sort_by(|a, b| {
                let o = match (a.get(f), b.get(f)) {
                    (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
                    (x, y) => format!("{x:?}").cmp(&format!("{y:?}")),
                };
                if *desc { o.reverse() } else { o }
            });
        }
        if let Some(n) = sel.limit.as_ref().and_then(|l| l.val()).and_then(|v| v.as_int()) {
            rows.truncate(n.max(0) as usize);
        }
        rows
    }

    /// Fetch what a run missed into the snapshot.
    pub fn fetch(&self, snap: &mut Snapshot, misses: &[Miss]) {
        for m in misses {
            match m {
                Miss::Rec { kind, key } => {
                    snap.recs.insert((kind.clone(), trace_key(key)), self.find(kind, key));
                }
                Miss::SelDerived { sel } if sel.all_lits().iter().any(|l| matches!(l.atom, Atom::NonEmpty(_) | Atom::Exists { .. })) => {}
                Miss::Sel { sel } | Miss::SelDerived { sel } => {
                    let rows = self.select(sel);
                    for r in &rows {
                        snap.recs.insert((sel.kind.clone(), trace_key(&key_of(&sel.kind, r))), Some(r.clone()));
                    }
                    snap.sels.insert(sel_sig(sel), rows);
                }
                _ => {}
            }
        }
    }

    /// Apply one write, as its keeper does; `Err` when it cannot be applied as written.
    pub fn apply(&mut self, w: &Write) -> Result<(), String> {
        let val = |e: &Expr, old: Option<&Value>| e.map(&|x| if *x == Expr::Old { Some(Expr::Lit(old.cloned().unwrap_or(Value::Null))) } else { None }).val().ok_or(format!("a value unknown at the landing: {e:?}"));
        match w {
            Write::Insert { kind, fields, same, on } => {
                let mut r = std::collections::HashMap::new();
                for (f, e) in fields {
                    r.insert(f.clone(), val(e, None)?);
                }
                let r: RecVals = Rc::new(r);
                // the same on a declared unique key: nothing where one holds its values
                if *same && on.iter().any(|f| f == mithaq::inspect::UNIQUE_KEY) {
                    return Err(format!("insert_or_nothing of {kind}: the in-memory store declares no unique key"));
                }
                if *same && !on.is_empty() && self.recs.get(kind).is_some_and(|l| l.iter().any(|x| on.iter().all(|f| x.get(f) == r.get(f)))) {
                    return Ok(());
                }
                match self.find(kind, &key_of(kind, &r)) {
                    Some(old) if *same && *old == *r => Ok(()),
                    Some(_) => Err(format!("insert of {kind} over a present key")),
                    None => {
                        self.put(kind, r);
                        Ok(())
                    }
                }
            }
            Write::Set { kind, key, sets, if_absent } => {
                let key: Vec<(String, Value)> = key.iter().map(|(c, e)| Ok((c.clone(), val(e, None)?))).collect::<Result<_, String>>()?;
                let list = self.recs.entry(kind.clone()).or_default();
                match list.iter_mut().find(|r| key_of(kind, r) == key) {
                    Some(r) => {
                        let mut m = (**r).clone();
                        for (f, e) in sets {
                            let v = val(e, r.get(f))?;
                            m.insert(f.clone(), v);
                        }
                        *r = Rc::new(m);
                        Ok(())
                    }
                    None => match if_absent {
                        Some(rec) => self.apply(&Write::Insert { kind: kind.clone(), fields: rec.clone(), same: false, on: vec![] }),
                        None => Err(format!("set of an absent {kind}")),
                    },
                }
            }
            Write::Delete { kind, key, if_present } => {
                let key: Vec<(String, Value)> = key.iter().map(|(c, e)| Ok((c.clone(), val(e, None)?))).collect::<Result<_, String>>()?;
                let list = self.recs.entry(kind.clone()).or_default();
                let n = list.len();
                list.retain(|r| key_of(kind, r) != key);
                if n == list.len() && !if_present { Err(format!("delete of an absent {kind}")) } else { Ok(()) }
            }
            Write::DeleteWhere { sel } => {
                let gone = self.select(sel);
                self.recs.entry(sel.kind.clone()).or_default().retain(|r| !gone.contains(r));
                Ok(())
            }
            // a take: the first record of the pool with room (the store's pick)
            Write::Take { kind, among, used, share, refuses, taken, fields, part } => {
                let among: Vec<(String, Value)> = among.iter().map(|(c, e)| Ok((c.clone(), val(e, None)?))).collect::<Result<_, String>>()?;
                let list = self.recs.entry(kind.clone()).or_default();
                let room = |r: &RecVals| among.iter().all(|(c, v)| r.get(c) == Some(v)) && matches!((r.get(used), r.get(share)), (Some(Value::Int(u)), Some(Value::Int(s))) if u < s);
                let Some(r) = list.iter_mut().find(|r| room(r)) else { return Err(format!("clause:{refuses}")) };
                let mut m = (**r).clone();
                if let Some(Value::Int(u)) = m.get(used).cloned() {
                    m.insert(used.clone(), Value::Int(u + 1));
                }
                let mut t = std::collections::HashMap::new();
                for (f, e) in fields {
                    t.insert(f.clone(), val(e, None)?);
                }
                for (tf, pf) in part {
                    t.insert(tf.clone(), m.get(pf).cloned().unwrap_or(Value::Null));
                }
                *r = Rc::new(m);
                self.put(taken, Rc::new(t));
                Ok(())
            }
            Write::Message { kind, fields } => {
                let vals: Result<Vec<String>, String> = fields.iter().map(|(f, e)| Ok(format!("{f}={:?}", val(e, None)?))).collect();
                self.sent.push(format!("{kind}({})", vals?.join(", ")));
                Ok(())
            }
            other => Err(format!("{} at request time", other.op())),
        }
    }
}

pub(crate) fn trace_key(k: &[(String, Value)]) -> String {
    format!("{k:?}")
}

/// A request decided over the records: its run, ready to land.
pub struct Decided<T> {
    pub run: RealRun<T>,
}

/// Decide: run the deed, fetching what it misses, until it misses nothing.
pub fn decide<D: Deed>(mem: &Memory, req: &D::Req) -> Decided<Result<D::Answer, D::Rejection>> {
    let mut snap = Snapshot::default();
    for _ in 0..32 {
        let r = run_real::<D>(req, snap.clone());
        if r.misses.is_empty() {
            return Decided { run: r };
        }
        mem.fetch(&mut snap, &r.misses);
    }
    Decided { run: run_real::<D>(req, snap) }
}

pub struct Ctx<'a> {
    pub dep: &'a Deployment,
    pub ix: &'a Index,
    pub guarantees: &'a [(Guarantee, Vec<Vec<Lit>>, u32)],
}

/// Land a decided request: validate, apply, test the clauses, record the owed work. A conflict
/// decides again, up to 8 times.
pub fn land<D: Deed>(ctx: &Ctx, mem: &mut Memory, req: &D::Req, mut d: Decided<Result<D::Answer, D::Rejection>>) -> (RunAnswer<D::Answer, D::Rejection>, usize, String) {
    let decides_in = D::In::NAME;
    for retry in 0..8 {
        let r = d.run;
        let out = match r.out {
            Err(msg) => return (RunAnswer::Fault(msg), retry, String::new()),
            Ok(Err(rej)) => return (RunAnswer::Refused(rej), retry, String::new()),
            Ok(Ok(a)) => a,
        };
        let again = decide::<D>(mem, req);
        // a question under an accepted gap may have changed: it is not validated
        let changed = r.asked.iter().filter(|a| (!a.real || a.label.is_some()) && !anomaly_for(D::all_anomalies(), a).is_some_and(|(_, k)| k.is_empty())).any(|a| !again.run.asked.iter().any(|b| b.atom == a.atom && b.answer == a.answer));
        let same_writes = format!("{:?}", again.run.writes.iter().map(|w| &w.write).collect::<Vec<_>>()) == format!("{:?}", r.writes.iter().map(|w| &w.write).collect::<Vec<_>>());
        if changed || !same_writes {
            d = again;
            continue;
        }
        let shown = RENDER_LANDING.get().map(|f| f(ctx, D::NAME, decides_in, &r.asked, &r.locks, &r.writes)).unwrap_or_default();
        let mut next = mem.clone();
        let mut owed = Vec::new();
        let mut mark = None;
        for w in &r.writes {
            match &w.step {
                Step::Outbox { endings, .. } => {
                    owed.push(format!("{} of {} {:?} at {} (ends: {})", w.write.op(), w.write.kind(), keys(&w.write), w.at, endings.iter().map(|e| e.deed.clone()).collect::<Vec<_>>().join(", ")));
                }
                _ => {
                    if w.mark_of.is_some() {
                        mark = Some((w.write.kind().to_string(), keys(&w.write)));
                    }
                    // `insert_or_nothing`: the store's unique key, as the deployment declares it
                    let resolved = match &w.write {
                        Write::Insert { kind, fields, same: true, on } if on.iter().any(|f| f == mithaq::inspect::UNIQUE_KEY) => ctx.ix.unique_key(kind).map(|on| Write::Insert { kind: kind.clone(), fields: fields.clone(), same: true, on }),
                        _ => None,
                    };
                    if let Err(e) = next.apply(resolved.as_ref().unwrap_or(&w.write)) {
                        // a pool's take with no part with room: the deed's refusal, as a store
                        // raises it
                        if let Some(rej) = e.strip_prefix("clause:").and_then(D::Rejection::from_code) {
                            return (RunAnswer::Refused(rej), retry, shown);
                        }
                        return (RunAnswer::Fault(format!("unappliable at {}: {e} (a defect)", w.at)), retry, shown);
                    }
                }
            }
        }
        // The guarantees' clauses, after the message: every record of the kind they are on.
        for (g, _, _) in ctx.guarantees {
            if !ctx.dep.keeper(g.on.arena).is_some_and(|k| k.offer.realizes.contains_key(&Need::ConditionalLanding)) {
                continue;
            }
            for rv in next.recs.get(g.on.name).cloned().unwrap_or_default() {
                let key: Vec<(String, Expr)> = key_of(g.on.name, &rv).into_iter().map(|(c, v)| (c, Expr::Lit(v))).collect();
                let rr = RecRef { src: Src::Rec { kind: g.on.name.into(), key }, vals: Some(rv.clone()), over: None };
                let mut snap = Snapshot::default();
                let mut holds = None;
                for _ in 0..8 {
                    let c = check_constraint(g, rr.clone(), snap.clone());
                    if c.misses.is_empty() {
                        holds = c.out.ok().and_then(|x| x.ok());
                        break;
                    }
                    next.fetch(&mut snap, &c.misses);
                }
                if holds == Some(false) {
                    return match D::Rejection::of_constraint(g.name).or_else(|| D::Rejection::from_code(g.refuses)) {
                        Some(rej) => (RunAnswer::Refused(rej), retry, shown),
                        None => (RunAnswer::Fault(format!("the clause {} ({}) refused the landing, and the deed has no refusal {}: a defect", g.name, g.at, g.refuses)), retry, shown),
                    };
                }
            }
        }
        next.owed.extend(owed.iter().cloned());
        *mem = next;
        return match mark {
            Some((kind, key)) if !owed.is_empty() => (RunAnswer::Pending(out, Mark { kind, key, outbox: owed }), retry, shown),
            _ => (RunAnswer::Done(out), retry, shown),
        };
    }
    (RunAnswer::Fault("gave up after 8 conflicts".into()), 8, String::new())
}

fn keys(w: &Write) -> Vec<String> {
    let k: Vec<(String, Expr)> = match w {
        Write::Insert { kind, fields, .. } => kind_info(kind).map(|i| i.key.iter().filter_map(|k| fields.iter().find(|(f, _)| f == k).cloned()).collect()).unwrap_or_default(),
        Write::Set { key, .. } | Write::Delete { key, .. } => key.clone(),
        _ => vec![],
    };
    k.iter().map(|(c, e)| format!("{c}={}", e.val().map(|v| format!("{v:?}")).unwrap_or("?".into()))).collect()
}

/// Decide and land at once.
pub fn execute<D: Deed>(ctx: &Ctx, mem: &mut Memory, req: &D::Req) -> (RunAnswer<D::Answer, D::Rejection>, usize, String) {
    // the boundary check of `cx::execute`, for the in-memory runner too
    if let Some(why) = mithaq::inspect::RawRequest::outside_type(req) {
        return (RunAnswer::OutsideType(why), 0, String::new());
    }
    let d = decide::<D>(mem, req);
    land::<D>(ctx, mem, req, d)
}

pub mod app;
pub mod cx;
pub mod fast;
pub mod landing;
pub mod observe;
pub mod outside;
pub mod fakes;
pub mod keyed;
pub mod prog;
pub mod relay;
pub mod store;

pub use app::{prelude, Fault, InMemoryStore, MemoryApp, Seed};

/// The refusal a landing's clause answers: the variant the deed's `#[refuses(G)]` names for a
/// guarantee raising `code` (built from the trait, never from the code's text); else a pool's take,
/// whose code is a value of the deed's own refusals. A take's code and a guarantee's can be the
/// same text, so a guarantee the deed does not name falls through to the take.
pub fn clause_refusal<R: mithaq::Rejection>(guarantees: &[(mithaq::inspect::Guarantee, Vec<Vec<mithaq::inspect::Lit>>, u32)], code: &str) -> Option<R> {
    guarantees.iter().map(|(g, _, _)| g).filter(|g| g.refuses == code).find_map(|g| R::of_constraint(g.name)).or_else(|| R::from_code(code))
}
