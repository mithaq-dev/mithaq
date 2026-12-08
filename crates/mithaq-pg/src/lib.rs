//! The Postgres adapter of Mithaq.
//!
//! # Running an application on Postgres
//!
//! Every store declared with [`mithaq::store`] and [`mithaq::app!`] gains
//! [`PostgresStore::deployment`], [`PostgresStore::connect`], and [`PostgresStore::for_test`]:
//!
//! ```no_run
//! # use mithaq::prelude::*;
//! # use mithaq_pg::{PgApp, Pool, PostgresStore as _};
//! # #[store(keeper = postgres)] pub struct Shop;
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
//! # async fn demo(url: &str) -> Result<(), Box<dyn std::error::Error>> {
//! let pool = Pool::connect(url)?;                      // or Pool::connect_with_tls(url, tls)?
//! let app: PgApp<Shop> = Shop::connect(pool).await?;   // verifies tables, uniques & enforced FKs
//! let res: Result<(), Refuse> = app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await?;
//! # let _ = res; Ok(())
//! # }
//! ```
//!
//! # Startup schema check & SSI isolation guard
//!
//! [`PostgresStore::connect`] inspects `pg_catalog` at startup and refuses to boot with
//! [`Fault::Schema`] (from [`SchemaError`]) if a declared table, `#[unique]` index, or
//! `#[reference(to = K, enforced)]` foreign key is missing or invalid in Postgres. It also runs
//! the catalog SSI isolation guard (rejecting mixed `serializable` + `planned` writers on the same
//! kind with [`Fault::Isolation`]).
//!
//! The same startup read gives every declared table's column types: a `String` (or
//! `Option<String>`) field over a column a text does not assign to — `date`, `jsonb`, `numeric`,
//! `inet`, `citext`, an enum, `bytea`, `time`, `interval`, .. — is cast to that column's type in
//! every statement (`'..'::text::date`, `NULL::text::jsonb`), and read back as the column's text,
//! so the field needs no `mithaq_pg::sql::CAST_COLUMNS` entry.
//!
//! Deeds marked `#[deed(isolation = serializable)]` run inside a `BEGIN ISOLATION LEVEL
//! SERIALIZABLE` transaction with automatic `40001` retry. All other deeds run under
//! [`Strategy::Planned`]: one read round trip and one commit transaction that takes the planner's
//! locks, validates every deciding read, and writes atomically.
//!
//! # Testing against a real Postgres instance
//!
//! - [`pg::Pg`] boots an isolated temporary Postgres cluster (`Pg::start`, `pg.fresh_db`).
//! - [`PostgresStore::for_test`] runs under [`Strategy::Planned`], [`Strategy::Locking`],
//!   [`Strategy::Serializable`], or [`Strategy::Unprotected`] (baseline for race tests).
//! - `conn::Conn::pause` (behind the `test-hooks` feature) pauses a request between decision and
//!   commit on a Postgres advisory lock key for deterministic forced-order race tests.

pub mod app;
pub mod conn;
pub mod engine;
pub mod listen;
pub mod lockplan_sql;
pub mod pg_process;
pub mod read_pool;
pub mod reads;
pub mod relay;
pub mod schema;
pub mod sql;
pub mod template;

pub use app::{
    classify_sqlstate, notify, prelude, validate_channel, validate_traceparent, Connect, Fault,
    FaultDetail, FaultKind, FromRow, InMemoryStore, KeyedOutcome, KeyedRequest, ListenEvent,
    Listener, MemoryApp, Notification, PgApp, PgError, Pool, PoolConfig, PostgresStore, ReadPool,
    ReadQuery, SchemaError, SchemaMismatch, Seed, Stats, StoredResponse, Strategy,
};
pub use schema::emit_ddl as emit_sql;
pub use schema::emit_ddl_pool as emit_sql_for_pool;

/// What the service is told of each request ([`Connect::observed_by`], [`PgApp::observed_by`]).
pub use mithaq_runtime::observe;

