//! Comprehensive integration and unit tests for:
//! 1. `ReadPool` (`query`, `query_one`, `query_opt`, `query_as`, `query_one_as`, `query_opt_as`,
//!    `query_unprepared*`, and 3-query `pipeline3` in 1 consistent `REPEATABLE READ READ ONLY`
//!    snapshot).
//! 2. SQL-injection safety, read-only enforcement (`25006` + healthy connection recovery on
//!    `max_size(1)`), `statement_timeout` (`57014`), and `SELECT`-only role bulkhead isolation
//!    alongside `PgApp`.
//! 3. Native `LISTEN`/`NOTIFY` (`validate_channel`, parameterized `notify`, `Listener::connect`,
//!    `recv`, and clean `shutdown`).
//! 4. `PoolConfig` (`Pool::builder`: `max_size`, `wait_timeout`, `lock_timeout(None)`, custom
//!    `lock_timeout` / `statement_timeout`).
//! 5. Observability (`validate_traceparent` + feature-gated `tracing`/`otel`/`metrics` runtime
//!    verification with strict zero-PII checks).

use std::time::Duration;

use mithaq::prelude::*;
use mithaq_pg::pg::TempPg;
use mithaq_pg::{
    notify, validate_channel, validate_traceparent, FromRow, ListenEvent, Listener, Notification,
    PgError, Pool, PoolConfig, PostgresStore as _, ReadPool, ReadQuery,
};

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId(pub i64);

#[kind(in = Shop, stored_as = "items")]
pub struct Item {
    #[key]
    pub id: ItemId,
    pub label: String,
    pub qty: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NotFound,
    OutOfStock,
}

#[derive(Request)]
pub struct ReserveItem {
    pub id: ItemId,
}

#[deed]
pub fn reserve_item(world: &World<Shop>, req: ReserveItem) -> Result<(), Refuse> {
    let it = world.require(Item::key(req.id), Refuse::NotFound)?;
    world.ensure(it.qty > 0, Refuse::OutOfStock)?;
    world.update(it, |i| i.qty -= 1);
    Ok(())
}

app! {
    pub Shop {
        kinds: [Item],
        deeds: [reserve_item],
    }
}

const SCHEMA: &str = "
CREATE TABLE items (
    id bigint PRIMARY KEY,
    label text NOT NULL,
    qty bigint NOT NULL
);
INSERT INTO items (id, label, qty) VALUES
    (1, 'alpha', 10),
    (2, 'beta', 5),
    (3, 'gamma', 0);
";

#[derive(Debug, PartialEq, Eq)]
struct ItemRow {
    id: i64,
    label: String,
    qty: i64,
}

