//! (moved from `mithaq_runtime::pg`) What a request runs with, whatever stores keep its arenas: the
//! strategies, the shared context, the statistics, the fakes' reads and landings, the checker, and
//! `execute`, which runs a request on a store (`crate::store::Store`).

use crate::outside::{Answer, Landing, Outsides};
use crate::Memory;
use crate::store::Store;
use mithaq::*; use mithaq::inspect::*;
use mithaq_planner::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Strategy {
    Planned,
    Narrow,
    /// `Narrow`'s locks while reading, and every premise still re-checked at landing: the lock only
    /// for speed, the re-check the proved guard (what today's kernel can state).
    NarrowChecked,
    Locking,
    Serializable,
    Unprotected,
}

pub const STRATEGIES: [Strategy; 6] = [Strategy::Planned, Strategy::Narrow, Strategy::NarrowChecked, Strategy::Locking, Strategy::Serializable, Strategy::Unprotected];

impl Strategy {
    pub fn parse(s: &str) -> Option<Strategy> {
        STRATEGIES.iter().copied().find(|x| format!("{x:?}").eq_ignore_ascii_case(s))
    }
}

/// What every request shares: the deployment, the checker's index and guarantees, `Narrow`'s
/// read-lock plans, the outside stores' adapters and the simulated clock.
pub struct Cx {
    pub dep: Deployment,
    pub ix: Index,
    pub guarantees: Vec<(Guarantee, Vec<Vec<Lit>>, u32)>,
    pub plans: BTreeMap<&'static str, NarrowPlan>,
    /// The scans each deed's landing re-reads as a set, each with the branch it is re-read on. No
    /// rule names one today: empty.
    pub sets: BTreeMap<&'static str, Vec<(SelRef, Option<SetGuard>)>>,
    /// The selections each deed's landing re-reads as one aggregate (`value_reads`): every simple
    /// aggregate over a read's rows whose predicate the call alone states, on a deed whose writing
    /// paths do not all read it.
    pub value_reads: BTreeMap<&'static str, Vec<(SelRef, mithaq::inspect::AggOp, Option<String>)>>,
    /// The adapters of the outside stores, by arena (`Outsides::check`ed at startup).
    pub outside: Outsides,
    pub clock: Arc<AtomicI64>,
    pub observer: Option<Arc<dyn crate::observe::Observer>>,
}

impl Cx {
    /// The service's observer, named where it starts the runtime.
    pub fn observed_by(mut self, o: impl crate::observe::Observer) -> Cx {
        self.observer = Some(Arc::new(o));
        self
    }

    pub fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    /// The primary (transactional/local) arena kept by this context's deployment.
    pub fn primary_arena(&self) -> &'static str {
        primary_arena(&self.dep)
    }
}

/// The primary (transactional/local) arena of `dep`: the keeper whose width exceeds 1 (e.g.,
/// Postgres, SQLite, or in-memory), or else the first registered keeper, defaulting to
/// `"Records"` when `dep` has none.
pub fn primary_arena(dep: &Deployment) -> &'static str {
    dep.keepers
        .iter()
        .find(|(_, k)| k.offer.width > 1 || matches!(k.name, "postgres" | "memory" | "sqlite"))
        .or_else(|| dep.keepers.iter().next())
        .map(|(arena, _)| *arena)
        .unwrap_or("Records")
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    /// Refused at the boundary, outside its type (`mithaq::Request::outside_type`): why.
    pub outside_type: Option<String>,
    pub hot: bool,
    pub trace_checked: bool,
    pub trace_diff: Option<String>,
    pub trips: u64,
    pub retries: u64,
    pub outcome: String,
    pub fault: Option<String>,
    /// Structured metadata for a backing-store fault when available.
    pub fault_detail: Option<crate::app::FaultDetail>,
    /// The landing statement (the last one sent).
    pub landing: Option<String>,
    /// The read rounds' statements (the last attempt's).
    pub reads: Vec<String>,
    pub rechecks: Vec<String>,
    pub covered: Vec<String>,
    pub owed: usize,
    pub conflicts: Vec<String>,
    /// The round trips spent preparing shapes new to the connection (and creating a landing
    /// function): none on a warm connection. `trips` counts them too.
    pub prepares: u64,
    /// The landing as sent: its function's `CREATE` and the call with its values.
    pub landing_fn: Option<(String, String)>,
    /// The statements of each read round (the fetches, without `BEGIN`/`COMMIT`).
    pub round_stmts: Vec<usize>,
    /// Runs of the deed at request time, and the time spent in Rust (deciding, building
    /// statements), apart from waiting for Postgres.
    pub runs: u64,
    pub rust_us: u64,
    /// Where the Rust time went, by part (microseconds): `decide` (the deed's runs), `ahead` (the
    /// runs looking ahead), `fetch` (building and shaping the reads), `merge`, `landing` (the
    /// planner's landing), `function` (its function and parameters).
    pub prof: BTreeMap<&'static str, u64>,
    /// The request ran as plain Rust (`mithaq::concrete`): its read plan's statements in the first
    /// round, then the rounds its misses needed.
    pub concrete: bool,
    /// Its landing's values came from the trace's fill (the model), not the path's program.
    pub filled: bool,
    pub fallback: Option<String>,
    /// A concrete run and the symbolic run of the same request disagreed (a defect of the concrete
    /// domain): what each decided.
    pub mismatch: Option<String>,
    pub verified: bool,
    /// The landing's values came from the symbolic run of this request (a path the trace's fill
    /// does not give, and why); its landing compiled, not built for the request.
    pub symbolic: Option<String>,
    /// The request's statements as the store can run them again, in order (the scan detector
    /// replays them on a larger copy).
    pub replay: Vec<String>,
}