use crate::conn::{Conn, LandingFn, Stmt};
use crate::sql::Protect;
use mithaq::*; use mithaq::inspect::*;
use mithaq_planner::*;
use mithaq_runtime::cx::{tick, Cx};
use mithaq_runtime::fast::Inputs;
use mithaq_runtime::landing::{Model, SlotSrc};
use mithaq_runtime::store::{Built, Failure, SendCSnap, SendSnapshot, Store};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The API the binaries and the bench use.
pub mod pg {
    pub use crate::conn::{Conn, PgError, Pool, PoolConfig};
    pub use crate::engine::{execute_symbolic, RUNTIME_TABLES};
    pub use crate::pg_process::{Pg, TempPg};
    pub use mithaq_runtime::cx::*;

    /// Run one request of `D` under `strat` on this connection (`mithaq_runtime::cx::execute`).
    pub async fn execute<D: mithaq::Deed>(cx: &Cx, conn: &mut Conn, req: &D::Req, strat: Strategy) -> (Stats, Option<Result<D::Answer, D::Rejection>>) {
        mithaq_runtime::cx::execute::<D, Conn>(cx, conn, req, strat).await
    }

    /// Run one ending-deed request of `D` built from `ended` (`Send`-safe for generic `EachDeed`
    /// visitors such as [`crate::relay::Relay`]).
    pub async fn execute_ended<D: mithaq::Deed>(
        cx: &Cx,
        conn: &mut Conn,
        ended: &mithaq::hooks::Ended,
        build: fn(&mithaq::hooks::Ended) -> Option<D::Req>,
        strat: Strategy,
    ) -> (Stats, Option<Result<&'static str, &'static str>>) {
        mithaq_runtime::cx::execute_ended::<D, Conn>(cx, conn, ended, build, strat).await
    }
}

/// Postgres: one database; every need realized (a re-check in the landing statement, a unique
/// index, an advisory lock on the key, the read values compared in the landing).
pub fn postgres(tables: &[(&'static str, &'static str)], uniques: &[(&'static str, &[&'static str])]) -> Keeper {
    let mut u: BTreeMap<&'static str, Vec<Vec<&'static str>>> = BTreeMap::new();
    for (k, f) in uniques {
        u.entry(*k).or_default().push(f.to_vec());
    }
    Keeper {
        name: "postgres",
        offer: Offer {
            width: usize::MAX,
            clauses: vec![],
            readable: true,
            owed: Some("Removal"),
            answers: None,
            realizes: BTreeMap::from([
                (Need::ConditionalLanding, "re-check in the landing statement (DO block, RAISE)"),
                (Need::Uniqueness, "unique index"),
                (Need::ExclusionByKey, "pg_advisory_xact_lock on the key"),
                (Need::HoldInputs, "read values compared in the landing"),
            ]),
            uniques: u,
            nullable: BTreeMap::new(),
            foreign_keys: Vec::new(),
            bounds: Vec::new(),
            mechanisms: Mechanisms {
                pessimistic: vec![],
                // a parent's version compared and raised in the landing; every validated read's
                // whole predicate re-read under the landing's locks (`ReadsAfterLocks`); a read
                // version re-checked before it is raised
                optimistic: vec!["parentVersionCas", "readSetValidation", "versionCas"],
                // partial unique indexes; foreign keys checked on write and kept; parent versions
                // raised by the landing, and only rising
                structural: vec!["uniqueFiltered", "referenceOnWrite", "referenceIntegrity", "raises", "rises"],
                schema_evolutions: vec!["addUnique", "addParentVersion", "addReferenceIntegrity", "softDelete", "verticalSplit", "outbox"],
            },
        },
        tables: tables.iter().copied().collect(),
        view: Some(lockplan_sql::view),
    }
}

/// One line per kind declaring fresh ids (`#[kind(.., ids = ..)]`), in the checker's terms
/// (`callerSupplied` / `generated` / a counter), saying who mints them. A `derived` key may come
/// back after a delete, gets no fresh-id credit, and is not listed.
pub fn id_sources_report() -> Vec<String> {
    mithaq::inspect::declared_id_sources()
        .into_iter()
        .filter_map(|(k, i)| match i {
            mithaq::inspect::Ids::CallerSupplied => Some(format!("  ids {k}: callerSupplied, minted by the caller (a fresh UUID per insert)")),
            mithaq::inspect::Ids::Generated => Some(format!("  ids {k}: generated, minted by the runtime")),
            mithaq::inspect::Ids::Counter { kind, field } => Some(format!("  ids {k}: counter, the value of {kind}.{field} read before the deed raises it")),
            mithaq::inspect::Ids::Derived => None,
        })
        .collect()
}

