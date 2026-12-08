//! A store, as the runtime sees it: one trait every adapter implements. The runtime runs a request
//! (the deed on plain values, which store gets which read, retries); the adapter translates the
//! plan into its store's language and speaks to it (statements, landing functions, prepared
//! statements, connections, pipelining, its errors). The runtime knows no store.
//!
//! Each adapter declares its offer (`mithaq_planner::Keeper`: what it keeps and which guards it
//! realizes), which the planner chooses among; this trait is how a request reaches it.

use crate::cx::{Cx, Stats, Strategy};
use crate::fast::Inputs;
use crate::landing::{Model, SlotSrc};
use mithaq::*; use mithaq::inspect::*;
use mithaq_planner::Compiled;
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

/// `Send`-safe record field map (`Arc` counterpart of [`mithaq::inspect::RecVals`]).
pub type SendRec = Arc<HashMap<String, Value>>;

/// Converts a single-thread [`RecVals`] into a [`SendRec`].
pub fn to_send_rec(r: &RecVals) -> SendRec {
    Arc::new((**r).clone())
}

/// Converts a [`SendRec`] into a single-thread [`RecVals`].
pub fn from_send_rec(r: &SendRec) -> RecVals {
    Rc::new((**r).clone())
}

/// Builds a [`SendRec`] from an outside store adapter's [`crate::outside::Fields`].
pub fn as_send_rec(fields: crate::outside::Fields) -> SendRec {
    Arc::new(fields.into_iter().collect())
}

/// `Send`-safe counterpart of [`mithaq::inspect::CSnap`] held across `.await` points.
#[derive(Default, Clone)]
pub struct SendCSnap {
    pub recs: HashMap<(&'static str, Vec<Value>), Option<SendRec>>,
    pub sites: HashMap<String, (Arc<Vec<SendRec>>, Vec<(String, bool)>)>,
    pub sels: HashMap<String, Arc<Vec<SendRec>>>,
    pub aggs: HashMap<String, Arc<Vec<(String, Value)>>>,
}

impl SendCSnap {
    /// Materializes a [`CSnap`] for synchronous concrete execution.
    pub fn to_csnap(&self) -> CSnap {
        CSnap {
            recs: self.recs.iter().map(|(k, v)| (k.clone(), v.as_ref().map(from_send_rec))).collect(),
            sites: self.sites.iter().map(|(k, (rows, ord))| (k.clone(), (Rc::new(rows.iter().map(from_send_rec).collect()), ord.clone()))).collect(),
            sels: self.sels.iter().map(|(k, rows)| (k.clone(), Rc::new(rows.iter().map(from_send_rec).collect()))).collect(),
            aggs: self.aggs.iter().map(|(k, v)| (k.clone(), Rc::new((**v).clone()))).collect(),
        }
    }

    /// Captures a [`CSnap`] into a `Send`-safe [`SendCSnap`].
    pub fn from_csnap(c: &CSnap) -> Self {
        Self {
            recs: c.recs.iter().map(|(k, v)| (k.clone(), v.as_ref().map(to_send_rec))).collect(),
            sites: c.sites.iter().map(|(k, (rows, ord))| (k.clone(), (Arc::new(rows.iter().map(to_send_rec).collect()), ord.clone()))).collect(),
            sels: c.sels.iter().map(|(k, rows)| (k.clone(), Arc::new(rows.iter().map(to_send_rec).collect()))).collect(),
            aggs: c.aggs.iter().map(|(k, v)| (k.clone(), Arc::new((**v).clone()))).collect(),
        }
    }

    /// Inserts a record keyed by `kind`'s key fields.
    pub fn put_rec(&mut self, kind: &'static KindInfo, r: &SendRec) {
        let kv: Vec<Value> = kind.key.iter().map(|c| r.get(*c).cloned().unwrap_or(Value::Null)).collect();
        self.recs.insert((kind.name, kv), Some(r.clone()));
    }

