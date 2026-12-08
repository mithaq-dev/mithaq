//! Integration and unit tests for:
//! - P0-5: PgBouncer-clean `Strategy::Serializable` (attempt-0 success with zero wasted rollback,
//!   zero session-level `pg_advisory_lock` / `pg_advisory_unlock_all` calls, unrelated session
//!   advisory locks preserved).
//! - P0-6: Hardened `mithaq_pg::relay::Relay` (`RelayObserver` for pass faults & DB errors,
//!   bounded concurrent delivery, lost-lease `rows_affected == 0` detection, and cached saga
//!   declarations reused across `PgApp::relay()` calls).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mithaq::inspect::Value;
use mithaq::prelude::*;
use mithaq_pg::pg::{execute, Conn, Pg, Pool};
use mithaq_pg::relay::{RelayObserver, Stepped, Stop};
use mithaq_pg::{PostgresStore as _, Strategy};
use mithaq_planner::Offer;
use mithaq_runtime::outside::{Answer, Fields, Landing, OutsideStore};
use mithaq_runtime::Memory;

// ---------------------------------------------------------------------------
// P0-5 unit test (no Postgres required)
// ---------------------------------------------------------------------------

#[test]
fn serializable_opening_never_emits_session_locks_or_unlock_all() {
    let none = mithaq_pg::engine::opening(Strategy::Serializable, &None, false).unwrap();
    assert_eq!(none, vec!["BEGIN ISOLATION LEVEL SERIALIZABLE".to_string()]);

    let with_locks = mithaq_pg::engine::opening(
        Strategy::Serializable,
        &Some(vec!["DO $$ BEGIN PERFORM pg_advisory_xact_lock(42); END $$".into()]),
        false,
    )
    .unwrap();
    assert_eq!(with_locks, vec!["BEGIN ISOLATION LEVEL SERIALIZABLE".to_string()]);
    for stmt in none.iter().chain(&with_locks) {
        assert!(!stmt.contains("pg_advisory_lock("), "unexpected session lock: {stmt}");
        assert!(!stmt.contains("pg_advisory_unlock_all"), "unexpected unlock_all: {stmt}");
    }
}

// ---------------------------------------------------------------------------
// P0-5 live Postgres test
// ---------------------------------------------------------------------------

mod ssi_app {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Shop;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CouponId(pub i64);

    #[kind(in = Shop, stored_as = "coupons")]
    pub struct Coupon {
        #[key]
        pub id: CouponId,
        pub cap: i64,
        pub used: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoCoupon,
        CouponSpent,
    }

    #[derive(Request)]
    pub struct UseCoupon {
        pub coupon: CouponId,
    }

    #[deed(isolation = serializable)]
    pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
        let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
        world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
        world.update(c, |c| c.used += 1);
        Ok(())
    }

    app! {
        pub Shop {
            kinds: [Coupon],
            deeds: [use_coupon],
        }
    }
}

