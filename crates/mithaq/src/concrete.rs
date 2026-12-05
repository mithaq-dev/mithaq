//! The concrete domain: a deed run at request time on plain values.
//!
//! The same compiled deed the tracer runs on stand-ins runs here on the request's values: every
//! value is a literal (`Expr::Lit`, never a tree: arithmetic is done as it is written), every
//! question is answered at once from the values, and of the question only its answer is kept, in

#![allow(missing_docs)]
//! order (the tape, which picks the path the trace knows). Reads are served from the records the read
//! plan fetched (`CSnap`): a record by its key's values, a selection by the site that reads it (the
//! plan fetched that site's one instance) or, where the plan cannot say which instance a site
//! reads, by the selection's signature, found by tracing its predicate alone. A read the snapshot
//! does not hold is a miss: the run goes on (absent, empty) and its outcome is dropped; the runtime
//! fetches it and runs again.

use crate::model::*;
use crate::trace::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The records a request's reads fetched.
#[derive(Default, Clone)]
pub struct CSnap {
    /// A record by its kind and its key's values (in the kind's key order); `None`: absent.
    pub recs: HashMap<(&'static str, Vec<Value>), Option<RecVals>>,
    /// A selection by the site that reads it, where the plan fetched that site's one instance:
    /// its records, in the order they were fetched in (fields, descending).
    pub sites: HashMap<String, (Rc<Vec<RecVals>>, Vec<(String, bool)>)>,
    /// A selection by its signature (`sel_sig`).
    pub sels: HashMap<String, Rc<Vec<RecVals>>>,
    /// (the fewest columns) A site whose records are only counted or summed: those figures
    /// (`count`, `sum:field`, `max:field`, `min:field`).
    pub aggs: HashMap<String, Rc<Vec<(String, Value)>>>,
}

impl CSnap {
    pub fn key_vals(kind: &'static KindInfo, key: &[(String, Value)]) -> Vec<Value> {
        kind.key.iter().map(|c| key.iter().find(|(f, _)| f == c).map(|(_, v)| v.clone()).unwrap_or(Value::Null)).collect()
    }
}

use crate::world::KindInfo;

thread_local! {
    pub(crate) static CSNAP: RefCell<Rc<CSnap>> = RefCell::new(Rc::new(CSnap::default()));
    /// Inside a predicate or a fold's function: its questions pick no path.
    static QUIET: Cell<u32> = const { Cell::new(0) };
    /// Inside an `each`'s body: its answers go to the body's tape.
    static SUB: Cell<u32> = const { Cell::new(0) };
    pub(crate) static SUBTAPE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// The values a fold or a computed list named, in order (`Folded::value`, `List::computed`).
    pub(crate) static NAMED: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
}

pub fn concrete() -> bool {
    mode() == Mode::Concrete
}

/// Keep an answer on the tape (none inside a predicate).
pub(crate) fn tape(answer: usize) -> usize {
    if QUIET.with(|q| q.get()) == 0 {
        if SUB.with(|s| s.get()) > 0 {
            SUBTAPE.with(|t| t.borrow_mut().push(answer as u8));
        } else {
            crate::trace::push_tape(answer as u8);
        }
    }
    answer
}

pub(crate) fn quietly<R>(f: impl FnOnce() -> R) -> R {
    QUIET.with(|q| q.set(q.get() + 1));
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            QUIET.with(|q| q.set(q.get() - 1));
        }
    }
    let _b = Back;
    f()
}

pub(crate) fn in_body<R>(f: impl FnOnce() -> R) -> R {
    SUB.with(|q| q.set(q.get() + 1));
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            SUB.with(|q| q.set(q.get() - 1));
        }
    }
    let _b = Back;
    f()
}

pub(crate) fn named(name: &str, v: &Value) {
    NAMED.with(|n| n.borrow_mut().push((name.to_string(), v.clone())));
}

pub(crate) fn snap<R>(f: impl FnOnce(&CSnap) -> R) -> R {
    CSNAP.with(|s| f(&s.borrow()))
}

/// Run `f` in another mode (a selection's predicate traced at request time).
pub(crate) fn with_mode<R>(m: Mode, f: impl FnOnce() -> R) -> R {
    let old = mode();
    set_mode(m);
    struct Back(Mode);
    impl Drop for Back {
        fn drop(&mut self) {
            set_mode(self.0);
        }
    }
    let _b = Back(old);
    f()
}

/// A literal's value; a tree at request time is a fault (a value the concrete run cannot hold).
pub(crate) fn lit_of(e: &Expr) -> Value {
    match e {
        Expr::Lit(v) => v.clone(),
        other => other.val().unwrap_or_else(|| panic!("fault: a value unknown at request time ({other:?})")),
    }
}

/// What a concrete run did.
pub struct ConcreteRun<T> {
    pub out: Result<T, String>,
    /// The answers, in order (each question asked again too); an `each`'s bodies apart.
    pub tape: Vec<u8>,
    pub subtape: Vec<u8>,
    pub writes: Vec<W>,
    pub locks: Vec<LockRef>,
    pub misses: Vec<Miss>,
    pub named: Vec<(String, Value)>,
}

/// Run a deed on a request's values over the records fetched (`decide::<Concrete>`).
pub fn run_concrete<D: crate::world::Deed>(req: &D::Req, snap: Rc<CSnap>) -> ConcreteRun<Result<D::Answer, D::Rejection>> {
    set_mode(Mode::Concrete);
    CSNAP.with(|s| *s.borrow_mut() = snap);
    MISSES.with(|m| m.borrow_mut().clear());
    NAMED.with(|m| m.borrow_mut().clear());
    SUBTAPE.with(|m| m.borrow_mut().clear());
    let r = run_once(|| D::decide_req(req));
    let misses = MISSES.with(|m| std::mem::take(&mut *m.borrow_mut()));
    let named = NAMED.with(|m| std::mem::take(&mut *m.borrow_mut()));
    let subtape = SUBTAPE.with(|m| std::mem::take(&mut *m.borrow_mut()));
    set_mode(Mode::Trace);
    CSNAP.with(|s| *s.borrow_mut() = Rc::new(CSnap::default()));
    ConcreteRun { out: r.out, tape: r.tape, subtape, writes: r.writes, locks: r.locks, misses, named }
}

/// The order a concrete selection's records are put in (as `mithaq_runtime::Memory::select` orders them:
/// numbers as numbers, anything else by its written form, nothing last).
pub(crate) fn sort_rows(rows: &mut [RecVals], order: &[(String, bool)]) {
    rows.sort_by(|a, b| {
        for (f, desc) in order {
            let o = match (a.get(f), b.get(f)) {
                (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
                (x, y) => format!("{x:?}").cmp(&format!("{y:?}")),
            };
            let o = if *desc { o.reverse() } else { o };
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    });
}

/// A record a concrete run holds: its values, no provenance.
pub(crate) fn rec(vals: RecVals) -> crate::world::RecRef {
    crate::world::RecRef { src: Src::Elem { kind: String::new(), depth: u32::MAX }, vals: Some(vals), over: None }
}

pub(crate) fn empty_rec() -> crate::world::RecRef {
    rec(Rc::new(HashMap::new()))
}

