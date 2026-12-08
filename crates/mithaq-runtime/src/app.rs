//! Mithaq 0.2 plain caller API for in-memory testing (`Venue::in_memory().with(seed)`,
//! `venue.run(deed, req).await?`, `venue.run_with_stats(deed, req).await?`) and shared [`Fault`].

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Mutex;

use mithaq::inspect::{trace_constraint, with_registry, Guarantee, IsolationError, Lit, Registry, RunAnswer, Value};
use mithaq::{Answer as DeedAnswer, AppSpec, Deed, Kind, Out, Req, Request as DeedRequest};
use mithaq_planner::{populate_keeper_from_schema, Deployment, Index, Keeper, Need, Offer};

use crate::cx::Stats;
use crate::{Ctx, Memory};

/// Coarse category of an infrastructure, store, or execution [`Fault`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FaultKind {
    /// Transient capacity, contention, or timeout pressure (safe to retry after backoff, e.g.
    /// SQLSTATE `40001`, `40P01`, `55P03`, `57014`, class `53xxx`, or pool checkout timeout).
    Capacity,
    /// Connectivity, availability, or upstream dependency failure (e.g. SQLSTATE class `08xxx`,
    /// `57P01..=57P05`, I/O / TLS / protocol error, or closed pool).
    Dependency,
    /// Integrity constraint violation raised by the backing store (e.g. SQLSTATE `23505`,
    /// `23514`, `23503`, `23P01`).
    Constraint,
    /// Schema, configuration, validation, or unexpected runtime defect.
    Defect,
}

impl FaultKind {
    /// Low-cardinality static label for structured telemetry (`"capacity"`, `"dependency"`,
    /// `"constraint"`, `"defect"`).
    pub fn as_str(self) -> &'static str {
        match self {
            FaultKind::Capacity => "capacity",
            FaultKind::Dependency => "dependency",
            FaultKind::Constraint => "constraint",
            FaultKind::Defect => "defect",
        }
    }
}

/// Structured metadata describing a backing-store fault without string parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultDetail {
    /// Coarse classification of the fault.
    pub kind: FaultKind,
    /// Backing-store SQLSTATE code when available (e.g. `"23505"`, `"55P03"`, `"57014"`).
    pub sqlstate: Option<String>,
    /// Violated database constraint name when available (e.g. `"coupons_pkey"`).
    pub constraint: Option<String>,
    /// `true` if the fault occurred during the commit/landing phase.
    pub during_commit: bool,
    /// Sanitized human-readable summary (never contains Postgres `DETAIL` payloads).
    pub message: String,
}

/// Infrastructure, startup, or execution fault returned by Mithaq 0.2 runners (`MemoryApp` /
/// `PgApp`). Domain rejections are returned inside `Ok(Err(rejection))`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// A request field held a value outside its declared domain; no decision ran.
    OutsideType(String),
    /// A store error, exhausted retry budget, or runtime defect prevented commit.
    Runtime(String),
    /// A structured backing-store fault carrying [`FaultKind`], SQLSTATE, constraint name, and
    /// commit-phase metadata.
    Store(FaultDetail),
    /// The catalog mixed a `serializable` deed with a `planned` writer of a kind it reads.
    Isolation(IsolationError),
    /// Startup schema verification found a missing or unvalidated unique/FK constraint in Postgres.
    Schema(String),
    /// An outside store the application declares has no adapter, or its adapter does not offer
    /// what the store's declaration promises (`Outsides::check`, at startup); or a deed deciding
    /// in an outside store was run by an application with no adapter keeping it (`PgApp::run`).
    Outside(String),
}

impl Fault {
    /// Returns the coarse [`FaultKind`] of this fault.
    pub fn kind(&self) -> FaultKind {
        match self {
            Fault::Store(d) => d.kind,
            Fault::Outside(_) => FaultKind::Dependency,
            Fault::OutsideType(_) | Fault::Runtime(_) | Fault::Isolation(_) | Fault::Schema(_) => {
                FaultKind::Defect
            }
        }
    }

    /// Returns the structured [`FaultDetail`] when this fault carries store metadata.
    pub fn detail(&self) -> Option<&FaultDetail> {
        match self {
            Fault::Store(d) => Some(d),
            _ => None,
        }
    }