pub fn tick(st: &mut Stats, part: &'static str, t: std::time::Instant) {
    *st.prof.entry(part).or_default() += t.elapsed().as_micros() as u64;
}

tokio::task_local! {
    static INPUT_VALS: Vec<(Expr, Value)>;
}

/// The values the request being served gave its inputs, for `sql::landing`'s `subst_sel`; empty
/// outside a request (a bench, a fake store: no statement to render).
pub fn input_vals() -> Vec<(Expr, Value)> {
    INPUT_VALS.try_with(|v| v.clone()).unwrap_or_default()
}

fn input_substs<R: RawRequest>(req: &R) -> Vec<(Expr, Value)> {
    req.inputs().into_iter().map(|(n, e)| (Expr::Input(n.to_string()), e.val().unwrap_or(Value::Null))).collect()
}

pub const MAX_TRIES: u64 = 50;

/// Serve an outside arena's reads into the snapshot: a record by its key from its adapter's
/// keyed read, a selection from its adapter's listing (asked only where a selection is missed).
pub async fn fake_fetch(cx: &Cx, arena: &str, snap: &mut crate::store::SendSnapshot, misses: &[Miss]) -> Result<(), String> {
    let adapter = cx.outside.get(arena)?;
    for m in misses {
        if let Miss::Rec { kind, key } = m {
            let found = adapter.read(kind, key, cx.now()).await?;
            snap.recs.insert((kind.clone(), crate::trace_key(key)), found.map(crate::store::as_send_rec));
        }
    }
    let rest: Vec<Miss> = misses.iter().filter(|m| !matches!(m, Miss::Rec { .. })).cloned().collect();
    if !rest.is_empty() {
        let mem: Memory = adapter.records(cx.now()).await?;
        let mut tmp = Snapshot::default();
        mem.fetch(&mut tmp, &rest);
        for (k, v) in tmp.recs {
            snap.recs.insert(k, v.as_ref().map(crate::store::to_send_rec));
        }
        for (k, rows) in tmp.sels {
            snap.sels.insert(k, rows.iter().map(crate::store::to_send_rec).collect());
        }
    }
    Ok(())
}

/// Does a selection's predicate read records beyond its own (a selection inside it, a keyed or
/// picked record)? Over a fake keeper, those records are the database's.
pub fn reads_another_keeper(sel: &SelRef) -> bool {
    fn nested(e: &Expr) -> bool {
        match e {
            Expr::Agg { .. } | Expr::Field { src: Src::Aggregate { .. } | Src::Rec { .. }, .. } => true,
            Expr::Bin { l, r, .. } => nested(l) || nested(r),
            Expr::Call { args, .. } => args.iter().any(nested),
            Expr::If { test, then, els } => test.exprs().into_iter().any(nested) || nested(then) || nested(els),
            _ => false,
        }
    }
    sel.all_lits().iter().any(|l| matches!(l.atom, Atom::NonEmpty(_) | Atom::Exists { .. }) || l.atom.exprs().into_iter().any(nested))
}

pub fn miss_kind(m: &Miss) -> &str {
    match m {
        Miss::Rec { kind, .. } | Miss::Derived { kind, .. } => kind,
        Miss::Sel { sel } | Miss::SelDerived { sel } => &sel.kind,
    }
}

