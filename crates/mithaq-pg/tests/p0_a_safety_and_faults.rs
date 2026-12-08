//! Live PostgreSQL regression tests for Phase 0 Batch P0-A:
//!
//! 1. Mid-flight cancellation safety (`R3-P0-1`): dropping/cancelling a multi-trip `Serializable`
//!    or `Locking` `PgApp::run(...)` future after Trip 1 (`BEGIN`) on a `max_size(1)` pool evicts
//!    the dirty connection via `deadpool_postgres::Object::take` instead of recycling an
//!    `IDLE IN TRANSACTION` socket or leaking row locks.
//! 2. Per-tx `SET LOCAL` timeout bounds for Neon PgBouncer (`PoolConfig::per_tx_timeouts` +
//!    `lock_timeout(None)`): ZERO startup `options`, enforced in both `PgApp::run` and
//!    `ReadPool::query`.
//! 3. Structured `Fault` & `PgError` (`FaultKind`, `sqlstate`, `constraint`, `during_commit`,
//!    `retry_after_secs`, clean `Display` without Postgres `DETAIL`, and `TelemetryObserver`
//!    `fault.kind` / `fault.sqlstate` / configurable `db.system`).

use std::time::{Duration, Instant};

use mithaq::prelude::*;
use mithaq_pg::pg::TempPg;
use mithaq_pg::{
    Fault, FaultKind, PgError, Pool, PostgresStore as _, ReadPool, Strategy,
};

#[store(keeper = postgres)]
pub struct Warehouse;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId(pub i64);

#[kind(in = Warehouse, stored_as = "w_items")]
pub struct WItem {
    #[key]
    pub id: ItemId,
    pub code: String,
    pub qty: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NotFound,
    OutOfStock,
}

#[derive(Request)]
pub struct TakeOne {
    pub id: ItemId,
}

#[derive(Request)]
pub struct CreateItem {
    pub id: ItemId,
    pub code: String,
    pub qty: i64,
}

#[derive(Request)]
pub struct ForceQty {
    pub id: ItemId,
    pub qty: i64,
}

#[deed]
pub fn take_one(world: &World<Warehouse>, req: TakeOne) -> Result<(), Refuse> {
    let it = world.require(WItem::key(req.id), Refuse::NotFound)?;
    world.ensure(it.qty > 0, Refuse::OutOfStock)?;
    world.update(it, |i| i.qty -= 1);
    Ok(())
}

#[deed]
pub fn create_item(world: &World<Warehouse>, req: CreateItem) -> Result<(), Refuse> {
    world.insert(WItem::new().id(req.id).code(req.code).qty(req.qty));
    Ok(())
}

#[deed]
pub fn force_qty(world: &World<Warehouse>, req: ForceQty) -> Result<(), Refuse> {
    let it = world.require(WItem::key(req.id), Refuse::NotFound)?;
    world.update(it, |i| i.qty.set(req.qty));
    Ok(())
}

app! {
    pub Warehouse {
        kinds: [WItem],
        deeds: [take_one, create_item, force_qty],
    }
}

#[store(keeper = postgres)]
pub struct SsiWarehouse;

#[kind(in = SsiWarehouse, stored_as = "w_items")]
pub struct SsiItem {
    #[key]
    pub id: ItemId,
    pub code: String,
    pub qty: i64,
}

#[deed(isolation = serializable)]
pub fn take_one_ssi(world: &World<SsiWarehouse>, req: TakeOne) -> Result<(), Refuse> {
    let it = world.require(SsiItem::key(req.id), Refuse::NotFound)?;
    world.ensure(it.qty > 0, Refuse::OutOfStock)?;
    world.update(it, |i| i.qty -= 1);
    Ok(())
}

app! {
    pub SsiWarehouse {
        kinds: [SsiItem],
        deeds: [take_one_ssi],
    }
}

const SCHEMA: &str = "
CREATE TABLE w_items (
    id bigint PRIMARY KEY,
    code text NOT NULL,
    qty bigint NOT NULL,
    CONSTRAINT w_items_code_uq UNIQUE (code),
    CONSTRAINT w_items_qty_nonneg CHECK (qty >= 0)
);
INSERT INTO w_items (id, code, qty) VALUES
    (1, 'SKU-SECRET-ALPHA', 10),
    (2, 'SKU-BETA', 5);
";

