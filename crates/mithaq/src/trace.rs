//! The notebook and the tracer (as in the first kit), with three changes: every question records
//! where the decision asked it; exploration covers every (question, answer) by default and goes on
//! to every path only on request; and the sites a run reaches are written down.

#![allow(missing_docs)]

use crate::model::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe, Location};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Trace,
    Real,
    /// A request run on plain values: every value a literal (never a tree), every
    /// question answered at once from the values and only its answer kept (the tape), reads
    /// served from the records the read plan fetched (`concrete::CSnap`).
    Concrete,
}

/// The domain a run of a deed is in: `Trace` (the tracer's stand-ins: what the checker
/// reads) or `Concrete` (a request's plain values). One compiled deed serves both: the domain is
/// the mode its values are made in, not a type parameter of every value.
pub trait Domain {
    const MODE: Mode;
}
pub struct Trace;
pub struct Concrete;
impl Domain for Trace {
    const MODE: Mode = Mode::Trace;
}
impl Domain for Concrete {
    const MODE: Mode = Mode::Concrete;
}

/// How a deed is traced: every (question, answer) (the default), or every path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracing {
    Cover,
    Paths,
}

pub type RecVals = Rc<HashMap<String, Value>>;

/// What a request-time run needs and doesn't have yet.
#[derive(Clone, Debug, PartialEq)]
pub enum Miss {
    Rec { kind: String, key: Vec<(String, Value)> },
    Sel { sel: SelRef },
    /// A record whose key comes from a read not fetched yet: fetched in the same round,
    /// its key computed by the keeper (a subquery), or through the selection `via` the key's
    /// record is an element of.
    Derived { kind: String, key: Vec<(String, Expr)>, via: Option<SelRef> },
    /// A selection whose predicate names values of reads not fetched yet: fetched in
    /// the same round, with those values.
    SelDerived { sel: SelRef },
}

#[derive(Default, Clone, Debug)]
pub struct Snapshot {
    pub recs: HashMap<(String, String), Option<RecVals>>,
    pub sels: HashMap<String, Vec<RecVals>>,
    /// A site the read plan fetched only the figures of (`count`, `sum:field`, ..): a
    /// symbolic run counts it from them, as a concrete run does (no read of its records).
    pub aggs: HashMap<String, std::rc::Rc<Vec<(String, Value)>>>,
}

pub fn key_text(key: &[(String, Value)]) -> String {
    format!("{key:?}")
}

/// A selection's identity: its kind, predicate (outside values as values), order and limit.
pub fn sel_sig(sel: &SelRef) -> String {
    let _t = Prof::new(1);
    let d = sel.depth;
    let canon = |e: &Expr| -> Option<Expr> {
        if let Expr::Field { src: Src::Elem { depth, kind }, field, val } = e {
            if *depth == d {
                return Some(Expr::Field { src: Src::Elem { depth: 0, kind: kind.clone() }, field: field.clone(), val: val.clone() });
            }
        }
        if !e.mentions_elem(d) {
            if let Some(v) = e.val() {
                return Some(Expr::Lit(v));
            }
        }
        None
    };
    let pred: Vec<Vec<(Atom, usize)>> = sel.pred.iter().map(|alt| alt.iter().map(|l| (l.atom.map(&canon), l.answer)).collect()).collect();
    let within = sel.within.as_ref().map(|w| sel_sig(w)).unwrap_or_default();
    format!("{}|{:?}|{:?}|{:?}|{within}", sel.kind, pred, sel.order, sel.limit)
}

#[derive(Default)]
pub(crate) struct Frame {
    planned: Vec<usize>,
    sym: usize,
    pub(crate) asked: Vec<Asked>,
    pub(crate) writes: Vec<W>,
    pub(crate) locks: Vec<LockRef>,
    points: Vec<(usize, usize)>,
    /// Every answer, in order (a question asked again too)
    pub(crate) tape: Vec<u8>,
    /// Every read, in order (while tracing)
    pub(crate) reads: Vec<ReadRef>,
    /// The answer's values only the export states (`answer::note_answer`): apart from `asked`,
    /// so no checker or planner question comes of them
    pub(crate) answered: Vec<Asked>,
}