/// The first `#[check]` of the kind `landing` writes that fails on the record about to land: its
/// refusal code. An outside store's checks are kept by its keeper, here, before its adapter is
/// called: through the relay (the effect's rejection ending answers it) and in [`land_fake`] (the
/// deed is refused). A delete lands no record, so it is never refused by one.
///
/// Only a check that reads the record alone is decided here: one that asks for other records (a
/// miss) is not kept by an outside store, and the planner refuses a design that leans on it
/// (`mithaq_planner::checks::record_local`). A check that cannot be evaluated on the record (a
/// field it reads is not in it) refuses: no record lands unchecked.
pub fn outside_check(cx: &Cx, landing: &Landing) -> Option<&'static str> {
    let (Landing::Insert { kind, values, .. } | Landing::Replace { kind, values, .. }) = landing else { return None };
    let rv = crate::outside::as_rec(values.clone());
    for (g, _, _) in cx.guarantees.iter().filter(|(g, _, _)| g.on.name == kind) {
        let key = crate::key_of(kind, &rv).into_iter().map(|(c, v)| (c, Expr::Lit(v))).collect();
        let c = check_constraint(g, RecRef { src: Src::Rec { kind: kind.clone(), key }, vals: Some(rv.clone()), over: None }, Snapshot::default());
        if c.misses.is_empty() && c.out.ok().and_then(|x| x.ok()) != Some(true) {
            return Some(g.refuses);
        }
    }
    None
}

/// The landing in an outside arena (a deed that decides there): its writes, one by one, by the
/// arena's adapter. Inserts, deletes and replaces (a deed's `update` or `put` of one record: its
/// field sets at one key, one replace); silence is a fault (the write may or may not be made).
///
/// `read` gives the record the deed read at a key (`None`: not read). Where the arena's adapter
/// offers `version_match` (the clause `VersionMismatch`), a replace of a record the deed read
/// names the version it read: the store lands it only while the record stands at that version,
/// so the record has not changed since the deed read it (the planner credits this as the deed's
/// read-set validation, `mithaq_planner::export::outside_versions`). A conflict is the adapter's
/// `Rejected("VersionMismatch: ..")`, a fault here: nothing of the deed landed.
///
/// Every landing is tested against its kind's checks ([`outside_check`]) before the first is
/// sent: a failure is `Err("clause:<code>")`, the deed's refusal, and nothing lands.
pub async fn land_fake(cx: &Cx, arena: &str, writes: &[W], read: &(dyn Fn(&str, &[(String, Value)]) -> Option<crate::outside::Fields> + Sync)) -> Result<(), String> {
    let adapter = cx.outside.get(arena)?;
    let versions = adapter.offer().clauses.iter().any(|c| c.code == "VersionMismatch");
    let vals = |v: &[(String, Expr)]| v.iter().map(|(f, e)| (f.clone(), e.val().unwrap_or(Value::Null))).collect::<Vec<_>>();
    let set_into = |values: &mut Vec<(String, Value)>, sets: &[(String, Expr)]| {
        for (f, v) in vals(sets) {
            match values.iter_mut().find(|(g, _)| *g == f) {
                Some(slot) => slot.1 = v,
                None => values.push((f, v)),
            }
        }
    };
    let mut landings: Vec<Landing> = Vec::new();
    for w in writes {
        let landing = match &w.write {
            Write::Insert { kind, fields, .. } => {
                let key = kind_info(kind).map(|i| i.key).unwrap_or(&[]);
                let values = vals(fields);
                Landing::Insert { kind: kind.clone(), key: values.iter().filter(|(f, _)| key.contains(&f.as_str())).cloned().collect(), values, deadline: None }
            }
            Write::Delete { kind, key, .. } => Landing::Delete { kind: kind.clone(), key: vals(key), deadline: None },
            Write::Set { kind, key, sets, .. } => {
                if let Some((f, _)) = sets.iter().find(|(_, e)| e.val().is_none()) {
                    return Err(format!("set of {kind}.{f} in {arena}: an outside store replaces a record with values, not with a change of the value it holds"));
                }
                let key = vals(key);
                // the field sets of one record (an `update` of several fields): one replace
                if let Some(Landing::Replace { values, .. }) = landings.iter_mut().find(|l| matches!(l, Landing::Replace { kind: k, key: at, .. } if k == kind && *at == key)) {
                    set_into(values, sets);
                    continue;
                }
                let held = read(kind, &key);
                let version = match held.as_ref().filter(|_| versions) {
                    None => None,
                    // a record read in a version-matching store replaces only at its version; one
                    // read with none would land blind under a validation the planner credited
                    Some(r) => match r.iter().find(|(f, _)| f == "version") {
                        Some((_, Value::Text(t))) => Some(t.clone()),
                        _ => return Err(format!("replace of {kind} in {arena}: the record read has no version, so the replace cannot be made conditional")),
                    },
                };
                // the record as read, its fields set: the whole record the replace writes
                let mut values: Vec<(String, Value)> = held.unwrap_or_else(|| key.clone());
                set_into(&mut values, sets);
                Landing::Replace { kind: kind.clone(), key, values, version, deadline: None }
            }
            other => return Err(format!("{} of {} in {arena}: an outside store takes inserts, deletes and replaces", other.op(), other.kind())),
        };
        landings.push(landing);
    }
    if let Some(code) = landings.iter().find_map(|l| outside_check(cx, l)) {
        return Err(format!("clause:{code}"));
    }
    for landing in landings {
        match adapter.land(landing, cx.now()).await {
            Answer::Landed => {}
            Answer::Rejected(why) => return Err(why),
            Answer::Silence => return Err("no answer (silence)".into()),
        }
    }
    Ok(())
}