    /// Converts this concrete snapshot into a [`SendSnapshot`] for the symbolic fallback.
    pub fn to_send_snapshot(&self) -> SendSnapshot {
        let mut s = SendSnapshot::default();
        for ((kind, kv), v) in &self.recs {
            if let Some(info) = kind_info(kind) {
                let pairs: Vec<(String, Value)> = info.key.iter().map(|k| k.to_string()).zip(kv.iter().cloned()).collect();
                s.recs.insert((kind.to_string(), key_text(&pairs)), v.clone());
            }
        }
        for (sig, rows) in &self.sels {
            s.sels.insert(sig.clone(), (**rows).clone());
        }
        for (site, figs) in &self.aggs {
            s.aggs.insert(site.clone(), figs.clone());
        }
        s
    }
}

/// `Send`-safe counterpart of [`mithaq::inspect::Snapshot`] held across `.await` points.
#[derive(Default, Clone, Debug)]
pub struct SendSnapshot {
    pub recs: HashMap<(String, String), Option<SendRec>>,
    pub sels: HashMap<String, Vec<SendRec>>,
    pub aggs: HashMap<String, Arc<Vec<(String, Value)>>>,
}

impl SendSnapshot {
    /// Materializes a [`Snapshot`] for synchronous symbolic execution.
    pub fn to_snapshot(&self) -> Snapshot {
        Snapshot {
            recs: self.recs.iter().map(|(k, v)| (k.clone(), v.as_ref().map(from_send_rec))).collect(),
            sels: self.sels.iter().map(|(k, rows)| (k.clone(), rows.iter().map(from_send_rec).collect())).collect(),
            aggs: self.aggs.iter().map(|(k, v)| (k.clone(), Rc::new((**v).clone()))).collect(),
        }
    }

    /// Captures a [`Snapshot`] into a `Send`-safe [`SendSnapshot`].
    pub fn from_snapshot(s: &Snapshot) -> Self {
        Self {
            recs: s.recs.iter().map(|(k, v)| (k.clone(), v.as_ref().map(to_send_rec))).collect(),
            sels: s.sels.iter().map(|(k, rows)| (k.clone(), rows.iter().map(to_send_rec).collect())).collect(),
            aggs: s.aggs.iter().map(|(k, v)| (k.clone(), Arc::new((**v).clone()))).collect(),
        }
    }
}

/// Why a landing did not land, in the runtime's terms.
pub struct Failure {
    /// The store's own words for it (shown in a fault).
    pub text: String,
    /// The conflict's name (`deadlock`, `unique key`, `recheck`, ..), for the statistics.
    pub conflict: String,
    /// A refusal by the store's own keys or a write that cannot apply: if the same decision
    /// meets it again after a retry, the decision cannot change (a fault).
    pub same_matters: bool,
    /// The world changed under the decision: decide again.
    pub retry: bool,
    /// A guarantee's clause refused, with its code.
    pub clause: Option<String>,
    /// Structured metadata for the underlying store error when available.
    pub detail: Option<crate::app::FaultDetail>,
}

/// A landing built for one request (no compiled form for its shape).
pub struct Built<B> {
    pub call: Option<B>,
    /// The landing as the store's text (the statements file shows it).
    pub text: String,
    pub rechecks: Vec<String>,
    pub owed: usize,
}

#[allow(async_fn_in_trait)]
pub trait Store: Send + Sized + 'static {
    /// The store's read plan for a deed, compiled once from its traced paths.
    type Reads: Send + Sync + 'static;
    /// A landing compiled for one path and one order of its values.
    type Landing: Send + Sync + 'static;
    /// A landing bound to one request's values, ready to send.
    type Call: Clone + Send + Sync;

    /// Round trips spent so far on this handle, and those spent preparing.
    fn trips(&self) -> u64;
    fn prepares(&self) -> u64;
    /// Statements sent so far on this handle.
    fn statements(&self) -> u64 {
        0
    }
    /// An observer is told of this request: the store times the locks its landings take
    /// (`take_waits`). Off: it sends what it sent before.
    fn observe(&mut self, _on: bool) {}
    fn take_waits(&mut self) -> Vec<crate::observe::LockWait> {
        vec![]
    }

    /// The read plan of a deed (`later`: what it leaves to a later round, and why; shown).
    fn compile_reads(c: &Compiled, cx: &Cx) -> Self::Reads;
    fn describe_reads(r: &Self::Reads) -> String;