impl FromRow for ItemRow {
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, PgError> {
        Ok(Self {
            id: row.try_get("id")?,
            label: row.try_get("label")?,
            qty: row.try_get("qty")?,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TextCol(String);

impl FromRow for TextCol {
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, PgError> {
        Ok(Self(row.try_get(0)?))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct IntCol(i64);

impl FromRow for IntCol {
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, PgError> {
        Ok(Self(row.try_get(0)?))
    }
}

fn assert_send<T: Send>(_: &T) {}
fn assert_send_sync<T: Send + Sync>(_: &T) {}

#[test]
fn new_handles_and_futures_are_send_sync() {
    fn check(pool: Pool, cfg: PoolConfig, rp: ReadPool, mut listener: Listener, note: Notification) {
        assert_send_sync(&pool);
        assert_send_sync(&cfg);
        assert_send_sync(&rp);
        assert_send(&listener);
        assert_send_sync(&note);

        let q = rp.query("t", "SELECT 1", &[]);
        assert_send(&q);

        let p3 = rp.pipeline3::<IntCol, IntCol, IntCol>(
            ReadQuery::new("q1", "SELECT 1::bigint", &[]),
            ReadQuery::new("q2", "SELECT 2::bigint", &[]),
            ReadQuery::unprepared("q3", "SELECT 3::bigint", &[]),
        );
        assert_send(&p3);

        let nf = notify(&pool, "notices", "hi");
        assert_send(&nf);

        let cf = Listener::connect("postgres://localhost/db", &["notices"]);
        assert_send(&cf);

        let rf = listener.recv();
        assert_send(&rf);

        drop(rf);
        let ref_ev = listener.recv_event();
        assert_send(&ref_ev);
    }
    let _ = check;
}

#[test]
fn validate_channel_rules() {
    assert_eq!(validate_channel("notices").unwrap(), "notices");
    assert_eq!(validate_channel("_chan_123").unwrap(), "_chan_123");
    assert_eq!(validate_channel("CaseChannel").unwrap(), "CaseChannel");
    let max_ok = "a".repeat(63);
    assert_eq!(validate_channel(&max_ok).unwrap(), max_ok.as_str());

    let too_long = "a".repeat(64);
    for bad in [
        "",
        "bad; DROP TABLE items",
        "bad\"chan",
        "bad'chan",
        "1abc",
        "has space",
        "a--comment",
        "a/*comment*/",
        "café",
        too_long.as_str(),
    ] {
        let err = validate_channel(bad).unwrap_err();
        assert!(
            matches!(err, PgError::InvalidIdentifier(_)),
            "expected InvalidIdentifier for {bad:?}, got {err:?}"
        );
    }
}

#[test]
fn validate_traceparent_rules() {
    assert!(validate_traceparent(
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
    ));
    assert!(validate_traceparent(
        "00-00000000000000000000000000000001-0000000000000001-00"
    ));

    for bad in [
        "",
        "00-abc*/; DROP TABLE x; --",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01*/; DROP TABLE items;--",
        // version ff is forbidden by W3C Trace Context
        "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        // all-zero trace_id is forbidden
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        // all-zero parent_id is forbidden
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        // uppercase hex is forbidden by W3C Trace Context
        "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
        // wrong separators
        "00_4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        // short
        "00-4bf92f3577b34da6a3ce929d0e0e473-00f067aa0ba902b7-01",
    ] {
        assert!(!validate_traceparent(bad), "expected reject for {bad:?}");
    }
}

#[test]
fn read_pool_queries_pipeline_injection_and_bulkhead() {
    let Some(pg) = TempPg::try_start("read_pool") else {
        return;
    };
    pg.fresh_db("read_pool_db", SCHEMA);
    pg.psql(
        "read_pool_db",
        "
        CREATE ROLE almfkr_ro LOGIN;
        GRANT CONNECT ON DATABASE read_pool_db TO almfkr_ro;
        GRANT USAGE ON SCHEMA public TO almfkr_ro;
        GRANT SELECT ON items TO almfkr_ro;
        REVOKE INSERT, UPDATE, DELETE ON items FROM almfkr_ro;
        ",
    );

    let url = pg.url("read_pool_db");
    let ro_url = url.replace("user=mithaq", "user=almfkr_ro");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // 1. Single-connection pool to prove error paths NEVER poison the connection (`25P02`).
        let pool = Pool::builder(&url).max_size(1).build().unwrap();
        assert_eq!(pool.max_size(), 1);
        let rp = ReadPool::new(pool.clone());

        // Basic query / query_as / query_one_as / query_opt_as / query_unprepared*
        let rows = rp
            .query("list_raw", "SELECT id, label, qty FROM items ORDER BY id", &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);

        let typed: Vec<ItemRow> = rp
            .query_as("list_items", "SELECT id, label, qty FROM items ORDER BY id", &[])
            .await
            .unwrap();
        assert_eq!(
            typed,
            vec![
                ItemRow { id: 1, label: "alpha".into(), qty: 10 },
                ItemRow { id: 2, label: "beta".into(), qty: 5 },
                ItemRow { id: 3, label: "gamma".into(), qty: 0 },
            ]
        );

        let one: ItemRow = rp
            .query_one_as(
                "get_item",
                "SELECT id, label, qty FROM items WHERE id = $1",
                &[&2i64],
            )
            .await
            .unwrap();
        assert_eq!(one.label, "beta");

        let opt_some: Option<ItemRow> = rp
            .query_opt_as(
                "get_item_opt",
                "SELECT id, label, qty FROM items WHERE id = $1",
                &[&1i64],
            )
            .await
            .unwrap();
        assert_eq!(opt_some.unwrap().label, "alpha");

        let opt_none: Option<ItemRow> = rp
            .query_opt_as(
                "get_item_opt",
                "SELECT id, label, qty FROM items WHERE id = $1",
                &[&999i64],
            )
            .await
            .unwrap();
        assert!(opt_none.is_none());

        // Unexpected row counts error cleanly
        let err_zero = rp
            .query_one("get_missing", "SELECT id FROM items WHERE id = $1", &[&999i64])
            .await
            .unwrap_err();
        assert!(matches!(
            err_zero,
            PgError::UnexpectedRowCount { expected: "1", actual: 0 }
        ));
        let err_many = rp
            .query_opt("get_too_many", "SELECT id FROM items", &[])
            .await
            .unwrap_err();
        assert!(matches!(
            err_many,
            PgError::UnexpectedRowCount { expected: "0 or 1", actual: 3 }
        ));

        // Unprepared family
        let unprep_all: Vec<ItemRow> = rp
            .query_unprepared_as(
                "unprep_list",
                "SELECT id, label, qty FROM items WHERE qty >= $1 ORDER BY id",
                &[&5i64],
            )
            .await
            .unwrap();
        assert_eq!(unprep_all.len(), 2);

        let unprep_one: ItemRow = rp
            .query_unprepared_one_as(
                "unprep_one",
                "SELECT id, label, qty FROM items WHERE id = $1",
                &[&3i64],
            )
            .await
            .unwrap();
        assert_eq!(unprep_one.label, "gamma");

        let unprep_opt: Option<ItemRow> = rp
            .query_unprepared_opt_as(
                "unprep_opt",
                "SELECT id, label, qty FROM items WHERE id = $1",
                &[&404i64],
            )
            .await
            .unwrap();
        assert!(unprep_opt.is_none());

        // 3-query pipeline3 in 1 consistent REPEATABLE READ READ ONLY snapshot
        let (items_p, iso_p, snap_p): (Vec<ItemRow>, Vec<TextCol>, Vec<TextCol>) = rp
            .pipeline3(
                ReadQuery::new(
                    "pipe_items",
                    "SELECT id, label, qty FROM items WHERE qty > $1 ORDER BY id",
                    &[&0i64],
                ),
                ReadQuery::new(
                    "pipe_iso",
                    "SELECT current_setting('transaction_isolation') || ':' || current_setting('transaction_read_only')",
                    &[],
                ),
                ReadQuery::unprepared(
                    "pipe_snap",
                    "SELECT pg_current_snapshot()::text",
                    &[],
                ),
            )
            .await
            .unwrap();
        assert_eq!(items_p.len(), 2);
        assert_eq!(iso_p, vec![TextCol("repeatable read:on".into())]);
        assert_eq!(snap_p.len(), 1);
        assert!(!snap_p[0].0.is_empty());

        // Verify two queries inside one pipeline observe the exact same snapshot
        let (s1, s2): (Vec<TextCol>, Vec<TextCol>) = rp
            .pipeline2(
                ReadQuery::new("snap_a", "SELECT pg_current_snapshot()::text", &[]),
                ReadQuery::new("snap_b", "SELECT pg_current_snapshot()::text", &[]),
            )
            .await
            .unwrap();
        assert_eq!(s1, s2);

        // 2. Read-only enforcement (25006) + connection health recovery on max_size(1)
        for (label, sql) in [
            ("try_insert", "INSERT INTO items (id, label, qty) VALUES (99, 'evil', 1)"),
            ("try_update", "UPDATE items SET qty = 0 WHERE id = 1"),
            ("try_delete", "DELETE FROM items WHERE id = 1"),
        ] {
            let err = rp.query(label, sql, &[]).await.unwrap_err();
            let (code, _) = err.code_and_message();
            assert_eq!(code, "25006", "expected 25006 read_only_sql_transaction for {label}, got {err}");
            // Connection must NOT be stuck in 25P02 aborted transaction state!
            let check: IntCol = rp
                .query_one_as("after_err_select", "SELECT count(*) FROM items", &[])
                .await
                .expect("pooled connection must stay healthy after 25006 error");
            assert_eq!(check.0, 3);
        }

        // Pipeline write failure must also roll back cleanly and keep connection healthy
        let pipe_err = rp
            .pipeline(&[
                ReadQuery::new("ok_first", "SELECT 1::bigint", &[]),
                ReadQuery::new("bad_write", "DELETE FROM items WHERE id = 1", &[]),
                ReadQuery::new("after_bad", "SELECT 2::bigint", &[]),
            ])
            .await
            .unwrap_err();
        assert_eq!(pipe_err.code_and_message().0, "25006");
        let still_ok: IntCol = rp
            .query_one_as("after_pipe_err", "SELECT count(*) FROM items", &[])
            .await
            .expect("pooled connection must stay healthy after failed pipeline");
        assert_eq!(still_ok.0, 3);

        // Statement timeout (57014) + connection recovery
        let fast_timeout_rp = rp.clone().statement_timeout(Some(Duration::from_millis(50)));
        let timeout_err = fast_timeout_rp
            .query("sleep_too_long", "SELECT pg_sleep(1)", &[])
            .await
            .unwrap_err();
        assert_eq!(timeout_err.code_and_message().0, "57014");
        let after_timeout: IntCol = rp
            .query_one_as("after_timeout_ok", "SELECT count(*) FROM items", &[])
            .await
            .expect("connection must stay healthy after statement_timeout");
        assert_eq!(after_timeout.0, 3);

        // SQL-injection bind parameter test on BOTH prepared and unprepared queries
        let payload = "'; DROP TABLE items; --";
        let echo_prep: TextCol = rp
            .query_one_as("echo_prep", "SELECT $1::text", &[&payload])
            .await
            .unwrap();
        assert_eq!(echo_prep.0, payload);

        let echo_unprep: TextCol = rp
            .query_unprepared_one_as("echo_unprep", "SELECT $1::text", &[&payload])
            .await
            .unwrap();
        assert_eq!(echo_unprep.0, payload);

        let intact: IntCol = rp
            .query_one_as("items_intact", "SELECT count(*) FROM items", &[])
            .await
            .unwrap();
        assert_eq!(intact.0, 3, "items table must remain completely intact");

        // Tuple `FromRow` impls (1-tuple through 8-tuple, zero boilerplate structs)
        let (one_i64,): (i64,) = rp
            .query_one_as("tuple_1", "SELECT 42::bigint", &[])
            .await
            .unwrap();
        assert_eq!(one_i64, 42);

        let (t_id, t_label, t_in_stock): (i64, String, bool) = rp
            .query_one_as(
                "tuple_3",
                "SELECT id, label, qty > 0 FROM items WHERE id = $1",
                &[&1i64],
            )
            .await
            .unwrap();
        assert_eq!((t_id, t_label, t_in_stock), (1, "alpha".to_string(), true));

        let tuple_8: (i64, i64, i64, i64, i64, i64, i64, i64) = rp
            .query_one_as(
                "tuple_8",
                "SELECT 1::bigint, 2::bigint, 3::bigint, 4::bigint, 5::bigint, 6::bigint, 7::bigint, 8::bigint",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(tuple_8, (1, 2, 3, 4, 5, 6, 7, 8));

        let decode_err = rp
            .query_one_as::<(i64,)>("tuple_bad_type", "SELECT 'not-an-int'::text", &[])
            .await
            .unwrap_err();
        assert!(
            matches!(decode_err, PgError::Decode(_)),
            "expected PgError::Decode on tuple column mismatch, got {decode_err:?}"
        );

        // Mid-flight cancellation safety on ReadPool (`max_size(1)`): cancelling an active query
        // or pipeline must evict the busy connection via `Object::take` instead of recycling it
        // to head-of-line block or return `25P02`.
        let cancelled_single = tokio::time::timeout(
            Duration::from_millis(60),
            rp.query("cancel_sleep_single", "SELECT pg_sleep(5)", &[]),
        )
        .await;
        assert!(cancelled_single.is_err(), "single sleep query should time out client-side");
        let t_recover = std::time::Instant::now();
        let (ok_after_single,): (i64,) = rp
            .query_one_as("after_cancel_single", "SELECT 77::bigint", &[])
            .await
            .expect("ReadPool must recover immediately after single-query cancellation");
        assert_eq!(ok_after_single, 77);
        assert!(
            t_recover.elapsed() < Duration::from_secs(2),
            "evicted connection should not head-of-line block next query (took {:?})",
            t_recover.elapsed()
        );

        let cancelled_pipe = tokio::time::timeout(
            Duration::from_millis(60),
            rp.pipeline(&[
                ReadQuery::new("cancel_pipe_1", "SELECT 1::bigint", &[]),
                ReadQuery::new("cancel_pipe_2", "SELECT pg_sleep(5)", &[]),
            ]),
        )
        .await;
        assert!(cancelled_pipe.is_err(), "pipeline sleep query should time out client-side");
        let t_recover2 = std::time::Instant::now();
        let (ok_after_pipe,): (i64,) = rp
            .query_one_as("after_cancel_pipe", "SELECT 88::bigint", &[])
            .await
            .expect("ReadPool must recover immediately after pipeline cancellation");
        assert_eq!(ok_after_pipe, 88);
        assert!(
            t_recover2.elapsed() < Duration::from_secs(2),
            "evicted pipeline connection should not head-of-line block next query (took {:?})",
            t_recover2.elapsed()
        );

        // 3. Bulkhead isolation: SELECT-only Postgres role alongside PgApp
        let app = Shop::connect(Pool::connect(&url).unwrap()).await.unwrap();
        assert_eq!(
            app.run(reserve_item, ReserveItem { id: ItemId(1) }).await.unwrap(),
            Ok(())
        );
        // PgApp::reader() sees the committed update
        let via_app_reader: ItemRow = app
            .reader()
            .query_one_as("app_read_item", "SELECT id, label, qty FROM items WHERE id = $1", &[&1i64])
            .await
            .unwrap();
        assert_eq!(via_app_reader.qty, 9);

        // Dedicated SELECT-only role pool with bare 1-RTT mode (`read_only_tx(false)`, `statement_timeout(None)`)
        let ro_pool = Pool::builder(&ro_url).max_size(2).build().unwrap();
        let ro_reader = ReadPool::new(ro_pool)
            .read_only_tx(false)
            .statement_timeout(None);
        let ro_item: ItemRow = ro_reader
            .query_one_as("ro_read_item", "SELECT id, label, qty FROM items WHERE id = $1", &[&1i64])
            .await
            .unwrap();
        assert_eq!(ro_item.qty, 9);

        let ro_write_err = ro_reader
            .query("ro_try_delete", "DELETE FROM items WHERE id = 1", &[])
            .await
            .unwrap_err();
        assert_eq!(
            ro_write_err.code_and_message().0,
            "42501",
            "SELECT-only role must be blocked by Postgres RBAC even without BEGIN READ ONLY"
        );
    });
}

#[test]
fn native_listen_and_notify() {
    let Some(pg) = TempPg::try_start("listen_notify") else {
        return;
    };
    pg.fresh_db("listen_db", SCHEMA);
    let url = pg.url("listen_db");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let pool = Pool::connect(&url).unwrap();

        // Invalid channel rejected before connecting
        let bad = Listener::connect(&url, &["ok_chan", "bad; DROP TABLE items"]).await;
        assert!(matches!(bad, Err(PgError::InvalidIdentifier(_))));
        let bad_notify = notify(&pool, "bad\"chan", "payload").await;
        assert!(matches!(bad_notify, Err(PgError::InvalidIdentifier(_))));

        let mut listener = Listener::connect(&url, &["notices", "CaseChan"])
            .await
            .expect("listener connect + initial LISTEN must succeed");

        let evil_payload = "hi'; DROP TABLE items;--";
        notify(&pool, "notices", evil_payload)
            .await
            .expect("parameterized notify must succeed");

        let received = tokio::time::timeout(Duration::from_secs(5), listener.recv())
            .await
            .expect("notification timed out")
            .expect("listener stream ended unexpectedly");
        assert_eq!(received.channel, "notices");
        assert_eq!(received.payload, evil_payload);
        assert!(received.process_id > 0);

        // Case-sensitive quoted channel matches pg_notify exact case
        notify(&pool, "CaseChan", "exact-case-ok")
            .await
            .expect("case-sensitive notify must succeed");
        let received2 = tokio::time::timeout(Duration::from_secs(5), listener.recv())
            .await
            .expect("second notification timed out")
            .expect("listener stream ended unexpectedly");
        assert_eq!(received2.channel, "CaseChan");
        assert_eq!(received2.payload, "exact-case-ok");

        // Verify `items` table is untouched
        let count: IntCol = ReadPool::new(pool)
            .query_one_as("check_items", "SELECT count(*) FROM items", &[])
            .await
            .unwrap();
        assert_eq!(count.0, 3);

        // Clean shutdown
        listener.shutdown().await;

        // Reconnect emits `ListenEvent::Reconnected` followed by fresh notifications
        let reconnect_url = format!("{url} application_name=mithaq_listen_reconnect_test");
        let mut rlistener = Listener::connect(&reconnect_url, &["reconnect_chan"])
            .await
            .expect("reconnect listener connect must succeed");

        let pool2 = Pool::connect(&url).unwrap();
        notify(&pool2, "reconnect_chan", "before-kill").await.unwrap();
        let ev1 = tokio::time::timeout(Duration::from_secs(5), rlistener.recv_event())
            .await
            .expect("initial recv_event timed out")
            .expect("listener closed");
        assert!(
            matches!(ev1, ListenEvent::Notification(ref n) if n.channel == "reconnect_chan" && n.payload == "before-kill"),
            "expected initial notification, got {ev1:?}"
        );

        // Kill the listener's backend session to force disconnect + reconnect
        let (killed,): (i64,) = ReadPool::new(pool2.clone())
            .read_only_tx(false)
            .query_one_as(
                "kill_listener_backend",
                "SELECT count(*) FROM (SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = 'mithaq_listen_reconnect_test' AND pid <> pg_backend_pid()) t",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(killed, 1, "expected exactly 1 listener backend terminated");

        let ev_reconn = tokio::time::timeout(Duration::from_secs(5), rlistener.recv_event())
            .await
            .expect("timed out waiting for ListenEvent::Reconnected")
            .expect("listener closed on reconnect");
        assert_eq!(ev_reconn, ListenEvent::Reconnected);

        // Notifications work seamlessly after reconnect
        notify(&pool2, "reconnect_chan", "after-reconnect").await.unwrap();
        let ev2 = tokio::time::timeout(Duration::from_secs(5), rlistener.recv_event())
            .await
            .expect("post-reconnect notification timed out")
            .expect("listener closed");
        assert!(
            matches!(ev2, ListenEvent::Notification(ref n) if n.channel == "reconnect_chan" && n.payload == "after-reconnect"),
            "expected post-reconnect notification, got {ev2:?}"
        );

        rlistener.shutdown().await;
    });
}

#[test]
fn pool_config_builder_options() {
    let Some(pg) = TempPg::try_start("pool_cfg") else {
        return;
    };
    pg.fresh_db("pool_cfg_db", SCHEMA);
    let url = pg.url("pool_cfg_db");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // 1. max_size + wait_timeout
        let pool1 = Pool::builder(&url)
            .max_size(1)
            .wait_timeout(Some(Duration::from_millis(80)))
            .build()
            .unwrap();
        assert_eq!(pool1.max_size(), 1);
        let held = pool1.take().await.unwrap();
        let wait_err = pool1.take().await.err().expect("second checkout must time out");
        assert!(
            matches!(
                wait_err,
                PgError::Pool(deadpool_postgres::PoolError::Timeout(_))
            ),
            "expected PoolError::Timeout, got {wait_err:?}"
        );
        drop(held);
        // Checkout works again once released
        let _reacquired = pool1.take().await.unwrap();

        // 2. lock_timeout(None) omits startup options completely -> server default `0`
        let no_opts_pool = Pool::builder(&url)
            .max_size(2)
            .lock_timeout(None)
            .statement_timeout(None)
            .build()
            .unwrap();
        assert_eq!(no_opts_pool.max_size(), 2);
        let ro = ReadPool::new(no_opts_pool)
            .read_only_tx(false)
            .statement_timeout(None);
        let lock_to: TextCol = ro
            .query_one_as("show_lock_timeout", "SHOW lock_timeout", &[])
            .await
            .unwrap();
        assert_eq!(
            lock_to.0, "0",
            "lock_timeout(None) must omit startup -c lock_timeout option"
        );

        // 3. Explicit lock_timeout and statement_timeout
        let custom_pool = Pool::builder(&url)
            .max_size(2)
            .lock_timeout(Some(Duration::from_millis(1234)))
            .statement_timeout(Some(Duration::from_millis(2345)))
            .build()
            .unwrap();
        let ro_custom = ReadPool::new(custom_pool)
            .read_only_tx(false)
            .statement_timeout(None);
        let lt: TextCol = ro_custom
            .query_one_as("show_lt", "SHOW lock_timeout", &[])
            .await
            .unwrap();
        let st: TextCol = ro_custom
            .query_one_as("show_st", "SHOW statement_timeout", &[])
            .await
            .unwrap();
        assert_eq!(lt.0, "1234ms");
        assert_eq!(st.0, "2345ms");
    });
}

#[cfg(any(feature = "tracing", feature = "metrics"))]
#[test]
fn telemetry_observer_and_read_pool_observability_are_pii_free() {
    use mithaq_pg::observe::TelemetryObserver;
    use mithaq_pg::relay::{RelayObserver, Stepped};

    let Some(pg) = TempPg::try_start("telemetry") else {
        return;
    };
    pg.fresh_db("telemetry_db", SCHEMA);
    let url = pg.url("telemetry_db");

    #[cfg(feature = "tracing")]
    let events = {
        use std::sync::{Arc, Mutex};
        use tracing::field::{Field, Visit};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Metadata, Subscriber};

        #[derive(Clone, Default)]
        struct CaptureSubscriber {
            events: Arc<Mutex<Vec<(String, String)>>>,
        }

        struct FieldCollector(String);
        impl Visit for FieldCollector {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(&mut self.0, "{}={:?} ", field.name(), value);
            }
            fn record_str(&mut self, field: &Field, value: &str) {
                use std::fmt::Write;
                let _ = write!(&mut self.0, "{}={} ", field.name(), value);
            }
        }

        impl Subscriber for CaptureSubscriber {
            fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }
            fn record(&self, _span: &Id, _values: &Record<'_>) {}
            fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let target = event.metadata().target().to_string();
                let mut v = FieldCollector(String::new());
                event.record(&mut v);
                self.events.lock().unwrap().push((target, v.0));
            }
            fn enter(&self, _span: &Id) {}
            fn exit(&self, _span: &Id) {}
        }

