//! The SQLite keeper of Mithaq: its [`Offer`], and a runner ([`SqliteApp`]) that lands each deed
//! on a SQLite database.
//!
//! # How a deed runs
//!
//! Every request runs inside one `BEGIN IMMEDIATE` transaction: SQLite's single write lock for the
//! whole database file is taken first, then the deed reads, decides, and its writes are applied,
//! then the transaction commits. No other writer runs between a request's first read and its
//! commit, so:
//!
//! - every lock a deed's design claims (a key, a group, a whole kind) is held, and more: the
//!   database's one write lock conflicts with every other writer (`ExclusionByKey`);
//! - every read and every premise is read under that lock, so it is current at the commit
//!   (`ConditionalLanding`, `HoldInputs`, and the read-set validation `ReadsAfterLocks` asks for);
//! - `UNIQUE` indexes and `FOREIGN KEY`s (`PRAGMA foreign_keys = ON`) refuse what they cover.
//!
//! A request reads only what it asks for: a record by its key (`WHERE id IS ?`), a selection by the
//! equalities its filter pins (`WHERE room_id IS ? AND day IS ?`), the record a write lands on by
//! its key, the records a guarantee (`#[check]`) reads. The in-memory runner
//! ([`mithaq_runtime::land`]) decides and applies the writes over those records alone, and the
//! records it changed are written back. Each `#[index(..)]` and each enforced reference gets an
//! index, so those reads touch the rows they return.
//!
//! A refusal is the deed's own (`world.ensure(.., Refuse::Taken)`, a `#[check(.., refuses = ..)]`
//! guarantee): typed, as on Postgres and in memory. A `UNIQUE` or `FOREIGN KEY` violation the
//! deed declares no refusal for is a [`Fault::Runtime`] naming the constraint, as on Postgres.
//!
//! ```no_run
//! # use mithaq::prelude::*;
//! # use mithaq_sqlite::SqliteStore as _;
//! # #[store(keeper = sqlite)] pub struct Shop;
//! # #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)] pub struct CouponId(pub i64);
//! # #[kind(in = Shop, stored_as = "coupons")] pub struct Coupon { #[key] pub id: CouponId, pub cap: i64, pub used: i64 }
//! # #[derive(Debug, PartialEq, Eq, Rejection)] pub enum Refuse { NoCoupon, CouponSpent }
//! # #[derive(Request)] pub struct UseCoupon { pub coupon: CouponId }
//! # #[deed] pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
//! #     let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
//! #     world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
//! #     world.update(c, |c| c.used += 1);
//! #     Ok(())
//! # }
//! # app! { pub Shop { kinds: [Coupon], deeds: [use_coupon] } }
//! # async fn demo() -> Result<(), mithaq_runtime::Fault> {
//! let app = Shop::sqlite("shop.db")?; // creates the tables, their unique indexes and foreign keys
//! let res: Result<(), Refuse> = app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await?;
//! # let _ = res; Ok(())
//! # }
//! ```

mod reads;

use std::collections::{BTreeMap, HashMap};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};

use mithaq::inspect::{check_constraint, kind_info, run_real, trace_constraint, with_registry, Expr, Guarantee, IsolationError, Lit, RawRequest, RecRef, Registry, RunAnswer, Snapshot, Src, Step, Value, W};
use mithaq::{Answer as DeedAnswer, AppSchema, AppSpec, Deed, Kind, Out, Req, Request as DeedRequest};
use mithaq_planner::{populate_keeper_from_schema, Deployment, Index, Keeper, Mechanisms, Need, Offer};
use mithaq_runtime::cx::Stats;
use mithaq_runtime::{key_of, Ctx, Decided, Fault, Memory};
use rusqlite::{params_from_iter, Connection, ErrorCode, OpenFlags, TransactionBehavior};

use crate::reads::Cache;