/// The arena kept by Postgres in `dep` (defaults to `"Records"` if none is registered).
pub fn pg_arena(dep: &Deployment) -> &'static str {
    dep.keepers
        .iter()
        .find(|(_, k)| k.name == "postgres")
        .map(|(arena, _)| *arena)
        .unwrap_or("Records")
}

/// Every arena kept by Postgres in `dep`, in declaration order.
pub fn pg_arenas(dep: &Deployment) -> Vec<&'static str> {
    dep.keepers
        .iter()
        .filter(|(_, k)| k.name == "postgres")
        .map(|(arena, _)| *arena)
        .collect()
}

/// The Postgres [`Keeper`] registered in `dep`, regardless of its arena name.
pub fn pg_keeper(dep: &Deployment) -> Option<&Keeper> {
    dep.keepers.values().find(|k| k.name == "postgres")
}

/// Like [`deployment`], naming the Postgres arena explicitly (for stores declaring
/// `#[store(keeper = postgres, arena = "CustomArena")]`).
pub fn deployment_for(
    arena: &'static str,
    tables: &[(&'static str, &'static str)],
    uniques: &[(&'static str, &[&'static str])],
) -> Deployment {
    let _ = mithaq_runtime::RENDER_LANDING.set(render_landing);
    let mut d = Deployment::default();
    d.keepers.insert(arena, postgres(tables, uniques));
    d
}

/// A deployment for one Postgres database: Postgres keeps the arena `Records` (the kinds named
/// in `tables`, with their unique keys), with its adapter's offer. The outside stores a catalog
/// declares are added from their declarations where it is exported or run
/// ([`Deployment::declare_outside`]).
///
/// `tables` maps a kind's name to its table; `uniques` lists each unique key as the kind and its
/// fields.
///
/// A foreign key constraint of the schema is declared on the keeper's offer afterwards, as
/// `(kind, its fields, the kind named, the fields named, checked at the commit)`; the last is
/// `true` for a deferred constraint. Declare only constraints the schema has: the checker credits
/// the store with refusing a record whose reference names nothing. A deed that copies a key into
/// a reference field without reading its target then marks the field
/// `#[reference(to = Target, enforced)]` on `#[kind]`.
///
/// ```no_run
/// let mut dep = mithaq_pg::deployment(&[("Room", "rooms"), ("Booking", "bookings")], &[]);
/// // bookings.room_id REFERENCES rooms (id)
/// dep.keepers.get_mut("Records").expect("the Postgres keeper").offer.foreign_keys.push(("Booking", &["room_id"], "Room", &["id"], false));
/// ```
pub fn deployment(tables: &[(&'static str, &'static str)], uniques: &[(&'static str, &[&'static str])]) -> Deployment {
    deployment_for("Records", tables, uniques)
}

/// Everything a service needs to run the deeds of `cat` on `dep`: the planner's index and plans,
/// the re-checks each landing owes, and a clock started at the current time. The outside stores
/// `cat` declares are added to `dep` from their declarations; their adapters are given afterwards
/// (`Cx::outside`, checked with `Outsides::check`). Build it once and share it (`Arc<Cx>`); pass
/// it to [`pg::execute`] with a connection.
///
/// ```no_run
/// # use mithaq::prelude::*;
/// # fn catalog() -> mithaq::inspect::Catalog { unimplemented!() }
/// let dep = mithaq_pg::deployment(&[("Room", "rooms")], &[]);
/// let cx = std::sync::Arc::new(mithaq_pg::context(&catalog(), dep));
/// ```
pub fn context(cat: &mithaq::inspect::Catalog, dep: Deployment) -> pg::Cx {
    context_with_sagas(cat, dep).0
}