thread_local! {
    static MODE: Cell<Mode> = const { Cell::new(Mode::Trace) };
    /// How the deed being traced is explored; its `each` loops are explored the same way.
    pub(crate) static TRACING: Cell<Tracing> = const { Cell::new(Tracing::Cover) };
    static STACK: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
    static LABEL: RefCell<Option<String>> = const { RefCell::new(None) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static LOC: Cell<Option<&'static Location<'static>>> = const { Cell::new(None) };
    pub(crate) static SNAP: RefCell<Snapshot> = RefCell::new(Snapshot::default());
    pub(crate) static MISSES: RefCell<Vec<Miss>> = const { RefCell::new(Vec::new()) };
    /// Keyed by depth and kind: at request time `each` does not deepen, so a selection
    /// ranged over inside another's `each` shares its depth.
    pub(crate) static PENDING: RefCell<HashMap<(u32, String), SelRef>> = RefCell::new(HashMap::new());
    pub(crate) static EACH_SEEN: RefCell<HashSet<String>> = RefCell::new(Default::default());
    /// Sites reached and parts entered while tracing, and writes made outside every site.
    pub(crate) static REACHED: RefCell<HashSet<String>> = RefCell::new(Default::default());
    pub(crate) static ENTERED: RefCell<HashSet<String>> = RefCell::new(Default::default());
    /// The sites of the `#[deed_fn]` parts entered while tracing, listed by no deed's macro.
    pub(crate) static DISCOVERED: RefCell<Vec<&'static crate::world::Site>> = const { RefCell::new(Vec::new()) };
    pub(crate) static UNINDEXED: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The selections read as this request's writes leave them (`Sel::as_written`),
    /// by site: invisible in a path (while tracing `as_written` is the selection itself).
    pub(crate) static WRITTEN_SELS: RefCell<std::collections::BTreeSet<String>> = const { RefCell::new(std::collections::BTreeSet::new()) };
    /// Each fold's name and whether its parts were read `as_written` (`None`: mixed).
    pub(crate) static WRITTEN_FOLDS: RefCell<std::collections::BTreeMap<String, Option<bool>>> = const { RefCell::new(std::collections::BTreeMap::new()) };
    /// At request time, each fold run (`FoldRun`). Read by differentials only
    /// (`take_fold_rows`); never by the runtime.
    pub(crate) static FOLD_ROWS: RefCell<Vec<FoldRun>> = const { RefCell::new(Vec::new()) };
    /// The defects a deed names (`world.expect`, `Few::expect`): where, and why.
    pub(crate) static DEFECTS: RefCell<std::collections::BTreeSet<(String, String)>> = const { RefCell::new(std::collections::BTreeSet::new()) };
    /// The stand-in records live while tracing (a loop's record, a selection's own
    /// record while its predicate is traced): kind, depth, where. A field names its record by
    /// depth and kind, so a new stand-in at a live one's depth makes the trace ambiguous.
    static BINDERS: RefCell<Vec<(String, u32, String)>> = const { RefCell::new(Vec::new()) };
    /// The ambiguous records found (`binding()`), for the report.
    pub(crate) static BINDING: RefCell<std::collections::BTreeSet<String>> = const { RefCell::new(std::collections::BTreeSet::new()) };
    /// Inside an `each` body at request time (`Mode::Real`): its answers stay off the
    /// run's tape, as the tracer keeps a body's answers in its own run, so a real run's tape names
    /// the traced path it took (as the runtime's `by_tape`).
    static REAL_BODY: Cell<u32> = const { Cell::new(0) };
    /// Panic location recorded by [`record_panic_location`] / [`quiet_panics`] on the active thread
    /// during `catch_unwind`, consumed by `panic_text` so broken trace paths retain where they panicked.
    static LAST_PANIC_LOC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Run an `each` body at request time with its answers off the tape.
pub(crate) fn real_body<R>(f: impl FnOnce() -> R) -> R {
    REAL_BODY.with(|b| b.set(b.get() + 1));
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            REAL_BODY.with(|b| b.set(b.get() - 1));
        }
    }
    let _b = Back;
    f()
}

