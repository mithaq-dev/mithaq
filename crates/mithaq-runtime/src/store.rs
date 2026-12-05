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
use std::sync::Arc;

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
pub trait Store: Sized + 'static {
    /// The store's read plan for a deed, compiled once from its traced paths.
    type Reads: Send + Sync + 'static;
    /// A landing compiled for one path and one order of its values.
    type Landing: Send + Sync + 'static;
    /// A landing bound to one request's values, ready to send.
    type Call: Clone;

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
    async fn read_plan(&mut self, reads: &Self::Reads, ins: &Inputs, snap: &mut CSnap, st: &mut Stats, db_us: &mut u64) -> Result<(), String>;
    /// The reads a run missed, in this store, fetched in one round and merged. `again`: every read
    /// of the earlier rounds (the plan's, and the misses fetched before), sent again in the same
    /// round, and this store's records in `snap` rebuilt from this round alone: a request's reads
    /// are one moment (the round's snapshot), whatever number of rounds it took.
    async fn fetch(&mut self, cx: &Cx, misses: &[Miss], again: Option<(&Self::Reads, &Inputs, &[Miss])>, snap: &mut CSnap, st: &mut Stats, db_us: &mut u64) -> Result<(), String>;
    /// A selection over another keeper's records whose test this store answers.
    async fn cross(&mut self, cx: &Cx, arena: &str, sel: &SelRef, snap: &mut CSnap, st: &mut Stats) -> Result<(), String>;
    /// The reads a symbolic run of the request missed, fetched in its form (`false`: none sent).
    async fn fetch_symbolic(&mut self, cx: &Cx, deed: &str, misses: &[Miss], snap: &mut Snapshot) -> bool;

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
    /// The landing's text for a model (the soundness check compares two).
    fn landing_text(cx: &Cx, deed: &str, m: (&[Asked], &[LockRef], &[W])) -> Result<String, String>;
    /// The soundness check: the call is the one built for this model (`Err`: what differs).
    fn verify(cx: &Cx, deed: &str, m: (&[Asked], &[LockRef], &[W]), call: &Self::Call) -> Result<(), String>;
    /// How a call is shown: its creation and its call with values.
    fn shown(call: &Self::Call) -> (String, String);
    /// The call as the store can run it again (the scan detector), where kept.
    fn replay_landing(_call: &Self::Call) -> Option<String> {
        None
    }
    /// Send the landing (its own transaction).
    async fn land(&mut self, call: &Self::Call) -> Result<(), Failure>;

    /// The store's engine for what the plain run does not take: a retry after a conflict (the
    /// landing's locks taken before reading again), the strategies other than `Planned`.
    async fn engine<D: Deed>(&mut self, cx: &Cx, req: &D::Req, strat: Strategy) -> (Stats, Option<Result<D::Answer, D::Rejection>>);

    /// The retry after the plain run's landing failed: the engine, told so (a store that learns its
    /// hot keys counts the conflict on the keys that landing locks). `prior`: the conflicts the
    /// attempts before this retry met (its stats start with them, so a conflict the engine counts
    /// to its cap — a second `lock timeout` — counts the earlier attempt's too).
    async fn retry<D: Deed>(&mut self, cx: &Cx, req: &D::Req, _prior: &[String]) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
        self.engine::<D>(cx, req, Strategy::Planned).await
    }

    /// A request one of whose keys is hot (its landings kept failing on it lately): it starts in
    /// the locking form, the engine's, those keys locked with its reads.
    fn starts_locked(&self, _deed: &str, _ins: &Inputs) -> bool {
        false
    }

    /// A request's reads end: the transaction they shared is committed.
    async fn end_reads(&mut self) {}

    /// Which of a request's landing locks its request alone names (keys that can be locked before
    /// the reads), for the report.
    fn learn_keys(_cx: &Cx, _deed: &str, _ins: &Inputs, _m: (&[Asked], &[LockRef], &[W])) {}

    /// The arena's answers store: the row stored under (caller, key), its fingerprint and answer,
    /// whatever its expiry. A store keeping no answers says so.
    async fn answer_of(&mut self, _caller: &str, _key: &str) -> Result<Option<(Vec<u8>, crate::keyed::StoredAnswer)>, String> {
        Err("this store keeps no answers".into())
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
    async fn keep_answer(&mut self, _row: &crate::keyed::AnswerRow) -> Result<bool, String> {
        Err("this store keeps no answers".into())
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