    /// Returns the backing-store SQLSTATE code when available (e.g. `"23505"`, `"55P03"`, `"57014"`).
    pub fn sqlstate(&self) -> Option<&str> {
        self.detail().and_then(|d| d.sqlstate.as_deref())
    }

    /// Returns the violated database constraint name when available.
    pub fn constraint(&self) -> Option<&str> {
        self.detail().and_then(|d| d.constraint.as_deref())
    }

    /// Returns `true` if this fault occurred during the commit/landing phase.
    pub fn is_during_commit(&self) -> bool {
        self.detail().is_some_and(|d| d.during_commit)
    }

    /// Returns a suggested retry delay in seconds for transient capacity faults (`Some(1)` for
    /// [`FaultKind::Capacity`], `None` otherwise).
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self.kind() {
            FaultKind::Capacity => Some(1),
            _ => None,
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::OutsideType(w) => write!(f, "request outside its type: {w}"),
            Fault::Runtime(m) => write!(f, "runtime fault: {m}"),
            Fault::Store(d) => write!(f, "runtime fault: {}", d.message),
            Fault::Isolation(e) => write!(f, "{e}"),
            Fault::Schema(m) => write!(f, "schema verification failed: {m}"),
            Fault::Outside(m) => write!(f, "outside store: {m}"),
        }
    }
}

impl std::error::Error for Fault {}

/// Builds an in-memory seed from plain `#[kind]` structs:
///
/// ```ignore
/// let seed = Seed::new()
///     .put(Room { id: RoomId(10), name: "hall".into(), price: Cents(40), open: true })
///     .put(Wallet { user_id: UserId(1), balance: Cents(100) });
/// let venue = Venue::in_memory().with(seed);
/// ```
#[derive(Default, Clone)]
pub struct Seed {
    mem: Memory,
}

impl Seed {
    /// Starts an empty seed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a plain record struct into the seed.
    pub fn put<K: Kind>(mut self, rec: K) -> Self {
        let map: HashMap<String, Value> = rec
            .values()
            .into_iter()
            .map(|(f, e)| (f, e.val().unwrap_or(Value::Null)))
            .collect();
        self.mem.put(K::INFO.name, Rc::new(map));
        self
    }

    /// Consumes the seed into a [`Memory`] store.
    pub fn into_memory(self) -> Memory {
        self.mem
    }
}

impl From<Seed> for Memory {
    fn from(s: Seed) -> Memory {
        s.mem
    }
}

/// Extension trait adding `Store::in_memory()` to every `#[store]` / `app!` store.
pub trait InMemoryStore: AppSpec {
    /// Creates an in-memory application handle for zero-database unit tests.
    fn in_memory() -> MemoryApp<Self> {
        MemoryApp::new()
    }
}

impl<S: AppSpec> InMemoryStore for S {}

/// In-memory application handle for zero-database unit tests (`Venue::in_memory()`).
pub struct MemoryApp<S: AppSpec> {
    registry: Registry,
    dep: Deployment,
    ix: Index,
    guarantees: Vec<(Guarantee, Vec<Vec<Lit>>, u32)>,
    mem: Mutex<Memory>,
    isolation_error: Option<IsolationError>,
    _store: PhantomData<fn() -> S>,
}

