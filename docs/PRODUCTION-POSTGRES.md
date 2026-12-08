# Production PostgreSQL Guide

This guide covers running `mithaq-pg` in production: server and pooler requirements, `Send` futures in async web servers, TLS & `PoolConfig` on managed Postgres, SQL-injection-proof read queries (`ReadPool`), native `LISTEN`/`NOTIFY`, HTTP idempotency (`PgApp::run_keyed`), feature-flagged observability, least-privilege roles with `no_ddl`, outbox relay operations, runtime environment variables, and zero-downtime rolling deploys.

For day-one deed authoring, see [ONBOARDING.md](ONBOARDING.md). For outbox effect design and adapter contracts, see [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md) and [ASSUMPTIONS.md](ASSUMPTIONS.md).

| Section | Covers |
|---|---|
| [1. Requirements](#1-requirements) | Postgres 15+, PgBouncer 1.21+ transaction pooling, `Strategy::Serializable` |
| [2. Async Web Servers](#2-async-web-servers-axum-tonic-tokiospawn) | `Send` + `Sync` handles, `Send` `run()` & `Relay::run()`, cancellation safety, `PgApp::run_keyed` |
| [3. TLS, `PoolConfig` & Structured Faults](#3-tls-poolconfig--structured-faults) | `Pool::builder` / `PoolConfig`, `.per_tx_timeouts`, `FaultKind` / `FaultDetail` / `PgError`, Neon / RDS / Supabase |
| [4. Read Queries (`ReadPool`) & `LISTEN`/`NOTIFY`](#4-read-queries-readpool--listennotify) | `&'static str` queries, `query_unprepared*`, 1-RTT `pipeline*`, `FromRow`, `app_ro` bulkhead, `Listener` / `ListenEvent` |
| [5. Observability (`tracing`, `otel`, `metrics`)](#5-observability-tracing-otel-metrics) | `TelemetryObserver` (deeds + relay), automatic `ReadPool` telemetry, `validate_traceparent`, zero PII/`DETAIL` leakage |
| [6. Least-Privilege Roles & Pre-Deployed SQL](#6-least-privilege-roles-pre-deployed-sql--write-ownership) | `emit_sql_for_pool()`, timed `_t` twins, dynamic writes, `Connect::no_ddl()`, `search_path`, `#[derive(Stored)]` / `#[derive(Finite)]` |
| [7. Outbox Relay Operations](#7-outbox-relay-operations) | `RelayObserver`, `Relay::concurrency`, `Stepped.lost_leases`, O(1) `app.relay()`, `tokio::spawn(relay.run())` |
| [8. Environment Variables & Tuning](#8-environment-variables--tuning) | `MITHAQ_POOL_MAX`, `MITHAQ_LOCK_TIMEOUT_MS`, `MITHAQ_TRACE_SAMPLE`, `MITHAQ_TRACE_FIRST` |
| [9. Zero-Downtime Rolling Deploys & Migrations](#9-zero-downtime-rolling-deploys--schema-migrations) | `land_<hash>` coexistence, union checks with `mithaq-check`, safe pruning |

---

## 1. Requirements

### PostgreSQL 15+

`mithaq-pg` requires **PostgreSQL 15 or newer**:

- **`NULLS NOT DISTINCT` unique indexes:** Startup schema verification ([`CONSTRAINTS_SQL`](../crates/mithaq-pg/src/schema.rs#L22-L49)) inspects `pg_index.indnullsnotdistinct`, introduced in PostgreSQL 15. A non-nullable `#[unique]` declaration over an `Option<T>` column requires `CREATE UNIQUE INDEX ... NULLS NOT DISTINCT` in Postgres; a nullable declaration (`whereHeld`) expects `NULLS DISTINCT` (`indnullsnotdistinct = false`).
- **Transaction-scoped advisory locks and non-blocking shard claims:** Generated `land_<hash>` functions acquire sorted `pg_advisory_xact_lock` / `pg_advisory_xact_lock_shared` locks, and both `hooks::Pool` and the outbox relay claim rows with `FOR UPDATE SKIP LOCKED`.

### PgBouncer 1.21+ (Transaction Pooling)

`mithaq-pg` is safe under **PgBouncer transaction pooling** (`pool_mode = transaction`) when PgBouncer **1.21+** is configured for protocol-level prepared statements:

```ini
[pgbouncer]
pool_mode = transaction
max_prepared_statements = 200
ignore_startup_parameters = extra_float_digits,options
```

Why each setting matters:

- **`max_prepared_statements > 0` (PgBouncer 1.21+):** `Conn::send` and `Conn::land_in` use `prepare_typed_cached` over the extended query protocol ([`crates/mithaq-pg/src/conn.rs`](../crates/mithaq-pg/src/conn.rs#L1546-L1574), [`land_in`](../crates/mithaq-pg/src/conn.rs#L1657-L1780)). Older PgBouncer releases without protocol-level prepared statement tracking fail with `prepared statement "..." does not exist` under transaction pooling.
- **Startup `options` vs. per-tx `SET LOCAL` timeouts:** By default, `Pool::connect` / `Pool::connect_with_tls` passes `-c lock_timeout=<ms>` in the startup `options` parameter ([`deadpool_with_options`](../crates/mithaq-pg/src/conn.rs#L1272-L1299)). For managed poolers (such as Neon `-pooler`) that reject startup `options`, build your pool with `Pool::builder(url).lock_timeout(None).per_tx_timeouts(Some(stmt), Some(lock), Some(idle))` ([§3](#3-tls-poolconfig--structured-faults)): omitting startup `options` completely while enforcing `SET LOCAL` bounds in 1 RTT on every deed and `ReadPool` transaction.
- **Regular schema placement (never `pg_temp`):** Compiled `land_<hash>` functions live on the active `search_path` (not `pg_temp`), so every backend behind PgBouncer shares them.
- **`Strategy::Serializable` is PgBouncer-safe:** Deeds tagged `#[deed(isolation = serializable)]` open only `BEGIN ISOLATION LEVEL SERIALIZABLE` ([`engine::opening`](../crates/mithaq-pg/src/engine.rs#L651-L660)) and commit with transaction-scoped `pg_advisory_xact_lock` + re-checks—**zero** session-level `pg_advisory_lock` calls and **zero** `pg_advisory_unlock_all()` calls, so backend sessions are never dirtied across transactions.

---

## 2. Async Web Servers (`axum`, `tonic`, `tokio::spawn`)

`Pool`, `ReadPool`, and `PgApp<S>` are `Send + Sync`, and `Connect::into_future()`, `PgApp::run(...)`, `PgApp::run_with_stats(...)`, `PgApp::run_keyed(...)`, `Pool::take()`, `Relay::run()`, and `Relay::step()` all return `Send` futures ([`crates/mithaq-pg/src/app.rs`](../crates/mithaq-pg/src/app.rs#L137-L366), [`Relay::run`](../crates/mithaq-pg/src/relay.rs#L442-L473), verified in [`crates/mithaq-pg/tests/send_and_tls.rs`](../crates/mithaq-pg/tests/send_and_tls.rs#L60-L103)). You can store `Arc<PgApp<Shop>>` directly in `axum::extract::State`, `tonic` service structs, or spawn both request handlers and the outbox relay with `tokio::spawn`.

```rust,ignore
use std::sync::Arc;
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use mithaq_pg::{observe::Log, Fault, FaultKind, PgApp, Pool, PostgresStore as _};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("DATABASE_URL")?;
    let pool = Pool::builder(&url)
        .max_size(25)
        .wait_timeout(Some(std::time::Duration::from_secs(3)))
        .build_with_tls(make_tls())?;
    let app = Arc::new(Shop::connect(pool).no_ddl().observed_by(Log).await?);

    // Optional: run the outbox relay directly on the Tokio runtime (`Relay::run` is `Send`):
    // let relay = app.relay().observed_by(TelemetryObserver::new());
    // let stop = relay.stopper();
    // tokio::spawn(relay.run());

    let router = Router::new()
        .route("/coupons/use", post(handle_use_coupon))
        .with_state(app);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await?;
    axum::serve(listener, router).await?;
    Ok(())
}

async fn handle_use_coupon(
    State(app): State<Arc<PgApp<Shop>>>,
    Json(req): Json<UseCoupon>,
) -> StatusCode {
    match app.run(use_coupon, req).await {
        Ok(Ok(())) => StatusCode::OK,
        Ok(Err(Refuse::NoCoupon)) => StatusCode::NOT_FOUND,
        Ok(Err(Refuse::CouponSpent)) => StatusCode::CONFLICT,
        Err(Fault::OutsideType(_)) => StatusCode::BAD_REQUEST,
        Err(fault) => match fault.kind() {
            FaultKind::Capacity | FaultKind::Dependency => StatusCode::SERVICE_UNAVAILABLE,
            FaultKind::Constraint => StatusCode::CONFLICT,
            FaultKind::Defect => StatusCode::INTERNAL_SERVER_ERROR,
        },
    }
}
```

- **Mid-flight cancellation safety:** Both `Conn` (multi-trip `PgApp::run`) and `ReadPool` (`CancelGuard`, [`read_pool.rs`](../crates/mithaq-pg/src/read_pool.rs#L156-L186)) guard checked-out pooled sockets with a drop guard that evicts the connection via `deadpool_postgres::Object::take` if an HTTP handler future is cancelled mid-flight (client disconnect or `tokio::time::timeout`), so an `IDLE IN TRANSACTION` or aborted (`25P02`) socket is never recycled under `RecyclingMethod::Fast`.
- **Relay on `tokio::spawn`:** `Relay::run` and `Relay::step` are `Send` ([`relay.rs`](../crates/mithaq-pg/src/relay.rs#L442-L473)), so you can launch a relay directly with `tokio::spawn(relay.run())`—or use `relay.spawn()` when you want a dedicated OS thread.

### HTTP Idempotency Keys (`PgApp::run_keyed`)

For HTTP endpoints accepting an `Idempotency-Key` header, use `PgApp::run_keyed` / `PgApp::run_keyed_with_stats` ([`app.rs`](../crates/mithaq-pg/src/app.rs#L336-L559), [`keyed.rs`](../crates/mithaq-runtime/src/keyed.rs#L47-L87)):

```rust,ignore
use std::time::Duration;
use mithaq_pg::{KeyedOutcome, KeyedRequest, StoredResponse};

let keyed = KeyedRequest {
    caller_id: caller_uuid.to_string(), // valid UUID (`idempotency_keys.caller_id`)
    key: idempotency_key,               // 1..=255 chars
    request_hash: None,                 // None -> 32-byte SHA-256 of (deed, caller_id, req); or supply your HTTP route+body hash
    ttl: Duration::from_secs(24 * 3600),
};

let outcome = app.run_keyed(use_coupon, req, keyed, |res| match res {
    Ok(()) => Some(StoredResponse {
        status: 204,
        body_json: None,                // stored as SQL NULL (`response_body` is nullable)
        body_bytes: None,               // optional exact rendered bytes (`response_bytes bytea`)
    }),
    Err(Refuse::CouponSpent) => Some(StoredResponse {
        status: 409,
        body_json: Some(serde_json::json!({ "error": "coupon_spent" })),
        body_bytes: Some(rendered_problem_json_bytes()),
    }),
    Err(Refuse::RateLimited) => None,   // returning `None` skips caching (e.g. 401/402/403/429/5xx)
}).await?;

match outcome {
    KeyedOutcome::Decided { outcome, stored } => { /* fresh decision (committed atomically with `stored`) */ }
    KeyedOutcome::Replayed(stored) => { /* return `stored` with `Idempotency-Replayed: true` */ }
    KeyedOutcome::KeyReused => { /* return 422: same key reused with a different request hash */ }
}
```

Key contract details:
- **Atomic storage & TTL replacement:** `RUNTIME_TABLES` defines `idempotency_keys` with nullable `response_body jsonb` and `response_bytes bytea`. Lookups filter `expires_at > now`, and expired rows are atomically replaced via upsert inside the same transaction as the deed's business writes.
- **Selective caching (`None` skip):** Return `None` from the `FnMut` encoder for transient or auth errors (`401`/`402`/`403`/`429`/`5xx`) so they are not pinned in `idempotency_keys`.
- **Concurrent duplicate replay (including business `23505`):** On a concurrent race against `idempotency_keys_pkey` *or* a business unique constraint (`23505`), `run_keyed` re-reads `idempotency_keys` and replays the winner's committed response (`KeyedOutcome::Replayed`) instead of surfacing a fault.

---

## 3. TLS, `PoolConfig` & Structured Faults

### Programmatic `Pool::builder` (`PoolConfig`) & TLS

Use `Pool::builder(url)` ([`PoolConfig`](../crates/mithaq-pg/src/conn.rs#L1993-L2109)) in production to configure sizing, checkout wait timeouts, TLS, and per-transaction `SET LOCAL` bounds without relying on process-wide environment variables:

```rust,ignore
use std::time::Duration;
use mithaq_pg::{Pool, PostgresStore as _};

// Option A: rustls (`tokio-postgres-rustls`)
let tls = tokio_postgres_rustls::MakeRustlsConnect::new(rustls_client_config);
// Option B: native-tls (`postgres-native-tls`)
// let tls = postgres_native_tls::MakeTlsConnector::new(native_tls_connector);

// Direct Postgres or PgBouncer allowing `options`:
let pool = Pool::builder(&database_url)
    .max_size(25)
    .wait_timeout(Some(Duration::from_secs(3)))
    .lock_timeout(Some(Duration::from_secs(5)))
    .build_with_tls(tls.clone())?;

// Neon `-pooler` or any managed PgBouncer that rejects startup `options`:
let neon_pool = Pool::builder(&neon_pooler_url)
    .max_size(25)
    .wait_timeout(Some(Duration::from_secs(3)))
    .lock_timeout(None) // omits startup `options` completely
    .per_tx_timeouts(
        Some(Duration::from_secs(4)),  // SET LOCAL statement_timeout
        Some(Duration::from_secs(5)),  // SET LOCAL lock_timeout
        Some(Duration::from_secs(10)), // SET LOCAL idle_in_transaction_session_timeout
    )
    .build_with_tls(tls)?;

let app = Shop::connect(neon_pool).no_ddl().await?;
```

`PoolConfig` methods ([`conn.rs`](../crates/mithaq-pg/src/conn.rs#L2004-L2109)):
- `.max_size(n)` — overrides `MITHAQ_POOL_MAX` (min `1`, default `25`).
- `.wait_timeout(Option<Duration>)` — `deadpool_postgres` checkout wait timeout.
- `.lock_timeout(Option<Duration>)` — startup `-c lock_timeout=<ms>`; pass `None` (leaving `.statement_timeout` and `.idle_in_transaction_session_timeout` as `None`) to omit the startup `options` packet entirely.
- `.statement_timeout(Option<Duration>)` / `.idle_in_transaction_session_timeout(Option<Duration>)` — optional startup `-c` defaults.
- `.per_tx_timeouts(statement, lock, idle_in_tx)` — prepends `SET LOCAL` timeout bounds to `BEGIN` in **1 RTT** on every deed transaction and is automatically inherited by `ReadPool::new(pool)` / `app.reader()`.
- `.build()` (`NoTls`) / `.build_with_tls(tls)` (any `T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static`).

Shorthand pool constructors remain available ([`conn.rs`](../crates/mithaq-pg/src/conn.rs#L2113-L2167)):

| Constructor | TLS | Error behavior | Use for |
|---|---|---|---|
| `Pool::builder(url).build_with_tls(tls)` | Any `MakeTlsConnect<Socket>` | Returns `Result<Pool, PgError>` | Production (full control, Neon/PgBouncer) |
| `Pool::connect_with_tls(url, tls)` | Any `MakeTlsConnect<Socket>` | Returns `Result<Pool, PgError>` | Production (env-var defaults) |
| `Pool::with_tls(url, rtt, tls)` | Any `MakeTlsConnect<Socket>` | Returns `Result<Pool, PgError>` | Latency-simulated tests |
| `Pool::connect(url)` | `NoTls` (plaintext) | Returns `Result<Pool, PgError>` | Local dev / Unix sockets / encrypted tunnel |
| `Pool::try_new(url, rtt)` / `Pool::new(url, rtt)` | `NoTls` (plaintext) | `Result` / deferred `PgError::InvalidPool` | Local tests |

### Structured `Fault`, `FaultKind` & Sanitized `PgError`

`Fault` ([`crates/mithaq-runtime/src/app.rs`](../crates/mithaq-runtime/src/app.rs#L19-L125)) and `PgError` ([`crates/mithaq-pg/src/conn.rs`](../crates/mithaq-pg/src/conn.rs#L601-L750)) provide structured classification without string parsing and never leak raw Postgres `DETAIL` payloads:

- **`FaultKind`:**
  - `FaultKind::Capacity` — transient contention, timeout, or resource pressure (SQLSTATE `40001`, `40P01`, `55P03`, `57014`, class `53xxx`, or pool checkout timeout). `fault.retry_after_secs()` returns `Some(1)`.
  - `FaultKind::Dependency` — connectivity/availability failure (SQLSTATE `08xxx`, `57P01..=57P05`, I/O/TLS/protocol error, closed pool, or `Fault::Outside`).
  - `FaultKind::Constraint` — store integrity constraint violation (`23505`, `23514`, `23503`, `23P01`).
  - `FaultKind::Defect` — schema, configuration, validation, or unexpected runtime defect.
- **Inspecting `Fault`:** `Fault::Store(FaultDetail)` carries `{ kind, sqlstate, constraint, during_commit, message }`, exposed cleanly via:
  - `fault.kind() -> FaultKind`
  - `fault.sqlstate() -> Option<&str>` (e.g. `Some("23505")`, `Some("55P03")`, `Some("57014")`)
  - `fault.constraint() -> Option<&str>` (e.g. `Some("coupons_pkey")`)
  - `fault.is_during_commit() -> bool` (`true` when the store fault occurred in Trip 2 / commit)
  - `fault.retry_after_secs() -> Option<u64>` (`Some(1)` for `FaultKind::Capacity`, `None` otherwise)
- **`PgError` variants & sanitized `Display`:** `Config`, `Build`, `Pool`, `Db`, `InvalidPool`, `MissingFunction { name, detail }`, `InvalidIdentifier`, `UnexpectedRowCount { expected, actual }`, and `Decode`. `Display` formats database errors as `"{sqlstate} {message}"`—**never** including Postgres `DETAIL` (which can contain PII or key values). `From<PgError> for Fault` maps `MissingFunction` to `Fault::Schema` and every other variant to `Fault::Store(e.fault_detail(false))`.

### Managed Cloud Postgres Notes (RDS, Neon, Supabase, Cloud SQL)

- **RDS / Aurora & Cloud SQL:** Load the provider's root CA bundle into `rustls::ClientConfig` or `native_tls::TlsConnector` and connect with `sslmode=verify-full` (or `verify-ca`).
- **Neon & Supabase (Pooled Endpoints):** Use `Pool::builder(pooler_url).lock_timeout(None).per_tx_timeouts(...)` on Neon `-pooler` or Supabase transaction pooler (port `6543`) so startup `options` are omitted while `SET LOCAL` bounds every transaction in 1 RTT. Point migrations (`emit_sql_for_pool()`) and `Listener::connect_with_tls(...)` at the **direct** (unpooled) session endpoint.

---

## 4. Read Queries (`ReadPool`) & `LISTEN`/`NOTIFY`

### SQL-Injection-Proof `ReadPool`

Use `ReadPool` ([`crates/mithaq-pg/src/read_pool.rs`](../crates/mithaq-pg/src/read_pool.rs#L143-L831)) for read endpoints, dashboards, and list views beside Mithaq write deeds:

- **SQL-injection safety by construction:** Every query method requires compile-time constant `name: &'static str` (low-cardinality telemetry label) and `sql: &'static str` (impossible to pass a concatenated `String`), with all user values sent exclusively as typed bind parameters (`&[&(dyn ToSql + Sync)]`).
- **Bulkhead isolation (`app_ro`):** Construct `ReadPool::new(ro_pool)` over a dedicated `SELECT`-only Postgres role pool so read spikes cannot starve write deeds and Postgres enforces read-only privileges at the role level—or call `app.reader()` ([`app.rs`](../crates/mithaq-pg/src/app.rs#L568-L570)) to share the app's pool with `BEGIN READ ONLY` (default `read_only_tx = true`, rejecting accidental writes with SQLSTATE `25006`) and `statement_timeout` (inherits `PoolConfig::per_tx_timeouts` or defaults to `4s`).
- **Methods & `FromRow`:**
  - Cached prepared queries: `query`, `query_one`, `query_opt`, `query_as`, `query_one_as`, `query_opt_as`.
  - Uncached custom plans (equivalent to `.persistent(false)`—uses `Client::prepare` without retaining statements in the per-connection cache): `query_unprepared`, `query_unprepared_as`, `query_unprepared_one_as`, `query_unprepared_opt_as`.
  - Single-RTT consistent snapshots (`BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY` + `SET LOCAL` timeouts + `N` queries + `COMMIT` in 1 RTT): `pipeline`, `pipeline2`, `pipeline3` using `ReadQuery::new(name, sql, params)` or `ReadQuery::unprepared(name, sql, params)`.
  - `FromRow` is implemented out of the box for **1..=8-tuples** of `FromSqlOwned` types ([`read_pool.rs`](../crates/mithaq-pg/src/read_pool.rs#L33-L66)), or implement `FromRow` for domain DTOs.

```rust,ignore
use mithaq_pg::{Pool, ReadPool, ReadQuery};

// Bulkhead pattern: dedicated SELECT-only role pool for read endpoints
let ro_pool = Pool::builder(&ro_database_url)
    .max_size(20)
    .lock_timeout(None)
    .per_tx_timeouts(Some(Duration::from_secs(3)), None, Some(Duration::from_secs(10)))
    .build_with_tls(tls)?;
let reads = ReadPool::new(ro_pool);

// Typed tuple decode via FromRow (1..=8-tuples built in):
let (balance, open): (i64, bool) = reads
    .query_one_as(
        "wallet_summary",
        "SELECT balance, open FROM wallets WHERE user_id = $1",
        &[&user_id],
    )
    .await?;

// 1-RTT REPEATABLE READ READ ONLY snapshot across 2 queries:
let (rooms, bookings): (Vec<(i64, String)>, Vec<(i64, i64)>) = reads
    .pipeline2(
        ReadQuery::new("list_rooms", "SELECT id, name FROM rooms ORDER BY id", &[]),
        ReadQuery::unprepared(
            "day_bookings",
            "SELECT room_id, id FROM bookings WHERE day = $1",
            &[&day],
        ),
    )
    .await?;
```

### Native `LISTEN` / `NOTIFY`

`mithaq_pg::listen` ([`crates/mithaq-pg/src/listen.rs`](../crates/mithaq-pg/src/listen.rs#L34-L185)) provides validated notifications and a direct-connection auto-reconnecting listener (use a **direct**, unpooled Postgres URL—never a transaction pooler):

- **`validate_channel(ch)`** enforces strict Postgres identifier rules (`[a-zA-Z_][a-zA-Z0-9_]{0,62}`), returning `PgError::InvalidIdentifier` on invalid names.
- **`notify(&pool, channel, payload)`** validates `channel` and executes parameterized `SELECT pg_notify($1, $2)`.
- **`Listener::connect` / `Listener::connect_with_tls(direct_url, tls, channels)`** confirms initial `LISTEN` before returning, reconnects with exponential backoff (`100ms` → `5s`), and yields **`ListenEvent`** via `listener.recv_event().await`:
  - `ListenEvent::Notification(Notification { channel, payload, process_id })`
  - `ListenEvent::Reconnected` — emitted after a disconnect/re-subscribe so SSE/WebSocket hubs can trigger a catch-up query for events missed while disconnected.

See **[LISTEN-AND-NOTIFY.md](LISTEN-AND-NOTIFY.md)** for the full deep dive (PgBouncer direct-URL rule, SQL-injection safety, disconnect timeline, copy-pasteable `axum` SSE hub recipe, backpressure, and atomicity guidance) and **[ERROR-HANDLING.md](ERROR-HANDLING.md)** for exhaustive `Fault` / `FaultKind` / `PgError` / HTTP RFC 9457 error handling.

---

## 5. Observability (`tracing`, `otel`, `metrics`)

All telemetry dependencies are **off by default** (`default = []` in `mithaq-pg` and `mithaq-runtime`) and enabled via Cargo features:

```toml
mithaq-pg = { version = "0.2.0-alpha.4", features = ["tracing", "otel", "metrics"] }
```

- **`TelemetryObserver`** ([`observe.rs`](../crates/mithaq-runtime/src/observe.rs#L174-L240), [`relay.rs`](../crates/mithaq-pg/src/relay.rs#L148-L244)): implements both `Observer` (attach via `.observed_by(TelemetryObserver::new())`) and `RelayObserver` (attach via `app.relay().observed_by(TelemetryObserver::new())`). Configure `.with_lock_waits(bool)`, `.slow_lock_threshold(Duration)` (default `100ms`), and `.db_system(&'static str)` (default `"postgresql"`).
  - Emits structured `tracing` events on targets `mithaq::deed` and `mithaq::relay` (upgrading to `WARN` on faults, retries, lost leases, or lock waits ≥ `slow_lock_threshold`) and `metrics` 0.24 histograms/counters (`mithaq_relay_rows_total`, `mithaq_relay_lost_leases_total`, deed latency/outcome counters).
- **Automatic `ReadPool` telemetry** ([`read_pool.rs`](../crates/mithaq-pg/src/read_pool.rs#L335-L455)): emits `mithaq::query` events (upgrading to `WARN` on errors or duration ≥ `slow_query_threshold`, default `500ms`) and `metrics` series `mithaq_pool_acquire_seconds`, `mithaq_query_duration_seconds`, and `mithaq_query_errors_total` keyed only by static `query.name` and `sqlstate`.
- **OpenTelemetry (`feature = "otel"`):** Adds OTel DB semantic convention fields (`db.system`, `db.operation.name`, `otel.status_code`) and supports W3C Trace Context SQL comment propagation (`reads.traceparent(tp)`), strictly guarded by **`validate_traceparent`** ([`read_pool.rs`](../crates/mithaq-pg/src/read_pool.rs#L79-L100): exact 55-byte lowercase hex `vv-traceid-parentid-ff`, silently dropping invalid headers so SQL comment injection is impossible).
- **Zero PII / zero `DETAIL` leakage:** `TelemetryObserver` and `ReadPool` never log request bind values, `#[logged]` payloads, or raw Postgres `DETAIL` strings—only static deed/query names, outcome/refusal labels, SQLSTATE, `FaultKind`, counts, and durations.

---

## 6. Least-Privilege Roles, Pre-Deployed SQL & Write Ownership

### Pre-Deploying DDL with `emit_sql_for_pool()`, `emit_sql()`, or `miq emit`

In production, application pods should not hold `CREATE` privileges on the database schema. Emit all runtime tables and compiled PL/pgSQL landing functions during your migration step:

- **Online, cast-aware (recommended when using `date`, `jsonb`, `numeric`, `inet`, or Postgres `ENUM` columns):** `Shop::emit_sql_for_pool(&pool).await?` / `PgApp::<Shop>::emit_sql_for_pool(&pool).await?` ([`app.rs`](../crates/mithaq-pg/src/app.rs#L59-L64), [`emit_ddl_pool`](../crates/mithaq-pg/src/schema.rs#L1499-L1529)). Connects to Postgres to read live column types (`record_column_casts`) so emitted casts and `land_<hash>` function hashes match `Store::connect` 100%.
- **Offline (CLI or Rust):** `miq emit --keeper postgres my-app --out migrations/0002_mithaq.sql` (or `Shop::emit_sql()` / `mithaq_pg::emit_sql(&Shop::catalog(), &Shop::deployment())`, [`emit_ddl`](../crates/mithaq-pg/src/schema.rs#L1470-L1494)).

What `emit_sql()` / `emit_sql_for_pool()` outputs:
1. `mithaq_pg::engine::RUNTIME_TABLES`: `CREATE TABLE IF NOT EXISTS mithaq_outbox (...)` + `mithaq_outbox_due` index, and `CREATE TABLE IF NOT EXISTS idempotency_keys (...)` (with nullable `response_body jsonb` and `response_bytes bytea`) + `idempotency_keys_expires` index.
2. `CREATE OR REPLACE FUNCTION land_<hash>(...)` **and its timed observer twin `land_<hash>_t(...)`** for every writing traced path across all Postgres arenas in the deployment—so `.no_ddl().observed_by(...)` works with zero runtime DDL.
3. **Dynamic loop & bulk writes under `no_ddl`:** `Write::Each`, `Write::InsertAll`, `Write::ReplaceAll`, and per-item request-list loops are lowered into constant-shape, array-parameterized `unnest(...)` landing functions (for both `0`-row and `>=1`-row cardinalities, [`schema.rs`](../crates/mithaq-pg/src/schema.rs#L988-L1002)), so dynamic writes run under least-privilege roles without runtime `CREATE FUNCTION`.

> **Note:** `emit_sql()` / `emit_sql_for_pool()` covers Mithaq's runtime tables and compiled `land_<hash>` / `land_<hash>_t` functions. Your application tables, `PRIMARY KEY`s, `#[unique]` indexes, `#[check]` constraints, and `#[reference(..., enforced)]` foreign keys belong in your normal schema migrations (verified at boot by `Store::connect`).

### `#[derive(Stored)]`, `uuid::Uuid`, and `#[derive(Finite)]` Postgres Types

- **Plain `String` newtypes map to `Ty::Text`:** `#[derive(Stored)] pub struct Slug(pub String);` binds as Postgres `text`.
- **Postgres `uuid` columns:** mark `String` UUID newtypes with `#[stored(key)]`, `#[stored(uuid)]`, or `#[stored(fresh)]` (all set `Ty::Key`, binding as `uuid`), **or** enable `mithaq = { features = ["uuid"] }` to use `uuid::Uuid` (and `#[derive(Stored)]` `uuid::Uuid` newtypes) directly ([`crates/mithaq/src/stored.rs`](../crates/mithaq/src/stored.rs#L217-L232)).
- **Custom Postgres `ENUM` columns (`#[derive(Finite)]`):** `#[derive(Finite)]` sets `Ty::Enum`, and `record_column_casts` / `emit_sql_for_pool` automatically detect custom Postgres enum types from `pg_catalog` and insert the required casts in both reads and landings ([`schema.rs`](../crates/mithaq-pg/src/schema.rs#L1499-L1529)).

### Hardened Startup with `Connect::no_ddl()` & Active `search_path`

Chain `.no_ddl()` on `Store::connect(pool)` in production application pods ([`crates/mithaq-pg/src/app.rs`](../crates/mithaq-pg/src/app.rs#L131-L225)):

```rust,ignore
let app = Shop::connect(pool)
    .no_ddl()
    .observed_by(TelemetryObserver::new())
    .await?;
```

What `.no_ddl()` enforces:
1. **Startup verification on active `search_path` (`pg_table_is_visible` & `pg_function_is_visible`):** Checks `pg_class` ([`RUNTIME_TABLES_SQL`](../crates/mithaq-pg/src/schema.rs#L550-L553)) for `mithaq_outbox` (if outbox/outside stores exist) and `idempotency_keys` (if keyed deeds exist), and checks `pg_proc` ([`LANDING_FUNCTIONS_SQL`](../crates/mithaq-pg/src/schema.rs#L556-L559)) that **every** compiled `land_<hash>` and `land_<hash>_t` function is visible on the active `search_path`. Missing tables or functions fail fast with `Fault::Schema`.
2. **Zero runtime DDL (including relay ending deeds):** Sets `conn.set_no_ddl(true)` on every request connection and propagates `no_ddl` into `app.relay()` so neither deeds nor relay endings ever issue `CREATE FUNCTION`.
3. **Clean runtime error on missing functions:** If a `land_<hash>` function is dropped while pods are running, `app.run(...)` returns `Err(Fault::Schema(...))` (from `PgError::MissingFunction`) rather than attempting DDL.

### Least-Privilege Roles & Write-Ownership (`GRANT` / `REVOKE`)

Mithaq's advisory locks (`pg_advisory_xact_lock`) are cooperative: `validCoop_is_valid` and `noWriterOutsideTheDesign` in [ASSUMPTIONS.md](ASSUMPTIONS.md) hold only when **every writer** to protected tables goes through Mithaq (or a declared actor taking matching locks).

Enforce write ownership in Postgres with separate **migrator**, **app**, and **read-only** roles:

```sql
-- 1. Lock down the schema so no unprivileged role can create functions or tables.
REVOKE CREATE ON SCHEMA public FROM PUBLIC;

-- 2. Dedicated migration role (owns tables/functions; runs migrations + emit_sql_for_pool()).
CREATE ROLE mithaq_migrator NOLOGIN; -- or LOGIN for CI/migration runner only
GRANT USAGE, CREATE ON SCHEMA public TO mithaq_migrator;

-- 3. Least-privilege runtime role for app pods & relay workers (used with .no_ddl()).
CREATE ROLE mithaq_app LOGIN PASSWORD '...';
GRANT USAGE ON SCHEMA public TO mithaq_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO mithaq_app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO mithaq_app;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO mithaq_app;

-- Default privileges so objects created later by `mithaq_migrator` grant access to `mithaq_app`:
ALTER DEFAULT PRIVILEGES FOR ROLE mithaq_migrator IN SCHEMA public
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO mithaq_app;
ALTER DEFAULT PRIVILEGES FOR ROLE mithaq_migrator IN SCHEMA public
    GRANT USAGE, SELECT ON SEQUENCES TO mithaq_app;
ALTER DEFAULT PRIVILEGES FOR ROLE mithaq_migrator IN SCHEMA public
    GRANT EXECUTE ON FUNCTIONS TO mithaq_app;

-- 4. Dedicated read-only role for ReadPool bulkhead & analytics (strictly SELECT-only):
CREATE ROLE app_ro LOGIN PASSWORD '...';
REVOKE ALL ON ALL TABLES IN SCHEMA public FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO app_ro;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO app_ro;
ALTER DEFAULT PRIVILEGES FOR ROLE mithaq_migrator IN SCHEMA public
    GRANT SELECT ON TABLES TO app_ro;
```

With `REVOKE CREATE ON SCHEMA public FROM PUBLIC`, `mithaq_app` cannot run `CREATE FUNCTION` or alter schema objects, and `app_ro` cannot mutate protected rows outside Mithaq.

### Automatic `42883` / `XX000` Drop-Poisoning Recovery (`no_ddl` Off)

When `.no_ddl()` is **not** set (e.g., dev clusters), a failover, schema reset, or manual `DROP FUNCTION` can invalidate cached state. `mithaq-pg` recovers automatically ([`FuncCache`](../crates/mithaq-pg/src/conn.rs#L1165-L1239), [`land_in`](../crates/mithaq-pg/src/conn.rs#L1682-L1780), [`engine.rs`](../crates/mithaq-pg/src/engine.rs#L1546-L1549)):

- **`FuncCache`:** Tracks which `land_<hash>` functions exist per pooled connection, keyed by `deadpool_postgres::StatementCache` pointer with a `std::sync::Weak` owner guard (bounded at `1,024` connections and `4,096` functions per connection).
- **Selective `42883` / `XX000` eviction:** Evicts `statement_cache` and `FuncCache` only on SQLSTATE `42883` (`undefined_function`), `XX000` (`"cache lookup failed for function"`), or an uncommitted caller transaction—never on ordinary conflicts (`recheck:*`, `40001`, `55P03`, `23505`).

---

## 7. Outbox Relay Operations

When a catalog sends cross-store effects (`mithaq_outbox`), run the relay alongside your application (via `tokio::spawn(relay.run())` or `relay.spawn()`) or in a dedicated worker binary.

### O(1) `app.relay()`, Unique Pod IDs & Bounded Concurrency

`PgApp::start` extracts and caches all saga declarations (`saga_plans`) once during startup, so `app.relay()` reuses the cached `Arc<BTreeMap<&'static str, SagaDecl>>` in O(1), generates a CSPRNG UUID v4 `claimed_by` ID (preventing PID-1 collisions across containers/pods), filters `CLAIM` by known sagas (safe during rolling deploys), releases the DB connection before external HTTP calls, and propagates `no_ddl` into ending deeds ([`crates/mithaq-pg/src/relay.rs`](../crates/mithaq-pg/src/relay.rs#L279-L320)).

| Method | Default | Meaning |
|---|---|---|
| `.holding(d)` | `30 s` | Claim lease duration (`claimed_until`); send timeout is `holding - 5 s` (`25 s` default) |
| `.claiming(rows)` | `64` | Maximum rows claimed per pass (`FOR UPDATE SKIP LOCKED`) |
| `.concurrency(n)` | `8` (min `1`) | Maximum claimed rows processed concurrently in one pass (`buffer_unordered`) |
| `.every(d)` | `1 s` | Sleep interval between passes |
| `.observed_by(obs)` | `None` | Attaches a [`RelayObserver`](../crates/mithaq-pg/src/relay.rs#L133-L145) (including `TelemetryObserver`) |

### Monitoring with `RelayObserver` & `Stepped.lost_leases`

Never run `Relay::run` unmonitored in production—attach `TelemetryObserver::new()` (with `tracing`/`metrics` features) or a custom `RelayObserver`:

```rust,ignore
use std::time::Duration;
use mithaq_pg::relay::{RelayObserver, Stepped};

struct MetricsRelayObserver;

impl RelayObserver for MetricsRelayObserver {
    fn on_step(&self, stepped: &Stepped) {
        if stepped.lost_leases > 0 {
            eprintln!("WARN relay lost {} claim lease(s) before recording", stepped.lost_leases);
        }
        for fault in &stepped.faults {
            eprintln!("ERROR relay row fault: {fault}");
        }
    }
    fn on_error(&self, error: &str) { eprintln!("ERROR relay pass failed: {error}"); }
    fn on_lost_lease(&self, row_id: i64) { eprintln!("ALERT relay lost lease on outbox row_id={row_id}"); }
}

let relay = app
    .relay()
    .concurrency(16)
    .holding(Duration::from_secs(30))
    .observed_by(MetricsRelayObserver);

let stop = relay.stopper();
let task = tokio::spawn(relay.run()); // `Relay::run` is `Send`; or `relay.spawn()` for a dedicated OS thread
// On graceful shutdown:
// stop.stop();
// task.await??;
```

**Operational alert thresholds:**
- **`Stepped.lost_leases > 0` / `on_lost_lease(row_id)`:** `RECORD` matched `0` rows because `holding` expired before recording finished. Investigate scheduler pauses, Postgres write latency, or an adapter `answers_within` bound too close to `send_timeout()` (`holding - 5 s`).
- **`on_error(err)`:** A pass could not check out a connection or execute `CLAIM` / `RECORD`. Page on sustained occurrences.
- **`!stepped.faults.is_empty()`:** Individual rows hit missing adapters, undeclared sagas, or ending-deed faults and will retry a lease later.

---

## 8. Environment Variables & Tuning

### Runtime Environment Variables

| Variable | Default | Read by | Behavior |
|---|---|---|---|
| `MITHAQ_POOL_MAX` | `25` | `mithaq-pg` (`default_pool_max`, overridden by `PoolConfig::max_size`) | Max `deadpool-postgres` connections per `Pool`; falls back to `25` if unset or unparseable ([`conn.rs`](../crates/mithaq-pg/src/conn.rs#L1977-L1979)). |
| `MITHAQ_LOCK_TIMEOUT_MS` | `5000` | `mithaq-pg` (`lock_timeout_ms`, overridden by `PoolConfig::lock_timeout`) | Default startup `-c lock_timeout=<ms>`. On SQLSTATE `55P03`, Mithaq retries once; a second `55P03` ends with `FaultKind::Capacity` (`Fault::Store`, `sqlstate = Some("55P03")`) ([`conn.rs`](../crates/mithaq-pg/src/conn.rs#L955-L958), [`engine.rs`](../crates/mithaq-pg/src/engine.rs#L482-L505), [`L1550-L1560`](../crates/mithaq-pg/src/engine.rs#L1550-L1560)). |
| `MITHAQ_TRACE_SAMPLE` | `1000` | `mithaq-runtime` (`trace_due`, cached via `OnceLock`) | Shadow-verifies the compiled `Prog` register VM against the reference model every `N` calls (`0` disables periodic sampling). On divergence, retires `Prog` for that path ([`fast.rs`](../crates/mithaq-runtime/src/fast.rs#L1044-L1054)). |
| `MITHAQ_TRACE_FIRST` | `1` (enabled; `"0"` disables) | `mithaq-runtime` (`trace_due`, cached via `OnceLock`) | Shadow-verifies the first execution of each traced path index when not `"0"` ([`fast.rs`](../crates/mithaq-runtime/src/fast.rs#L1044-L1054)). |

*(Build/CLI-only variables—never read by `PgApp` in production: `MITHAQ_CHECK`, `MITHAQ_EXPORT_NOTES`, `MITHAQ_NO_CONTROLS`.)*

### Practical Tuning Notes

- **Pool sizing:** Size each pod's pool so `(pods * max_size)` stays within Postgres `max_connections` (or PgBouncer's `default_pool_size`). Because Trip-2 locks are held for a single PL/pgSQL call and never across network RTTs, moderate pools (`15–30` per pod) saturate throughput without queuing lock waiters inside Postgres.
- **Timeouts:** Keep `lock_timeout` and `statement_timeout` below your HTTP/gRPC request deadline so contended requests fail fast with `FaultKind::Capacity` (`retry_after_secs() == Some(1)`).
- **Pre-warming (`Pool::try_warm`):** Call `pool.try_warm().await?` at startup to establish TLS handshakes before the readiness probe passes.
- **Adaptive hot-key escalation (`engine::hot`):** When a request-keyed advisory lock hits `>= 3` conflicts inside a `2,000 ms` window, `mithaq-pg` automatically escalates that key for `5 s` to lock before reading—turning Trip-2 retry storms into queued reads with no config changes ([`crates/mithaq-pg/src/engine.rs`](../crates/mithaq-pg/src/engine.rs#L94-L107)).

---

## 9. Zero-Downtime Rolling Deploys & Schema Migrations

### Why `land_<hash>` Functions Coexist Safely

Every landing function is named `land_<24_hex>`, derived from the first 12 bytes of `SHA-256("{declare}\n{parameterized_body}")` ([`LandingFn::new`](../crates/mithaq-pg/src/conn.rs#L1869-L1900)). Because the name hashes the exact SQL template:

- **Unchanged paths** between `v1` and `v2` keep the identical `land_<hash>` name.
- **Modified paths** in `v2` get new `land_<v2>` names and sit alongside `land_<v1>` in `pg_proc` with zero name collisions.
- **Old (`v1`) and new (`v2`) pods** can run concurrently against the same database while traffic shifts.

### Rolling Deploy Sequence

1. **Verify the union design with `mithaq-check`:** During a rolling deploy, `v1` and `v2` deeds run concurrently against the same tables. Before shipping `v2`, verify the **union** of every `v1` and `v2` deed that can overlap on shared kinds using `miq check` so `v2` lock/constraint changes cannot open a race against still-live `v1` pods.
2. **Apply additive schema migrations first:**
   - Because `Store::connect` rejects any `NOT NULL` column without a default/identity/generated expression that a `#[kind]` omits (`REQUIRED_COLUMNS_SQL`), add new columns as nullable or with a `DEFAULT` while `v1` pods are still running (or starting).
   - Build new `#[unique]` indexes with `CREATE UNIQUE INDEX CONCURRENTLY ...` before deploying pods whose `#[kind]` declares them (`CONSTRAINTS_SQL` requires `indisvalid AND indisready AND indislive`).
   - Add new `#[reference(..., enforced)]` foreign keys as `NOT VALID` and run `ALTER TABLE ... VALIDATE CONSTRAINT ...` before deploying `v2` pods (`CONSTRAINTS_SQL` requires `convalidated = true`).
3. **Pre-deploy `v2` DDL (`emit_sql_for_pool()`):** Run `v2`'s `Shop::emit_sql_for_pool(&pool).await?` (or `emit_sql()`) as `mithaq_migrator`. `v1`'s `land_<v1>` functions remain untouched in `pg_proc`.
4. **Roll out `v2` pods (`.no_ddl()`):** Each `v2` pod verifies `v2`'s schema, `RUNTIME_TABLES`, and `land_<v2>` / `land_<v2>_t` functions on the active `search_path` at startup and immediately serves traffic while draining `v1` pods continue calling `land_<v1>`.
5. **Drain `v1` pods, then clean up:** Once zero `v1` pods remain, drop retired columns/constraints and optionally prune unused `land_<old>` functions.

### Pruning Stale `land_<hash>` Functions After Drain

Each `land_<hash>` entry in `pg_proc` is small (~1 KB) and incurs zero runtime overhead on unused functions, so cleanup is optional and should only run **after all old pods have drained** (otherwise an in-flight `v1` pod in `.no_ddl()` mode will fail with `Fault::Schema` / `PgError::MissingFunction`).

To inspect existing landing functions visible on the active `search_path`:

```sql
SELECT n.nspname AS schema,
       p.proname,
       pg_get_function_identity_arguments(p.oid) AS args
FROM pg_proc p
JOIN pg_namespace n ON n.oid = p.pronamespace
WHERE pg_function_is_visible(p.oid)
  AND p.proname LIKE 'land\_%' ESCAPE '\'
ORDER BY p.proname;
```

Compare against the active function names emitted by your live version's `emit_sql_for_pool()` / `emit_sql()` (or `compiled_landing_fns`), and drop only retired hashes using `DROP FUNCTION IF EXISTS <name>(uuid[], timestamptz[], date[], int8[], text[], boolean[]);`.