    /// The plan's round: its reads bound to the request's values, sent, merged into `snap`.
    /// `Err`: a fault.
    fn read_plan(&mut self, reads: &Self::Reads, ins: &Inputs, snap: &mut SendCSnap, st: &mut Stats, db_us: &mut u64) -> impl Future<Output = Result<(), String>> + Send;
    /// The reads a run missed, in this store, fetched in one round and merged. `again`: every read
    /// of the earlier rounds (the plan's, and the misses fetched before), sent again in the same
    /// round, and this store's records in `snap` rebuilt from this round alone: a request's reads
    /// are one moment (the round's snapshot), whatever number of rounds it took.
    fn fetch(&mut self, cx: &Cx, misses: &[Miss], again: Option<(&Self::Reads, &Inputs, &[Miss])>, snap: &mut SendCSnap, st: &mut Stats, db_us: &mut u64) -> impl Future<Output = Result<(), String>> + Send;
    /// A selection over another keeper's records whose test this store answers.
    fn cross(&mut self, cx: &Cx, arena: &str, sel: &SelRef, snap: &mut SendCSnap, st: &mut Stats) -> impl Future<Output = Result<(), String>> + Send;
    /// The reads a symbolic run of the request missed, fetched in its form (`false`: none sent).
    fn fetch_symbolic(&mut self, cx: &Cx, deed: &str, misses: &[Miss], snap: &mut SendSnapshot) -> impl Future<Output = bool> + Send;

    /// A landing for this model's path and the order of its values (`Err`: the landing itself
    /// cannot be built; `None`: its shape depends on its values beyond their order).
    fn compile_landing(cx: &Cx, deed: &str, m: &Model) -> Result<Option<Arc<Self::Landing>>, String>;
    /// A request's values fit the compiled landing (its fixed values are the request's).
    fn fits<T: SlotSrc + ?Sized>(l: &Self::Landing, slots: &T) -> bool;
    fn bind<T: SlotSrc + ?Sized>(l: &Self::Landing, slots: &T, owed: &[String]) -> Option<Self::Call>;
    /// The compiled landing's re-checks, text and owed steps.
    fn landing_info(l: &Self::Landing) -> (Vec<String>, String, usize);
    /// A landing built for this request's model alone.
    fn build_landing(cx: &Cx, deed: &str, m: (&[Asked], &[LockRef], &[W])) -> Result<Built<Self::Call>, String>;
    /// The soundness check: the call is the one built for this model (`Err`: what differs).
    fn verify(cx: &Cx, deed: &str, m: (&[Asked], &[LockRef], &[W]), call: &Self::Call) -> Result<(), String>;
    /// How a call is shown: its creation and its call with values.
    fn shown(call: &Self::Call) -> (String, String);
    /// Send the landing (its own transaction).
    fn land(&mut self, call: &Self::Call) -> impl Future<Output = Result<(), Failure>> + Send;

    /// The store's engine for what the plain run does not take: a retry after a conflict (the
    /// landing's locks taken before reading again), the strategies other than `Planned`.
    async fn engine_with<D: Deed, Q: crate::cx::ReqSource<D>, M: crate::cx::OutcomeMode<D>>(
        &mut self,
        cx: &Cx,
        req: &Q,
        strat: Strategy,
    ) -> (Stats, Option<Result<M::Ok, M::Err>>);