#[test]
fn mid_flight_cancellation_evicts_dirty_tx_on_max_size_1() {
    let Some(pg) = TempPg::try_start("cancel_safety") else {
        return;
    };
    pg.fresh_db("cancel_db", SCHEMA);
    let url = pg.url("cancel_db");

    // Use a single-threaded runtime so thread-local `pause_before_landing` fires deterministically.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // 1. Multi-trip Serializable (`BEGIN ISOLATION LEVEL SERIALIZABLE` in Trip 1, paused
        //    before landing, then dropped/cancelled mid-flight) on a `max_size(1)` pool.
        let ssi_pool = Pool::builder(&url)
            .max_size(1)
            .wait_timeout(Some(Duration::from_secs(2)))
            .build()
            .unwrap();
        let ssi_app = SsiWarehouse::connect(ssi_pool).await.unwrap();

        let (reached, _go) = mithaq_runtime::fast::pause_before_landing("take_one_ssi");
        {
            let run_fut = ssi_app.run(take_one_ssi, TakeOne { id: ItemId(1) });
            tokio::pin!(run_fut);
            let mut reached_fut = std::pin::pin!(reached.notified());
            // Drive `run_fut` until Trip 1 (`BEGIN ISOLATION LEVEL SERIALIZABLE` + `SELECT`) has
            // finished and paused right before landing, then drop `run_fut` WITHOUT committing!
            tokio::select! {
                _ = &mut run_fut => panic!("take_one_ssi should have paused before landing"),
                _ = &mut reached_fut => {}
            }
            // `run_fut` drops here while holding an open Serializable transaction!
        }

        // Next `app.run(...)` on the SAME `max_size(1)` pool must succeed cleanly!
        assert_eq!(
            ssi_app.run(take_one_ssi, TakeOne { id: ItemId(1) }).await.unwrap(),
            Ok(())
        );
        // `app.reader().query(...)` on the SAME `max_size(1)` pool must succeed cleanly!
        let (qty,): (i64,) = ssi_app
            .reader()
            .query_one_as("check_qty_after_ssi_cancel", "SELECT qty FROM w_items WHERE id = $1", &[&1i64])
            .await
            .expect("reader must work cleanly after mid-flight Serializable cancellation");
        assert_eq!(qty, 9);

        // Zero leaked `idle in transaction` sessions on this database.
        let (leaked_tx,): (i64,) = ssi_app
            .reader()
            .query_one_as(
                "check_no_idle_in_tx",
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND state LIKE 'idle in transaction%'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(leaked_tx, 0, "no connection may remain idle in transaction after cancellation");

        // 2. Multi-trip `Strategy::Locking` (`BEGIN; SELECT ... FOR UPDATE` acquires an exclusive
        //    row lock in Trip 1, paused before landing, then dropped mid-flight) on `max_size(1)`.
        let lock_pool = Pool::builder(&url)
            .max_size(1)
            .lock_timeout(Some(Duration::from_millis(500)))
            .wait_timeout(Some(Duration::from_secs(2)))
            .build()
            .unwrap();
        let lock_app = Warehouse::for_test(lock_pool, Strategy::Locking);

        let (reached2, _go2) = mithaq_runtime::fast::pause_before_landing("take_one");
        {
            let run_fut = lock_app.run(take_one, TakeOne { id: ItemId(1) });
            tokio::pin!(run_fut);
            let mut reached_fut = std::pin::pin!(reached2.notified());
            tokio::select! {
                _ = &mut run_fut => panic!("take_one should have paused before landing"),
                _ = &mut reached_fut => {}
            }
            // `run_fut` drops here while holding a `FOR UPDATE` row lock on `w_items.id = 1`!
        }

        // Next `app.run(...)` on the SAME row must acquire the lock immediately (zero leaked row
        // locks, zero `55P03`, zero `25P02`)!
        assert_eq!(
            lock_app.run(take_one, TakeOne { id: ItemId(1) }).await.unwrap(),
            Ok(())
        );
        let (qty2,): (i64,) = lock_app
            .reader()
            .query_one_as("check_qty_after_lock_cancel", "SELECT qty FROM w_items WHERE id = $1", &[&1i64])
            .await
            .unwrap();
        assert_eq!(qty2, 8);
    });
}