#[test]
fn serializable_succeeds_on_attempt_zero_and_preserves_session_locks() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-test-serializable-p05");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55505, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pg.fresh_db(
            "ssi",
            "CREATE TABLE coupons (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL);\n\
             INSERT INTO coupons VALUES (1, 5, 0);",
        );
        let url = pg.url("ssi");
        let cx = Arc::new(mithaq_pg::context(&ssi_app::Shop::catalog(), ssi_app::Shop::deployment()));
        tokio::task::LocalSet::new().block_on(&rt, async {
            let mut conn = Conn::connect(&url, Duration::ZERO).await;

            // Acquire an unrelated session-level advisory lock on this connection.
            // A PgBouncer-safe Serializable execution MUST NEVER call pg_advisory_unlock_all().
            const UNRELATED_LOCK_KEY: i64 = 777_888;
            conn.exec(&format!("SELECT pg_advisory_lock({UNRELATED_LOCK_KEY})"))
                .await
                .expect("take unrelated session advisory lock");

            // Attempt 0 must succeed directly with zero retries, zero wasted rollback, and zero
            // session-level advisory lock statements.
            let (stats, out) = execute::<ssi_app::use_coupon>(
                &cx,
                &mut conn,
                &Req::new(ssi_app::UseCoupon { coupon: ssi_app::CouponId(1) }),
                Strategy::Serializable,
            )
            .await;
            assert_eq!(out.map(|r| r.map(|o| o.plain())), Some(Ok(())), "fault: {:?}", stats.fault);
            assert_eq!(stats.retries, 0, "Strategy::Serializable must succeed on attempt 0; conflicts={:?}", stats.conflicts);
            assert!(stats.conflicts.is_empty(), "expected zero conflicts on uncontended Serializable attempt 0: {:?}", stats.conflicts);

            for sql in stats.reads.iter().chain(stats.landing.iter()) {
                assert!(!sql.contains("pg_advisory_lock("), "session pg_advisory_lock found in SQL: {sql}");
                assert!(!sql.contains("pg_advisory_lock_shared("), "session pg_advisory_lock_shared found in SQL: {sql}");
                assert!(!sql.contains("pg_advisory_unlock_all"), "pg_advisory_unlock_all found in SQL: {sql}");
            }

            // Verify our unrelated session advisory lock is STILL held on `conn`!
            let held_rows = conn
                .q(&format!(
                    "SELECT count(*) FROM pg_locks \
                     WHERE locktype = 'advisory' AND pid = pg_backend_pid() AND granted \
                     AND ((classid::bigint << 32) | objid::bigint) = {UNRELATED_LOCK_KEY}"
                ))
                .await
                .expect("query pg_locks");
            let held_count = held_rows
                .last()
                .and_then(|rs| rs.first())
                .and_then(|r| r.first())
                .and_then(|v| v.as_deref());
            assert_eq!(held_count, Some("1"), "unrelated session advisory lock was unexpectedly unlocked!");
            conn.exec(&format!("SELECT pg_advisory_unlock({UNRELATED_LOCK_KEY})")).await.unwrap();

            // Also verify via PgApp::connect (which resolves #[deed(isolation = serializable)] -> Strategy::Serializable)
            let app = ssi_app::Shop::connect(Pool::new(&url, Duration::ZERO))
                .await
                .expect("connect");
            let (app_stats, app_res) = app
                .run_with_stats(ssi_app::use_coupon, ssi_app::UseCoupon { coupon: ssi_app::CouponId(1) })
                .await
                .expect("run_with_stats");
            assert_eq!(app_res, Ok(()));
            assert_eq!(app_stats.retries, 0);
            assert!(app_stats.conflicts.is_empty());

            // Concurrent contention: 4 writers racing for the remaining 3 uses (cap=5, used=2 -> 3 left).
            let mut handles = Vec::new();
            for _ in 0..4 {
                let cx = cx.clone();
                let url = url.clone();
                handles.push(tokio::task::spawn_local(async move {
                    let mut c = Conn::connect(&url, Duration::ZERO).await;
                    execute::<ssi_app::use_coupon>(
                        &cx,
                        &mut c,
                        &Req::new(ssi_app::UseCoupon { coupon: ssi_app::CouponId(1) }),
                        Strategy::Serializable,
                    )
                    .await
                }));
            }
            let mut ok_count = 0;
            let mut spent_count = 0;
            for h in handles {
                let (st, res) = h.await.unwrap();
                match res.map(|r| r.map(|o| o.plain())) {
                    Some(Ok(())) => ok_count += 1,
                    Some(Err(ssi_app::Refuse::CouponSpent)) => spent_count += 1,
                    other => panic!("unexpected result: {other:?}, fault: {:?}", st.fault),
                }
            }
            assert_eq!((ok_count, spent_count), (3, 1), "3 must succeed and 1 must be refused CouponSpent");
        });
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

// ---------------------------------------------------------------------------
// P0-6 live Postgres tests (RelayObserver, bounded concurrency, lost lease, cached plans)
// ---------------------------------------------------------------------------

mod relay_app {
    use std::time::Duration;
    use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Billing;

    #[store(keeper = outside, once_per_key)]
    pub struct Gateway;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct JobId(pub i64);

    #[kind(in = Billing, stored_as = "jobs", ids = natural)]
    pub struct Job {
        #[key]
        pub id: JobId,
        pub done_at: Option<Instant>,
        pub failed_at: Option<Instant>,
    }

    #[kind(in = Gateway, ids = natural)]
    pub struct Charge {
        #[key]
        pub id: JobId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoJob,
        NotOpen,
    }

