//! The engine: a request of a deed on Postgres, under every strategy. The `Records` arena is a
//! Postgres database (reached through the round-trip-counting `Conn`); `Media` and `Payments` are
//! the failing fakes of `fakes.rs`. The strategies:
//!
//! - `Planned`: reads round by round (dependent reads by subquery in the same round), each round in
//!   a read-only repeatable-read snapshot; the decision; one landing statement (a `DO` block) with
//!   the locks and re-checks the checker chose. A failed re-check retries; the retry takes the
//!   landing's locks before reading (the hot key escalates).
//! - `Narrow`: lock as you read. The read rounds run in a transaction and take `FOR SHARE` / `FOR
//!   NO KEY UPDATE` / `FOR UPDATE` on exactly the records each guarded premise depends on (records
//!   found through another read included), and the key lock of a selection or keyed read whose
//!   record could be inserted (the phantom case). The landing re-checks only premises those locks
//!   do not cover, and commits in the same trip. Locks are held across one round trip.
//! - `Locking`: every record read `FOR UPDATE`; the writes, the guarantees' clauses and commit in
//!   one trip.
//! - `Serializable`: a serializable transaction, retried on a serialization failure.
//! - `Unprotected`: one read-committed transaction, no locks, no re-checks, no clauses.


use mithaq_runtime::cx::*;

use mithaq_runtime::{key_of, Memory};
use mithaq::*; use mithaq::inspect::*;
use crate::sql::{self, Part, Protect};
use mithaq_planner::*;
use crate::conn::Conn;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use std::sync::Mutex;


static AHEAD: std::sync::LazyLock<Mutex<std::collections::HashMap<String, (Vec<Vec<usize>>, bool)>>> = std::sync::LazyLock::new(Default::default);

/// What a request's run of a round shows of the request: where it asked a question it could answer
/// and the answer, and what it missed (kinds, selections' sites).
fn ahead_key<T>(r: &RealRun<T>) -> String {
    let mut k = String::new();
    for a in r.asked.iter().filter(|a| a.real) {
        k += &format!("{}={};", a.at, a.answer);
    }
    for m in &r.misses {
        match m {
            Miss::Rec { kind, .. } | Miss::Derived { kind, .. } => k += kind,
            Miss::Sel { sel } | Miss::SelDerived { sel } => k += &sel.site,
        }
        k.push(',');
    }
    k
}

/// How many runs of the deed may look ahead for the reads of a round (every question the decision
/// can ask answered each way at least once, `Tracing::Cover`).
const LOOK_AHEAD: usize = 64;