#[test]
fn per_tx_set_local_timeouts_work_with_zero_startup_options() {
    let Some(pg) = TempPg::try_start("per_tx_timeouts") else {
        return;
    };
    pg.fresh_db("tx_to_db", SCHEMA);
    let url = pg.url("tx_to_db");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let pool = Pool::builder(&url)
            .max_size(2)
            .lock_timeout(None)
            .per_tx_timeouts(
                Some(Duration::from_millis(200)),
                Some(Duration::from_millis(150)),
                Some(Duration::from_secs(5)),
            )
            .build()
            .unwrap();

        // 1. Verify ZERO startup `options` were sent: bare session defaults are all `0`.
        let bare = ReadPool::new(pool.clone())
            .read_only_tx(false)
            .statement_timeout(None)
            .lock_timeout(None)
            .idle_in_transaction_session_timeout(None);
        let (st0,): (String,) = bare.query_one_as("show_st0", "SHOW statement_timeout", &[]).await.unwrap();
        let (lt0,): (String,) = bare.query_one_as("show_lt0", "SHOW lock_timeout", &[]).await.unwrap();
        let (it0,): (String,) = bare
            .query_one_as("show_it0", "SHOW idle_in_transaction_session_timeout", &[])
            .await
            .unwrap();
        assert_eq!(st0, "0", "startup statement_timeout must be omitted");
        assert_eq!(lt0, "0", "startup lock_timeout must be omitted");
        assert_eq!(it0, "0", "startup idle_in_transaction_session_timeout must be omitted");

        // 2. Verify `ReadPool` enforces all 3 `SET LOCAL` timeouts inside transactions.
        let app = Warehouse::connect(pool.clone()).await.unwrap();
        let reader = app.reader();
        let (st,): (String,) = reader.query_one_as("show_st", "SHOW statement_timeout", &[]).await.unwrap();
        let (lt,): (String,) = reader.query_one_as("show_lt", "SHOW lock_timeout", &[]).await.unwrap();
        let (it,): (String,) = reader
            .query_one_as("show_it", "SHOW idle_in_transaction_session_timeout", &[])
            .await
            .unwrap();
        assert_eq!(st, "200ms");
        assert_eq!(lt, "150ms");
        assert_eq!(it, "5s");

        // Enforced live: `pg_sleep(1)` hits `57014` via `SET LOCAL statement_timeout = '200ms'`.
        let st_err = reader
            .query("sleep_per_tx_st", "SELECT pg_sleep(1)", &[])
            .await
            .unwrap_err();
        assert_eq!(st_err.sqlstate(), Some("57014"));
        assert_eq!(st_err.fault_kind(), FaultKind::Capacity);
        let st_fault = Fault::from(st_err);
        assert_eq!(st_fault.kind(), FaultKind::Capacity);
        assert_eq!(st_fault.sqlstate(), Some("57014"));
        assert_eq!(st_fault.retry_after_secs(), Some(1));

        // 3. Verify `PgApp::run` enforces `SET LOCAL lock_timeout = '150ms'` with ZERO startup options!
        //    Hold an exclusive row lock on `w_items.id = 1` on a separate connection.
        let locker_pool = Pool::builder(&url).max_size(1).lock_timeout(None).build().unwrap();
        let mut locker = locker_pool.take().await.unwrap();
        locker.exec("BEGIN").await.unwrap();
        locker.exec("SELECT 1 FROM w_items WHERE id = 1 FOR UPDATE").await.unwrap();

        let t0 = Instant::now();
        let err = app
            .run(take_one, TakeOne { id: ItemId(1) })
            .await
            .expect_err("take_one must fail with lock_timeout via SET LOCAL");
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "per-tx SET LOCAL lock_timeout should fail fast (took {:?})",
            t0.elapsed()
        );
        assert_eq!(err.kind(), FaultKind::Capacity, "got {err:?}");
        assert_eq!(err.sqlstate(), Some("55P03"), "got {err:?}");
        assert_eq!(err.retry_after_secs(), Some(1), "got {err:?}");

        locker.exec("ROLLBACK").await.unwrap();
        drop(locker);

        // Once the lock is released, `PgApp::run` commits cleanly in 1 RTT with `SET LOCAL` bounds.
        assert_eq!(
            app.run(take_one, TakeOne { id: ItemId(1) }).await.unwrap(),
            Ok(())
        );
    });
}