/// Supplies a deed's request synchronously inside an execution attempt so callers without
/// `D::Req: Send + Sync` bounds (such as `EachDeed` visitors) can construct `D::Req` on demand
/// from a `Send + Sync` value without holding `D::Req` across `.await`.
pub trait ReqSource<D: Deed> {
    fn with_req<T>(&self, f: impl FnOnce(&D::Req) -> T) -> T;

    /// Optional custom encoder for `Ok(&D::Answer)` when executing under an idempotency key.
    ///
    /// Returns:
    /// - `None` to fall back to the default `OutcomeMode::row_of` encoding;
    /// - `Some(Some(row))` to commit `row` atomically inside the landing transaction;
    /// - `Some(None)` to skip storing in `idempotency_keys` (e.g. non-cacheable responses).
    fn encode_keyed_ok(
        &self,
        _key: &crate::keyed::KeyCtx,
        _ok: &D::Answer,
    ) -> Option<Option<crate::keyed::AnswerRow>> {
        None
    }
}

/// Borrows an existing `&D::Req`.
pub struct DirectReq<'a, D: Deed>(pub &'a D::Req);

impl<D: Deed> ReqSource<D> for DirectReq<'_, D> {
    fn with_req<T>(&self, f: impl FnOnce(&D::Req) -> T) -> T {
        f(self.0)
    }
}

/// Builds `D::Req` on demand from a `Send + Sync` [`mithaq::hooks::Ended`] and a function pointer.
/// Always `Send + Sync` regardless of whether `D::Req` is bounded by `Send + Sync`.
pub struct EndedReq<'a, D: Deed> {
    pub ended: &'a mithaq::hooks::Ended,
    pub build: fn(&mithaq::hooks::Ended) -> Option<D::Req>,
}

impl<D: Deed> ReqSource<D> for EndedReq<'_, D> {
    fn with_req<T>(&self, f: impl FnOnce(&D::Req) -> T) -> T {
        let req = (self.build)(self.ended).expect("EndedReq::build already validated as Some");
        f(&req)
    }
}

/// Controls what outcome types are held across `.await` points during execution: either the full
/// `(D::Answer, D::Rejection)` ([`TypedOutcome`]) or erased `(&'static str, &'static str)`
/// ([`ErasedOutcome`]) so generic `EachDeed` runners stay `Send`.
pub trait OutcomeMode<D: Deed> {
    type Ok;
    type Err;
    fn ok(a: D::Answer) -> Self::Ok;
    fn err(r: D::Rejection) -> Self::Err;
    fn case_name(ok: &Self::Ok) -> &'static str;
    fn rej_code(err: &Self::Err) -> &'static str;
    fn row_of(key: &crate::keyed::KeyCtx, ok: &Self::Ok) -> Option<crate::keyed::AnswerRow>;
    fn row_of_with<Q: ReqSource<D>>(
        _req: &Q,
        key: &crate::keyed::KeyCtx,
        ok: &Self::Ok,
    ) -> Option<crate::keyed::AnswerRow> {
        Self::row_of(key, ok)
    }
}