/// SQLite: one database file, one writer at a time. Each landing runs inside `BEGIN IMMEDIATE`,
/// so the database's write lock is held from the deed's first read to its commit.
///
/// It offers what that gives, and nothing it does not run: no parent versions (`parentVersionCas`,
/// `raises`, `rises`), no version compare-and-set of its own (`versionCas`), no owed work kept
/// (an outbox), no schema evolution.
pub fn sqlite(tables: &[(&'static str, &'static str)], uniques: &[(&'static str, &[&'static str])]) -> Keeper {
    let mut u: BTreeMap<&'static str, Vec<Vec<&'static str>>> = BTreeMap::new();
    for (k, f) in uniques {
        u.entry(*k).or_default().push(f.to_vec());
    }
    Keeper {
        name: "sqlite",
        offer: Offer {
            width: usize::MAX,
            clauses: vec![],
            readable: true,
            owed: None,
            answers: None,
            realizes: BTreeMap::from([
                (Need::ConditionalLanding, "the deed decides again inside BEGIN IMMEDIATE"),
                (Need::Uniqueness, "UNIQUE index"),
                (Need::ExclusionByKey, "BEGIN IMMEDIATE: one writer per database"),
                (Need::HoldInputs, "every input read inside BEGIN IMMEDIATE"),
            ]),
            uniques: u,
            nullable: BTreeMap::new(),
            foreign_keys: Vec::new(),
            bounds: Vec::new(),
            mechanisms: Mechanisms {
                // every read the deed made is read again under the write lock
                optimistic: vec!["readSetValidation"],
                ..Mechanisms::default()
            },
        },
        tables: tables.iter().copied().collect(),
        view: None,
    }
}

/// A deployment for one SQLite database: SQLite keeps the arena `Records`.
pub fn deployment(tables: &[(&'static str, &'static str)], uniques: &[(&'static str, &[&'static str])]) -> Deployment {
    let mut d = Deployment::default();
    d.keepers.insert("Records", sqlite(tables, uniques));
    d
}

/// Extension trait adding `Store::deployment_sqlite()`, `Store::sqlite(path)` and
/// `Store::sqlite_in_memory()` to every `#[store]` / `app!` store.
pub trait SqliteStore: AppSpec {
    /// The SQLite [`Deployment`]: tables from `stored_as`, uniques from `#[unique]`, foreign keys
    /// from `#[reference(.., enforced)]`.
    fn deployment_sqlite() -> Deployment {
        let schema = Self::schema();
        let mut dep = deployment(&[], &[]);
        if schema.arena != "Records" {
            let k = dep.keepers.remove("Records").expect("the SQLite keeper");
            dep.keepers.insert(schema.arena, k);
        }
        populate_keeper_from_schema(&schema, dep.keepers.get_mut(schema.arena).expect("the SQLite keeper"));
        dep.declare_outside(&Self::catalog().kinds);
        dep
    }

    /// Opens (or creates) the database file at `path`, in WAL mode, creating each kind's table.
    fn sqlite(path: impl AsRef<Path>) -> Result<SqliteApp<Self>, Fault> {
        SqliteApp::open(path)
    }

    /// A private in-memory database (one connection), for tests.
    fn sqlite_in_memory() -> Result<SqliteApp<Self>, Fault> {
        SqliteApp::in_memory()
    }
}

impl<S: AppSpec> SqliteStore for S {}

/// How many times a request is tried again when the database is busy.
const BUSY_TRIES: usize = 50;

/// An application on a SQLite database. Cheap to clone: clones share the database.
pub struct SqliteApp<S: AppSpec> {
    inner: Arc<Inner>,
    _store: PhantomData<fn() -> S>,
}

impl<S: AppSpec> Clone for SqliteApp<S> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone(), _store: PhantomData }
    }
}

struct Inner {
    path: Option<PathBuf>,
    /// Idle connections (a file database), or the one connection (in memory).
    conns: Mutex<Vec<Connection>>,
    /// Wakes threads waiting for the in-memory connection to return to `conns`.
    conn_ready: Condvar,
    schema: AppSchema,
    registry: Registry,
    dep: Deployment,
    ix: Index,
    guarantees: Vec<(Guarantee, Vec<Vec<Lit>>, u32)>,
    isolation_error: Option<IsolationError>,
}

/// RAII checkout guard ensuring a connection is always returned to the pool (and waiters woken)
/// even on early return or panic.
struct ConnGuard<'a> {
    inner: &'a Inner,
    conn: Option<Connection>,
}

impl Deref for ConnGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("connection checked out")
    }
}

impl DerefMut for ConnGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("connection checked out")
    }
}

impl Drop for ConnGuard<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            self.inner.give(c);
        }
    }
}

fn db(e: rusqlite::Error) -> Fault {
    if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) {
        return Fault::Runtime(format!("sqlite: {e}: the store refused the landing, and the deed declares no refusal for it"));
    }
    Fault::Runtime(format!("sqlite: {e}"))
}