/// Hot keys, learned. A request on a hot key starts in the locking form: its hot keys locked with
/// its reads, in one sorted pass; the landing tries the rest (`Landing::try_body`). Keys a landing
/// names by values it read (a stored record's, a selection's per record) are not known before the
/// reads: not learned.
pub mod hot {
    use mithaq_runtime::fast::Inputs;
    use std::collections::{BTreeSet, HashMap, VecDeque};
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};

    pub fn window() -> Duration {
        Duration::from_millis(2000)
    }
    /// Conflicts within the window that make a key hot.
    pub fn hot_after() -> usize {
        3
    }
    pub const HOT_FOR: Duration = Duration::from_secs(5);
    /// The process's first conflict, for the hot-key log's times.
    static T0: LazyLock<Instant> = LazyLock::new(Instant::now);

    #[derive(Default)]
    struct Heat {
        seen: VecDeque<Instant>,
        hot_until: Option<Instant>,
    }

    /// Per deed, the key locks' shapes over the request's fields; per (deed, key), its conflicts.
    static SHAPES: LazyLock<Mutex<HashMap<String, BTreeSet<String>>>> = LazyLock::new(Default::default);
    static HEAT: LazyLock<Mutex<HashMap<(String, String), Heat>>> = LazyLock::new(Default::default);

    /// The request's values by field, as a landing's literals spell them.
    fn values(ins: &Inputs) -> Vec<(&'static str, String)> {
        ins.0
            .iter()
            .filter_map(|(f, v)| match v {
                mithaq::inspect::Value::Text(t) if !t.contains('\'') && !t.is_empty() => Some((*f, t.clone())),
                mithaq::inspect::Value::Int(i) => Some((*f, i.to_string())),
                _ => None,
            })
            .collect()
    }

    /// The exclusive key locks of a landing's lock statements (`locks_sql`): the elements of its
    /// sorted pass's exclusive array, or its one lock; and its shared ones (`hot_shared`).
    fn exclusive(locks_sql: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for l in locks_sql {
            if let Some(i) = l.find("unnest(ARRAY[") {
                let rest = &l[i + "unnest(ARRAY[".len()..];
                // the exclusive array: the loop's only one, or the one marked `false`
                let (mut depth, mut start, mut end) = (0i32, 0usize, None);
                let mut parts = Vec::new();
                for (j, c) in rest.char_indices() {
                    match c {
                        '(' | '[' => depth += 1,
                        ')' if depth > 0 => depth -= 1,
                        ']' if depth == 0 => {
                            end = Some(j);
                            break;
                        }
                        ']' => depth -= 1,
                        ',' if depth == 0 => {
                            parts.push(rest[start..j].trim().to_string());
                            start = j + 1;
                        }
                        _ => {}
                    }
                }
                let Some(end) = end else { continue };
                parts.push(rest[start..end].trim().to_string());
                let after = &rest[end..];
                let shared = after.starts_with("]), true") || (l.contains("pg_advisory_xact_lock_shared(_k); END LOOP") && !l.contains("IF _s"));
                // a writer's shared key is learned too, and a hot one is taken exclusively in the
                // locking form: writers of one record conflict on its row, not on the key, and a
                // hot key makes them go one at a time from their reads
                {
                    out.extend(parts);
                }
                // the one pass's second array (the shared keys), when the first is the exclusive one
                if !shared {
                    if let Some(j) = after.find("SELECT unnest(ARRAY[") {
                        out.extend(exclusive(&[format!("x {}", &after[j..])]));
                    }
                }
            } else if let Some(i) = l.find("PERFORM pg_advisory_xact_lock(") {
                let rest = &l[i + "PERFORM pg_advisory_xact_lock(".len()..];
                if let Some(j) = rest.find(");") {
                    out.push(rest[..j].to_string());
                }
            } else if let Some(i) = l.find("PERFORM pg_advisory_xact_lock_shared(").filter(|_| true) {
                let rest = &l[i + "PERFORM pg_advisory_xact_lock_shared(".len()..];
                if let Some(j) = rest.find(");") {
                    out.push(rest[..j].to_string());
                }
            }
        }
        out
    }

    /// A lock's shape over the request's fields: every value literal one of the request's (the
    /// separator and the kind's name stay); `None` where a value comes from elsewhere (read, computed).
    fn shape(lock: &str, vals: &[(&'static str, String)]) -> Option<String> {
        if ["SELECT", "CASE", "r1.", "_k", " d.", " g."].iter().any(|x| lock.contains(x)) || lock.contains(|c: char| c == '$') {
            return None;
        }
        let mut out = String::new();
        let mut rest = lock;
        let mut n = 0;
        let mut named = 0;
        while let Some(i) = rest.find('\'') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let j = after.find('\'')?;
            let lit = &after[..j];
            // a key part's `NULL` mark (`sql::NULL_PART`): fixed text, as the separator
            if format!("'{lit}'") == crate::sql::NULL_PART {
                out.push_str(&format!("'{lit}'"));
                rest = &after[j + 1..];
                continue;
            }
            n += 1;
            match vals.iter().find(|(_, v)| v == lit) {
                Some((f, _)) if n > 2 => {
                    out.push_str(&format!("'{{{f}}}'"));
                    named += 1;
                }
                _ if n <= 2 => out.push_str(&format!("'{lit}'")),
                _ => return None,
            }
            rest = &after[j + 1..];
        }
        out.push_str(rest);
        // a value written as a number (an instant, a count) is computed, never the request's
        let unquoted = out.split('\'').step_by(2).any(|x| x.as_bytes().windows(2).any(|w| w[0] == b'(' && (w[1].is_ascii_digit() || w[1] == b'-')));
        (named > 0 && !unquoted).then_some(out)
    }

    fn fill(shape: &str, vals: &[(&'static str, String)]) -> Option<String> {
        let mut s = shape.to_string();
        while let Some(i) = s.find("'{") {
            let j = s[i..].find("}'")? + i;
            let f = &s[i + 2..j];
            let v = &vals.iter().find(|(n, _)| *n == f)?.1;
            s.replace_range(i..j + 2, &format!("'{v}'"));
        }
        Some(s)
    }

    /// A landing of `deed` failed (a conflict): its request-keyed locks learned, each counted.
    pub fn note(deed: &str, ins: &Inputs, locks_sql: &[String]) {
        if hot_after() == 0 {
            return;
        }
        let vals = values(ins);
        let now = Instant::now();
        LazyLock::force(&T0);
        for lock in exclusive(locks_sql) {
            let Some(sh) = shape(&lock, &vals) else { continue };
            SHAPES.lock().unwrap().entry(deed.to_string()).or_default().insert(sh);
            let mut heat = HEAT.lock().unwrap();
            let h = heat.entry((deed.to_string(), lock.clone())).or_default();
            h.seen.push_back(now);
            while h.seen.front().is_some_and(|t| now.duration_since(*t) > window()) {
                h.seen.pop_front();
            }
            if h.seen.len() >= hot_after() {
                let _was = h.hot_until.is_some_and(|t| t > now);
                h.hot_until = Some(now + HOT_FOR);
            }
        }
    }

    /// The request's hot keys, as the statement that locks them in one sorted pass (`None`: none hot).
    pub fn locks(deed: &str, ins: &Inputs) -> Option<Vec<String>> {
        if hot_after() == 0 {
            return None;
        }
        let shapes = SHAPES.lock().unwrap().get(deed).cloned()?;
        let vals = values(ins);
        let now = Instant::now();
        let heat = HEAT.lock().unwrap();
        let hot: BTreeSet<String> = shapes
            .iter()
            .filter_map(|sh| fill(sh, &vals))
            .filter(|k| heat.get(&(deed.to_string(), k.clone())).and_then(|h| h.hot_until).is_some_and(|t| t > now))
            .collect();
        if hot.is_empty() {
            return None;
        }
        let keys: Vec<String> = hot.into_iter().collect();
        Some(vec![format!(
            "DO $$ DECLARE _k int4; BEGIN FOR _k IN SELECT DISTINCT x FROM unnest(ARRAY[{}]) x ORDER BY x LOOP PERFORM pg_advisory_xact_lock(_k); END LOOP; END $$",
            keys.join(", ")
        )])
    }

    /// Per deed, the shapes of the exclusive key locks its landings took that the request alone
    /// names, and how many of its landings' exclusive locks it does not.
    static STATABLE: LazyLock<Mutex<std::collections::BTreeMap<String, (BTreeSet<String>, usize, usize)>>> = LazyLock::new(Default::default);

    pub fn statable(deed: &str, ins: &Inputs, locks_sql: &[String]) {
        let vals = values(ins);
        let mut m = STATABLE.lock().unwrap();
        let e = m.entry(deed.to_string()).or_default();
        for lock in exclusive(locks_sql) {
            match shape(&lock, &vals) {
                Some(sh) => {
                    e.0.insert(sh);
                }
                None => e.1 += 1,
            }
        }
        e.2 += 1;
    }

    pub fn statable_all() -> Vec<(String, Vec<String>, usize, usize)> {
        STATABLE.lock().unwrap().iter().map(|(d, (s, n, l))| (d.clone(), s.iter().cloned().collect(), *n, *l)).collect()
    }

    /// The deeds and the shapes of their keys learned so far (for the report).
    pub fn learned() -> Vec<(String, Vec<String>)> {
        SHAPES.lock().unwrap().iter().map(|(d, s)| (d.clone(), s.iter().cloned().collect())).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn a_writer_s_shared_key_is_learned_too() {
            // the one pass: an exclusive array, then the writers' shared one
            let sql = vec!["DO $$ DECLARE _k int4; _s bool; BEGIN\n  FOR _k, _s IN SELECT DISTINCT x, s FROM (SELECT unnest(ARRAY[hashtext(concat_ws('|', 'A', ('a')::text))]), false UNION ALL SELECT unnest(ARRAY[hashtext(concat_ws('|', 'Seat', ('e1')::text, ('s1')::text)), hashtext(concat_ws('|', 'B', ('b')::text))]), true) z(x, s) ORDER BY x, s LOOP IF _s THEN PERFORM pg_advisory_xact_lock_shared(_k); ELSE PERFORM pg_advisory_xact_lock(_k); END IF; END LOOP;\nEND $$".to_string()];
            assert_eq!(exclusive(&sql).len(), 3, "{:?}", exclusive(&sql));
            // shared alone: its loop, and its one lock
            assert_eq!(exclusive(&["FOR _k IN SELECT DISTINCT x FROM unnest(ARRAY[k1, k2]) x ORDER BY x LOOP PERFORM pg_advisory_xact_lock_shared(_k); END LOOP;".to_string()]), vec!["k1", "k2"]);
            assert_eq!(exclusive(&["PERFORM pg_advisory_xact_lock_shared(k3);".to_string()]), vec!["k3"]);
        }

        #[test]
        fn a_request_keyed_lock_is_learned_and_filled() {
            let mut a = HashMap::new();
            a.insert("guest", mithaq::inspect::Value::Text("s1".into()));
            a.insert("show", mithaq::inspect::Value::Text("e1".into()));
            let ins = Inputs(a, HashMap::new());
            let sql = vec!["DO $$ DECLARE r1 seats%ROWTYPE; _k int4; BEGIN\n  FOR _k IN SELECT DISTINCT x FROM unnest(ARRAY[hashtext(concat_ws('|', 'Seat', ('e1')::text, ('s1')::text)), CASE WHEN r1.\"id\" IS NOT NULL THEN hashtext(concat_ws('|', 'Sitting#row', (r1.\"id\")::text)) END, hashtext(concat_ws('|', 'SittingQuestion', ('q')::text, ('n')::text))]) x ORDER BY x LOOP PERFORM pg_advisory_xact_lock(_k); END LOOP;\nEND $$".to_string()];
            let ex = exclusive(&sql);
            assert_eq!(ex.len(), 3);
            let vals = values(&ins);
            let sh = shape(&ex[0], &vals).unwrap();
            assert_eq!(sh, "hashtext(concat_ws('|', 'Seat', ('{show}')::text, ('{guest}')::text))");
            assert!(shape(&ex[1], &vals).is_none());
            assert!(shape(&ex[2], &vals).is_none());
            assert!(shape("hashtext(concat_ws('|', 'PaymentRefund', (1799999940000000)::text, ('s1')::text))", &vals).is_none());
            let mut b = HashMap::new();
            b.insert("guest", mithaq::inspect::Value::Text("s2".into()));
            b.insert("show", mithaq::inspect::Value::Text("e1".into()));
            assert_eq!(fill(&sh, &values(&Inputs(b.clone(), HashMap::new()))).unwrap(), "hashtext(concat_ws('|', 'Seat', ('e1')::text, ('s2')::text))");
            // a key whose parts carry their `NULL` mark (D3): the same shape, filled the same
            let marked = crate::sql::key_lock_sql("Seat", &["('e1')::text".into(), "('s1')::text".into()]);
            let msh = shape(&marked, &vals).expect("a marked key's shape");
            assert_eq!(fill(&msh, &values(&Inputs(b, HashMap::new()))).unwrap(), crate::sql::key_lock_sql("Seat", &["('e1')::text".into(), "('s2')::text".into()]));
            for _ in 0..hot_after() {
                note("d", &ins, &sql);
            }
            assert!(locks("d", &ins).unwrap()[0].contains("('s1')"));
        }
    }
}

/// The records and keys this attempt's reads locked (`Narrow`'s coverage).
#[derive(Default)]
pub struct Taken {
    rows: HashSet<(String, String)>,
    keys: HashSet<(String, String)>,
    sels: HashSet<String>,
    /// The locks as statements, in a global order (key locks, then rows by table and key): a
    /// retry takes them first, in that order, so two retries do not deadlock again.
    ordered: std::collections::BTreeSet<(u8, String)>,
}

fn norm_key(kind: &str, key: &[(String, Value)]) -> String {
    let info = kind_info(kind);
    let mut k: Vec<(String, Value)> = key.to_vec();
    if let Some(i) = info {
        k.sort_by_key(|(c, _)| i.key.iter().position(|x| x == c).unwrap_or(99));
    }
    key_text(&k)
}

fn vals_of(key: &[(String, Expr)]) -> Option<Vec<(String, Value)>> {
    key.iter().map(|(c, e)| e.val().map(|v| (c.clone(), v))).collect()
}

impl Taken {
    fn covers(&self, atom: &Atom, answer: usize) -> bool {
        let mut needs = 0;
        let mut leaves = Vec::new();
        for e in atom.exprs() {
            deep_leaves(e, &mut leaves);
        }
        for l in leaves {
            match l {
                Expr::Field { src: Src::Rec { kind, key }, .. } => {
                    needs += 1;
                    match vals_of(key) {
                        Some(k) if self.rows.contains(&(kind.clone(), norm_key(kind, &k))) => {}
                        _ => return false,
                    }
                }
                Expr::Field { src: Src::Aggregate { sel, .. }, .. } => {
                    needs += 1;
                    if !self.sels.contains(&sel_sig(sel)) {
                        return false;
                    }
                }
                _ => {}
            }
        }
        for sel in sels_of(atom) {
            needs += 1;
            if !self.sels.contains(&sel_sig(sel)) {
                return false;
            }
        }
        if let Atom::Exists { kind, key } = atom {
            needs += 1;
            let Some(k) = vals_of(key) else { return false };
            let k = (kind.clone(), norm_key(kind, &k));
            let ok = if answer == 0 { self.rows.contains(&k) } else { self.keys.contains(&k) };
            if !ok {
                return false;
            }
        }
        needs > 0
    }
}

/// A landing's answers row met another under the same key: that request answered.
pub fn answered_elsewhere(code: &str, msg: &str) -> bool {
    code == "23505" && msg.contains("idempotency_keys_pkey")
}

pub fn db_err(e: &tokio_postgres::Error) -> (String, String) {
    match e.as_db_error() {
        Some(d) => (d.code().code().to_string(), d.message().to_string()),
        None => (String::new(), e.to_string()),
    }
}

pub fn retryable(code: &str, msg: &str) -> bool {
    // a write that cannot apply as decided (`unappliable:`) means the world changed under the
    // decision: a conflict, decided again a foreign key's row gone or held under the landing
    // (`23503`): its guard failed a lock wait ended by `lock_timeout` (`55P03`): retried once
    matches!(code, "40001" | "40P01" | "23505" | "23503" | "55P03") || (code == "P0001" && (msg.starts_with("recheck:") || msg.starts_with("unappliable:")))
}

/// The conflict a lock wait ended by `lock_timeout` is named.
pub const LOCK_TIMEOUT: &str = "lock timeout";

/// A second lock wait ended by its deadline: the request ends, named.
pub fn timed_out_twice(conflicts: &[String], now: &str) -> bool {
    now == LOCK_TIMEOUT && conflicts.iter().any(|c| c == LOCK_TIMEOUT)
}

pub fn conflict(code: &str, msg: &str) -> String {
    match code {
        "40P01" => "deadlock".into(),
        "40001" => "serialization".into(),
        "23505" => "unique key".into(),
        "23503" => "foreign key".into(),
        "55P03" => LOCK_TIMEOUT.into(),
        // the re-check or the write by its label (`recheck:one_open_seat`)
        _ => msg.split_whitespace().next().unwrap_or("").to_string(),
    }
}

/// A selection over an outside store whose predicate also reads the database. Its adapter gives
/// its records; one statement asks the database every literal it can state over them, sent as a
/// `VALUES` list (`s`); the rest (a hatch over a field: `in_swept_folder`) is evaluated here; then
/// the selection's order and limit. One round trip (none when the fake holds no record).
pub(crate) async fn cross_select(cx: &Cx, conn: &mut Conn, pg: &sql::Pg<'_>, arena: &str, sel: &SelRef, open: &[String]) -> Result<(Option<String>, Vec<RecVals>, Vec<String>), String> {
    let now = cx.now();
    let all: Vec<RecVals> = cx.outside.get(arena)?.records(now).await?
    .recs
    .remove(&sel.kind)
    .unwrap_or_default();
    let info = kind_info(&sel.kind).ok_or("a kind with no fields")?;
    let ctx = sql::Ctx { elems: vec![(sel.depth, "s".into())], current: true };
    // every literal: its column in the statement, or `None` (evaluated here)
    let cols: Vec<Vec<Option<String>>> = sel.pred.iter().map(|alt| alt.iter().map(|l| pg.atom(&l.atom, l.answer, &ctx)).collect()).collect();
    let stated: Vec<&String> = cols.iter().flatten().flatten().collect();
    let mut sql_text = None;
    let mut answers: Vec<Vec<bool>> = vec![vec![]; all.len()];
    if !all.is_empty() && !stated.is_empty() {
        // the fake's records as one array per field (`unnest`), its answers as booleans
        let arr = |c: &str, t: Ty| -> String {
            let items: Vec<String> = all.iter().map(|r| match r.get(c).unwrap_or(&Value::Null) {
                Value::Null => "NULL".to_string(),
                Value::Int(i) if t == Ty::Instant => format!("\"{}\"", sql::ts_text(*i)),
                Value::Int(i) => i.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Text(x) => format!("\"{}\"", x.replace('\\', "\\\\").replace('"', "\\\"")),
                Value::List(_) => "NULL".to_string(),
            }).collect();
            let ty = match t {
                Ty::Instant => "timestamptz[]",
                Ty::Int => "int8[]",
                Ty::Bool => "boolean[]",
                Ty::Key => "uuid[]",
                _ => "text[]",
            };
            format!("{}::{ty}", sql::quote(&format!("{{{}}}", items.join(","))))
        };
        let names: Vec<String> = info.fields.iter().map(|(c, _)| format!("\"{c}\"")).collect();
        let q = format!(
            "SELECT s.__i, {} FROM unnest({}) WITH ORDINALITY s({}, __i) ORDER BY s.__i",
            stated.iter().map(|c| format!("({c}) IS TRUE")).collect::<Vec<_>>().join(", "),
            info.fields.iter().map(|(c, t)| arr(c, *t)).collect::<Vec<_>>().join(", "),
            names.join(", ")
        );
        let stmt = crate::conn::Stmt::of(&q)?;
        let mut batch: Vec<crate::conn::Stmt> = open.iter().map(|x| if x.starts_with("DO ") { Ok(crate::conn::Stmt::Raw(x.clone())) } else { crate::conn::Stmt::of(x) }).collect::<Result<_, _>>()?;
        batch.push(stmt.clone());
        let res = conn.send(&batch).await.map_err(|e| {
            let (code, msg) = db_err(&e);
            format!("read: {code} {msg}")
        })?;
        for row in res.last().cloned().unwrap_or_default() {
            let i = row[0].as_int().ok_or("a row index")? as usize - 1;
            answers[i] = row[1..].iter().map(|c| *c == Value::Bool(true)).collect();
        }
        sql_text = Some(stmt.show());
    }
    let d = sel.depth;
    // a nested selection the statement found empty for a record kept (`NOT EXISTS`): read, empty,
    // for that record (its signature with the record's values), so the decision's own read of it (a
    // premise per record) is answered too
    let mut empty: Vec<String> = Vec::new();
    let keep: Vec<RecVals> = all
        .into_iter()
        .zip(answers)
        .filter(|(r, got)| {
            let sub = |e: &Expr| -> Option<Expr> {
                match e {
                    Expr::Field { src: Src::Elem { depth, .. }, field, .. } if *depth == d => Some(Expr::Lit(r.get(field).cloned().unwrap_or(Value::Null))),
                    _ => None,
                }
            };
            let mut it = got.iter();
            let mut proved: Vec<String> = Vec::new();
            let kept = sel.pred.iter().zip(&cols).any(|(alt, cs)| {
                alt.iter().zip(cs).fold(true, |ok, (l, c)| {
                    let here = match c {
                        Some(_) => *it.next().unwrap_or(&false),
                        None => l.atom.map(&sub).eval() == Some(l.answer),
                    };
                    if let (true, Atom::NonEmpty(inner), 1) = (here, &l.atom, l.answer) {
                        let mut s = inner.clone();
                        for x in s.pred.iter_mut().flatten() {
                            x.atom = x.atom.map(&sub);
                        }
                        proved.push(sel_sig(&s));
                    }
                    ok && here
                })
            });
            if kept {
                empty.extend(proved);
            }
            kept
        })
        .map(|(r, _)| r)
        .collect();
    // the order and the limit, over the records accepted
    let mut mem = Memory::default();
    mem.recs.insert(sel.kind.clone(), keep);
    let mut every = sel.clone();
    every.pred = vec![vec![]];
    Ok((sql_text, mem.select(&every), empty))
}


/// The statements that open the transaction a strategy reads in (`None`: `Planned` reads outside
/// one, each round one snapshot). A deed that writes nothing (no write site), retried or started
/// hot, reads every round in one snapshot: no landing holds its answer, so its reads must be one
/// moment (in read committed each statement is its own);
pub fn opening(strat: Strategy, escalate: &Option<Vec<String>>, writes_nothing: bool) -> Option<Vec<String>> {
    match (strat, escalate) {
        // its locks already held at the session's level (`session_locks`, sent before): taken again
        // for the transaction (granted at once), the session's let go; the snapshot is the first
        // statement's, taken once every key is held
        (Strategy::Serializable, Some(locks)) => Some(std::iter::once("BEGIN ISOLATION LEVEL SERIALIZABLE".to_string()).chain(locks.iter().cloned()).chain(std::iter::once("SELECT pg_advisory_unlock_all()".to_string())).collect()),
        (Strategy::Planned, None) => None,
        (Strategy::Planned, Some(_)) if writes_nothing && true => Some(vec!["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY".into()]),
        (Strategy::Planned | Strategy::Narrow | Strategy::NarrowChecked, Some(locks)) => Some(std::iter::once("BEGIN".to_string()).chain(locks.iter().cloned()).collect()),
        (Strategy::Serializable, _) => Some(vec!["BEGIN ISOLATION LEVEL SERIALIZABLE".into()]),
        _ => Some(vec!["BEGIN".into()]),
    }
}


/// A landing's lock statements (`locks_sql`) at the session's level: each key waited for and held
/// past the statement (row locks and reads in them end with it).
pub fn session_locks(locks: &[String]) -> String {
    locks.iter().map(|l| l.replace("pg_advisory_xact_lock_shared(", "pg_advisory_lock_shared(").replace("pg_advisory_xact_lock(", "pg_advisory_lock(")).collect::<Vec<_>>().join(";\n")
}

/// Merge one Postgres fetch's results into the snapshot.
#[allow(clippy::too_many_arguments)]
pub fn merge(pg: &sql::Pg, snap: &mut Snapshot, taken: &mut Taken, m: &Miss, parts: &[(Part, String)], results: &[Vec<Vec<Value>>], mode: Option<&str>, key_locked: bool) {
    let locked = mode.is_some();
    let row_lock = |taken: &mut Taken, kind: &str, k: &[(String, Value)]| {
        let key: Vec<(String, Expr)> = k.iter().map(|(c, v)| (c.clone(), Expr::Lit(v.clone()))).collect();
        if let (Some(m), Some(w)) = (mode, pg.key_where(kind, &key, "")) {
            taken.ordered.insert((1, format!("SELECT 1 FROM {} WHERE {w} FOR {m}", pg.table(kind))));
        }
    };
    let mut outer: Vec<(Expr, Value)> = Vec::new();
    for ((part, _), rows) in parts.iter().zip(results) {
        match part {
            Part::Lock => {}
            Part::Outer => {
                if let Miss::SelDerived { sel } = m {
                    let es = sql::outer_unknown(sel);
                    let cells = rows.first().cloned().unwrap_or_default();
                    outer = es.iter().cloned().zip(cells).collect();
                }
            }
            Part::Rows { kind, exact } => {
                let recs: Vec<RecVals> = rows.iter().filter_map(|r| sql::record(kind, r)).map(Rc::new).collect();
                match m {
                    Miss::Rec { kind, key } => {
                        let k = norm_key(kind, key);
                        snap.recs.insert((kind.clone(), key_text(key)), recs.first().cloned());
                        if locked {
                            taken.rows.insert((kind.clone(), k.clone()));
                            row_lock(taken, kind, key);
                        }
                        if key_locked {
                            taken.keys.insert((kind.clone(), k));
                            let vals: Vec<String> = key.iter().map(|(_, v)| format!("({})::text", sql::lit(v))).collect();
                            taken.ordered.insert((0, format!("SELECT pg_advisory_xact_lock({})", sql::key_lock_sql(kind, &vals))));
                        }
                    }
                    Miss::Derived { kind, .. } => {
                        for r in recs {
                            let k = key_of(kind, &r);
                            if locked {
                                taken.rows.insert((kind.clone(), norm_key(kind, &k)));
                                row_lock(taken, kind, &k);
                            }
                            snap.recs.insert((kind.clone(), key_text(&k)), Some(r));
                        }
                    }
                    Miss::Sel { sel } | Miss::SelDerived { sel } => {
                        let sel = if outer.is_empty() { sel.clone() } else { sql::subst_sel(sel, &outer) };
                        let list = if *exact {
                            recs
                        } else {
                            let mut mem = Memory::default();
                            mem.recs.insert(sel.kind.clone(), recs);
                            mem.select(&sel)
                        };
                        for r in &list {
                            let k = key_of(&sel.kind, r);
                            if locked {
                                taken.rows.insert((sel.kind.clone(), norm_key(&sel.kind, &k)));
                                row_lock(taken, &sel.kind, &k);
                            }
                            snap.recs.insert((sel.kind.clone(), key_text(&k)), Some(r.clone()));
                        }
                        if locked && key_locked {
                            taken.sels.insert(sel_sig(&sel));
                            if let Some(l) = pg.sel_key_lock(&sel, &sql::Ctx::default()) {
                                taken.ordered.insert((0, format!("SELECT pg_advisory_xact_lock({l})")));
                            }
                        }
                        snap.sels.insert(sel_sig(&sel), list);
                    }
                }
            }
        }
    }
}

thread_local! {
    /// The next request of a deed through the engine on this thread: starts as a retry does (reads
    /// in a transaction, read committed) and holds on a shared advisory key a race test holds after
    /// its first read statement: (deed, key).
    static HOLD_IN_READS: std::cell::RefCell<Option<(String, i64)>> = const { std::cell::RefCell::new(None) };
}

pub fn hold_in_reads(deed: &str, key: i64) {
    HOLD_IN_READS.with(|h| *h.borrow_mut() = Some((deed.to_string(), key)));
}


/// A decision that lands nothing (an answer with no write, or a refusal) made in a
/// retry's or a hot start's transaction, whose reads were read committed (each statement its own
/// moment): its questions re-checked under its locks, as a landing with no writes, then committed.
enum Settled {
    Committed,
    Retry(String, Vec<String>),
    Fault(String),
}

async fn settle_reads(cx: &Cx, conn: &mut Conn, deed: &str, asked: &[Asked], claims: &[LockRef], taken: &Taken) -> Settled {
    let landing = match sql::landing(&cx.ix, &cx.dep, deed, "Records", &cx.guarantees, asked, &[], &[], &[], claims, &[], Protect::Planned, &|a, n| taken.covers(a, n)) {
        Ok(l) => l,
        Err(e) => {
            let _ = conn.exec("ROLLBACK").await;
            return Settled::Fault(format!("landing (re-checks only): {e}"));
        }
    };
    let sent = if landing.sql.is_empty() { conn.exec("COMMIT").await } else { conn.exec(&format!("{}\nCOMMIT", landing.try_sql)).await };
    match sent {
        Ok(()) => Settled::Committed,
        Err(e) => {
            let _ = conn.exec("ROLLBACK").await;
            let (code, msg) = db_err(&e);
            if retryable(&code, &msg) {
                Settled::Retry(conflict(&code, &msg), landing.locks_sql)
            } else {
                Settled::Fault(format!("landing (re-checks only): {code} {msg}"))
            }
        }
    }
}

/// The engine: the deed run symbolically round by round, the landing built per request.
pub async fn execute_symbolic<D: Deed>(cx: &Cx, conn: &mut Conn, req: &D::Req, strat: Strategy) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
    execute_noting::<D>(cx, conn, req, strat, false, &[]).await
}

/// the engine; `noting`: called after the plain run's landing failed, whose conflict is counted on
/// the keys this request's first landing locks. `prior`: the conflicts of the attempts before this
/// retry (empty otherwise), its stats' own from the start.
pub async fn execute_noting<D: Deed>(cx: &Cx, conn: &mut Conn, req: &D::Req, strat: Strategy, noting: bool, prior: &[String]) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
    let ins = mithaq_runtime::fast::Inputs::of(req);
    // the request's inputs by the names their stand-ins have: `sql::landing` fills them into a
    // declared scan whose predicate names one
    let vals: Vec<(Expr, Value)> = ins.0.iter().map(|(n, v)| (Expr::Input(n.to_string()), v.clone())).collect();
    let start = conn.trips;
    let start_prep = conn.prepares;
    let mut st = Stats { conflicts: prior.to_vec(), ..Default::default() };
    let t_req = std::time::Instant::now();
    let mut db_us: u64 = 0;
    let decides_in = D::In::NAME;
    let plan = cx.plans.get(D::NAME);
    let keeper = cx.dep.keeper("Records").expect("Records");
    let pg = sql::Pg::with_ix(keeper, &cx.ix);
    // a hot key: its locks taken with the first reads
    let mut escalate: Option<Vec<String>> = if strat == Strategy::Planned { hot::locks(D::NAME, &ins).or_else(|| false.then(Vec::new)) } else { None };
    st.hot = escalate.is_some();
    let mut hold = HOLD_IN_READS.with(|h| h.borrow_mut().take_if(|(d, _)| d == D::NAME).map(|x| x.1));
    if hold.is_some() && escalate.is_none() {
        escalate = Some(Vec::new());
    }
    let writes_nothing = D::sites().is_empty();
    let mut answer = None;
    // the landing a unique key (or a write that cannot apply) refused, and why: a retry that
    // decides the same landing again is refused again, so it is a fault, not a third try
    let mut refused_same: Option<(String, String)> = None;
    let mut session_held = false;
    'attempt: for attempt in 0..MAX_TRIES {
        st.retries = attempt;
        // a `Serializable` try after the first: its keys waited for before its snapshot
        if strat == Strategy::Serializable {
            if let Some(locks) = escalate.as_ref().filter(|l| !l.is_empty()) {
                session_held = true;
                if let Err(e) = conn.exec(&session_locks(locks)).await {
                    let _ = conn.exec("SELECT pg_advisory_unlock_all()").await;
                    let (code, msg) = db_err(&e);
                    if retryable(&code, &msg) && !timed_out_twice(&st.conflicts, &conflict(&code, &msg)) {
                        st.conflicts.push(conflict(&code, &msg));
                        continue;
                    }
                    st.fault = Some(format!("serializable keys: {code} {msg}"));
                    break;
                }
            }
        }
        st.reads.clear();
        let mut snap = Snapshot::default();
        let mut taken = Taken::default();
        let mut in_tx = false;
        let mut rounds = 0;
        // the fetches of the earlier rounds outside a transaction: each later round sends them
        // again, and the snapshot's records are this round's alone (one moment)
        let mut earlier_fetches: Vec<(Miss, Vec<(Part, String)>)> = Vec::new();
        // the look-ahead of the last round: its key, and whether it replayed remembered paths
        let mut last_ahead: Option<(String, bool)> = None;
        let r = loop {
            let t = std::time::Instant::now();
            let r = run_real::<D>(req, snap.clone());
            tick(&mut st, "decide", t);
            st.runs += 1;
            // check BEFORE `r.misses.is_empty` so even a zero-read path fetches any declared
            // `value` read's rows into `snap` inside the same snapshot.
            let mut missing_val = Vec::new();
            for (sel, _, _) in cx.value_reads.get(D::NAME).map(|v| v.as_slice()).unwrap_or(&[]) {
                let sel = sql::subst_sel(sel, &vals);
                if !snap.sels.contains_key(&mithaq::inspect::sel_sig(&sel)) {
                    let m = Miss::Sel { sel };
                    if !missing_val.contains(&m) {
                        missing_val.push(m);
                    }
                }
            }
            if r.misses.is_empty() && missing_val.is_empty() {
                break r;
            }
            // another round after a look-ahead: one its full exploration needed too (a read keyed
            // by the deed's own computation) is noted; one the remembered paths did not foresee
            // forgets them, and the next request like this one explores again
            if let Some((k, replayed)) = last_ahead.take() {
                let mut m = AHEAD.lock().unwrap();
                match (replayed, m.get(&k).map(|x| x.1)) {
                    (true, Some(false)) => {
                        m.remove(&k);
                    }
                    (false, Some(_)) => {
                        if let Some(x) = m.get_mut(&k) {
                            x.1 = true;
                        }
                    }
                    _ => {}
                }
            }
            // the reads of this round: those the run missed, and those every other path of the
            // decision would miss over the records read so far (the reads keyed by the request, or
            // by records read, all in the first round)
            let mut r = r;
            if strat == Strategy::Planned {
                let t = std::time::Instant::now();
                // the paths that found reads for a request like this one, remembered (a deed, its
                // round, and what its own run missed and answered): replayed alone
                let key = format!("{}|{rounds}|{}", D::NAME, ahead_key(&r));
                let known = AHEAD.lock().unwrap().get(&key).map(|(p, _)| p.clone());
                let (ahead, useful, runs) = misses_ahead::<D>(req, snap.clone(), LOOK_AHEAD, known.as_deref());
                if known.is_none() {
                    AHEAD.lock().unwrap().insert(key.clone(), (useful, false));
                }
                last_ahead = Some((key, known.is_some()));
                tick(&mut st, "ahead", t);
                st.runs += runs as u64;
                for m in ahead {
                    if !r.misses.contains(&m) {
                        r.misses.push(m);
                    }
                }
            }
            rounds += 1;
            if rounds > 16 {
                st.fault = Some(format!("reads that never resolve: {:?}", r.misses.iter().map(miss_kind).collect::<Vec<_>>()));
                break 'attempt;
            }
            let mut ours = Vec::new();
            let mut by_arena: BTreeMap<String, Vec<Miss>> = BTreeMap::new();
            for m in r.misses {
                let a = cx.dep.arena_of(miss_kind(&m));
                if a == "Records" {
                    ours.push(m);
                } else {
                    by_arena.entry(a).or_default().push(m);
                }
            }
            for (a, ms) in &by_arena {
                // a selection of a fake keeper's records filtered by what the database holds is
                // answered by both (`cross_select`), never by the fake alone
                let (cross, plain): (Vec<Miss>, Vec<Miss>) = ms.iter().cloned().partition(|m| matches!(m, Miss::Sel { sel } | Miss::SelDerived { sel } if reads_another_keeper(sel)));
                if let Err(e) = fake_fetch(cx, a, &mut snap, &plain).await {
                    st.fault = Some(e);
                    break 'attempt;
                }
                // one statement per predicate: a selection ordered or limited otherwise is the same
                // records, ordered and cut here
                let mut base: BTreeMap<String, Vec<RecVals>> = BTreeMap::new();
                for m in &cross {
                    let (Miss::Sel { sel } | Miss::SelDerived { sel }) = m else { continue };
                    let mut plain = sel.clone();
                    plain.order.clear();
                    plain.limit = None;
                    let got = match base.get(&sel_sig(&plain)) {
                        Some(rows) => {
                            let mut mem = Memory::default();
                            mem.recs.insert(sel.kind.clone(), rows.clone());
                            let mut every = sel.clone();
                            every.pred = vec![vec![]];
                            Ok((None, mem.select(&every), vec![]))
                        }
                        None => {
                            let open = if in_tx { vec![] } else { opening(strat, &escalate, writes_nothing).unwrap_or_default() };
                            let got = cross_select(cx, conn, &pg, a, &plain, &open).await;
                            // the transaction is open once a statement went (none, over no records)
                            in_tx |= !open.is_empty() && matches!(&got, Ok((Some(_), _, _)) | Err(_));
                            got
                        }
                        .map(|(sql, rows, empty)| {
                            base.insert(sel_sig(&plain), rows.clone());
                            let mut mem = Memory::default();
                            mem.recs.insert(sel.kind.clone(), rows);
                            let mut every = sel.clone();
                            every.pred = vec![vec![]];
                            (sql, mem.select(&every), empty)
                        }),
                    };
                    match got {
                        Ok((sql, rows, empty)) => {
                            if let Some(sql) = sql {
                                st.reads.push(sql);
                            }
                            for r in &rows {
                                snap.recs.insert((sel.kind.clone(), key_text(&key_of(&sel.kind, r))), Some(r.clone()));
                            }
                            snap.sels.insert(sel_sig(sel), rows);
                            for e in empty {
                                snap.sels.entry(e).or_default();
                            }
                        }
                        Err(e) => {
                            if in_tx {
                                let _ = conn.exec("ROLLBACK").await;
                            }
                            let code = e.strip_prefix("read: ").and_then(|r| r.split(' ').next()).unwrap_or("");
                            if retryable(code, "") {
                                st.conflicts.push(conflict(code, ""));
                                continue 'attempt;
                            }
                            st.fault = Some(e);
                            break 'attempt;
                        }
                    }
                }
            }
            // add any missing declared `value` read's rows into this snapshot round
            for m in missing_val {
                if !ours.contains(&m) {
                    ours.push(m);
                }
            }
            if ours.is_empty() {
                continue;
            }
            let mut stmts: Vec<String> = Vec::new();
            let mut skip = 0;
            // `Planned` reads outside a transaction: one statement is one snapshot; a round of
            // several shares one, `BEGIN.. COMMIT` pipelined with them (below)
            let mut snapshot_tx = false;
            if !in_tx {
                match opening(strat, &escalate, writes_nothing) {
                    None => snapshot_tx = true,
                    Some(open) => {
                        skip = open.len();
                        stmts.extend(open);
                        in_tx = true;
                    }
                }
            }
            let t_fetch = std::time::Instant::now();
            let mut fetches = Vec::new();
            let again = snapshot_tx && !earlier_fetches.is_empty();
            let mut earlier = 0;
            if again {
                for (m, parts) in &earlier_fetches {
                    stmts.extend(parts.iter().map(|(_, s)| s.clone()));
                    fetches.push((m.clone(), parts.clone(), None, false));
                }
                earlier = fetches.len();
            }
            for m in &ours {
                let (row, key) = match strat {
                    Strategy::Locking => (Some("UPDATE"), false),
                    Strategy::Narrow | Strategy::NarrowChecked => match (m, plan) {
                        (Miss::Rec { kind, .. } | Miss::Derived { kind, .. }, Some(p)) => (p.by_key.get(kind).copied(), p.key_locks.contains(kind)),
                        (Miss::Sel { sel } | Miss::SelDerived { sel }, Some(p)) => match p.sels.get(&sel.site) {
                            Some(mode) => (Some(*mode), true),
                            None => (None, false),
                        },
                        _ => (None, false),
                    },
                    _ => (None, false),
                };
                let Some(parts) = pg.fetch_parts(m, row, key) else {
                    // a selection correlated to the records of another selection not fetched yet
                    // (`answers.filter(|a| pin_of(a)..)`: the answer's fields are unknown this
                    // round): the run asks it again, concretely, once those records are in; only a
                    // round with nothing else to fetch is stuck
                    if matches!(m, Miss::SelDerived { .. }) {
                        continue;
                    }
                    st.fault = Some(format!("a read the keeper can't be sent: {m:?}"));
                    break 'attempt;
                };
                stmts.extend(parts.iter().map(|(_, s)| s.clone()));
                fetches.push((m.clone(), parts, row, key));
            }
            if fetches.is_empty() {
                st.fault = Some(format!("a read the keeper can't be sent: {:?}", ours.first()));
                break 'attempt;
            }
            let fetched = stmts.len() - skip;
            st.round_stmts.push(fetched);
            // a hold after the request's first read statement
            let mut held_at = None;
            if in_tx && !snapshot_tx {
                if let Some(k) = hold {
                    let at = if fetched > 1 { skip + 1 } else if rounds > 1 { skip } else { usize::MAX };
                    if at != usize::MAX {
                        stmts.insert(at, format!("SELECT pg_advisory_xact_lock_shared({k}::int8)"));
                        held_at = Some(at);
                        hold = None;
                    }
                }
            }
            if snapshot_tx && fetched > 1 {
                stmts.insert(0, "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY".into());
                skip = 1;
                stmts.push("COMMIT".into());
            }
            // a `DO` block (the locks taken again before a retry's reads) is sent as it is
            let batch: Result<Vec<crate::conn::Stmt>, String> = stmts.iter().map(|x| if x.starts_with("DO ") { Ok(crate::conn::Stmt::Raw(x.clone())) } else { crate::conn::Stmt::of(x) }).collect();
            let batch = match batch {
                Ok(b) => b,
                Err(e) => {
                    st.fault = Some(format!("a statement with a value of no stated type: {e}"));
                    break 'attempt;
                }
            };
            st.reads.push(batch.iter().map(|x| x.show()).collect::<Vec<_>>().join(";\n"));
            tick(&mut st, "fetch", t_fetch);
            let t_db = std::time::Instant::now();
            let sent = conn.send(&batch).await;
            db_us += t_db.elapsed().as_micros() as u64;
            // observed: the locks taken before reading (a hot key's locking form, a retry), timed
            // with the round they open (their waits and the reads pipelined after)
            let locks_first = stmts.iter().filter(|x| x.starts_with("DO ")).count();
            if conn.timed && locks_first > 0 {
                conn.waits.push(mithaq_runtime::observe::LockWait { key: format!("{locks_first} lock statement(s), with the reads after them"), mode: mithaq_runtime::observe::LockMode::BeforeReads, waited: t_db.elapsed() });
            }
            match sent {
                Ok(mut results) => {
                    let t = std::time::Instant::now();
                    if let Some(at) = held_at {
                        if at < results.len() {
                            results.remove(at);
                        }
                    }
                    let mut it = results.into_iter().skip(skip);
                    if again {
                        snap.recs.retain(|(k, _), _| cx.dep.arena_of(k) != "Records");
                    }
                    if snapshot_tx {
                        earlier_fetches.extend(fetches[earlier..].iter().map(|(m, p, _, _)| (m.clone(), p.clone())));
                    }
                    for (m, parts, locked, key) in &fetches {
                        let res: Vec<_> = it.by_ref().take(parts.len()).collect();
                        merge(&pg, &mut snap, &mut taken, m, parts, &res, *locked, *key);
                    }
                    // the records as read, for the set re-checks' values
                    conn.as_read.of_snapshot(&snap, true);
                    tick(&mut st, "merge", t);
                }
                Err(e) => {
                    if in_tx {
                        let _ = conn.exec("ROLLBACK").await;
                    }
                    let (code, msg) = db_err(&e);
                    if retryable(&code, &msg) {
                        if timed_out_twice(&st.conflicts, &conflict(&code, &msg)) {
                            st.fault = Some(format!("lockTimeout: a lock wait ended by its deadline twice ({code} {msg})"));
                            break 'attempt;
                        }
                        st.conflicts.push(conflict(&code, &msg));
                        if matches!(strat, Strategy::Narrow | Strategy::NarrowChecked) {
                            escalate = Some(taken.ordered.iter().map(|(_, s)| s.clone()).collect());
                        }
                        continue 'attempt;
                    }
                    st.fault = Some(format!("read: {code} {msg}"));
                    break 'attempt;
                }
            }
        };
        // A retry or a hot start: its decision re-checked even where it lands
        // nothing (a deed with no write site reads such rounds in one repeatable-read snapshot:
        // `opening`)
        let settles = strat == Strategy::Planned && in_tx && escalate.is_some() && decides_in == "Records" && !writes_nothing;
        let out = match r.out {
            Err(panic) => {
                if in_tx {
                    let _ = conn.exec("ROLLBACK").await;
                }
                st.fault = Some(panic);
                break;
            }
            Ok(Err(rej)) => {
                if settles {
                    match settle_reads(cx, conn, D::NAME, &r.asked, &r.locks, &taken).await {
                        Settled::Committed => {}
                        Settled::Retry(c, locks) => {
                            if timed_out_twice(&st.conflicts, &c) {
                                st.fault = Some("lockTimeout: a lock wait ended by its deadline twice".into());
                                break;
                            }
                            st.conflicts.push(c);
                            escalate = Some(locks);
                            continue;
                        }
                        Settled::Fault(f) => {
                            st.fault = Some(f);
                            break;
                        }
                    }
                } else if in_tx {
                    let _ = conn.exec("COMMIT").await;
                }
                st.outcome = format!("refused {}", rej.code());
                answer = Some(Err(rej));
                break;
            }
            Ok(Ok(a)) => a,
        };
        if decides_in != "Records" {
            // a deed that decides in a fake arena: its landing there, the reads' locks held across it
            let read = |kind: &str, key: &[(String, Value)]| snap.recs.get(&(kind.to_string(), key_text(key))).cloned().flatten().map(|r| r.iter().map(|(f, v)| (f.clone(), v.clone())).collect());
            let res = land_fake(cx, decides_in, &r.writes, &read).await;
            if in_tx {
                let _ = conn.exec("COMMIT").await;
            }
            match res {
                Ok(()) => {
                    st.outcome = "ok".into();
                    answer = Some(Ok(out));
                }
                // the keeper's check refused the record: the deed's refusal
                Err(e) => match e.strip_prefix("clause:").and_then(|c| mithaq_runtime::clause_refusal::<D::Rejection>(&cx.guarantees, c)) {
                    Some(rej) => {
                        st.outcome = format!("refused {}", rej.code());
                        answer = Some(Err(rej));
                    }
                    None => st.fault = Some(format!("{decides_in}: {e}")),
                },
            }
            break;
        }
        let protect = match strat {
            Strategy::Planned => Protect::Planned,
            Strategy::Narrow => Protect::Narrow,
            Strategy::NarrowChecked => Protect::Planned,
            // `Serializable` lands as `Planned` does: its keys (taken before its snapshot) and
            // re-checks
            Strategy::Serializable => Protect::Planned,
            Strategy::Locking => Protect::Clauses,
            Strategy::Unprotected => Protect::Bare,
        };
        let has_writes = r.writes.iter().any(|w| !matches!(w.write, Write::Each { .. }));
        if !has_writes {
            // nothing to land (the rule: a decision that writes nothing is not
            // re-checked), unless its reads were not one moment. Then its answer's
            // reads (the `answered`: each answer field = its value as read) are re-checked beside
            // its questions, under the same locks: an answer that moved is a retry, as a moved
            // question is.
            if settles {
                let asked: Vec<Asked> = { r.asked.iter().chain(&r.answered).cloned().collect() };
                match settle_reads(cx, conn, D::NAME, &asked, &r.locks, &taken).await {
                    Settled::Committed => {}
                    Settled::Retry(c, locks) => {
                        if timed_out_twice(&st.conflicts, &c) {
                            st.fault = Some("lockTimeout: a lock wait ended by its deadline twice".into());
                            break;
                        }
                        st.conflicts.push(c);
                        escalate = Some(locks);
                        continue;
                    }
                    Settled::Fault(f) => {
                        st.fault = Some(f);
                        break;
                    }
                }
            } else if in_tx {
                let _ = conn.exec("COMMIT").await;
            }
            st.outcome = "ok".into();
            answer = Some(Ok(out));
            break;
        }
        mithaq_runtime::fast::hold_before_landing(D::NAME).await;
        let t = std::time::Instant::now();
        let landing = match sql::landing(&cx.ix, &cx.dep, D::NAME, "Records", &cx.guarantees, &r.asked, cx.sets.get(D::NAME).map(|v| v.as_slice()).unwrap_or(&[]), cx.value_reads.get(D::NAME).map(|v| v.as_slice()).unwrap_or(&[]), &vals, &r.locks, &r.writes, protect, &|a, n| taken.covers(a, n)) {
            Ok(l) => l,
            Err(e) => {
                if in_tx {
                    let _ = conn.exec("ROLLBACK").await;
                }
                st.fault = Some(format!("landing: {e}"));
                break;
            }
        };
        tick(&mut st, "landing", t);
        if noting && attempt == 0 && strat == Strategy::Planned {
            hot::note(D::NAME, &ins, &landing.locks_sql);
        }
        // a `Serializable` first try: its keys learnt, its landing not sent
        if strat == Strategy::Serializable && escalate.is_none() && !landing.locks_sql.is_empty() {
            if in_tx {
                let _ = conn.exec("ROLLBACK").await;
            }
            st.conflicts.push("serializable: its keys first".into());
            escalate = Some(landing.locks_sql.clone());
            continue;
        }
        st.rechecks = landing.rechecks.clone();
        st.covered = landing.covered.clone();
        st.owed = landing.owed.len();
        if has_writes {
            st.landing = Some(landing.sql.clone());
        }
        // the landing as its function, called with its values; or the `DO` block
        let t_db = std::time::Instant::now();
        // a retry holds the locks it took before reading: its landing only tries the locks (one it
        // lacks may sort before one it holds); a lock held elsewhere fails it, and the next try
        // takes this landing's set first
        let retrying = (strat == Strategy::Planned || (strat == Strategy::Serializable)) && in_tx && escalate.is_some();
        let (body, do_sql) = if retrying { (landing.try_body.clone(), landing.try_sql.clone()) } else { (landing.body.clone(), landing.sql.clone()) };
        // a keyed request's answer, stored in the landing's transaction
        if let Some(k) = conn.key.clone() {
            conn.carry = Some(mithaq_runtime::keyed::row_of::<D::Answer, D::Rejection>(&k, Ok(&out)));
        }
        let landed = match (landing.sql.is_empty(), false) {
            (true, _) if in_tx => conn.exec("COMMIT").await,
            (true, _) => Ok(()),
            (false, true) => conn.exec(&if in_tx { format!("{do_sql}\nCOMMIT") } else { do_sql.clone() }).await,
            (false, false) => match {
                let t = std::time::Instant::now();
                let f = crate::conn::LandingFn::new(&landing.declare, &body);
                tick(&mut st, "function", t);
                f
            } {
                Ok(f) => {
                    st.landing_fn = Some((f.create.clone(), f.shown.clone()));
                    conn.land(&f, in_tx.then_some("COMMIT")).await
                }
                Err(e) => {
                    if in_tx {
                        let _ = conn.exec("ROLLBACK").await;
                    }
                    st.fault = Some(format!("landing: a value of no stated type: {e}"));
                    break;
                }
            },
        };
        db_us += t_db.elapsed().as_micros() as u64;
        // the landing's round trip, apart
        tick(&mut st, "landing_db", t_db);
        match landed {
            Ok(()) => {
                st.outcome = if landing.owed.is_empty() { "ok".into() } else { "pending".into() };
                answer = Some(Ok(out));
                break;
            }
            Err(e) => {
                if in_tx {
                    let _ = conn.exec("ROLLBACK").await;
                }
                let (code, msg) = db_err(&e);
                if answered_elsewhere(&code, &msg) {
                    st.fault = Some(format!("{} ({code} {msg})", mithaq_runtime::keyed::ANSWERED_ELSEWHERE));
                    break;
                }
                if code == "23505" || code == "23503" || msg.starts_with("unappliable:") {
                    let now = (landing.sql.clone(), conflict(&code, &msg));
                    if refused_same.as_ref() == Some(&now) {
                        st.conflicts.push(now.1);
                        st.fault = Some(format!("landing: {code} {msg} (decided the same after a retry: the decision cannot change)"));
                        break;
                    }
                    refused_same = Some(now);
                }
                if retryable(&code, &msg) {
                    if timed_out_twice(&st.conflicts, &conflict(&code, &msg)) {
                        st.conflicts.push(conflict(&code, &msg));
                        st.fault = Some(format!("lockTimeout: a lock wait ended by its deadline twice ({code} {msg})"));
                        break;
                    }
                    st.conflicts.push(conflict(&code, &msg));
                    if strat == Strategy::Planned {
                        hot::note(D::NAME, &ins, &landing.locks_sql);
                        escalate = Some(landing.locks_sql.clone());
                    }
                    if strat == Strategy::Serializable {
                        escalate = Some(landing.locks_sql.clone());
                    }
                    if matches!(strat, Strategy::Narrow | Strategy::NarrowChecked) {
                        escalate = Some(taken.ordered.iter().map(|(_, s)| s.clone()).collect());
                    }
                    continue;
                }
                if code == "P0001" {
                    if let Some(c) = msg.strip_prefix("clause:") {
                        match mithaq_runtime::clause_refusal::<D::Rejection>(&cx.guarantees, c) {
                            Some(rej) => {
                                st.outcome = format!("refused {c} (clause)");
                                answer = Some(Err(rej));
                            }
                            // a variant with data: decided again (as `f2`)
                            None if D::Rejection::VARIANTS.contains(&c) => {
                                st.conflicts.push(format!("clause:{c}"));
                                escalate = Some(landing.locks_sql.clone());
                                continue;
                            }
                            None => st.fault = Some(format!("the clause refused with {c}, which the deed lacks")),
                        }
                        break;
                    }
                }
                st.fault = Some(format!("landing: {code} {msg}"));
                break;
            }
        }
    }
    if st.outcome.is_empty() && st.fault.is_none() {
        st.fault = Some(format!("gave up after {MAX_TRIES} tries"));
    }
    // no key left held at the session's level (a try that ended before its opening let them go)
    if session_held {
        let _ = conn.exec("SELECT pg_advisory_unlock_all()").await;
    }
    st.trips = conn.trips - start;
    st.prepares = conn.prepares - start_prep;
    st.rust_us = (t_req.elapsed().as_micros() as u64).saturating_sub(db_us);
    (st, answer)
}