/// Builds both [`pg::Cx`] and the extracted saga declarations in a single catalog trace pass so
/// [`PgApp::relay`] can reuse the cached plans without re-tracing the catalog.
pub(crate) fn context_with_sagas(
    cat: &mithaq::inspect::Catalog,
    mut dep: Deployment,
) -> (pg::Cx, BTreeMap<&'static str, mithaq_runtime::relay::SagaDecl>) {
    // Register kinds into the active/global registry so standalone callers of
    // `mithaq_pg::context(&App::catalog(), App::deployment())` + `pg::execute` resolve `kind_info`
    // across threads, and trace inside `cat.with_registry(...)` so full kind metadata (`ids`,
    // reference policies, etc.) is visible to the planner.
    for k in &cat.kinds {
        register(k);
    }
    cat.with_registry(|| {
        dep.declare_outside(&cat.kinds);
        let (ix, guarantees, plans) = mithaq_runtime::cx::checker(cat, &dep);
        let traces: Vec<mithaq::inspect::DeedTrace> = cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect();
        let saga_plans = mithaq_planner::export::sagas::declarations(&traces)
            .into_iter()
            .map(|d| (d.name, d))
            .collect();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as i64).unwrap_or(0);
        let cx = pg::Cx {
            sets: Default::default(),
            value_reads: mithaq_runtime::cx::value_reads(&ix, &dep, &traces),
            dep,
            ix,
            guarantees,
            plans,
            outside: Default::default(),
            clock: Arc::new(std::sync::atomic::AtomicI64::new(now)),
            observer: None,
        };
        (cx, saga_plans)
    })
}

/// The in-memory runner's landing shown as Postgres would take it.
fn render_landing(ctx: &mithaq_runtime::Ctx, deed: &str, decides_in: &str, asked: &[Asked], claims: &[LockRef], writes: &[W]) -> String {
    sql::landing(ctx.ix, ctx.dep, deed, decides_in, ctx.guarantees, asked, &[], &[], &[], claims, writes, Protect::Planned, &|_, _| false).map(|l| l.sql).unwrap_or_else(|e| format!("(no SQL: {e})"))
}

/// A Postgres error's code and message.
pub fn db_err(e: &tokio_postgres::Error) -> (String, String) {
    engine::db_err(e)
}

impl Store for Conn {
    type Reads = reads::Reads;
    type Landing = template::Template;
    type Call = LandingFn;

    fn trips(&self) -> u64 {
        self.trips
    }
    fn prepares(&self) -> u64 {
        self.prepares
    }
    fn statements(&self) -> u64 {
        self.stmts
    }
    fn observe(&mut self, on: bool) {
        self.timed = on;
    }
    fn take_waits(&mut self) -> Vec<mithaq_runtime::observe::LockWait> {
        std::mem::take(&mut self.waits)
    }

    fn compile_reads(c: &Compiled, cx: &Cx) -> reads::Reads {
        let r = reads::compile(c, cx);
        r
    }
    fn describe_reads(p: &reads::Reads) -> String {
        format!("{} reads, sites {:?}; later: {:?}", p.reads.len(), p.sites, p.later)
    }