/// Keeps the deed's concrete `D::Answer` and `D::Rejection`.
pub struct TypedOutcome;

impl<D: Deed> OutcomeMode<D> for TypedOutcome {
    type Ok = D::Answer;
    type Err = D::Rejection;
    fn ok(a: D::Answer) -> Self::Ok {
        a
    }
    fn err(r: D::Rejection) -> Self::Err {
        r
    }
    fn case_name(ok: &Self::Ok) -> &'static str {
        mithaq::inspect::AnswerValue::case(ok)
    }
    fn rej_code(err: &Self::Err) -> &'static str {
        err.code()
    }
    fn row_of(key: &crate::keyed::KeyCtx, ok: &Self::Ok) -> Option<crate::keyed::AnswerRow> {
        Some(crate::keyed::row_of::<D::Answer, D::Rejection>(key, Ok(ok)))
    }
    fn row_of_with<Q: ReqSource<D>>(
        req: &Q,
        key: &crate::keyed::KeyCtx,
        ok: &Self::Ok,
    ) -> Option<crate::keyed::AnswerRow> {
        match req.encode_keyed_ok(key, ok) {
            Some(opt) => opt,
            None => <Self as OutcomeMode<D>>::row_of(key, ok),
        }
    }
}

/// Erases `D::Answer` and `D::Rejection` synchronously into their `'static` case/rejection names.
pub struct ErasedOutcome;

impl<D: Deed> OutcomeMode<D> for ErasedOutcome {
    type Ok = &'static str;
    type Err = &'static str;
    fn ok(a: D::Answer) -> Self::Ok {
        mithaq::inspect::AnswerValue::case(&a)
    }
    fn err(r: D::Rejection) -> Self::Err {
        r.code()
    }
    fn case_name(ok: &Self::Ok) -> &'static str {
        ok
    }
    fn rej_code(err: &Self::Err) -> &'static str {
        err
    }
    fn row_of(_key: &crate::keyed::KeyCtx, _ok: &Self::Ok) -> Option<crate::keyed::AnswerRow> {
        None
    }
}

/// Run one request of `D` under `strat`. The answer is `None` on a fault.
pub async fn execute<D: Deed, S: Store>(cx: &Cx, conn: &mut S, req: &D::Req, strat: Strategy) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
    execute_with::<D, S, DirectReq<'_, D>, TypedOutcome>(cx, conn, &DirectReq(req), strat).await
}

/// Run one ending-deed request of `D` built from `ended` via `build`, returning an erased
/// `(&'static str, &'static str)` outcome so the returned future is `Send` even when `D` comes
/// from an unconstrained `EachDeed` visitor.
pub async fn execute_ended<D: Deed, S: Store>(
    cx: &Cx,
    conn: &mut S,
    ended: &mithaq::hooks::Ended,
    build: fn(&mithaq::hooks::Ended) -> Option<D::Req>,
    strat: Strategy,
) -> (Stats, Option<Result<&'static str, &'static str>>) {
    let src = EndedReq { ended, build };
    execute_with::<D, S, EndedReq<'_, D>, ErasedOutcome>(cx, conn, &src, strat).await
}

/// Run one request of `D` supplied by `req` under `strat`, holding outcomes in `M`.
pub async fn execute_with<D: Deed, S: Store, Q: ReqSource<D>, M: OutcomeMode<D>>(
    cx: &Cx,
    conn: &mut S,
    req: &Q,
    strat: Strategy,
) -> (Stats, Option<Result<M::Ok, M::Err>>) {
    // the one branch a request pays with no observer named
    let Some(obs) = &cx.observer else {
        return run_with::<D, S, Q, M>(cx, conn, req, strat).await;
    };
    let t = std::time::Instant::now();
    let (trips, stmts) = (conn.trips(), conn.statements());
    conn.observe(obs.wants_lock_waits());
    let (st, a) = run_with::<D, S, Q, M>(cx, conn, req, strat).await;
    conn.observe(false);
    let locks = conn.take_waits();
    let took = t.elapsed();
    use crate::observe::{Decided, Landing, Outcome};
    let decided = match (&a, &st.outside_type, &st.fault) {
        (Some(Ok(x)), _, _) => Decided::Case(M::case_name(x)),
        (Some(Err(r)), _, _) => Decided::Refused(M::rej_code(r)),
        (None, Some(_), _) => Decided::OutsideType,
        (None, None, f) => Decided::Failed(f.as_deref().unwrap_or("no answer")),
    };
    let landing = if st.landing_fn.is_none() && st.landing.as_deref().is_none_or(str::is_empty) {
        Landing::Nothing
    } else if let Some(why) = st.symbolic.as_deref().or(st.fallback.as_deref()) {
        Landing::Slow(why)
    } else if st.hot {
        Landing::Slow("a hot key: the locking form")
    } else if !st.concrete {
        Landing::Slow("the engine")
    } else if st.filled {
        Landing::Filled
    } else {
        Landing::Compiled
    };
    let logged = req.with_req(|r| mithaq::inspect::RawRequest::logged(r));
    let o = Outcome {
        deed: D::NAME,
        decided,
        locks: &locks,
        trips: conn.trips() - trips,
        statements: conn.statements() - stmts,
        attempts: st.retries + 1,
        retried: &st.conflicts,
        landing,
        took,
        logged: &logged,
        fault: st.fault_detail.as_ref(),
    };
    // the observer cannot change the answer: a panic in it is dropped
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| obs.decided(&o)));
    (st, a)
}