    pub struct SendCharge;
    impl Effect for SendCharge {
        type Step = Charge;
        type Mark = Job;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.keep_asking(Duration::from_secs(30))
                .open_while_absent(Job::done_at)
                .open_while_absent(Job::failed_at)
                .done_by(mark_done)
                .undone_on_rejection_by(mark_failed)
        }
    }

    #[derive(Request)]
    pub struct OpenJob {
        pub id: JobId,
    }

    #[deed]
    pub fn open_job(world: &World<Billing>, req: OpenJob) -> Result<(), Refuse> {
        world.send(
            SendCharge,
            Charge::insert(Charge::new().id(req.id.clone())),
            Job::insert(Job::new().id(req.id)),
        );
        Ok(())
    }

    #[derive(Request)]
    pub struct EndJob {
        pub id: JobId,
        pub at: Instant,
    }

    impl FromEnded for EndJob {
        fn from_ended(e: &Ended) -> Option<Self> {
            Some(EndJob { id: e.key::<JobId>()?, at: e.at() })
        }
    }

    #[deed]
    pub fn mark_done(world: &World<Billing>, req: EndJob) -> Result<(), Refuse> {
        let j = world.require(Job::key(req.id), Refuse::NoJob)?;
        world.ensure(j.done_at.is_none() && j.failed_at.is_none(), Refuse::NotOpen)?;
        world.update(j, |j| j.done_at.set(req.at));
        Ok(())
    }

    #[deed]
    pub fn mark_failed(world: &World<Billing>, req: EndJob) -> Result<(), Refuse> {
        let j = world.require(Job::key(req.id), Refuse::NoJob)?;
        world.ensure(j.done_at.is_none() && j.failed_at.is_none(), Refuse::NotOpen)?;
        world.update(j, |j| j.failed_at.set(req.at));
        Ok(())
    }

    app! {
        pub Billing {
            kinds: [Job, Charge],
            deeds: [open_job, mark_done, mark_failed],
        }
    }
}

#[derive(Clone)]
struct SlowGateway {
    delay: Duration,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    steal_lease_url: Option<String>,
    stole_once: Arc<AtomicBool>,
}

impl SlowGateway {
    fn new(delay: Duration) -> Self {
        Self {
            delay,
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
            steal_lease_url: None,
            stole_once: Arc::new(AtomicBool::new(false)),
        }
    }

    fn stealing_lease_on(mut self, url: String) -> Self {
        self.steal_lease_url = Some(url);
        self
    }
}

impl OutsideStore for SlowGateway {
    type Arena = relay_app::Gateway;

    fn offer(&self) -> Offer {
        mithaq_planner::promised(mithaq::Promises {
            once_per_key: true,
            ..Default::default()
        })
    }

    fn answers_within(&self) -> Option<Duration> {
        Some(Duration::from_secs(5))
    }

    async fn land(&self, _write: Landing, _now: i64) -> Answer {
        let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if let Some(url) = &self.steal_lease_url {
            if !self.stole_once.swap(true, Ordering::SeqCst) {
                // Simulate another relay taking over after lease expiry while this send was in flight.
                let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
                    .await
                    .expect("steal connect");
                tokio::task::spawn_local(async move {
                    let _ = conn.await;
                });
                client
                    .execute("UPDATE mithaq_outbox SET claimed_by = 'other-relay'", &[])
                    .await
                    .expect("steal claim");
            }
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Answer::Landed
    }

    async fn read(&self, _kind: &str, _key: &[(String, Value)], _now: i64) -> Result<Option<Fields>, String> {
        Ok(None)
    }

    async fn records(&self, _now: i64) -> Result<Memory, String> {
        Ok(Memory::default())
    }
}

#[derive(Clone, Default)]
struct RecordingObserver {
    steps: Arc<Mutex<Vec<Stepped>>>,
    errors: Arc<Mutex<Vec<String>>>,
    lost_leases: Arc<Mutex<Vec<i64>>>,
    stop_on_step: Arc<Mutex<Option<Stop>>>,
    stop_on_error: Arc<Mutex<Option<Stop>>>,
}

impl RelayObserver for RecordingObserver {
    fn on_step(&self, stepped: &Stepped) {
        self.steps.lock().unwrap().push(stepped.clone());
        if let Some(stop) = self.stop_on_step.lock().unwrap().as_ref() {
            stop.stop();
        }
    }

    fn on_error(&self, error: &str) {
        self.errors.lock().unwrap().push(error.to_string());
        if let Some(stop) = self.stop_on_error.lock().unwrap().as_ref() {
            stop.stop();
        }
    }

