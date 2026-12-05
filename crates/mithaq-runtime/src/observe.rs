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