/// The tables the runtime itself needs in a database, beside the application's: the steps owed
/// after a commit (the outbox, read by the relay: `crate::relay`) and the removals owed to the
/// object store.
///
/// An outbox row is written only inside its opener's commit, with `saga`, the step (`kind`, `op`,
/// `key`, `fields`), its `endings` and its mark (`mark_kind`, `mark_key`). The relay owns the rest:
/// `state` (`owed`, `landed`, `rejected`, `silent`, `ended`), `next_at` (when it is looked at again;
/// `NULL`: never, the application ends it), `attempts` (sends), `claimed_by` and
/// `claimed_until` (the lease of the relay sending it), `last` (the last answer or ending run).
pub const RUNTIME_TABLES: &str = "CREATE TABLE mithaq_outbox (
  id bigserial PRIMARY KEY,
  saga text NOT NULL DEFAULT '',
  kind text NOT NULL,
  op text NOT NULL,
  key text NOT NULL,
  fields text NOT NULL,
  endings text NOT NULL,
  mark_kind text,
  mark_key text,
  opened_at timestamptz NOT NULL DEFAULT now(),
  state text NOT NULL DEFAULT 'owed' CHECK (state IN ('owed', 'landed', 'rejected', 'silent', 'ended')),
  next_at timestamptz DEFAULT now(),
  attempts int4 NOT NULL DEFAULT 0,
  claimed_by text,
  claimed_until timestamptz,
  last text
);
CREATE INDEX mithaq_outbox_due ON mithaq_outbox (next_at) WHERE state <> 'ended';";