    fn on_lost_lease(&self, row_id: i64) {
        self.lost_leases.lock().unwrap().push(row_id);
    }
}

fn now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}

#[test]
fn relay_hardening_observer_concurrency_lost_lease_and_cached_plans() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-test-relay-p06");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55506, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let schema = format!(
        "CREATE TABLE jobs (id int8 PRIMARY KEY, done_at timestamptz, failed_at timestamptz);\n{}",
        mithaq_pg::pg::RUNTIME_TABLES
    );

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            // 1. Cached saga plans & bounded concurrent delivery
            pg.fresh_db("relay_conc", &schema);
            let url = pg.url("relay_conc");
            let gw = SlowGateway::new(Duration::from_millis(150));
            let app = relay_app::Billing::connect(Pool::new(&url, Duration::ZERO))
                .with(gw.clone())
                .await
                .expect("connect");

            // PgApp::relay() reuses the cached Arc<BTreeMap<..>> (zero re-tracing)
            let r1 = app.relay();
            let r2 = app.relay();
            assert_eq!(
                r1.cached_plans_ptr(),
                r2.cached_plans_ptr(),
                "PgApp::relay() must reuse cached saga plans rather than re-tracing"
            );

            // Enqueue 4 jobs and process them with bounded concurrency = 4
            for i in 1..=4 {
                app.run(
                    relay_app::open_job,
                    relay_app::OpenJob { id: relay_app::JobId(i) },
                )
                .await
                .unwrap()
                .unwrap();
            }
            let obs = RecordingObserver::default();
            let t0 = Instant::now();
            let st = app
                .relay()
                .concurrency(4)
                .observed_by(obs.clone())
                .step(now_us())
                .await
                .expect("step");
            let elapsed = t0.elapsed();
            assert_eq!((st.claimed, st.sent, st.ran, st.ended, st.lost_leases), (4, 4, 4, 4, 0), "{st:?}");
            assert!(st.faults.is_empty(), "{st:?}");
            assert!(
                gw.max_in_flight.load(Ordering::SeqCst) >= 2,
                "expected concurrent delivery (max_in_flight >= 2), got {}",
                gw.max_in_flight.load(Ordering::SeqCst)
            );
            assert!(
                elapsed < Duration::from_millis(550),
                "4 x 150ms sends should overlap concurrently, took {elapsed:?}"
            );
            assert_eq!(obs.steps.lock().unwrap().len(), 1);
            assert!(obs.errors.lock().unwrap().is_empty());
            assert!(obs.lost_leases.lock().unwrap().is_empty());

            // 2. Lost-lease detection (RECORD rows_affected == 0)
            pg.fresh_db("relay_lost", &schema);
            let lost_url = pg.url("relay_lost");
            let steal_gw = SlowGateway::new(Duration::from_millis(10)).stealing_lease_on(lost_url.clone());
            let app_lost = relay_app::Billing::connect(Pool::new(&lost_url, Duration::ZERO))
                .with(steal_gw)
                .await
                .expect("connect");
            app_lost
                .run(relay_app::open_job, relay_app::OpenJob { id: relay_app::JobId(99) })
                .await
                .unwrap()
                .unwrap();
            let obs_lost = RecordingObserver::default();
            let st_lost = app_lost
                .relay()
                .observed_by(obs_lost.clone())
                .step(now_us())
                .await
                .expect("step");
            assert_eq!(st_lost.claimed, 1);
            assert_eq!(st_lost.lost_leases, 1, "must detect lost lease when RECORD affects 0 rows: {st_lost:?}");
            assert_eq!(st_lost.ended, 0, "lost-lease row must not be counted as ended: {st_lost:?}");
            assert!(
                st_lost.faults.iter().any(|f| f.contains("lost lease")),
                "expected lost lease fault message: {:?}",
                st_lost.faults
            );
            assert_eq!(obs_lost.lost_leases.lock().unwrap().len(), 1);
            assert_eq!(obs_lost.steps.lock().unwrap().len(), 1);

            // 3. Rolling-deploy safety (R2-P1-2): UnknownSaga rows are NEVER claimed or orphaned
            //    by a pod whose plans do not declare that saga.
            pg.fresh_db("relay_fault", &schema);
            let fault_url = pg.url("relay_fault");
            let app_fault = relay_app::Billing::connect(Pool::new(&fault_url, Duration::ZERO))
                .with(SlowGateway::new(Duration::ZERO))
                .await
                .expect("connect");
            let (db, drv) = tokio_postgres::connect(&fault_url, tokio_postgres::NoTls).await.unwrap();
            tokio::task::spawn_local(async move {
                let _ = drv.await;
            });
            db.execute(
                "INSERT INTO mithaq_outbox (saga, kind, op, key, fields, endings) \
                 VALUES ('FutureSagaFromNewerPod', 'Charge', 'insert', '[]', '[]', '[]')",
                &[],
            )
            .await
            .unwrap();
            let st_unknown = app_fault.relay().step(now_us()).await.expect("step");
            assert_eq!(st_unknown.claimed, 0, "older pod must NOT claim unknown saga: {st_unknown:?}");
            let (claimed_by, has_next_at): (Option<String>, bool) = db
                .query_one(
                    "SELECT claimed_by, next_at IS NOT NULL FROM mithaq_outbox WHERE saga = 'FutureSagaFromNewerPod'",
                    &[],
                )
                .await
                .map(|r| (r.get(0), r.get(1)))
                .unwrap();
            assert_eq!(claimed_by, None, "unknown saga row must remain unclaimed");
            assert!(has_next_at, "unknown saga row must keep non-NULL next_at for newer pods");

            // 3b. Relay::run reports per-row faults via RelayObserver::on_step (never silently discarded)
            db.execute(
                "INSERT INTO mithaq_outbox (saga, kind, op, key, fields, endings) \
                 VALUES ('SendCharge', 'NoSuchKind', 'insert', '[]', '[]', '[]')",
                &[],
            )
            .await
            .unwrap();
            let obs_fault = RecordingObserver::default();
            let relay_fault = app_fault
                .relay()
                .every(Duration::from_millis(10))
                .observed_by(obs_fault.clone());
            *obs_fault.stop_on_step.lock().unwrap() = Some(relay_fault.stopper());
            relay_fault.run().await.expect("run completes cleanly when stopped");
            let seen_steps = obs_fault.steps.lock().unwrap();
            assert!(!seen_steps.is_empty(), "on_step must be called by Relay::run");
            assert!(
                seen_steps[0].faults.iter().any(|f| f.contains("NoSuchKind")),
                "on_step must surface per-row faults: {:?}",
                seen_steps[0]
            );

            // 4. Relay::run reports DB / step errors via RelayObserver::on_error (never silently discarded)
            db.execute("DROP TABLE mithaq_outbox", &[]).await.unwrap();
            let obs_err = RecordingObserver::default();
            let relay_err = app_fault
                .relay()
                .every(Duration::from_millis(10))
                .observed_by(obs_err.clone());
            *obs_err.stop_on_error.lock().unwrap() = Some(relay_err.stopper());
            relay_err.run().await.expect("run stops cleanly after reporting DB error");
            let seen_errs = obs_err.errors.lock().unwrap();
            assert!(!seen_errs.is_empty(), "on_error must be called when step() fails in Relay::run");
            assert!(
                seen_errs[0].contains("claim:"),
                "expected claim error from dropped outbox table, got: {:?}",
                seen_errs[0]
            );
        });
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