fn busy(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn configure(c: &Connection, file: bool) -> rusqlite::Result<()> {
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.pragma_update(None, "foreign_keys", "ON")?;
    if file {
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(())
}

impl<S: AppSpec> SqliteApp<S> {
    /// Opens (or creates) the database file at `path` and creates each kind's table.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Fault> {
        let path = path.as_ref().to_path_buf();
        let c = Connection::open(&path).map_err(db)?;
        Self::with_conn(Some(path), c)
    }

    /// A private in-memory database.
    pub fn in_memory() -> Result<Self, Fault> {
        Self::with_conn(None, Connection::open_in_memory().map_err(db)?)
    }

    fn with_conn(path: Option<PathBuf>, c: Connection) -> Result<Self, Fault> {
        configure(&c, path.is_some()).map_err(db)?;
        let schema = S::schema();
        let dep = S::deployment_sqlite();
        let cat = S::catalog();
        let isolation_error = cat.check_isolation().err();
        let (_, ix) = cat.with_registry(|| mithaq_planner::export::trace_and_index(&cat, &dep));
        let registry = cat.registry;
        let guarantees = with_registry(&registry, || {
            cat.constraints
                .into_iter()
                .map(|g| {
                    let (depth, alts) = trace_constraint(&g);
                    (g, alts, depth)
                })
                .collect()
        });
        let ddl = with_registry(&registry, || create_tables(&schema))?;
        c.execute_batch(&ddl).map_err(db)?;
        let inner = Inner {
            path,
            conns: Mutex::new(vec![c]),
            conn_ready: Condvar::new(),
            schema,
            registry,
            dep,
            ix,
            guarantees,
            isolation_error,
        };
        Ok(Self { inner: Arc::new(inner), _store: PhantomData })
    }

    /// The deployment the deeds were checked against.
    pub fn deployment(&self) -> &Deployment {
        &self.inner.dep
    }

    /// The catalog's isolation check.
    pub fn check_isolation(&self) -> Result<(), IsolationError> {
        self.inner.isolation_error.clone().map_or(Ok(()), Err)
    }

    /// Runs a deed with a plain request: its answer, or its refusal. The request runs on a
    /// blocking thread (`tokio::task::spawn_blocking`): call it from a Tokio runtime, as
    /// `PgApp::run` and `MemoryApp::run` are.
    pub async fn run<D, R, A>(&self, deed: D, req: R) -> Result<Result<A, D::Rejection>, Fault>
    where
        S: 'static,
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>> + Send + 'static,
        D::Rejection: Send,
        R: DeedRequest + Send + 'static,
        A: DeedAnswer + Send + 'static,
    {
        self.run_with_stats(deed, req).await.map(|(_, o)| o)
    }

    /// [`SqliteApp::run`], with the request's statements (`Stats::reads`, each with the rows it
    /// returned) and its retries.
    pub async fn run_with_stats<D, R, A>(&self, deed: D, req: R) -> Result<(Stats, Result<A, D::Rejection>), Fault>
    where
        S: 'static,
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>> + Send + 'static,
        D::Rejection: Send,
        R: DeedRequest + Send + 'static,
        A: DeedAnswer + Send + 'static,
    {
        let app = self.clone();
        tokio::task::spawn_blocking(move || app.run_sync_with_stats(deed, req)).await.map_err(|e| Fault::Runtime(format!("the request's thread: {e}")))?
    }

    /// [`SqliteApp::run`] on the calling thread, blocking it.
    pub fn run_sync<D, R, A>(&self, deed: D, req: R) -> Result<Result<A, D::Rejection>, Fault>
    where
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        self.run_sync_with_stats(deed, req).map(|(_, o)| o)
    }

    /// [`SqliteApp::run_with_stats`] on the calling thread, blocking it.
    pub fn run_sync_with_stats<D, R, A>(&self, _deed: D, req: R) -> Result<(Stats, Result<A, D::Rejection>), Fault>
    where
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        let me = &self.inner;
        if let Some(e) = &me.isolation_error {
            return Err(Fault::Isolation(e.clone()));
        }
        let req = Req::new(req);
        if let Some(why) = RawRequest::outside_type(&req) {
            return Err(Fault::OutsideType(why));
        }
        let mut c = me.take()?;
        let mut stats = Stats::default();
        let mut last = None;
        for _ in 0..BUSY_TRIES {
            match me.land::<D>(&mut c, &req, &mut stats) {
                Err(Landing::Busy(e)) => {
                    stats.retries += 1;
                    last = Some(e);
                    std::thread::yield_now();
                }
                Err(Landing::Fault(f)) => {
                    return Err(f);
                }
                Ok(answer) => {
                    return match answer {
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
                    };
                }
            }
        }
        Err(Fault::Runtime(format!("sqlite: busy after {BUSY_TRIES} tries: {}", last.map(|e| e.to_string()).unwrap_or_default())))
    }

    /// Every record of kind `K` now stored, for assertions.
    pub fn records<K: Kind>(&self) -> Result<Vec<HashMap<String, Value>>, Fault> {
        let me = &self.inner;
        let c = me.take()?;
        let got = with_registry(&me.registry, || {
            let mut cache = Cache::new(&c, &me.schema);
            cache.whole(K::INFO.name).map(|_| cache.mem)
        });
        Ok(got.map_err(db)?.recs.remove(K::INFO.name).unwrap_or_default().into_iter().map(|r| (*r).clone()).collect())
    }

    /// Stores a record as it is (no deed): for seeding.
    pub fn put<K: Kind>(&self, rec: K) -> Result<(), Fault> {
        self.put_all([rec])
    }

    /// Stores records as they are (no deed), in one transaction: for seeding.
    pub fn put_all<K: Kind>(&self, recs: impl IntoIterator<Item = K>) -> Result<(), Fault> {
        let me = &self.inner;
        let k = me.schema.kinds.iter().find(|k| k.name == K::INFO.name).ok_or_else(|| Fault::Runtime(format!("{} is no kind of this store", K::INFO.name)))?;
        let mut c = me.take()?;
        let r = with_registry(&me.registry, || -> rusqlite::Result<()> {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for rec in recs {
                let vals: HashMap<String, Value> = rec.values().into_iter().map(|(f, e)| (f, e.val().unwrap_or(Value::Null))).collect();
                insert(&tx, k.stored_as, K::INFO.name, &vals)?;
            }
            tx.commit()
        });
        r.map_err(db)
    }
}