fn on_tape() -> bool {
    REAL_BODY.with(|b| b.get()) == 0
}

/// How deep selections may nest inside selection closures while tracing.
pub const MAX_NESTED_SELECTIONS: usize = 8;

/// The defect a selection nested deeper than `MAX_NESTED_SELECTIONS` is named by.
pub const NESTED_SELECTIONS: &str = "selections nested too deep";

/// Run `f` with a stand-in record of `kind` at `depth` live (made at `at`). Tracing only: names
/// every live stand-in at the same depth (the trace then cannot tell their fields apart) in
/// `binding`;
pub(crate) fn binder<R>(kind: &str, depth: u32, at: &str, f: impl FnOnce() -> R, show: impl FnOnce(&R) -> String) -> R {
    if mode() != Mode::Trace || depth == u32::MAX {
        return f();
    }
    // ponytail: a fixed bound; tracing a nested selection costs about twice the one around it
    if BINDERS.with(|b| b.borrow().len()) >= MAX_NESTED_SELECTIONS {
        // named for the export (`NESTED_SELECTIONS`), then the run cut short: tracing deeper would
        // not end in time, or would overflow the stack
        DEFECTS.with(|d| d.borrow_mut().insert((at.to_string(), format!("{NESTED_SELECTIONS}: a selection of `{kind}` inside {MAX_NESTED_SELECTIONS} selection closures"))));
        panic!("{at}: {NESTED_SELECTIONS}");
    }
    let clash: Vec<(String, u32, String)> = BINDERS.with(|b| b.borrow().iter().filter(|(_, d, _)| *d == depth).cloned().collect());
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            BINDERS.with(|b| b.borrow_mut().pop());
        }
    }
    BINDERS.with(|b| b.borrow_mut().push((kind.to_string(), depth, at.to_string())));
    let pop = Pop;
    let r = f();
    drop(pop);
    if !clash.is_empty() {
        let what = show(&r);
        for (k, _, w) in clash {
            let same = if k == kind { "the same kind: one record compared with itself" } else { "another kind" };
            BINDING.with(|b| b.borrow_mut().insert(format!("{at}: {kind} at depth {depth} made while the record of {k} at {w} is live at that depth ({same}); traced as {what}")));
        }
    }
    r
}

pub(crate) fn note_binding(s: String) {
    BINDING.with(|b| b.borrow_mut().insert(s));
}

pub fn binding() -> Vec<String> {
    BINDING.with(|b| b.borrow().iter().cloned().collect())
}

/// A short text of an expression, its records named `Kind@depth`.
pub fn brief(e: &Expr) -> String {
    match e {
        Expr::Lit(v) => format!("{v:?}"),
        Expr::Input(n) => format!("in:{n}"),
        Expr::Old => "old".into(),
        Expr::Field { src: Src::Elem { kind, depth }, field, .. } => format!("{kind}@{depth}.{field}"),
        Expr::Field { src: Src::Rec { kind, key }, field, .. } => format!("{kind}({}).{field}", key.iter().map(|(_, k)| brief(k)).collect::<Vec<_>>().join(",")),
        Expr::Field { src: Src::Aggregate { sel, .. }, field, .. } => format!("pick({}@{}).{field}", sel.kind, sel.depth),
        Expr::Agg { sel, op, field, .. } => format!("{op:?}({}@{} where {}{})", sel.kind, sel.depth, brief_pred(&sel.pred), field.as_ref().map(|f| format!(", {f}")).unwrap_or_default()),
        Expr::Bin { op, l, r } => format!("{op:?}({}, {})", brief(l), brief(r)),
        Expr::Call { name, args, .. } => format!("{name}({})", args.iter().map(brief).collect::<Vec<_>>().join(", ")),
        Expr::If { test, then, els } => format!("if {} then {} else {}", brief_atom(test), brief(then), brief(els)),
    }
}