        let cap = CaptureSubscriber::default();
        let events = Arc::clone(&cap.events);
        tracing::subscriber::set_global_default(cap).expect("set global tracing subscriber");
        events
    };

    #[cfg(feature = "metrics")]
    let metric_names = {
        use std::collections::HashSet;
        use std::sync::{Arc, Mutex};

        struct CaptureRecorder {
            names: Arc<Mutex<HashSet<String>>>,
        }

        impl metrics::Recorder for CaptureRecorder {
            fn describe_counter(
                &self,
                _key: metrics::KeyName,
                _unit: Option<metrics::Unit>,
                _description: metrics::SharedString,
            ) {
            }
            fn describe_gauge(
                &self,
                _key: metrics::KeyName,
                _unit: Option<metrics::Unit>,
                _description: metrics::SharedString,
            ) {
            }
            fn describe_histogram(
                &self,
                _key: metrics::KeyName,
                _unit: Option<metrics::Unit>,
                _description: metrics::SharedString,
            ) {
            }
            fn register_counter(
                &self,
                key: &metrics::Key,
                _metadata: &metrics::Metadata<'_>,
            ) -> metrics::Counter {
                self.names.lock().unwrap().insert(key.name().to_string());
                metrics::Counter::noop()
            }
            fn register_gauge(
                &self,
                key: &metrics::Key,
                _metadata: &metrics::Metadata<'_>,
            ) -> metrics::Gauge {
                self.names.lock().unwrap().insert(key.name().to_string());
                metrics::Gauge::noop()
            }
            fn register_histogram(
                &self,
                key: &metrics::Key,
                _metadata: &metrics::Metadata<'_>,
            ) -> metrics::Histogram {
                self.names.lock().unwrap().insert(key.name().to_string());
                metrics::Histogram::noop()
            }
        }

        let names = Arc::new(Mutex::new(HashSet::new()));
        let _ = metrics::set_global_recorder(CaptureRecorder { names: Arc::clone(&names) });
        names
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let obs = TelemetryObserver::new();
        let app = Shop::connect(Pool::connect(&url).unwrap())
            .observed_by(obs.clone())
            .await
            .unwrap();

        // Committed deed + refused deed
        assert_eq!(
            app.run(reserve_item, ReserveItem { id: ItemId(1) }).await.unwrap(),
            Ok(())
        );
        assert_eq!(
            app.run(reserve_item, ReserveItem { id: ItemId(3) }).await.unwrap(),
            Err(Refuse::OutOfStock)
        );

        // ReadPool query (ok + error) with secret bind param and (under otel) valid + invalid traceparent
        let secret_pii = "secret-user-pii-do-not-log-9942";
        #[allow(unused_mut)]
        let mut rp = app.reader();
        #[cfg(feature = "otel")]
        {
            // Invalid injection traceparent must be ignored
            let rp_bad = rp.clone().traceparent("00-abc*/; DROP TABLE items; --");
            let _: TextCol = rp_bad
                .query_one_as("otel_bad_tp", "SELECT $1::text", &[&secret_pii])
                .await
                .unwrap();

            // Valid W3C traceparent attached cleanly
            rp = rp.traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
        }

        let got: TextCol = rp
            .query_one_as("pii_echo_query", "SELECT $1::text", &[&secret_pii])
            .await
            .unwrap();
        assert_eq!(got.0, secret_pii);

        let _ = rp
            .query("bad_write_query", "DELETE FROM items WHERE label = $1", &[&secret_pii])
            .await
            .unwrap_err();

        // Failed pipeline must emit single-pass error telemetry for ALL queries (zero false "ok"
        // for q1 when q2 fails, and zero double-counted errors).
        let _ = rp
            .pipeline(&[
                ReadQuery::new("pipe_q1_before_fail", "SELECT 1::bigint", &[]),
                ReadQuery::new("pipe_q2_fail_write", "DELETE FROM items WHERE id = 1", &[]),
            ])
            .await
            .unwrap_err();

        // Relay observer events & metrics
        obs.on_step(&Stepped {
            claimed: 2,
            sent: 1,
            ran: 1,
            ended: 1,
            lost_leases: 1,
            faults: vec!["row 7: transient error".into()],
        });
        obs.on_lost_lease(7);
        obs.on_error("claim: connection reset");
    });

    #[cfg(feature = "tracing")]
    {
        let list = events.lock().unwrap();
        assert!(
            list.iter().any(|(t, f)| t == "mithaq::deed" && f.contains("deed.name=reserve_item") && f.contains("deed.outcome=committed")),
            "expected committed deed event, got {list:?}"
        );
        assert!(
            list.iter().any(|(t, f)| t == "mithaq::deed" && f.contains("deed.outcome=refused") && f.contains("deed.refusal_code=OutOfStock")),
            "expected refused deed event, got {list:?}"
        );
        assert!(
            list.iter().any(|(t, f)| t == "mithaq::query" && f.contains("query.name=pii_echo_query") && f.contains("outcome=ok")),
            "expected ok query event, got {list:?}"
        );
        assert!(
            list.iter().any(|(t, f)| t == "mithaq::query" && f.contains("query.name=bad_write_query") && f.contains("sqlstate=25006")),
            "expected 25006 error query event, got {list:?}"
        );
        // Pipeline telemetry check (R3-P1-2): q1 must NOT get a false `outcome=ok` when q2 fails,
        // and each query in the failed pipeline gets exactly 1 `outcome=error` event.
        let pipe_q1_events: Vec<_> = list
            .iter()
            .filter(|(t, f)| t == "mithaq::query" && f.contains("query.name=pipe_q1_before_fail"))
            .collect();
        assert_eq!(
            pipe_q1_events.len(),
            1,
            "expected exactly 1 telemetry event for pipe_q1_before_fail, got {pipe_q1_events:?}"
        );
        assert!(
            pipe_q1_events[0].1.contains("outcome=error")
                && !pipe_q1_events[0].1.contains("outcome=ok")
                && pipe_q1_events[0].1.contains("sqlstate=25006"),
            "expected error outcome with sqlstate=25006 for pipe_q1_before_fail, got {:?}",
            pipe_q1_events[0]
        );
        let pipe_q2_events: Vec<_> = list
            .iter()
            .filter(|(t, f)| t == "mithaq::query" && f.contains("query.name=pipe_q2_fail_write"))
            .collect();
        assert_eq!(
            pipe_q2_events.len(),
            1,
            "expected exactly 1 telemetry event for pipe_q2_fail_write, got {pipe_q2_events:?}"
        );
        assert!(
            pipe_q2_events[0].1.contains("outcome=error")
                && pipe_q2_events[0].1.contains("sqlstate=25006"),
            "expected error outcome with sqlstate=25006 for pipe_q2_fail_write, got {:?}",
            pipe_q2_events[0]
        );
        assert!(
            list.iter().any(|(t, f)| t == "mithaq::relay" && f.contains("claimed=2") && f.contains("lost_leases=1")),
            "expected relay step event, got {list:?}"
        );
        #[cfg(feature = "otel")]
        {
            assert!(
                list.iter().any(|(t, f)| t == "mithaq::deed" && f.contains("db.system=postgresql") && f.contains("otel.status_code=OK")),
                "expected otel attributes on deed event, got {list:?}"
            );
            assert!(
                list.iter().any(|(t, f)| t == "mithaq::query" && f.contains("db.system=postgresql") && f.contains("otel.status_code=ERROR")),
                "expected otel attributes on error query event, got {list:?}"
            );
        }
        // Strict zero-PII check
        assert!(
            list.iter().all(|(_, f)| !f.contains("secret-user-pii-do-not-log-9942")),
            "PII bind value leaked into tracing output: {list:?}"
        );
    }

    #[cfg(feature = "metrics")]
    {
        let recorded = metric_names.lock().unwrap();
        for expected in [
            "mithaq_deed_duration_seconds",
            "mithaq_deed_lock_wait_seconds",
            "mithaq_deed_total",
            "mithaq_query_duration_seconds",
            "mithaq_query_errors_total",
            "mithaq_pool_acquire_seconds",
            "mithaq_relay_rows_total",
            "mithaq_relay_lost_leases_total",
        ] {
            assert!(
                recorded.contains(expected),
                "expected metric `{expected}` to be recorded, got {recorded:?}"
            );
        }
    }
}