impl Inner {
    fn take(&self) -> Result<ConnGuard<'_>, Fault> {
        let mut guard = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(c) = guard.pop() {
                return Ok(ConnGuard { inner: self, conn: Some(c) });
            }
            match &self.path {
                Some(p) => {
                    drop(guard);
                    let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(db)?;
                    configure(&c, true).map_err(db)?;
                    return Ok(ConnGuard { inner: self, conn: Some(c) });
                }
                // the in-memory database's one connection is in use: park on the Condvar until
                // `give` returns it rather than spinning the CPU
                None => {
                    guard = self.conn_ready.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    fn give(&self, c: Connection) {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).push(c);
        self.conn_ready.notify_one();
    }

    /// One try: `BEGIN IMMEDIATE`; decide, reading what the deed asks for; read what its writes
    /// and the guarantees they touch need; land in memory; write what changed; commit. A refusal
    /// or a fault rolls back.
    fn land<D: Deed>(&self, c: &mut Connection, req: &D::Req, stats: &mut Stats) -> Result<RunAnswer<D::Answer, D::Rejection>, Landing> {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(Landing::of)?;
        let answer = with_registry(&self.registry, || {
            let mut cache = Cache::new(&tx, &self.schema);
            let mut snap = Snapshot::default();
            let mut run = run_real::<D>(req, snap.clone());
            for _ in 0..32 {
                if run.misses.is_empty() {
                    break;
                }
                for m in &run.misses {
                    cache.miss(m).map_err(Landing::of)?;
                }
                cache.mem.fetch(&mut snap, &run.misses);
                run = run_real::<D>(req, snap.clone());
            }
            if matches!(run.out, Ok(Ok(_))) {
                for w in run.writes.iter().filter(|w| !matches!(w.step, Step::Outbox { .. })) {
                    cache.write(&w.write, &self.ix).map_err(Landing::of)?;
                }
                self.guarantee_reads(&mut cache, &run.writes).map_err(Landing::of)?;
            }
            let before = cache.mem.clone();
            let mut mem = cache.mem.clone();
            stats.reads = std::mem::take(&mut cache.log);
            let ctx = Ctx { dep: &self.dep, ix: &self.ix, guarantees: &self.guarantees };
            let (answer, _, _) = mithaq_runtime::land::<D>(&ctx, &mut mem, req, Decided { run });
            if matches!(answer, RunAnswer::Done(_) | RunAnswer::Pending(..)) {
                write_back(&tx, &self.schema, &before, &mem).map_err(Landing::of)?;
            }
            Ok(answer)
        })?;
        if matches!(answer, RunAnswer::Done(_) | RunAnswer::Pending(..)) {
            tx.commit().map_err(Landing::of)?;
        }
        Ok(answer)
    }

    /// Reads what each guarantee (`#[check]`) asks of the records as the writes leave them, until
    /// it asks nothing new: the landing then checks each over records it holds.
    fn guarantee_reads(&self, cache: &mut Cache, writes: &[W]) -> rusqlite::Result<()> {
        if self.guarantees.is_empty() {
            return Ok(());
        }
        for _ in 0..8 {
            let mut next = cache.mem.clone();
            for w in writes.iter().filter(|w| !matches!(w.step, Step::Outbox { .. })) {
                let _ = next.apply(&w.write);
            }
            let mut misses = Vec::new();
            for (g, _, _) in &self.guarantees {
                for rv in next.recs.get(g.on.name).cloned().unwrap_or_default() {
                    let key = key_of(g.on.name, &rv).into_iter().map(|(c, v)| (c, Expr::Lit(v))).collect();
                    let rr = RecRef { src: Src::Rec { kind: g.on.name.into(), key }, vals: Some(rv), over: None };
                    let mut snap = Snapshot::default();
                    for _ in 0..8 {
                        let c = check_constraint(g, rr.clone(), snap.clone());
                        if c.misses.is_empty() {
                            break;
                        }
                        next.fetch(&mut snap, &c.misses);
                        misses.extend(c.misses);
                    }
                }
            }
            let mut sent = false;
            for m in &misses {
                sent |= cache.miss(m)?;
            }
            if !sent {
                break;
            }
        }
        Ok(())
    }
}

enum Landing {
    Busy(rusqlite::Error),
    Fault(Fault),
}

impl Landing {
    fn of(e: rusqlite::Error) -> Self {
        if busy(&e) { Landing::Busy(e) } else { Landing::Fault(db(e)) }
    }
}

/// `CREATE TABLE IF NOT EXISTS` for each kind: its key, its unique fields, its enforced
/// references. Columns are untyped: a value is stored as the deed holds it.
fn create_tables(schema: &AppSchema) -> Result<String, Fault> {
    let mut ddl = String::new();
    for k in &schema.kinds {
        let info = kind_info(k.name).ok_or_else(|| Fault::Schema(format!("{} is not registered", k.name)))?;
        let mut cols: Vec<String> = info.fields.iter().map(|(f, _)| {
            let null = if info.optional.contains(f) { "" } else { " NOT NULL" };
            format!("{}{null}", quote(f))
        }).collect();
        cols.push(format!("PRIMARY KEY ({})", k.key.iter().map(|f| quote(f)).collect::<Vec<_>>().join(", ")));
        for u in k.uniques {
            if u.expr.is_some() || u.when.is_some() || u.fields.is_empty() {
                return Err(Fault::Schema(format!("{}: a unique by an expression or with a condition is not kept by mithaq-sqlite", k.name)));
            }
            cols.push(format!("UNIQUE ({})", u.fields.iter().map(|f| quote(f)).collect::<Vec<_>>().join(", ")));
        }
        for r in k.references {
            if let mithaq::RefMode::Enforced { deferred } = r.mode {
                let to = schema.kinds.iter().find(|t| t.name == r.target_kind).ok_or_else(|| Fault::Schema(format!("{}.{}: {} is no kind of this store", k.name, r.field, r.target_kind)))?;
                let when = if deferred { " DEFERRABLE INITIALLY DEFERRED" } else { "" };
                cols.push(format!("FOREIGN KEY ({}) REFERENCES {} ({}){when}", quote(r.field), quote(to.stored_as), r.target_key.iter().map(|f| quote(f)).collect::<Vec<_>>().join(", ")));
            }
        }
        ddl += &format!("CREATE TABLE IF NOT EXISTS {} (\n  {}\n);\n", quote(k.stored_as), cols.join(",\n  "));
        // each declared index, and each enforced reference's field (a reference is looked up by)
        let enforced = k.references.iter().filter(|r| matches!(r.mode, mithaq::RefMode::Enforced { .. })).map(|r| r.field_slice);
        for fields in k.indexes.iter().map(|i| i.fields).chain(enforced) {
            let name = format!("{}_{}_idx", k.stored_as, fields.join("_"));
            ddl += &format!("CREATE INDEX IF NOT EXISTS {} ON {} ({});\n", quote(&name), quote(k.stored_as), fields.iter().map(|f| quote(f)).collect::<Vec<_>>().join(", "));
        }
    }
    Ok(ddl)
}

pub(crate) fn to_sql(v: &Value) -> rusqlite::Result<rusqlite::types::Value> {
    use rusqlite::types::Value as Q;
    Ok(match v {
        Value::Null => Q::Null,
        Value::Bool(b) => Q::Integer(*b as i64),
        Value::Int(i) => Q::Integer(*i),
        Value::Text(t) => Q::Text(t.clone()),
        Value::List(_) => return Err(rusqlite::Error::ToSqlConversionFailure("a list field is not stored by mithaq-sqlite".into())),
    })
}

pub(crate) fn of_sql(v: rusqlite::types::Value, ty: mithaq::inspect::Ty) -> Value {
    use rusqlite::types::Value as Q;
    match v {
        Q::Null => Value::Null,
        Q::Integer(i) if ty == mithaq::inspect::Ty::Bool => Value::Bool(i != 0),
        Q::Integer(i) => Value::Int(i),
        Q::Text(t) => Value::Text(t),
        Q::Real(r) => Value::Int(r as i64),
        Q::Blob(b) => Value::Text(String::from_utf8_lossy(&b).into_owned()),
    }
}

fn insert(c: &Connection, table: &str, kind: &str, r: &HashMap<String, Value>) -> rusqlite::Result<()> {
    let info = kind_info(kind).expect("a registered kind");
    let vals = info.fields.iter().map(|(f, _)| to_sql(r.get(*f).unwrap_or(&Value::Null))).collect::<rusqlite::Result<Vec<_>>>()?;
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        quote(table),
        info.fields.iter().map(|(f, _)| quote(f)).collect::<Vec<_>>().join(", "),
        vec!["?"; vals.len()].join(", ")
    );
    c.prepare_cached(&sql)?.execute(params_from_iter(vals))?;
    Ok(())
}