pub fn brief_atom(a: &Atom) -> String {
    match a {
        Atom::Cmp { l, op, r } => format!("{} {op:?} {}", brief(l), brief(r)),
        Atom::NonEmpty(s) => format!("exists {}@{} where {}", s.kind, s.depth, brief_pred(&s.pred)),
        Atom::Variant { e, of } => format!("{} in {}", brief(e), of.join("|")),
        Atom::Null(e) => format!("{} is null", brief(e)),
        a => a.exprs().iter().map(|e| brief(e)).collect::<Vec<_>>().join(" ? "),
    }
}

pub fn brief_pred(p: &[Vec<Lit>]) -> String {
    let lit = |l: &Lit| match &l.atom {
        Atom::Variant { e, of } => format!("{} = {}", brief(e), of.get(l.answer).cloned().unwrap_or_default()),
        a => format!("{}{}", if l.answer == 0 { "" } else { "!" }, brief_atom(a)),
    };
    let alts: Vec<String> = p.iter().map(|alt| alt.iter().map(lit).collect::<Vec<_>>().join(" && ")).collect();
    if alts.len() == 1 { alts[0].clone() } else { format!("({})", alts.join(" || ")) }
}

/// A state the schema rules out is a defect here, never a rejection: named while tracing, for the
/// report.
pub(crate) fn note_defect(why: &str, at: &Location) {
    if mode() == Mode::Trace {
        DEFECTS.with(|d| d.borrow_mut().insert((loc_text(at), why.to_string())));
    }
}

pub fn defects() -> Vec<(String, String)> {
    DEFECTS.with(|d| d.borrow().iter().cloned().collect())
}

pub fn mode() -> Mode {
    MODE.with(|m| m.get())
}

/// Run `f` as a trace of its own, outside whatever decision is being traced or run
/// (a state function derived on first use): its own stack, the tracer's mode, no precondition.
pub fn aside<R>(f: impl FnOnce() -> R) -> R {
    let stack = STACK.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let v2_state = crate::table::save_aside();
    let mode = MODE.with(|m| m.replace(Mode::Trace));
    let label = LABEL.with(|l| l.borrow_mut().take());
    let loc = LOC.with(|c| c.get());
    let r = catch_unwind(AssertUnwindSafe(f));
    STACK.with(|s| *s.borrow_mut() = stack);
    crate::table::restore_aside(v2_state);
    MODE.with(|m| m.set(mode));
    LABEL.with(|l| *l.borrow_mut() = label);
    LOC.with(|c| c.set(loc));
    r.unwrap_or_else(|e| std::panic::resume_unwind(e))
}

pub fn set_mode(m: Mode) {
    MODE.with(|c| c.set(m))
}

pub(crate) fn next_depth() -> u32 {
    DEPTH.with(|d| d.get() + 1)
}

/// The depth the run is at (a loop's body, a predicate: its record's).
pub(crate) fn depth() -> u32 {
    DEPTH.with(|d| d.get())
}

pub(crate) fn with_depth<R>(depth: u32, f: impl FnOnce() -> R) -> R {
    let old = DEPTH.with(|d| d.replace(depth));
    let r = f();
    DEPTH.with(|d| d.set(old));
    r
}

/// Remember where the decision is (an entry point with `#[track_caller]` calls this).
pub fn here(l: &'static Location<'static>) {
    LOC.with(|c| c.set(Some(l)))
}

pub fn loc_text(l: &Location) -> String {
    let f = l.file();
    let f = f.rsplit_once("src/").map(|(_, r)| r).unwrap_or(f);
    format!("{f}:{}", l.line())
}

/// A write's name: its call's file, line and column, so two writes on one line stay two.
pub fn site_text(l: &Location) -> String {
    format!("{}:{}", loc_text(l), l.column())
}