// ---------------------------------------------------------------------------
// R2-P1-1 / P2: Relay::run is Send (runs on multi-threaded tokio::spawn) & unique UUID IDs
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_run_is_send_on_tokio_spawn_and_uses_unique_uuid_ids() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-test-relay-send");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55515, false);
    let schema = format!(
        "CREATE TABLE jobs (id int8 PRIMARY KEY, done_at timestamptz, failed_at timestamptz);\n{}",
        mithaq_pg::pg::RUNTIME_TABLES
    );
    pg.fresh_db("relay_send", &schema);
    let url = pg.url("relay_send");
    let app = relay_app::Billing::connect(Pool::connect(&url).expect("pool"))
        .with(SlowGateway::new(Duration::ZERO))
        .await
        .expect("connect");

    let r1 = app.relay();
    let r2 = app.relay();
    assert_ne!(r1.id(), r2.id(), "each relay must get a globally unique UUID-based id");
    assert!(r1.id().starts_with("relay-"), "unexpected relay id: {}", r1.id());

    app.run(relay_app::open_job, relay_app::OpenJob { id: relay_app::JobId(42) })
        .await
        .unwrap()
        .unwrap();

    let obs = RecordingObserver::default();
    let relay = app
        .relay()
        .every(Duration::from_millis(10))
        .observed_by(obs.clone());
    *obs.stop_on_step.lock().unwrap() = Some(relay.stopper());

    // Spawning `relay.run()` directly on the multi-threaded Tokio executor proves `Send`.
    let handle = tokio::spawn(relay.run());
    handle.await.expect("join").expect("relay.run succeeded");

    let steps = obs.steps.lock().unwrap();
    assert!(!steps.is_empty());
    assert_eq!(steps[0].ended, 1, "spawned Send relay must end the queued job: {:?}", steps[0]);
    pg.stop();
}