/// Writes what the landing changed: deletes, updates, and inserts, by key.
///
/// For normal updates (including single-row updates to `UNIQUE` columns and non-cyclic handoffs
/// ordered topologically), rows are updated in-place via `UPDATE ... WHERE pk` so `ON DELETE
/// CASCADE`/`SET NULL`, `DELETE` triggers, `rowid`, and extra unmapped columns on pre-existing
/// databases are preserved.
///
/// SQLite enforces `UNIQUE` constraints immediately per statement (they cannot be `DEFERRABLE`).
/// Only rows participating in an actual intra-batch unique swap/rotation cycle fall back to
/// delete-then-reinsert inside the same `BEGIN IMMEDIATE` transaction (with
/// `PRAGMA defer_foreign_keys = ON` deferring foreign key checks to commit).
fn write_back(c: &Connection, schema: &AppSchema, before: &Memory, after: &Memory) -> rusqlite::Result<()> {
    // references are checked at the commit, once every write is in: the landing is one write
    c.pragma_update(None, "defer_foreign_keys", "ON")?;
    for k in &schema.kinds {
        let info = kind_info(k.name).expect("a registered kind");
        let by_key = |m: &Memory| -> BTreeMap<String, Rc<HashMap<String, Value>>> {
            m.recs.get(k.name).into_iter().flatten().map(|r| (format!("{:?}", mithaq_runtime::key_of(k.name, r)), r.clone())).collect()
        };
        let (old, new) = (by_key(before), by_key(after));
        let key_where = k.key.iter().map(|f| format!("{} = ?", quote(f))).collect::<Vec<_>>().join(" AND ");
        let key_vals = |r: &HashMap<String, Value>| k.key.iter().map(|f| to_sql(r.get(*f).unwrap_or(&Value::Null))).collect::<rusqlite::Result<Vec<_>>>();
        let delete_sql = format!("DELETE FROM {} WHERE {key_where}", quote(k.stored_as));

        // 1. Delete removed rows.
        for (key, r) in &old {
            if !new.contains_key(key) {
                c.prepare_cached(&delete_sql)?.execute(params_from_iter(key_vals(r)?))?;
            }
        }

        // Collect modified rows and brand-new inserts.
        let mut modified: Vec<(&Rc<HashMap<String, Value>>, &Rc<HashMap<String, Value>>)> = Vec::new();
        let mut inserts: Vec<&Rc<HashMap<String, Value>>> = Vec::new();
        for (key, r) in &new {
            match old.get(key) {
                Some(o) if o == r => {}
                Some(o) => modified.push((o, r)),
                None => inserts.push(r),
            }
        }

        // Partition modified rows into topologically ordered in-place `UPDATE`s vs. genuine
        // intra-batch unique-collision cycles requiring delete-then-reinsert.
        let mut unique_replaces: Vec<&Rc<HashMap<String, Value>>> = Vec::new();
        let mut in_place_updates: Vec<&Rc<HashMap<String, Value>>> = Vec::new();
        if modified.len() <= 1 || k.uniques.is_empty() {
            in_place_updates.extend(modified.iter().map(|(_, r)| *r));
        } else {
            let unique_tuple = |row: &HashMap<String, Value>, fields: &[&str]| -> Option<Vec<Value>> {
                let mut vals = Vec::with_capacity(fields.len());
                for f in fields {
                    let v = row.get(*f).unwrap_or(&Value::Null);
                    // In SQLite UNIQUE constraints, NULL values are distinct and never collide.
                    if matches!(v, Value::Null) {
                        return None;
                    }
                    vals.push(v.clone());
                }
                Some(vals)
            };
            // `deps[i]` lists every other updated row `j` holding a unique value that row `i`
            // wants to take (`j` must vacate its old unique value before `i` updates in-place).
            let m = modified.len();
            let mut deps: Vec<Vec<usize>> = vec![Vec::new(); m];
            for u in k.uniques {
                if u.fields.is_empty() {
                    continue;
                }
                let mut old_holder: HashMap<Vec<Value>, usize> = HashMap::with_capacity(m);
                for (j, (o, _)) in modified.iter().enumerate() {
                    if let Some(t) = unique_tuple(o, u.fields) {
                        old_holder.insert(t, j);
                    }
                }
                for (i, (_, r)) in modified.iter().enumerate() {
                    if let Some(t) = unique_tuple(r, u.fields) {
                        if let Some(&j) = old_holder.get(&t) {
                            if j != i && !deps[i].contains(&j) {
                                deps[i].push(j);
                            }
                        }
                    }
                }
            }
            let mut scheduled = vec![false; m];
            loop {
                let mut progressed = false;
                for i in 0..m {
                    if !scheduled[i] && deps[i].iter().all(|&j| scheduled[j]) {
                        scheduled[i] = true;
                        in_place_updates.push(modified[i].1);
                        progressed = true;
                    }
                }
                if !progressed {
                    break;
                }
            }
            for i in 0..m {
                if !scheduled[i] {
                    unique_replaces.push(modified[i].1);
                }
            }
        }

        // 2. Delete only rows participating in an intra-batch unique swap/rotation cycle.
        for r in &unique_replaces {
            c.prepare_cached(&delete_sql)?.execute(params_from_iter(key_vals(r)?))?;
        }

        // 3. Apply in-place updates (preserving ON DELETE CASCADE, triggers, rowid, unmapped cols).
        let rest: Vec<&str> = info.fields.iter().map(|(f, _)| *f).filter(|f| !k.key.contains(f)).collect();
        if !rest.is_empty() && !in_place_updates.is_empty() {
            let set = rest.iter().map(|f| format!("{} = ?", quote(f))).collect::<Vec<_>>().join(", ");
            let update_sql = format!("UPDATE {} SET {set} WHERE {key_where}", quote(k.stored_as));
            for r in in_place_updates {
                let mut vals = rest.iter().map(|f| to_sql(r.get(*f).unwrap_or(&Value::Null))).collect::<rusqlite::Result<Vec<_>>>()?;
                vals.extend(key_vals(r)?);
                c.prepare_cached(&update_sql)?.execute(params_from_iter(vals))?;
            }
        }

        // 4. Re-insert cycle rows, then insert brand-new rows.
        for r in unique_replaces.into_iter().chain(inserts) {
            insert(c, k.stored_as, k.name, r)?;
        }
    }
    Ok(())
}