/// Ask a question. `known` is the answer when the values are there (request time).
pub fn ask(atom: Atom, known: Option<usize>) -> usize {
    if mode() == Mode::Concrete {
        return crate::concrete::tape(known.unwrap_or_else(|| panic!("fault: a question with no answer at request time ({atom:?})")));
    }
    let _t = Prof::new(2);
    let arity = atom.arity();
    let at = LOC.with(|c| c.get()).map(loc_text).unwrap_or_default();
    // a question about a snapshot selection alone is that snapshot's decision (`snapshot.rs`)
    let label = crate::snapshot::decision_of(&atom).or_else(|| LABEL.with(|l| l.borrow().clone()));
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        let mut again = None;
        for f in s.iter_mut().rev() {
            if let Some(a) = f.asked.iter_mut().find(|a| a.atom == atom) {
                // asked again under another precondition: the decision depends on it there too
                if a.label != label && !a.also.contains(&label) {
                    a.also.push(label.clone());
                }
                again = Some(a.answer);
                break;
            }
        }
        if let Some(answer) = again {
            if let Some(f) = s.last_mut().filter(|_| on_tape()) {
                f.tape.push(answer as u8);
            }
            return answer;
        }
        let f = s.last_mut().expect("a question asked outside a decision");
        let (answer, real) = match known {
            Some(a) => (a, true),
            None => {
                let i = f.sym;
                f.sym += 1;
                let a = match f.planned.get(i) {
                    Some(a) => *a,
                    None => {
                        f.points.push((i, arity));
                        0
                    }
                };
                (a, false)
            }
        };
        f.asked.push(Asked { atom, answer, label, real, at, also: vec![] });
        if on_tape() {
            f.tape.push(answer as u8);
        }
        answer
    })
}

/// An answer of a concrete run, on its frame's tape.
pub(crate) fn push_tape(a: u8) {
    STACK.with(|s| {
        if let Some(f) = s.borrow_mut().last_mut() {
            f.tape.push(a);
        }
    })
}

/// A read made while tracing, for the read plan.
pub(crate) fn note_read(r: ReadRef) {
    STACK.with(|s| {
        if let Some(f) = s.borrow_mut().last_mut() {
            f.reads.push(r);
        }
    })
}

/// Name a read the writes at `at` depend on that their own values do not show (the
/// records an `each` or an `insert_all` ranges over, the source of a computed list): a question
/// whose answer is known ("as read"), so it never forks a path; the checker protects it like a
/// precondition's read.
pub(crate) fn note_source(atom: Atom, label: String, at: String) {
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        if s.iter().any(|f| f.asked.iter().any(|a| a.atom == atom)) {
            return;
        }
        if let Some(f) = s.last_mut() {
            f.asked.push(Asked { atom, answer: 0, label: Some(label), real: true, at, also: vec![] });
        }
    })
}

/// A read an answer field comes from (`answer::note_answer`): asked "as read", as a
/// source is; a question the decision already asked (or noted) gets this label too.
pub(crate) fn note_also(atom: Atom, label: String, at: String) {
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        let Some(f) = s.last_mut() else { return };
        match f.asked.iter_mut().find(|a| a.atom == atom) {
            Some(a) => {
                if a.label.as_deref() != Some(label.as_str()) && !a.also.iter().any(|l| l.as_deref() == Some(label.as_str())) {
                    a.also.push(Some(label));
                }
            }
            None => f.asked.push(Asked { atom, answer: 0, label: Some(label), real: true, at, also: vec![] }),
        }
    })
}

/// An answer's value the export states and nothing else asks: kept apart from `asked`.
pub(crate) fn note_answered(atom: Atom, label: String, at: String) {
    STACK.with(|s| {
        if let Some(f) = s.borrow_mut().last_mut() {
            if !f.answered.iter().any(|a| a.atom == atom && a.label.as_deref() == Some(label.as_str())) {
                f.answered.push(Asked { atom, answer: 0, label: Some(label), real: true, at, also: vec![] });
            }
        }
    })
}

/// Has the decision written anything so far?
pub(crate) fn writes_so_far_any() -> bool {
    STACK.with(|s| s.borrow().last().is_some_and(|f| !f.writes.is_empty()))
}

/// The labels `note_source` gives start with this.
pub const SOURCE: &str = "source: ";