    async fn read_plan(&mut self, plan: &reads::Reads, ins: &Inputs, snap: &mut SendCSnap, st: &mut Stats, db_us: &mut u64) -> Result<(), String> {
        // a request's records as read start here
        self.as_read.of_send_csnap(snap);
        if plan.reads.is_empty() {
            return Ok(());
        }
        let t = std::time::Instant::now();
        let mut batch = reads::bound(plan, ins).map_err(|e| format!("the read plan: {e}"))?;
        let n = batch.len();
        st.round_stmts.push(n);
        let tx_timeouts = self.per_tx_timeouts();
        let wrap = n > 1 || !tx_timeouts.is_empty();
        let skip = if wrap {
            batch.insert(
                0,
                Stmt::Raw(tx_timeouts.begin_sql("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")),
            );
            batch.push(Stmt::Raw("COMMIT".into()));
            1
        } else {
            0
        };
        {
            st.reads.push(batch.iter().map(|x| x.show()).collect::<Vec<_>>().join(";\n"));
        }
        tick(st, "plan", t);
        let t_db = std::time::Instant::now();
        if wrap {
            self.set_in_tx(true);
        }
        let sent = self.send(&batch).await;
        *db_us += t_db.elapsed().as_micros() as u64;
        match sent {
            Ok(res) => {
                if wrap {
                    self.set_in_tx(false);
                }
                let t = std::time::Instant::now();
                let res: Vec<Vec<Vec<Value>>> = res[skip..skip + n].to_vec();
                let mut csnap = snap.to_csnap();
                reads::merge_plan(plan, &res, ins, &mut csnap);
                *snap = SendCSnap::from_csnap(&csnap);
                self.as_read.of_send_csnap(snap);
                tick(st, "merge", t);
                Ok(())
            }
            Err(e) => {
                let (code, msg) = e.code_and_message();
                let text = format!("read: {code} {msg}");
                let mut d = e.fault_detail(false);
                d.message = text.clone();
                st.fault_detail = Some(d);
                if wrap {
                    if self.exec("ROLLBACK").await.is_err() {
                        self.evict();
                    }
                    self.release();
                }
                Err(text)
            }
        }
    }

    async fn fetch(&mut self, cx: &Cx, ours: &[Miss], again: Option<(&reads::Reads, &Inputs, &[Miss])>, s: &mut SendCSnap, st: &mut Stats, db_us: &mut u64) -> Result<(), String> {
        let t = std::time::Instant::now();
        let arena = pg_arena(&cx.dep);
        let (mut batch, earlier, n_plan, fetches) = {
            let keeper = pg_keeper(&cx.dep).expect("postgres keeper");
            let pg = sql::Pg::with_ix(keeper, &cx.ix);
            let mut fetches = Vec::new();
            let mut batch = Vec::new();
            // the earlier rounds' reads again, first: the plan's, then each miss fetched
            let mut earlier = Vec::new();
            let mut n_plan = 0;
            if let Some((plan, ins, before)) = again {
                let b = reads::bound(plan, ins).map_err(|e| format!("the read plan: {e}"))?;
                n_plan = b.len();
                batch.extend(b);
                for m in before {
                    if let Some(parts) = pg.fetch_parts(m, None, false) {
                        for (_, x) in &parts {
                            batch.push(Stmt::of(x).map_err(|e| format!("a statement with a value of no stated type: {e}"))?);
                        }
                        earlier.push((m.clone(), parts));
                    }
                }
            }
            for m in ours {
                let Some(parts) = pg.fetch_parts(m, None, false) else {
                    // a selection keyed by records not read yet: asked again, concretely, next round
                    if matches!(m, Miss::SelDerived { .. }) {
                        continue;
                    }
                    return Err(format!("a read the keeper can't be sent: {m:?}"));
                };
                for (_, x) in &parts {
                    match Stmt::of(x) {
                        Ok(s) => batch.push(s),
                        Err(e) => return Err(format!("a statement with a value of no stated type: {e}")),
                    }
                }
                fetches.push((m.clone(), parts));
            }
            if fetches.is_empty() {
                return Err(format!("a read the keeper can't be sent: {:?}", ours.first()));
            }
            (batch, earlier, n_plan, fetches)
        };
        let n = batch.len();
        st.round_stmts.push(n);
        let tx_timeouts = self.per_tx_timeouts();
        let wrap = n > 1 || !tx_timeouts.is_empty();
        if wrap {
            batch.insert(
                0,
                Stmt::Raw(tx_timeouts.begin_sql("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")),
            );
            batch.push(Stmt::Raw("COMMIT".into()));
        }
        {
            st.reads.push(batch.iter().map(|x| x.show()).collect::<Vec<_>>().join(";\n"));
        }
        tick(st, "fetch", t);
        let t_db = std::time::Instant::now();
        if wrap {
            self.set_in_tx(true);
        }
        let sent = self.send(&batch).await;
        *db_us += t_db.elapsed().as_micros() as u64;
        match sent {
            Ok(res) => {
                if wrap {
                    self.set_in_tx(false);
                }
                let mut csnap = s.to_csnap();
                let mut it = res.into_iter().skip(if wrap { 1 } else { 0 });
                if let Some((plan, ins, _)) = again {
                    // this store's records from this round alone: one snapshot for every read
                    csnap.recs.retain(|(k, _), _| cx.dep.arena_of(k) != arena);
                    let got: Vec<_> = it.by_ref().take(n_plan).collect();
                    reads::merge_plan(plan, &got, ins, &mut csnap);
                    for (m, parts) in &earlier {
                        let got: Vec<_> = it.by_ref().take(parts.len()).collect();
                        reads::merge_miss(&mut csnap, m, parts, &got);
                    }
                }
                for (m, parts) in &fetches {
                    let got: Vec<_> = it.by_ref().take(parts.len()).collect();
                    reads::merge_miss(&mut csnap, m, parts, &got);
                }
                *s = SendCSnap::from_csnap(&csnap);
                self.as_read.of_send_csnap(s);
                Ok(())
            }
            Err(e) => {
                if wrap {
                    if self.exec("ROLLBACK").await.is_err() {
                        self.evict();
                    }
                    self.release();
                }
                let (code, msg) = e.code_and_message();
                let mut d = e.fault_detail(false);
                d.message = format!("read: {code} {msg}");
                st.fault_detail = Some(d);
                Err(format!("read: {code} {msg} [in: {}]", st.reads.last().cloned().unwrap_or_default().chars().take(1500).collect::<String>()))
            }
        }
    }