#[test]
fn structured_fault_exposes_constraint_sqlstate_and_hides_detail() {
    let Some(pg) = TempPg::try_start("structured_fault") else {
        return;
    };
    pg.fresh_db("fault_db", SCHEMA);
    let url = pg.url("fault_db");

    #[cfg(feature = "tracing")]
    let events = {
        use std::sync::{Arc, Mutex};
        use tracing::field::{Field, Visit};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Metadata, Subscriber};

        #[derive(Clone, Default)]
        struct CapSub {
            events: Arc<Mutex<Vec<(String, String)>>>,
        }
        struct Visitor(String);
        impl Visit for Visitor {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(&mut self.0, "{}={:?} ", field.name(), value);
            }
            fn record_str(&mut self, field: &Field, value: &str) {
                use std::fmt::Write;
                let _ = write!(&mut self.0, "{}={} ", field.name(), value);
            }
        }
        impl Subscriber for CapSub {
            fn enabled(&self, _: &Metadata<'_>) -> bool { true }
            fn new_span(&self, _: &Attributes<'_>) -> Id { Id::from_u64(1) }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut v = Visitor(String::new());
                event.record(&mut v);
                self.events
                    .lock()
                    .unwrap()
                    .push((event.metadata().target().to_string(), v.0));
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }
        let sub = CapSub::default();
        let events = Arc::clone(&sub.events);
        let _ = tracing::subscriber::set_global_default(sub);
        events
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let pool = Pool::builder(&url)
            .max_size(2)
            .lock_timeout(Some(Duration::from_millis(120)))
            .build()
            .unwrap();

        #[cfg(any(feature = "tracing", feature = "metrics"))]
        let app = Warehouse::connect(pool.clone())
            .observed_by(mithaq_pg::observe::TelemetryObserver::new().db_system("cockroachdb"))
            .await
            .unwrap();
        #[cfg(not(any(feature = "tracing", feature = "metrics")))]
        let app = Warehouse::connect(pool.clone()).await.unwrap();

        // 1. Unique constraint violation (`23505` on `w_items_code_uq`): exposes exact sqlstate,
        //    exact constraint name, `FaultKind::Constraint`, `during_commit == true`, and NEVER
        //    leaks Postgres `DETAIL` (which would contain `SKU-SECRET-ALPHA`).
        let dup_err = app
            .run(
                create_item,
                CreateItem {
                    id: ItemId(99),
                    code: "SKU-SECRET-ALPHA".into(),
                    qty: 1,
                },
            )
            .await
            .expect_err("duplicate unique code must fail with 23505");
        assert!(matches!(dup_err, Fault::Store(_)), "expected Fault::Store, got {dup_err:?}");
        assert_eq!(dup_err.kind(), FaultKind::Constraint);
        assert_eq!(dup_err.sqlstate(), Some("23505"));
        assert_eq!(dup_err.constraint(), Some("w_items_code_uq"));
        assert!(dup_err.is_during_commit());
        assert_eq!(dup_err.retry_after_secs(), None);
        let dup_display = dup_err.to_string();
        assert!(
            !dup_display.contains("SKU-SECRET-ALPHA") && !dup_display.contains("DETAIL"),
            "Display must never leak Postgres DETAIL payloads: {dup_display}"
        );

        // 2. CHECK constraint violation (`23514` on `w_items_qty_nonneg`): exposes exact sqlstate
        //    and exact constraint name without retries.
        let chk_err = app
            .run(
                force_qty,
                ForceQty {
                    id: ItemId(2),
                    qty: -5,
                },
            )
            .await
            .expect_err("negative qty must fail with 23514");
        assert!(matches!(chk_err, Fault::Store(_)), "expected Fault::Store, got {chk_err:?}");
        assert_eq!(chk_err.kind(), FaultKind::Constraint);
        assert_eq!(chk_err.sqlstate(), Some("23514"));
        assert_eq!(chk_err.constraint(), Some("w_items_qty_nonneg"));
        assert!(chk_err.is_during_commit());
        assert_eq!(chk_err.retry_after_secs(), None);

        // 3. `PgError` directly exposes `sqlstate()`, `constraint()`, `fault_kind()` on ReadPool
        //    and `PoolError::Timeout` maps to `FaultKind::Capacity`.
        let tiny = Pool::builder(&url)
            .max_size(1)
            .wait_timeout(Some(Duration::from_millis(50)))
            .build()
            .unwrap();
        let _held = tiny.take().await.unwrap();
        let pool_to: PgError = tiny.take().await.err().expect("pool checkout should time out");
        assert_eq!(pool_to.fault_kind(), FaultKind::Capacity);
        assert_eq!(pool_to.sqlstate(), None);
        let pool_fault = Fault::from(pool_to);
        assert_eq!(pool_fault.kind(), FaultKind::Capacity);
        assert_eq!(pool_fault.retry_after_secs(), Some(1));
    });

    #[cfg(feature = "tracing")]
    {
        let list = events.lock().unwrap();
        assert!(
            list.iter().any(|(t, f)| {
                t == "mithaq::deed"
                    && f.contains("deed.outcome=faulted")
                    && f.contains("fault.kind=constraint")
                    && f.contains("fault.sqlstate=23514")
            }),
            "expected fault.kind=constraint and fault.sqlstate=23514 in telemetry, got {list:?}"
        );
        #[cfg(feature = "otel")]
        assert!(
            list.iter().any(|(t, f)| t == "mithaq::deed" && f.contains("db.system=cockroachdb")),
            "expected configurable db.system=cockroachdb in otel telemetry, got {list:?}"
        );
    }
}