pub(crate) fn push_write(w: W) -> usize {
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        let f = s.last_mut().expect("a write outside a decision");
        f.writes.push(w);
        f.writes.len() - 1
    })
}

/// The writes the decision has made so far (request time: what a fold `as_written` sees).
pub(crate) fn writes_so_far() -> Vec<W> {
    STACK.with(|s| s.borrow().last().map(|f| f.writes.clone()).unwrap_or_default())
}

pub(crate) fn with_write<R>(i: usize, f: impl FnOnce(&mut W) -> R) -> R {
    STACK.with(|s| f(&mut s.borrow_mut().last_mut().expect("frame").writes[i]))
}

pub(crate) fn miss(m: Miss) {
    MISSES.with(|v| {
        let mut v = v.borrow_mut();
        if !v.contains(&m) {
            v.push(m)
        }
    })
}

/// Name the precondition whose questions `f` asks.
pub fn precondition<R>(name: &str, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            LABEL.with(|l| *l.borrow_mut() = old);
        }
    }
    let _restore = Restore(LABEL.with(|l| l.replace(Some(name.to_string()))));
    f()
}

/// `ensure("may_enter", || cond, Rejection::MayNotEnter)?`
pub fn ensure<E>(name: &str, cond: impl FnOnce() -> bool, err: E) -> Result<(), E> {
    if precondition(name, cond) {
        Ok(())
    } else {
        Err(err)
    }
}

pub struct Run<T> {
    pub asked: Vec<Asked>,
    pub writes: Vec<W>,
    pub locks: Vec<LockRef>,
    pub out: Result<T, String>,
    pub tape: Vec<u8>,
    pub reads: Vec<ReadRef>,
    /// The answer's values only the export states, never a question (`Frame::answered`)
    pub answered: Vec<Asked>,
}

pub(crate) fn push_claim(c: LockRef) {
    STACK.with(|s| s.borrow_mut().last_mut().expect("a claim outside a decision").locks.push(c))
}

/// Records the current panic's source location on this thread so [`run_planned`] / [`run_once`]
/// can include it in `Outcome::Broken { message }`.
pub fn record_panic_location(info: &std::panic::PanicHookInfo<'_>) {
    if let Some(loc) = info.location() {
        LAST_PANIC_LOC.with(|cell| *cell.borrow_mut() = Some(loc_text(loc)));
    }
}

fn panic_text(e: Box<dyn std::any::Any + Send>) -> String {
    let msg = e
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_else(|| "panic".into());
    let loc = LAST_PANIC_LOC.with(|cell| cell.borrow_mut().take());
    match loc {
        Some(at) if !msg.starts_with(&at) && !msg.contains(&format!("at {at}")) => {
            format!("{msg} (at {at})")
        }
        _ => msg,
    }
}

fn run_planned<T>(planned: Vec<usize>, f: &mut impl FnMut() -> T) -> (Run<T>, Vec<(usize, usize)>) {
    let _v2_scope = crate::table::enter_scope();
    LAST_PANIC_LOC.with(|cell| *cell.borrow_mut() = None);
    STACK.with(|s| s.borrow_mut().push(Frame { planned, ..Frame::default() }));
    let out = catch_unwind(AssertUnwindSafe(&mut *f)).map_err(panic_text);
    let frame = STACK.with(|s| s.borrow_mut().pop()).expect("frame");
    (Run { asked: frame.asked, writes: frame.writes, locks: frame.locks, out, tape: frame.tape, reads: frame.reads, answered: frame.answered }, frame.points)
}

pub const MAX_RUNS: usize = 4096;

/// What one exploration did.
pub struct Explored<T> {
    pub runs: Vec<Run<T>>,
    pub truncated: bool,
    /// Each run's planned answers (the answers to the questions it could not answer).
    pub plans: Vec<Vec<usize>>,
}