    async fn cross(&mut self, cx: &Cx, a: &str, sel: &SelRef, s: &mut SendCSnap, st: &mut Stats) -> Result<(), String> {
        let mut detail = None;
        let res = engine::cross_select(cx, self, a, sel, &[], &mut detail).await;
        if let Some(d) = detail {
            st.fault_detail = Some(d);
        }
        let (sqlt, rows, empty) = res?;
        if let Some(t) = sqlt {
            st.reads.push(t);
        }
        if let Some(info) = kind_info(&sel.kind) {
            for r in &rows {
                s.put_rec(info, r);
            }
        }
        s.sels.insert(sel_sig(sel), Arc::new(rows));
        for e in empty {
            s.sels.entry(e).or_insert_with(|| Arc::new(vec![]));
        }
        self.as_read.of_send_csnap(s);
        Ok(())
    }

    async fn fetch_symbolic(&mut self, cx: &Cx, _deed: &str, misses: &[Miss], ts: &mut SendSnapshot) -> bool {
        let arena = pg_arena(&cx.dep);
        let (batch, fetches) = {
            let keeper = pg_keeper(&cx.dep).expect("postgres keeper");
            let pg = sql::Pg::with_ix(keeper, &cx.ix);
            let mut batch = Vec::new();
            let mut fetches = Vec::new();
            for m in misses {
                if cx.dep.arena_of(mithaq_runtime::cx::miss_kind(m)) != arena {
                    continue;
                }
                if let Some(parts) = pg.fetch_parts(m, None, false) {
                    for (_, x) in &parts {
                        if let Ok(s) = Stmt::of(x) {
                            batch.push(s);
                        }
                    }
                    fetches.push((m.clone(), parts));
                }
            }
            (batch, fetches)
        };
        if batch.is_empty() {
            return false;
        }
        let Ok(res) = self.send(&batch).await else { return false };
        let keeper = pg_keeper(&cx.dep).expect("postgres keeper");
        let pg = sql::Pg::with_ix(keeper, &cx.ix);
        let mut snap = ts.to_snapshot();
        let mut it = res.into_iter();
        let mut taken = engine::Taken::default();
        for (m, parts) in &fetches {
            let got: Vec<_> = it.by_ref().take(parts.len()).collect();
            engine::merge(&pg, &mut snap, &mut taken, m, parts, &got, None, false);
        }
        *ts = SendSnapshot::from_snapshot(&snap);
        // the symbolic run's records as read: the landing it builds compares them
        self.as_read.of_send_snapshot(ts, false);
        true
    }