async fn run_with<D: Deed, S: Store, Q: ReqSource<D>, M: OutcomeMode<D>>(
    cx: &Cx,
    conn: &mut S,
    req: &Q,
    strat: Strategy,
) -> (Stats, Option<Result<M::Ok, M::Err>>) {
    // a request outside its type is refused at the boundary, by name, before any decision: here,
    // the one entry of `Planned` and of the engine under every strategy
    let (outside, substs) = req.with_req(|r| {
        if let Some(why) = mithaq::inspect::RawRequest::outside_type(r) {
            (Some(why), Vec::new())
        } else {
            (None, input_substs(r))
        }
    });
    if let Some(why) = outside {
        return (Stats { outcome: "outside its type".into(), outside_type: Some(why), ..Default::default() }, None);
    }
    // the request's input values, in scope for its landing builds ('s, under `Planned`)
    INPUT_VALS.scope(substs, dispatch_with::<D, S, Q, M>(cx, conn, req, strat)).await
}

async fn dispatch_with<D: Deed, S: Store, Q: ReqSource<D>, M: OutcomeMode<D>>(
    cx: &Cx,
    conn: &mut S,
    req: &Q,
    strat: Strategy,
) -> (Stats, Option<Result<M::Ok, M::Err>>) {
    if strat == Strategy::Planned {
        return crate::fast::execute_with::<D, S, Q, M>(cx, conn, req).await;
    }
    conn.engine_with::<D, Q, M>(cx, req, strat).await
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetGuard {
    pub input: Option<(String, String)>,
    pub kind: Option<(mithaq::inspect::Expr, String, String)>,
}

/// (Lean with the store's unconditional backing) The selections each deed's landing re-reads as one
/// aggregate: `mithaq_planner::export::value_reads::store_backed_value_reads` per trace.
pub fn value_reads(ix: &Index, dep: &Deployment, traces: &[mithaq::inspect::DeedTrace]) -> BTreeMap<&'static str, Vec<(SelRef, mithaq::inspect::AggOp, Option<String>)>> {
    let mut out: BTreeMap<&'static str, Vec<(SelRef, mithaq::inspect::AggOp, Option<String>)>> = BTreeMap::new();
    for t in traces {
        let v = mithaq_planner::export::value_reads::store_backed_value_reads(ix, dep, t);
        if !v.is_empty() {
            out.insert(t.name, v);
        }
    }
    out
}


/// The checker's view, built once: the index from every path of every deed, the guarantees, and
/// `Narrow`'s read-lock plan per deed.
pub fn checker(cat: &Catalog, dep: &Deployment) -> (Index, Vec<(Guarantee, Vec<Vec<Lit>>, u32)>, BTreeMap<&'static str, NarrowPlan>) {
    let every: Vec<DeedTrace> = cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
    let ix = Index::build(&every, dep);
    let mut plans = BTreeMap::new();
    for t in &every {
        let mut p = ix.narrow_plan(t);
        // the traced paths, for the request-time plan compiled from them
        p.compiled = Some(ix.compiled(t));
        plans.insert(t.name, p);
    }
    let guarantees = cat
        .constraints
        .iter()
        .map(|g| {
            let g2 = Guarantee { name: g.name, on: g.on, refuses: g.refuses, at: g.at.clone(), test: g.test };
            let (depth, alts) = trace_constraint(&g2);
            (g2, alts, depth)
        })
        .collect();
    (ix, guarantees, plans)
}