/// Run `f` once per path (`Paths`), or until every (question, answer) is taken (`Cover`). In
/// `Cover`, the alternatives skipped as already covered are kept; when `aim` says some site or
/// rejection is still unreached, they are explored too (exhaustively from there) until `aim` is satisfied or the budget
/// is spent.
pub fn explore<T>(mode: Tracing, budget: usize, aim: &dyn Fn(&[Run<T>]) -> bool, mut f: impl FnMut() -> T) -> Explored<T> {
    let mut runs = Vec::new();
    let mut plans = Vec::new();
    let mut todo: Vec<Vec<usize>> = vec![vec![]];
    let mut skipped: Vec<Vec<usize>> = Vec::new();
    let mut truncated = false;
    let mut covered: HashSet<(String, usize)> = Default::default();
    let mut aiming = false;
    loop {
        let planned = match todo.pop() {
            Some(p) => p,
            None => {
                if mode == Tracing::Cover && !aiming && !skipped.is_empty() && !aim(&runs) {
                    aiming = true;
                    todo = std::mem::take(&mut skipped);
                    continue;
                }
                break;
            }
        };
        if aiming && aim(&runs) {
            break;
        }
        if runs.len() >= budget {
            truncated = true;
            break;
        }
        plans.push(planned.clone());
        let (run, points) = run_planned(planned, &mut f);
        let syms: Vec<&Asked> = run.asked.iter().filter(|a| !a.real).collect();
        let answers: Vec<usize> = syms.iter().map(|a| a.answer).collect();
        for a in &syms {
            covered.insert((format!("{:?}", a.atom), a.answer));
        }
        for &(pos, arity) in &points {
            for alt in 1..arity {
                let mut p = answers[..pos].to_vec();
                p.push(alt);
                if mode == Tracing::Cover && !aiming && covered.contains(&(format!("{:?}", syms[pos].atom), alt)) {
                    skipped.push(p);
                    continue;
                }
                todo.push(p);
            }
        }
        runs.push(run);
    }
    Explored { runs, truncated, plans }
}

pub fn count_paths(budget: usize, mut f: impl FnMut()) -> (Vec<Vec<(usize, String)>>, bool) {
    let mut out = Vec::new();
    let mut todo: Vec<Vec<usize>> = vec![vec![]];
    while let Some(planned) = todo.pop() {
        if out.len() >= budget {
            return (out, true);
        }
        let (run, points) = run_planned(planned, &mut f);
        let syms: Vec<(usize, String)> = run.asked.into_iter().filter(|a| !a.real).map(|a| (a.answer, a.at)).collect();
        for &(pos, arity) in &points {
            for alt in 1..arity {
                let mut p: Vec<usize> = syms[..pos].iter().map(|s| s.0).collect();
                p.push(alt);
                todo.push(p);
            }
        }
        out.push(syms);
    }
    (out, false)
}

/// Run `f` once per planned answers given (request time: paths remembered).
pub fn replay<T>(plans: &[Vec<usize>], mut f: impl FnMut() -> T) -> usize {
    for p in plans {
        let _ = run_planned(p.clone(), &mut f);
    }
    plans.len()
}

/// Run `f` once (request time).
pub fn run_once<T>(f: impl FnOnce() -> T) -> Run<T> {
    let _v2_scope = crate::table::enter_scope();
    LAST_PANIC_LOC.with(|cell| *cell.borrow_mut() = None);
    STACK.with(|s| s.borrow_mut().push(Frame::default()));
    let out = catch_unwind(AssertUnwindSafe(f)).map_err(panic_text);
    let frame = STACK.with(|s| s.borrow_mut().pop()).expect("frame");
    Run { asked: frame.asked, writes: frame.writes, locks: frame.locks, out, tape: frame.tape, reads: frame.reads, answered: frame.answered }
}

pub fn quiet_panics() {
    std::panic::set_hook(Box::new(|info| {
        record_panic_location(info);
    }));
}

