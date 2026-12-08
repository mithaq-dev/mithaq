//! What the service is told of each request: one `Outcome` per request, given to the `Observer` the
//! service names where it starts the runtime (`Cx::observed_by`). A deed's author writes nothing
//! for it.
//!
//! A panic in it is caught and dropped. With no observer named, a request costs one branch more
//! (`cx::execute`), and the adapter sends what it sent before.

use mithaq::inspect::Value;
use std::time::Duration;

/// One request, as the service is told it.
#[derive(Debug)]
pub struct Outcome<'a> {
    pub deed: &'static str,
    pub decided: Decided<'a>,
    /// Each lock the landing took (each attempt's, in the order taken) and how long it waited.
    pub locks: &'a [LockWait],
    /// Round trips to the store (prepares included) and statements sent (`BEGIN` and `COMMIT`
    /// included; a landing is one statement, its function's creation another).
    pub trips: u64,
    pub statements: u64,
    pub attempts: u64,
    pub retried: &'a [String],
    pub landing: Landing<'a>,
    pub took: Duration,
    /// The request's fields marked `#[logged]`, by name, in their order, and nothing else of it.
    pub logged: &'a [(&'static str, Value)],
    /// Structured metadata for a backing-store fault when `decided` is [`Decided::Failed`].
    pub fault: Option<&'a crate::app::FaultDetail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decided<'a> {
    /// The case taken: the answer's variant (`#[derive(Answer)]` enum), or `ok`.
    Case(&'static str),
    /// A premise's refusal: its code (never the values it carries).
    Refused(&'static str),
    /// Refused at the boundary, outside its type (by name, before any decision).
    OutsideType,
    /// No answer: the runtime's own fault.
    Failed(&'a str),
}

/// How the request's writes landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landing<'a> {
    /// Nothing to land (a refusal, a path that writes nothing, a landing in a fake keeper).
    Nothing,
    /// The path's compiled landing, its values from the path's program.
    Compiled,
    /// The path's compiled landing, its values from the trace's fill (the model).
    Filled,
    /// The slow path (the symbolic run's values, a landing built for this request, the engine), and
    /// why.
    Slow(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockMode {
    Shared,
    Exclusive,
    /// A row lock (`for no key update`, `for share`, `for update`).
    Row(String),
    /// A key lock per record of a selection, the selection's records taken in one statement.
    PerRecord,
    /// (the engine: a hot key's locking form, a retry) the landing's locks taken before reading,
    /// timed with the read round they open: their waits, and the reads pipelined after them.
    BeforeReads,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockWait {
    /// The key as the landing names it.
    pub key: String,
    pub mode: LockMode,
    pub waited: Duration,
}

pub trait Observer: Send + Sync + 'static {
    fn decided(&self, outcome: &Outcome<'_>);
    /// Whether the record names each lock's wait (`Outcome::locks`): the landing then runs its
    /// timed copy. Not asked for, the landing is the one an unobserved request sends and `locks` is
    /// empty.
    fn wants_lock_waits(&self) -> bool {
        false
    }
}

/// One line per request on standard error.
pub struct Log;

impl Observer for Log {
    fn decided(&self, o: &Outcome<'_>) {
        eprintln!("{}", line(o));
    }
    fn wants_lock_waits(&self) -> bool {
        true
    }
}

/// The `Log` observer's line.
pub fn line(o: &Outcome<'_>) -> String {
    let decided = match o.decided {
        Decided::Case(c) => format!("case:{c}"),
        Decided::Refused(c) => format!("refused:{c}"),
        Decided::OutsideType => "outside_type".into(),
        Decided::Failed(f) => format!("failed:{}", f.lines().next().unwrap_or("")),
    };
    let landing = match o.landing {
        Landing::Nothing => "-".to_string(),
        Landing::Compiled => "compiled".into(),
        Landing::Filled => "filled".into(),
        Landing::Slow(why) => format!("slow({why})"),
    };
    let locks: Vec<String> = o
        .locks
        .iter()
        .map(|l| {
            let m = match &l.mode {
                LockMode::Shared => "s".to_string(),
                LockMode::Exclusive => "x".into(),
                LockMode::Row(m) => m.clone(),
                LockMode::PerRecord => "each".into(),
                LockMode::BeforeReads => "before reads".into(),
            };
            format!("{}[{m}]:{}us", l.key, l.waited.as_micros())
        })
        .collect();
    let logged: Vec<String> = o.logged.iter().map(|(n, v)| format!("{n}:{}", show(v))).collect();
    format!(
        "deed={} decided={decided} landing={landing} attempts={} retried=[{}] trips={} statements={} took={}us locks=[{}] logged=[{}]",
        o.deed,
        o.attempts,
        o.retried.join(","),
        o.trips,
        o.statements,
        o.took.as_micros(),
        locks.join(","),
        logged.join(",")
    )
}

fn show(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        other => format!("{other:?}"),
    }
}

/// Parse the landing's timed answer (`<mode>\t<us>\t<key>`, `conn::Conn::land` when observed).
pub fn lock_wait(raw: &str) -> Option<LockWait> {
    let mut it = raw.splitn(3, '\t');
    let (mode, us, key) = (it.next()?, it.next()?, it.next()?);
    let mode = match mode {
        "shared" => LockMode::Shared,
        "exclusive" => LockMode::Exclusive,
        "each" => LockMode::PerRecord,
        m => LockMode::Row(m.to_string()),
    };
    Some(LockWait { key: key.to_string(), mode, waited: Duration::from_micros(us.parse::<i64>().ok()?.max(0) as u64) })
}

/// Strictly PII-free structured telemetry observer for Mithaq deeds.
///
/// Enabled when either the `tracing` or `metrics` crate feature is active (with optional
/// OpenTelemetry semantic conventions under `feature = "otel"`). Never logs request bind values,
/// `#[logged]` payloads, or raw PostgreSQL error details — only static deed names, outcome
/// classifications, refusal codes, counts, and durations.
#[cfg(any(feature = "tracing", feature = "metrics"))]
#[derive(Clone, Debug)]
pub struct TelemetryObserver {
    lock_waits: bool,
    slow_lock_threshold: Duration,
    db_system: &'static str,
}

#[cfg(any(feature = "tracing", feature = "metrics"))]
impl Default for TelemetryObserver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(feature = "tracing", feature = "metrics"))]
impl TelemetryObserver {
    /// Creates a new [`TelemetryObserver`] with lock-wait collection enabled (`true`), a
    /// default slow-lock warning threshold of `100ms`, and OTel `db.system = "postgresql"`.
    pub fn new() -> Self {
        Self {
            lock_waits: true,
            slow_lock_threshold: Duration::from_millis(100),
            db_system: "postgresql",
        }
    }

    /// Configures whether the runtime should execute timed landing twins (`land_*_t`) to collect
    /// per-lock wait timings (`wants_lock_waits`).
    pub fn with_lock_waits(mut self, enabled: bool) -> Self {
        self.lock_waits = enabled;
        self
    }

    /// Configures the cumulative lock-wait duration above which a deed emits a `WARN` event under
    /// `feature = "tracing"` (default `100ms`).
    pub fn slow_lock_threshold(mut self, threshold: Duration) -> Self {
        self.slow_lock_threshold = threshold;
        self
    }

    /// Configures the OpenTelemetry `db.system` attribute emitted when `feature = "otel"` is
    /// enabled (default `"postgresql"`).
    pub fn db_system(mut self, system: &'static str) -> Self {
        self.db_system = system;
        self
    }
}

#[cfg(any(feature = "tracing", feature = "metrics"))]
impl Observer for TelemetryObserver {
    fn wants_lock_waits(&self) -> bool {
        self.lock_waits
    }

    fn decided(&self, outcome: &Outcome<'_>) {
        let deed_name = outcome.deed;
        let (outcome_label, refusal_code, is_fault): (&'static str, &'static str, bool) =
            match outcome.decided {
                Decided::Case(_) => ("committed", "", false),
                Decided::Refused(code) => ("refused", code, false),
                Decided::OutsideType => ("refused", "outside_type", false),
                Decided::Failed(_) => ("faulted", "", true),
            };
        let retries = outcome.attempts.saturating_sub(1);
        let trips = outcome.trips;
        let duration_secs = outcome.took.as_secs_f64();
        let lock_wait: Duration = outcome.locks.iter().map(|l| l.waited).sum();
        let lock_wait_secs = lock_wait.as_secs_f64();
        let fault_kind: &'static str = if is_fault {
            outcome.fault.map(|d| d.kind.as_str()).unwrap_or("defect")
        } else {
            ""
        };
        let fault_sqlstate: &str = if is_fault {
            outcome.fault.and_then(|d| d.sqlstate.as_deref()).unwrap_or("")
        } else {
            ""
        };

        #[cfg(feature = "tracing")]
        {
            let duration_ms = duration_secs * 1000.0;
            let lock_wait_ms = lock_wait_secs * 1000.0;
            let is_warn = is_fault || retries > 0 || lock_wait >= self.slow_lock_threshold;

            #[cfg(feature = "otel")]
            {
                let otel_status = if is_fault { "ERROR" } else { "OK" };
                let db_system = self.db_system;
                if is_warn {
                    tracing::event!(
                        target: "mithaq::deed",
                        tracing::Level::WARN,
                        {
                            deed.name = deed_name,
                            deed.outcome = outcome_label,
                            deed.refusal_code = refusal_code,
                            deed.retries = retries,
                            deed.trips = trips,
                            duration_ms = duration_ms,
                            lock_wait_ms = lock_wait_ms,
                            fault.kind = fault_kind,
                            fault.sqlstate = fault_sqlstate,
                            db.system = db_system,
                            db.operation.name = deed_name,
                            otel.status_code = otel_status
                        },
                        "deed completed"
                    );
                } else if outcome_label == "refused" {
                    tracing::event!(
                        target: "mithaq::deed",
                        tracing::Level::DEBUG,
                        {
                            deed.name = deed_name,
                            deed.outcome = outcome_label,
                            deed.refusal_code = refusal_code,
                            deed.retries = retries,
                            deed.trips = trips,
                            duration_ms = duration_ms,
                            lock_wait_ms = lock_wait_ms,
                            fault.kind = fault_kind,
                            fault.sqlstate = fault_sqlstate,
                            db.system = db_system,
                            db.operation.name = deed_name,
                            otel.status_code = otel_status
                        },
                        "deed completed"
                    );
                } else {
                    tracing::event!(
                        target: "mithaq::deed",
                        tracing::Level::INFO,
                        {
                            deed.name = deed_name,
                            deed.outcome = outcome_label,
                            deed.refusal_code = refusal_code,
                            deed.retries = retries,
                            deed.trips = trips,
                            duration_ms = duration_ms,
                            lock_wait_ms = lock_wait_ms,
                            fault.kind = fault_kind,
                            fault.sqlstate = fault_sqlstate,
                            db.system = db_system,
                            db.operation.name = deed_name,
                            otel.status_code = otel_status
                        },
                        "deed completed"
                    );
                }
            }

            #[cfg(not(feature = "otel"))]
            {
                let _ = self.db_system;
                if is_warn {
                    tracing::event!(
                        target: "mithaq::deed",
                        tracing::Level::WARN,
                        {
                            deed.name = deed_name,
                            deed.outcome = outcome_label,
                            deed.refusal_code = refusal_code,
                            deed.retries = retries,
                            deed.trips = trips,
                            duration_ms = duration_ms,
                            lock_wait_ms = lock_wait_ms,
                            fault.kind = fault_kind,
                            fault.sqlstate = fault_sqlstate
                        },
                        "deed completed"
                    );
                } else if outcome_label == "refused" {
                    tracing::event!(
                        target: "mithaq::deed",
                        tracing::Level::DEBUG,
                        {
                            deed.name = deed_name,
                            deed.outcome = outcome_label,
                            deed.refusal_code = refusal_code,
                            deed.retries = retries,
                            deed.trips = trips,
                            duration_ms = duration_ms,
                            lock_wait_ms = lock_wait_ms,
                            fault.kind = fault_kind,
                            fault.sqlstate = fault_sqlstate
                        },
                        "deed completed"
                    );
                } else {
                    tracing::event!(
                        target: "mithaq::deed",
                        tracing::Level::INFO,
                        {
                            deed.name = deed_name,
                            deed.outcome = outcome_label,
                            deed.refusal_code = refusal_code,
                            deed.retries = retries,
                            deed.trips = trips,
                            duration_ms = duration_ms,
                            lock_wait_ms = lock_wait_ms,
                            fault.kind = fault_kind,
                            fault.sqlstate = fault_sqlstate
                        },
                        "deed completed"
                    );
                }
            }
        }

        #[cfg(feature = "metrics")]
        {
            metrics::histogram!(
                "mithaq_deed_duration_seconds",
                "deed" => deed_name,
                "outcome" => outcome_label
            )
            .record(duration_secs);
            if self.lock_waits || !outcome.locks.is_empty() {
                metrics::histogram!(
                    "mithaq_deed_lock_wait_seconds",
                    "deed" => deed_name
                )
                .record(lock_wait_secs);
            }
            metrics::counter!(
                "mithaq_deed_total",
                "deed" => deed_name,
                "outcome" => outcome_label,
                "refusal_code" => refusal_code
            )
            .increment(1);
            if retries > 0 {
                metrics::counter!(
                    "mithaq_deed_retries_total",
                    "deed" => deed_name
                )
                .increment(retries);
            }
        }

        #[cfg(not(feature = "tracing"))]
        let _ = (trips, is_fault, fault_kind, fault_sqlstate, self.db_system);
    }
}

#[cfg(all(test, any(feature = "tracing", feature = "metrics")))]
mod telemetry_tests {
    use super::*;

    #[test]
    fn telemetry_observer_config_and_outcomes() {
        let obs = TelemetryObserver::new()
            .with_lock_waits(false)
            .slow_lock_threshold(Duration::from_millis(25))
            .db_system("sqlite");
        assert!(!obs.wants_lock_waits());
        assert_eq!(obs.db_system, "sqlite");

        let obs_default = TelemetryObserver::default();
        assert!(obs_default.wants_lock_waits());
        assert_eq!(obs_default.db_system, "postgresql");

        let locks = [LockWait {
            key: "Item#row|1".into(),
            mode: LockMode::Exclusive,
            waited: Duration::from_millis(50),
        }];
        let logged = [("secret", Value::Text("do-not-emit".into()))];
        let detail = crate::app::FaultDetail {
            kind: crate::app::FaultKind::Constraint,
            sqlstate: Some("23505".into()),
            constraint: Some("items_pkey".into()),
            during_commit: true,
            message: "duplicate key".into(),
        };

        for decided in [
            Decided::Case("ok"),
            Decided::Refused("OutOfStock"),
            Decided::OutsideType,
            Decided::Failed("detail=secret-pii"),
        ] {
            let o = Outcome {
                deed: "reserve_item",
                decided,
                locks: &locks,
                trips: 2,
                statements: 3,
                attempts: 2,
                retried: &["recheck:qty".into()],
                landing: Landing::Compiled,
                took: Duration::from_millis(75),
                logged: &logged,
                fault: matches!(decided, Decided::Failed(_)).then_some(&detail),
            };
            obs.decided(&o);
        }
    }
}