    fn compile_landing(cx: &Cx, deed: &str, m: &Model) -> Result<Option<Arc<template::Template>>, String> {
        template::template(cx, deed, m)
    }
    fn fits<T: SlotSrc + ?Sized>(l: &template::Template, slots: &T) -> bool {
        l.fits(slots)
    }
    fn bind<T: SlotSrc + ?Sized>(tpl: &template::Template, slots: &T, owed: &[String]) -> Option<LandingFn> {
        let args = tpl.bind(slots, owed)?;
        Some(LandingFn { name: tpl.name.clone(), create: tpl.create.clone(), args, shown: format!("SELECT {}(..)", tpl.name), bells: tpl.bells })
    }
    fn landing_info(tpl: &template::Template) -> (Vec<String>, String, usize) {
        (tpl.rechecks.clone(), tpl.sql.clone(), tpl.owed)
    }
    fn build_landing(cx: &Cx, deed: &str, (asked, claims, writes): (&[Asked], &[LockRef], &[W])) -> Result<Built<LandingFn>, String> {
        let vals = mithaq_runtime::cx::input_vals();
        let arena = pg_arena(&cx.dep);
        let landing = sql::landing(&cx.ix, &cx.dep, deed, arena, &cx.guarantees, asked, cx.sets.get(deed).map(|v| v.as_slice()).unwrap_or(&[]), cx.value_reads.get(deed).map(|v| v.as_slice()).unwrap_or(&[]), &vals, claims, writes, Protect::Planned, &|_, _| false).map_err(|e| format!("landing: {e}"))?;
        let f = if landing.sql.is_empty() {
            None
        } else {
            Some(LandingFn::new(&landing.declare, &landing.body).map_err(|e| format!("landing: a value of no stated type: {e}"))?)
        };
        Ok(Built { call: f, text: landing.sql, rechecks: landing.rechecks, owed: landing.owed.len() })
    }
    fn verify(cx: &Cx, deed: &str, (asked, claims, writes): (&[Asked], &[LockRef], &[W]), f: &LandingFn) -> Result<(), String> {
        let vals = mithaq_runtime::cx::input_vals();
        let arena = pg_arena(&cx.dep);
        let b = sql::landing(&cx.ix, &cx.dep, deed, arena, &cx.guarantees, asked, cx.sets.get(deed).map(|v| v.as_slice()).unwrap_or(&[]), cx.value_reads.get(deed).map(|v| v.as_slice()).unwrap_or(&[]), &vals, claims, writes, Protect::Planned, &|_, _| false).and_then(|l| LandingFn::new(&l.declare, &l.body));
        match b {
            Ok(b) if b.name == f.name && b.args == f.args => Ok(()),
            Ok(b) => Err(format!("bound landing {} {:?}\n  the engine's {} {:?}", f.name, f.args, b.name, b.args)),
            Err(e) => Err(format!("the engine's landing: {e}")),
        }
    }
    fn shown(f: &LandingFn) -> (String, String) {
        (f.create.clone(), f.shown.clone())
    }
    async fn land(&mut self, f: &LandingFn) -> Result<(), Failure> {
        Conn::land(self, f, None).await.map_err(|e| {
            let detail = Some(e.fault_detail(true));
            if matches!(e, PgError::MissingFunction { .. }) {
                return Failure {
                    text: e.to_string(),
                    conflict: "missing function".into(),
                    same_matters: false,
                    retry: false,
                    clause: None,
                    detail,
                };
            }
            let (code, msg) = e.code_and_message();
            if engine::answered_elsewhere(&code, &msg) {
                return Failure {
                    text: format!("{} ({code} {msg})", mithaq_runtime::keyed::ANSWERED_ELSEWHERE),
                    conflict: "answered".into(),
                    same_matters: false,
                    retry: false,
                    clause: None,
                    detail,
                };
            }
            Failure {
                text: format!("{code} {msg}"),
                conflict: engine::conflict(&code, &msg),
                same_matters: code == "23505" || code == "23503" || msg.starts_with("unappliable:"),
                retry: engine::retryable(&code, &msg),
                clause: if code == "P0001" { msg.strip_prefix("clause:").map(String::from) } else { None },
                detail,
            }
        })
    }