pub(crate) fn reset_trace_state() {
    EACH_SEEN.with(|e| e.borrow_mut().clear());
    REACHED.with(|e| e.borrow_mut().clear());
    ENTERED.with(|e| e.borrow_mut().clear());
    DISCOVERED.with(|e| e.borrow_mut().clear());
    UNINDEXED.with(|e| e.borrow_mut().clear());
    WRITTEN_SELS.with(|e| e.borrow_mut().clear());
    WRITTEN_FOLDS.with(|e| e.borrow_mut().clear());
    DEFECTS.with(|e| e.borrow_mut().clear());
    BINDING.with(|e| e.borrow_mut().clear());
    crate::snapshot::reset();
}

/// Note a fold traced: its parts all read `as_written`, none, or mixed (trace mode only).
pub(crate) fn note_fold(name: &str, written: &[bool]) {
    if mode() != Mode::Trace || written.is_empty() {
        return;
    }
    let now = if written.iter().all(|w| *w) { Some(true) } else if written.iter().any(|w| *w) { None } else { Some(false) };
    WRITTEN_FOLDS.with(|m| {
        let mut m = m.borrow_mut();
        let e = m.entry(name.to_string()).or_insert(now);
        if *e != now {
            *e = None;
        }
    });
}

/// The folds traced, by name: read `as_written` (`Some(true)`), as read, or mixed.
pub fn written_folds() -> Vec<(String, Option<bool>)> {
    WRITTEN_FOLDS.with(|r| r.borrow().iter().map(|(k, v)| (k.clone(), *v)).collect())
}

/// A fold run at request time: its name, its parts' records as read (what its call
/// records, for the commit), the records it folded (`as_written`'s), its other arguments, its value.
#[derive(Clone, Debug)]
pub struct FoldRun {
    pub name: String,
    pub read: Vec<crate::model::Value>,
    pub folded: Vec<crate::model::Value>,
    pub args: Vec<crate::model::Value>,
    pub value: crate::model::Value,
}

pub fn take_fold_records() -> Vec<FoldRun> {
    FOLD_ROWS.with(|r| std::mem::take(&mut *r.borrow_mut()))
}

/// The selections read `as_written` while tracing, by site.
pub fn written_sels() -> Vec<String> {
    WRITTEN_SELS.with(|r| r.borrow().iter().cloned().collect())
}

pub fn reached() -> HashSet<String> {
    REACHED.with(|r| r.borrow().clone())
}
/// Notes a `#[deed_fn]` part's sites, entered while tracing.
pub(crate) fn discover(sites: &'static [crate::world::Site]) {
    if mode() != Mode::Trace {
        return;
    }
    DISCOVERED.with(|d| {
        let mut d = d.borrow_mut();
        for s in sites {
            if !d.iter().any(|x| x.id == s.id) {
                d.push(s);
            }
        }
    })
}
/// The sites of the `#[deed_fn]` parts entered while tracing.
pub(crate) fn discovered() -> Vec<&'static crate::world::Site> {
    DISCOVERED.with(|d| d.borrow().clone())
}
pub fn entered() -> HashSet<String> {
    ENTERED.with(|r| r.borrow().clone())
}
pub fn unindexed() -> Vec<(String, String)> {
    UNINDEXED.with(|r| r.borrow().clone())
}

// (profiling) time spent per part at request time: 0 trace_pred, 1 sel_sig, 2 ask, 3 make
thread_local! { pub static PROF: RefCell<[(u64, u64); 6]> = const { RefCell::new([(0, 0); 6]) }; static PROF_ON: Cell<bool> = const { Cell::new(false) }; }
pub struct Prof(usize, Option<std::time::Instant>);
impl Prof {
    pub fn new(i: usize) -> Prof {
        Prof(i, PROF_ON.with(|p| p.get()).then(std::time::Instant::now))
    }
}
impl Drop for Prof {
    fn drop(&mut self) {
        if let Some(t) = self.1 {
            let ns = t.elapsed().as_nanos() as u64;
            PROF.with(|p| { let mut p = p.borrow_mut(); p[self.0].0 += ns; p[self.0].1 += 1; });
        }
    }
}
pub fn prof_on(on: bool) { PROF_ON.with(|p| p.set(on)) }
pub fn prof_take() -> [(u64, u64); 6] { PROF.with(|p| std::mem::take(&mut *p.borrow_mut())) }