fn memory_deployment(schema: &mithaq::AppSchema, kinds: &[&'static mithaq::inspect::KindInfo]) -> Deployment {
    let mut keeper = Keeper {
        name: "memory",
        offer: Offer {
            width: usize::MAX,
            clauses: vec![],
            readable: true,
            owed: Some("Removal"),
            answers: None,
            realizes: BTreeMap::from([
                (Need::ConditionalLanding, "in-memory clause check"),
                (Need::Uniqueness, "in-memory unique check"),
                (Need::ExclusionByKey, "single-threaded memory"),
                (Need::HoldInputs, "in-memory validation"),
            ]),
            uniques: BTreeMap::new(),
            nullable: BTreeMap::new(),
            foreign_keys: Vec::new(),
            bounds: Vec::new(),
            mechanisms: Default::default(),
        },
        tables: BTreeMap::new(),
        view: None,
    };
    populate_keeper_from_schema(schema, &mut keeper);
    let mut dep = Deployment::default();
    dep.keepers.insert(schema.arena, keeper);
    dep.declare_outside(kinds);
    dep
}

impl<S: AppSpec> MemoryApp<S> {
    /// Constructs a new empty in-memory handle for `S`.
    pub fn new() -> Self {
        let schema = S::schema();
        let cat = S::catalog();
        let dep = memory_deployment(&schema, &cat.kinds);
        let isolation_error = cat.check_isolation().err();
        let (_, ix) = cat.with_registry(|| mithaq_planner::export::trace_and_index(&cat, &dep));
        let registry = cat.registry;
        let guarantees: Vec<(Guarantee, Vec<Vec<Lit>>, u32)> = with_registry(&registry, || {
            cat.constraints
                .into_iter()
                .map(|g| {
                    let (depth, alts) = trace_constraint(&g);
                    (g, alts, depth)
                })
                .collect()
        });
        Self {
            registry,
            dep,
            ix,
            guarantees,
            mem: Mutex::new(Memory::default()),
            isolation_error,
            _store: PhantomData,
        }
    }

    /// Replaces the in-memory store with `seed` (a [`Seed`] or [`Memory`]).
    pub fn with(self, seed: impl Into<Memory>) -> Self {
        *self.mem.lock().unwrap() = seed.into();
        self
    }

    /// Appends a single plain record struct into the in-memory store.
    pub fn put<K: Kind>(self, rec: K) -> Self {
        let map: HashMap<String, Value> = rec
            .values()
            .into_iter()
            .map(|(f, e)| (f, e.val().unwrap_or(Value::Null)))
            .collect();
        self.mem.lock().unwrap().put(K::INFO.name, Rc::new(map));
        self
    }

    /// Checks whether the catalog's SSI isolation guard passed.
    pub fn check_isolation(&self) -> Result<(), IsolationError> {
        match &self.isolation_error {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    /// Runs a deed with a plain request and returns the plain answer or domain rejection.
    pub async fn run<D, R, A>(
        &self,
        deed: D,
        req: R,
    ) -> Result<Result<A, D::Rejection>, Fault>
    where
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        let (_, outcome) = self.run_with_stats(deed, req).await?;
        Ok(outcome)
    }

    /// Runs a deed with a plain request and returns `(Stats, Result<A, D::Rejection>)`.
    pub async fn run_with_stats<D, R, A>(
        &self,
        _deed: D,
        req: R,
    ) -> Result<(Stats, Result<A, D::Rejection>), Fault>
    where
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        if let Some(err) = &self.isolation_error {
            return Err(Fault::Isolation(err.clone()));
        }
        let wrapped = Req::new(req);
        let ctx = Ctx {
            dep: &self.dep,
            ix: &self.ix,
            guarantees: &self.guarantees,
        };
        let (answer, retries, shown) = {
            let mut mem = self.mem.lock().unwrap();
            with_registry(&self.registry, || crate::execute::<D>(&ctx, &mut mem, &wrapped))
        };
        let mut stats = Stats {
            retries: retries as u64,
            landing: (!shown.is_empty()).then_some(shown),
            ..Default::default()
        };
        match answer {
            RunAnswer::Done(out) | RunAnswer::Pending(out, _) => {
                stats.outcome = "done".into();
                Ok((stats, Ok(out.plain())))
            }
            RunAnswer::Refused(rej) => {
                stats.outcome = "refused".into();
                Ok((stats, Err(rej)))
            }
            RunAnswer::OutsideType(why) => Err(Fault::OutsideType(why)),
            RunAnswer::Fault(msg) => Err(Fault::Runtime(msg)),
        }
    }

    /// Returns a cloned snapshot of the current in-memory records (for test assertions).
    pub fn memory(&self) -> Memory {
        self.mem.lock().unwrap().clone()
    }
}

impl<S: AppSpec> Default for MemoryApp<S> {
    fn default() -> Self {
        Self::new()
    }
}

/// Convenience imports for Mithaq 0.2 in-memory testing.
pub mod prelude {
    pub use super::{Fault, FaultDetail, FaultKind, InMemoryStore, MemoryApp, Seed};
}