    async fn engine_with<D: Deed, Q: mithaq_runtime::cx::ReqSource<D>, M: mithaq_runtime::cx::OutcomeMode<D>>(
        &mut self,
        cx: &Cx,
        req: &Q,
        strat: Strategy,
    ) -> (Stats, Option<Result<M::Ok, M::Err>>) {
        // the engine keeps a transaction open across round trips (a retry's locks, a strategy that
        // locks while reading): the connection is this request's alone meanwhile
        self.hold().await;
        let r = engine::execute_noting_with::<D, Q, M>(cx, self, req, strat, false, &[]).await;
        self.release();
        r
    }

    async fn retry_with<D: Deed, Q: mithaq_runtime::cx::ReqSource<D>, M: mithaq_runtime::cx::OutcomeMode<D>>(
        &mut self,
        cx: &Cx,
        req: &Q,
        prior: &[String],
    ) -> (Stats, Option<Result<M::Ok, M::Err>>) {
        self.hold().await;
        let r = engine::execute_noting_with::<D, Q, M>(cx, self, req, Strategy::Planned, true, prior).await;
        self.release();
        r
    }

    async fn answer_of(&mut self, caller: &str, key: &str, now: i64) -> Result<Option<(Vec<u8>, mithaq_runtime::keyed::StoredAnswer)>, String> {
        // read committed, its own statement: a row is there once its landing committed, and only
        // while unexpired at `now`
        let q = format!(
            "SELECT encode(request_hash, 'hex'), response_status, response_body::text, encode(response_bytes, 'hex') \
             FROM idempotency_keys \
             WHERE caller_id = {}::uuid AND key = {} \
               AND expires_at > (TIMESTAMPTZ 'epoch' + ({now}::int8 * INTERVAL '1 microsecond'))",
            sql::quote(caller),
            sql::quote(key),
        );
        let rows = self.q(&q).await.map_err(|e| format!("{e:?}"))?;
        let Some(r) = rows.last().and_then(|r| r.first()) else { return Ok(None) };
        let hex = r.first().cloned().flatten().unwrap_or_default();
        let fp: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
        let status = r.get(1).cloned().flatten().and_then(|s| s.parse().ok()).unwrap_or(500);
        let raw_body = r.get(2).cloned().flatten();
        let body_is_null = raw_body.is_none();
        let body = raw_body.and_then(|b| serde_json::from_str(&b).ok()).unwrap_or(serde_json::Value::Null);
        let bytes = r.get(3).cloned().flatten().map(|bh| {
            (0..bh.len() / 2).filter_map(|i| u8::from_str_radix(&bh[2 * i..2 * i + 2], 16).ok()).collect()
        });
        Ok(Some((fp, mithaq_runtime::keyed::StoredAnswer { status, body, bytes, body_is_null })))
    }
    fn set_key(&mut self, k: Option<mithaq_runtime::keyed::KeyCtx>) {
        self.key = k;
    }
    fn key(&self) -> Option<&mithaq_runtime::keyed::KeyCtx> {
        self.key.as_ref()
    }
    fn carry_answer(&mut self, row: Option<mithaq_runtime::keyed::AnswerRow>) {
        self.carry = row;
        if self.carry.is_none() {
            self.carried = false;
        }
    }
    fn answer_carried(&mut self) -> bool {
        self.carried
    }
    async fn keep_answer(&mut self, row: &mithaq_runtime::keyed::AnswerRow) -> Result<bool, String> {
        let ins = format!("{} RETURNING 1", conn::answer_insert(row));
        let rows = self.q(&ins).await.map_err(|e| format!("{e:?}"))?;
        Ok(rows.last().is_some_and(|r| !r.is_empty()))
    }

    fn profiling() -> mithaq_runtime::store::Profiling {
        mithaq_runtime::store::Profiling::Plans
    }

    fn starts_locked(&self, deed: &str, ins: &mithaq_runtime::fast::Inputs) -> bool {
        engine::hot::locks(deed, ins).is_some()
    }
}