    /// Convenience wrapper over [`Store::engine_with`] for a direct `&D::Req` and typed outcome.
    async fn engine<D: Deed>(&mut self, cx: &Cx, req: &D::Req, strat: Strategy) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
        self.engine_with::<D, crate::cx::DirectReq<'_, D>, crate::cx::TypedOutcome>(cx, &crate::cx::DirectReq(req), strat).await
    }

    /// The retry after the plain run's landing failed: the engine, told so (a store that learns its
    /// hot keys counts the conflict on the keys that landing locks). `prior`: the conflicts the
    /// attempts before this retry met (its stats start with them, so a conflict the engine counts
    /// to its cap — a second `lock timeout` — counts the earlier attempt's too).
    async fn retry_with<D: Deed, Q: crate::cx::ReqSource<D>, M: crate::cx::OutcomeMode<D>>(
        &mut self,
        cx: &Cx,
        req: &Q,
        _prior: &[String],
    ) -> (Stats, Option<Result<M::Ok, M::Err>>) {
        self.engine_with::<D, Q, M>(cx, req, Strategy::Planned).await
    }

    /// Convenience wrapper over [`Store::retry_with`] for a direct `&D::Req` and typed outcome.
    async fn retry<D: Deed>(&mut self, cx: &Cx, req: &D::Req, prior: &[String]) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
        self.retry_with::<D, crate::cx::DirectReq<'_, D>, crate::cx::TypedOutcome>(cx, &crate::cx::DirectReq(req), prior).await
    }

    /// A request one of whose keys is hot (its landings kept failing on it lately): it starts in
    /// the locking form, the engine's, those keys locked with its reads.
    fn starts_locked(&self, _deed: &str, _ins: &Inputs) -> bool {
        false
    }

    /// A request's reads end: the transaction they shared is committed.
    fn end_reads(&mut self) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// The arena's answers store: the active (unexpired at `now`, epoch microseconds) row stored
    /// under `(caller, key)`, its fingerprint and answer. A store keeping no answers says so.
    fn answer_of(&mut self, _caller: &str, _key: &str, _now: i64) -> impl Future<Output = Result<Option<(Vec<u8>, crate::keyed::StoredAnswer)>, String>> + Send {
        async { Err("this store keeps no answers".into()) }
    }
    /// The keyed request this handle runs (its key, fingerprint, instant); `None` once it ends.
    fn set_key(&mut self, _k: Option<crate::keyed::KeyCtx>) {}
    fn key(&self) -> Option<&crate::keyed::KeyCtx> {
        None
    }
    /// The answers row the next landing stores in its own transaction (`None`: none);
    /// `answer_carried`: the last landing committed it.
    fn carry_answer(&mut self, _row: Option<crate::keyed::AnswerRow>) {}
    fn answer_carried(&mut self) -> bool {
        false
    }
    /// A refusal, or an answer that lands nothing, stored on its own (its only commit): `false`
    /// where the key holds a row already.
    fn keep_answer(&mut self, _row: &crate::keyed::AnswerRow) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err("this store keeps no answers".into()) }
    }

    /// What this store's profiler offers (`deed profile`); a store that can't says so.
    fn profiling() -> Profiling {
        Profiling::None
    }
}

/// `deed profile` asks every store and prints whatever comes back in one shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profiling {
    /// The store says nothing (the gateway fake).
    None,
    /// Requests counted by kind (the object store fake).
    Counts,
    /// Each statement's plan, rows, buffers and time, the locks a landing takes, the store's own
    /// statement statistics (Postgres: `EXPLAIN (ANALYZE, BUFFERS)` through `auto_explain`,
    /// `pg_locks`, `pg_stat_statements`).
    Plans,
}

/// One statement as a store's profiler saw it.
#[derive(Clone, Debug, Default)]
pub struct StmtProfile {
    pub text: String,
    /// Where it comes from: the deed's source line (a selection's site), a keyed read, a landing's
    /// write or re-check.
    pub origin: String,
    /// The store's plan, as its profiler printed it.
    pub plan: String,
    pub rows: f64,
    pub buffers: i64,
    /// Rows a filter read and dropped.
    pub removed: i64,
    pub ms: f64,
    pub calls: u64,
    pub flags: Vec<String>,
}

/// The one report shape every adapter fills.
#[derive(Clone, Debug)]
pub struct Profiled {
    pub store: String,
    pub can: Profiling,
    pub statements: Vec<StmtProfile>,
    /// Requests by kind (a store that counts).
    pub requests: Vec<(String, u64)>,
    pub notes: Vec<String>,
}

impl Profiled {
    pub fn none(store: &str) -> Profiled {
        Profiled { store: store.into(), can: Profiling::None, statements: vec![], requests: vec![], notes: vec!["this store does not profile".into()] }
    }
}