// ---------------------------------------------------------------------------
// R2-P1-3: Strategy::Serializable retries 40001 on COMMIT for refusing / write-free paths
// ---------------------------------------------------------------------------

mod ssi_commit_app {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Ledger;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CellId(pub i64);

    #[kind(in = Ledger, stored_as = "cells")]
    pub struct Cell {
        #[key]
        pub id: CellId,
        pub val: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
        NotZero,
    }

    #[derive(Request)]
    pub struct CheckCells {
        pub a: CellId,
        pub b: CellId,
    }

    /// Write-free / refusing SSI deed: reads two cells, refuses `NotZero` if `a + b != 0`, or
    /// returns `Ok(())` without writing if `a + b == 0`.
    #[deed(isolation = serializable)]
    pub fn check_cells(world: &World<Ledger>, req: CheckCells) -> Result<(), Refuse> {
        let ca = world.require(Cell::key(req.a), Refuse::Missing)?;
        let cb = world.require(Cell::key(req.b), Refuse::Missing)?;
        world.ensure(ca.val + cb.val == 0, Refuse::NotZero)?;
        Ok(())
    }

    app! {
        pub Ledger {
            kinds: [Cell],
            deeds: [check_cells],
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serializable_commit_retries_40001_on_refusing_and_write_free_paths() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/pg-test-ssi-commit");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55516, false);
    pg.fresh_db(
        "ssi_commit",
        "CREATE TABLE cells (id int8 PRIMARY KEY, val int8 NOT NULL);\n\
         INSERT INTO cells VALUES (1, 0), (2, 0);",
    );
    let url = pg.url("ssi_commit");
    let app = ssi_commit_app::Ledger::connect(Pool::connect(&url).expect("pool"))
        .await
        .expect("connect");

    // Verify a classic PostgreSQL SSI read-only/write-free transaction commits cleanly and
    // under concurrent writers that trigger 40001 on COMMIT, Strategy::Serializable retries
    // instead of returning a fault or unserializable result.
    let (admin, drv) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = drv.await;
    });

    // Run concurrent SSI read-only checks alongside concurrent SSI writers alternating (1, -1) / (-1, 1)
    // and (1, 1) so read-only SSI transactions encounter dangerous rw-antidependency cycles at COMMIT.
    let mut writer_tasks = Vec::new();
    for w in 0..2 {
        let url = url.clone();
        writer_tasks.push(tokio::spawn(async move {
            let (c, d) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(async move {
                let _ = d.await;
            });
            for i in 0..20 {
                let _ = c.batch_execute("BEGIN ISOLATION LEVEL SERIALIZABLE").await;
                let _ = c.query("SELECT val FROM cells WHERE id = $1", &[&(if w == 0 { 1i64 } else { 2i64 })]).await;
                let _ = c
                    .execute(
                        "UPDATE cells SET val = $1 WHERE id = $2",
                        &[&(if (i + w) % 2 == 0 { 1i64 } else { 0i64 }), &(if w == 0 { 2i64 } else { 1i64 })],
                    )
                    .await;
                if c.batch_execute("COMMIT").await.is_err() {
                    let _ = c.batch_execute("ROLLBACK").await;
                }
            }
        }));
    }

    for _ in 0..20 {
        let res = app
            .run(
                ssi_commit_app::check_cells,
                ssi_commit_app::CheckCells {
                    a: ssi_commit_app::CellId(1),
                    b: ssi_commit_app::CellId(2),
                },
            )
            .await
            .expect("Strategy::Serializable must retry 40001 on COMMIT instead of faulting");
        assert!(matches!(res, Ok(()) | Err(ssi_commit_app::Refuse::NotZero)));
    }
    for t in writer_tasks {
        t.await.unwrap();
    }
    let _ = admin;
    pg.stop();
}
