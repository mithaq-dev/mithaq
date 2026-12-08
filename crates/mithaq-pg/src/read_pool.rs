//! SQL-injection-proof, single-RTT pipelined read-only query API over a PostgreSQL [`Pool`].
//!
//! [`ReadPool`] is designed for read endpoints, dashboards, and reporting queries that sit beside
//! Mithaq write deeds:
//!
//! - **SQL-injection safety by construction:** every query method takes compile-time constant
//!   `name: &'static str` (low-cardinality telemetry label) and `sql: &'static str` (impossible to
//!   pass a dynamically concatenated `String`), with all user values transmitted exclusively as
//!   typed bind parameters (`params: &[&(dyn ToSql + Sync)]`) over the PostgreSQL extended query
//!   protocol.
//! - **Read-only defense in depth:** by default ([`ReadPool::read_only_tx`] = `true`), every query
//!   executes inside `BEGIN READ ONLY`, causing PostgreSQL to reject accidental mutations with
//!   SQLSTATE `25006` (`read_only_sql_transaction`) even when sharing a read-write role's pool, or
//!   attach [`ReadPool::new`] to a dedicated `SELECT`-only role pool for bulkhead isolation.
//! - **Single-RTT pipelining:** single queries with `read_only_tx` or `statement_timeout` pipeline
//!   `BEGIN READ ONLY; SET LOCAL statement_timeout = '...'`, the parameterized `SELECT`, and
//!   `COMMIT` in **one network round trip** on warm connections; [`ReadPool::pipeline`],
//!   [`ReadPool::pipeline2`], and [`ReadPool::pipeline3`] execute `N` queries inside one
//!   `REPEATABLE READ READ ONLY` consistent snapshot in **one network round trip**.
//! - **Uncached custom plans:** the `query_unprepared*` methods bypass the per-connection
//!   statement cache (`Client::prepare`) so PostgreSQL builds a fresh custom plan without
//!   retaining cached statements or resorting to `simple_query` string interpolation.

use std::time::{Duration, Instant};

use futures_util::future::{join3, join_all};
use tokio_postgres::types::ToSql;
use tokio_postgres::Row;

use crate::conn::{PgError, Pool};

/// Decodes a typed value from a [`tokio_postgres::Row`].
pub trait FromRow: Sized {
    /// Extracts `Self` from `row`, returning [`PgError`] on column/type decoding errors.
    fn from_row(row: &Row) -> Result<Self, PgError>;
}

macro_rules! impl_from_row_tuple {
    ($(($idx:tt, $ty:ident)),+ $(,)?) => {
        impl<$($ty: tokio_postgres::types::FromSqlOwned),+> FromRow for ($($ty,)+) {
            fn from_row(row: &Row) -> Result<Self, PgError> {
                Ok((
                    $(row.try_get::<usize, $ty>($idx).map_err(|e| PgError::Decode(e.to_string()))?,)+
                ))
            }
        }
    };
}

impl_from_row_tuple!((0, T0));
impl_from_row_tuple!((0, T0), (1, T1));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6));
impl_from_row_tuple!(
    (0, T0),
    (1, T1),
    (2, T2),
    (3, T3),
    (4, T4),
    (5, T5),
    (6, T6),
    (7, T7)
);

/// Validates a W3C Trace Context Level 1 `traceparent` header value
/// (`{version:2}-{trace-id:32}-{parent-id:16}-{trace-flags:2}`).
///
/// Enforces exact 55-byte lowercase hexadecimal structure:
/// - `version`: 2 lowercase hex chars, not `"ff"`
/// - `trace-id`: 32 lowercase hex chars, not all zeros
/// - `parent-id`: 16 lowercase hex chars, not all zeros
/// - `trace-flags`: 2 lowercase hex chars
///
/// Only ASCII `[0-9a-f-]` characters can pass, preventing SQL comment injection (`*/`, `;`, `--`,
/// `'`) when attached as a `/*traceparent='...'*/` SQL comment.
pub fn validate_traceparent(tp: &str) -> bool {
    let b = tp.as_bytes();
    if b.len() != 55 {
        return false;
    }
    if b[2] != b'-' || b[35] != b'-' || b[52] != b'-' {
        return false;
    }
    let is_lower_hex = |s: &[u8]| s.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    let version = &b[0..2];
    let trace_id = &b[3..35];
    let parent_id = &b[36..52];
    let flags = &b[53..55];

    is_lower_hex(version)
        && version != b"ff"
        && is_lower_hex(trace_id)
        && trace_id.iter().any(|&c| c != b'0')
        && is_lower_hex(parent_id)
        && parent_id.iter().any(|&c| c != b'0')
        && is_lower_hex(flags)
}

/// One parameterized query inside a [`ReadPool::pipeline`] / [`ReadPool::pipeline2`] /
/// [`ReadPool::pipeline3`] batch.
#[derive(Clone, Copy)]
pub struct ReadQuery<'a> {
    /// Low-cardinality static label used for structured logs and metrics.
    pub name: &'static str,
    /// Compile-time constant SQL text with `$1, $2, ...` placeholders.
    pub sql: &'static str,
    /// Parameterized bind values transmitted via the extended query protocol.
    pub params: &'a [&'a (dyn ToSql + Sync)],
    /// When `true` (default), caches the prepared statement on the pooled connection.
    /// When `false`, prepares an uncached statement for a fresh custom plan.
    pub prepared: bool,
}

impl<'a> ReadQuery<'a> {
    /// Creates a cached-prepared query for pipelined execution.
    pub fn new(
        name: &'static str,
        sql: &'static str,
        params: &'a [&'a (dyn ToSql + Sync)],
    ) -> Self {
        Self { name, sql, params, prepared: true }
    }

    /// Creates an uncached-prepared query for pipelined execution (fresh custom plan, zero
    /// statement-cache retention).
    pub fn unprepared(
        name: &'static str,
        sql: &'static str,
        params: &'a [&'a (dyn ToSql + Sync)],
    ) -> Self {
        Self { name, sql, params, prepared: false }
    }
}

/// Read-only, single-RTT pipelined query handle backed by a PostgreSQL [`Pool`].
///
/// Construct directly via [`ReadPool::new`] (for bulkhead isolation over a dedicated `SELECT`-only
/// role pool) or via [`crate::PgApp::reader`] (sharing an application's pool).
#[derive(Clone)]
pub struct ReadPool {
    pool: Pool,
    statement_timeout: Option<Duration>,
    lock_timeout: Option<Duration>,
    idle_in_transaction_session_timeout: Option<Duration>,
    read_only_tx: bool,
    slow_query_threshold: Option<Duration>,
    #[cfg(feature = "otel")]
    traceparent: Option<String>,
}

/// Drop guard around a checked-out `deadpool_postgres::Object` that evicts the connection via
/// `Object::take` if dropped mid-flight (cancelled before execution and any rollback finish).
struct CancelGuard {
    obj: Option<deadpool_postgres::Object>,
    evict: bool,
}

impl CancelGuard {
    fn new(obj: deadpool_postgres::Object) -> Self {
        Self { obj: Some(obj), evict: true }
    }

    fn disarm(&mut self) {
        self.evict = false;
    }
}

impl std::ops::Deref for CancelGuard {
    type Target = deadpool_postgres::Object;
    fn deref(&self) -> &Self::Target {
        self.obj.as_ref().expect("CancelGuard holds Object until Drop")
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.evict {
            if let Some(obj) = self.obj.take() {
                let _ = deadpool_postgres::Object::take(obj);
            }
        }
    }
}

fn timeout_ms(d: Duration) -> u64 {
    if d.is_zero() {
        0
    } else {
        (d.as_millis().min(i32::MAX as u128) as u64).max(1)
    }
}

impl ReadPool {
    /// Creates a new [`ReadPool`] over `pool` with safe defaults:
    /// - `statement_timeout`: inherits [`crate::PoolConfig::per_tx_timeouts`]'s statement timeout
    ///   when set, otherwise `Some(Duration::from_secs(4))`
    /// - `lock_timeout` / `idle_in_transaction_session_timeout`: inherits
    ///   [`crate::PoolConfig::per_tx_timeouts`] when set (`None` otherwise)
    /// - `read_only_tx`: `true` (`BEGIN READ ONLY`)
    /// - `slow_query_threshold`: `Some(Duration::from_millis(500))`
    pub fn new(pool: Pool) -> Self {
        let tx = pool.per_tx_timeouts();
        Self {
            pool,
            statement_timeout: tx.statement.or(Some(Duration::from_secs(4))),
            lock_timeout: tx.lock,
            idle_in_transaction_session_timeout: tx.idle_in_tx,
            read_only_tx: true,
            slow_query_threshold: Some(Duration::from_millis(500)),
            #[cfg(feature = "otel")]
            traceparent: None,
        }
    }

    /// Sets the per-transaction `SET LOCAL statement_timeout` applied to queries and pipelines.
    /// Pass `None` to disable per-query `SET LOCAL statement_timeout`.
    pub fn statement_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.statement_timeout = timeout;
        self
    }

    /// Sets the per-transaction `SET LOCAL lock_timeout` applied to queries and pipelines.
    /// Pass `None` to disable per-query `SET LOCAL lock_timeout`.
    pub fn lock_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// Sets the per-transaction `SET LOCAL idle_in_transaction_session_timeout` applied to queries
    /// and pipelines. Pass `None` to disable per-query `SET LOCAL idle_in_transaction_session_timeout`.
    pub fn idle_in_transaction_session_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.idle_in_transaction_session_timeout = timeout;
        self
    }

    /// Controls whether single queries wrap execution in `BEGIN READ ONLY ... COMMIT` (default
    /// `true`).
    ///
    /// Set to `false` only when authenticated as a PostgreSQL role with DB-enforced `SELECT`-only
    /// privileges and a role-level `statement_timeout` to execute bare single-statement queries.
    /// Multi-query [`ReadPool::pipeline`] always uses `REPEATABLE READ READ ONLY`.
    pub fn read_only_tx(mut self, enabled: bool) -> Self {
        self.read_only_tx = enabled;
        self
    }

    /// Sets the duration threshold above which queries emit a `WARN` telemetry event when
    /// `feature = "tracing"` is enabled (default `500ms`).
    pub fn slow_query_threshold(mut self, threshold: Option<Duration>) -> Self {
        self.slow_query_threshold = threshold;
        self
    }

    /// Attaches a W3C `traceparent` header value for SQL comment propagation
    /// (`/*traceparent='...'*/`).
    ///
    /// Values failing [`validate_traceparent`] are silently ignored and never interpolated into
    /// SQL.
    #[cfg(feature = "otel")]
    pub fn traceparent(mut self, traceparent: impl Into<String>) -> Self {
        let s = traceparent.into();
        if validate_traceparent(&s) {
            self.traceparent = Some(s);
        } else {
            self.traceparent = None;
        }
        self
    }

    /// Clears any attached W3C `traceparent` value.
    #[cfg(feature = "otel")]
    pub fn clear_traceparent(mut self) -> Self {
        self.traceparent = None;
        self
    }

    /// Returns a reference to the underlying [`Pool`].
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    fn build_begin_sql(&self, repeatable_read: bool) -> String {
        let mut sql = String::new();
        #[cfg(feature = "otel")]
        if let Some(tp) = &self.traceparent {
            // `tp` was validated by `validate_traceparent` (strictly `[0-9a-f-]`, 55 bytes).
            sql.push_str("/*traceparent='");
            sql.push_str(tp);
            sql.push_str("'*/ ");
        }
        if repeatable_read {
            sql.push_str("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY");
        } else if self.read_only_tx {
            sql.push_str("BEGIN READ ONLY");
        } else {
            sql.push_str("BEGIN");
        }
        if let Some(d) = self.statement_timeout {
            sql.push_str(&format!("; SET LOCAL statement_timeout = '{}ms'", timeout_ms(d)));
        }
        if let Some(d) = self.lock_timeout {
            sql.push_str(&format!("; SET LOCAL lock_timeout = '{}ms'", timeout_ms(d)));
        }
        if let Some(d) = self.idle_in_transaction_session_timeout {
            sql.push_str(&format!(
                "; SET LOCAL idle_in_transaction_session_timeout = '{}ms'",
                timeout_ms(d)
            ));
        }
        sql
    }

    async fn prepare_stmt(
        &self,
        obj: &deadpool_postgres::Object,
        sql: &'static str,
        prepared: bool,
    ) -> Result<tokio_postgres::Statement, PgError> {
        if prepared {
            obj.prepare_cached(sql).await.map_err(PgError::Db)
        } else {
            #[cfg(feature = "otel")]
            if let Some(tp) = &self.traceparent {
                let annotated = format!("/*traceparent='{tp}'*/ {sql}");
                return obj.prepare(&annotated).await.map_err(PgError::Db);
            }
            obj.prepare(sql).await.map_err(PgError::Db)
        }
    }

    #[allow(unused_variables)]
    fn record_telemetry(
        &self,
        name: &'static str,
        acquire: Duration,
        exec: Duration,
        rows: usize,
        err: Option<&PgError>,
    ) {
        #[cfg(any(feature = "tracing", feature = "metrics"))]
        {
            let outcome: &'static str = if err.is_some() { "error" } else { "ok" };
            let sqlstate = err
                .map(|e| e.code_and_message().0)
                .unwrap_or_default();

            #[cfg(feature = "tracing")]
            {
                let acquire_ms = acquire.as_secs_f64() * 1000.0;
                let exec_ms = exec.as_secs_f64() * 1000.0;
                let is_slow = self.slow_query_threshold.is_some_and(|t| exec >= t);
                let is_warn = err.is_some() || is_slow;

                #[cfg(feature = "otel")]
                {
                    let otel_status = if err.is_some() { "ERROR" } else { "OK" };
                    if is_warn {
                        tracing::event!(
                            target: "mithaq::query",
                            tracing::Level::WARN,
                            {
                                query.name = name,
                                pool_acquire_ms = acquire_ms,
                                exec_ms = exec_ms,
                                rows = rows as u64,
                                outcome = outcome,
                                sqlstate = sqlstate.as_str(),
                                db.system = "postgresql",
                                db.operation.name = name,
                                otel.status_code = otel_status
                            },
                            "read query completed"
                        );
                    } else {
                        tracing::event!(
                            target: "mithaq::query",
                            tracing::Level::DEBUG,
                            {
                                query.name = name,
                                pool_acquire_ms = acquire_ms,
                                exec_ms = exec_ms,
                                rows = rows as u64,
                                outcome = outcome,
                                sqlstate = sqlstate.as_str(),
                                db.system = "postgresql",
                                db.operation.name = name,
                                otel.status_code = otel_status
                            },
                            "read query completed"
                        );
                    }
                }
                #[cfg(not(feature = "otel"))]
                {
                    if is_warn {
                        tracing::event!(
                            target: "mithaq::query",
                            tracing::Level::WARN,
                            {
                                query.name = name,
                                pool_acquire_ms = acquire_ms,
                                exec_ms = exec_ms,
                                rows = rows as u64,
                                outcome = outcome,
                                sqlstate = sqlstate.as_str()
                            },
                            "read query completed"
                        );
                    } else {
                        tracing::event!(
                            target: "mithaq::query",
                            tracing::Level::DEBUG,
                            {
                                query.name = name,
                                pool_acquire_ms = acquire_ms,
                                exec_ms = exec_ms,
                                rows = rows as u64,
                                outcome = outcome,
                                sqlstate = sqlstate.as_str()
                            },
                            "read query completed"
                        );
                    }
                }
            }

            #[cfg(feature = "metrics")]
            {
                metrics::histogram!("mithaq_pool_acquire_seconds", "query" => name)
                    .record(acquire.as_secs_f64());
                metrics::histogram!(
                    "mithaq_query_duration_seconds",
                    "query" => name,
                    "outcome" => outcome
                )
                .record(exec.as_secs_f64());
                if err.is_some() {
                    let code_label = if sqlstate.is_empty() {
                        "unknown".to_string()
                    } else {
                        sqlstate
                    };
                    metrics::counter!(
                        "mithaq_query_errors_total",
                        "query" => name,
                        "sqlstate" => code_label
                    )
                    .increment(1);
                }
            }
        }
    }

    async fn exec_single(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
        prepared: bool,
    ) -> Result<Vec<Row>, PgError> {
        let t_acq = Instant::now();
        let obj = match self.pool.checkout_client().await {
            Ok(o) => o,
            Err(e) => {
                self.record_telemetry(name, t_acq.elapsed(), Duration::ZERO, 0, Some(&e));
                return Err(e);
            }
        };
        let mut guard = CancelGuard::new(obj);
        let acq_dur = t_acq.elapsed();
        let t_exec = Instant::now();

        let stmt = match self.prepare_stmt(&guard, sql, prepared).await {
            Ok(s) => s,
            Err(e) => {
                if !guard.is_closed() {
                    guard.disarm();
                }
                self.record_telemetry(name, acq_dur, t_exec.elapsed(), 0, Some(&e));
                return Err(e);
            }
        };

        let needs_tx = self.read_only_tx
            || self.statement_timeout.is_some()
            || self.lock_timeout.is_some()
            || self.idle_in_transaction_session_timeout.is_some();
        let res: Result<Vec<Row>, PgError> = if needs_tx {
            let begin_sql = self.build_begin_sql(false);
            let (begin_res, query_res, commit_res) = {
                let client: &tokio_postgres::Client = &**guard;
                join3(
                    client.batch_execute(&begin_sql),
                    client.query(&stmt, params),
                    client.batch_execute("COMMIT"),
                )
                .await
            };

            match (begin_res, query_res, commit_res) {
                (Ok(()), Ok(rows), Ok(())) => {
                    if !guard.is_closed() {
                        guard.disarm();
                    }
                    Ok(rows)
                }
                (Err(e), _, commit_r) => {
                    if !guard.is_closed()
                        && (commit_r.is_ok() || guard.batch_execute("ROLLBACK").await.is_ok())
                    {
                        guard.disarm();
                    }
                    Err(PgError::Db(e))
                }
                (Ok(()), Err(e), commit_r) => {
                    // In PostgreSQL, pipelined `COMMIT` on a failed transaction ends it with a
                    // clean rollback. If `COMMIT` itself failed, issue an explicit `ROLLBACK` and
                    // keep `guard` armed (evicting via `Object::take`) if rollback fails so a
                    // `25P02` connection is never recycled.
                    if !guard.is_closed()
                        && (commit_r.is_ok() || guard.batch_execute("ROLLBACK").await.is_ok())
                    {
                        guard.disarm();
                    }
                    Err(PgError::Db(e))
                }
                (Ok(()), Ok(_), Err(e)) => {
                    if !guard.is_closed() && guard.batch_execute("ROLLBACK").await.is_ok() {
                        guard.disarm();
                    }
                    Err(PgError::Db(e))
                }
            }
        } else {
            let r = guard.query(&stmt, params).await.map_err(PgError::Db);
            if !guard.is_closed() {
                guard.disarm();
            }
            r
        };

        let exec_dur = t_exec.elapsed();
        match &res {
            Ok(rows) => self.record_telemetry(name, acq_dur, exec_dur, rows.len(), None),
            Err(e) => self.record_telemetry(name, acq_dur, exec_dur, 0, Some(e)),
        }
        res
    }

    /// Executes a cached prepared query and returns all resulting rows.
    pub async fn query(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgError> {
        self.exec_single(name, sql, params, true).await
    }

    /// Executes a cached prepared query expecting **exactly 1** row.
    pub async fn query_one(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgError> {
        let rows = self.query(name, sql, params).await?;
        if rows.len() != 1 {
            return Err(PgError::UnexpectedRowCount { expected: "1", actual: rows.len() });
        }
        Ok(rows.into_iter().next().unwrap())
    }

    /// Executes a cached prepared query expecting **0 or 1** rows.
    pub async fn query_opt(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgError> {
        let rows = self.query(name, sql, params).await?;
        if rows.len() > 1 {
            return Err(PgError::UnexpectedRowCount { expected: "0 or 1", actual: rows.len() });
        }
        Ok(rows.into_iter().next())
    }

    /// Executes a cached prepared query and decodes every row via [`FromRow`].
    pub async fn query_as<T: FromRow>(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<T>, PgError> {
        let rows = self.query(name, sql, params).await?;
        rows.iter().map(T::from_row).collect()
    }

    /// Executes a cached prepared query expecting **exactly 1** row, decoded via [`FromRow`].
    pub async fn query_one_as<T: FromRow>(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<T, PgError> {
        let row = self.query_one(name, sql, params).await?;
        T::from_row(&row)
    }

    /// Executes a cached prepared query expecting **0 or 1** rows, decoded via [`FromRow`].
    pub async fn query_opt_as<T: FromRow>(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<T>, PgError> {
        let row = self.query_opt(name, sql, params).await?;
        row.as_ref().map(T::from_row).transpose()
    }

    /// Executes an uncached prepared query (`Client::prepare`, zero `statement_cache` retention,
    /// fresh PostgreSQL custom plan) using strictly parameterized bind values.
    pub async fn query_unprepared(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgError> {
        self.exec_single(name, sql, params, false).await
    }

    /// Executes an uncached prepared query and decodes every row via [`FromRow`].
    pub async fn query_unprepared_as<T: FromRow>(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<T>, PgError> {
        let rows = self.query_unprepared(name, sql, params).await?;
        rows.iter().map(T::from_row).collect()
    }

    /// Executes an uncached prepared query expecting **exactly 1** row, decoded via [`FromRow`].
    pub async fn query_unprepared_one_as<T: FromRow>(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<T, PgError> {
        let rows = self.query_unprepared(name, sql, params).await?;
        if rows.len() != 1 {
            return Err(PgError::UnexpectedRowCount { expected: "1", actual: rows.len() });
        }
        T::from_row(&rows[0])
    }

    /// Executes an uncached prepared query expecting **0 or 1** rows, decoded via [`FromRow`].
    pub async fn query_unprepared_opt_as<T: FromRow>(
        &self,
        name: &'static str,
        sql: &'static str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<T>, PgError> {
        let rows = self.query_unprepared(name, sql, params).await?;
        if rows.len() > 1 {
            return Err(PgError::UnexpectedRowCount { expected: "0 or 1", actual: rows.len() });
        }
        rows.first().map(T::from_row).transpose()
    }

    /// Pipelines `N` queries inside a single `BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY`
    /// snapshot on one connection in **1 network RTT** (on warm prepared caches).
    ///
    /// If any query fails, the transaction is cleanly rolled back so the pooled connection is
    /// never returned in an aborted (`25P02`) state.
    pub async fn pipeline(&self, queries: &[ReadQuery<'_>]) -> Result<Vec<Vec<Row>>, PgError> {
        if queries.is_empty() {
            return Ok(Vec::new());
        }
        let t_acq = Instant::now();
        let obj = match self.pool.checkout_client().await {
            Ok(o) => o,
            Err(e) => {
                let acq = t_acq.elapsed();
                for q in queries {
                    self.record_telemetry(q.name, acq, Duration::ZERO, 0, Some(&e));
                }
                return Err(e);
            }
        };
        let mut guard = CancelGuard::new(obj);
        let acq_dur = t_acq.elapsed();
        let t_exec = Instant::now();

        let prep_results =
            join_all(queries.iter().map(|q| self.prepare_stmt(&guard, q.sql, q.prepared))).await;
        let mut stmts = Vec::with_capacity(queries.len());
        let mut prep_err: Option<PgError> = None;
        for res in prep_results {
            match res {
                Ok(s) => stmts.push(s),
                Err(e) => {
                    if prep_err.is_none() {
                        prep_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = prep_err {
            if !guard.is_closed() {
                guard.disarm();
            }
            let exec_dur = t_exec.elapsed();
            for q in queries {
                self.record_telemetry(q.name, acq_dur, exec_dur, 0, Some(&e));
            }
            return Err(e);
        }

        let begin_sql = self.build_begin_sql(true);
        let (begin_res, query_results, commit_res) = {
            let client: &tokio_postgres::Client = &**guard;
            join3(
                client.batch_execute(&begin_sql),
                join_all(
                    stmts
                        .iter()
                        .zip(queries.iter())
                        .map(|(st, q)| client.query(st, q.params)),
                ),
                client.batch_execute("COMMIT"),
            )
            .await
        };

        let exec_dur = t_exec.elapsed();

        let mut rows_out = Vec::with_capacity(queries.len());
        let mut first_query_err: Option<tokio_postgres::Error> = None;
        for qres in query_results {
            match qres {
                Ok(rows) => rows_out.push(rows),
                Err(e) => {
                    if first_query_err.is_none() {
                        first_query_err = Some(e);
                    }
                }
            }
        }

        let outcome: Result<Vec<Vec<Row>>, PgError> = match (begin_res, first_query_err, commit_res)
        {
            (Ok(()), None, Ok(())) => {
                if !guard.is_closed() {
                    guard.disarm();
                }
                Ok(rows_out)
            }
            (Err(e), _, commit_r) => {
                if !guard.is_closed()
                    && (commit_r.is_ok() || guard.batch_execute("ROLLBACK").await.is_ok())
                {
                    guard.disarm();
                }
                Err(PgError::Db(e))
            }
            (Ok(()), Some(e), commit_r) => {
                if !guard.is_closed()
                    && (commit_r.is_ok() || guard.batch_execute("ROLLBACK").await.is_ok())
                {
                    guard.disarm();
                }
                Err(PgError::Db(e))
            }
            (Ok(()), None, Err(e)) => {
                if !guard.is_closed() && guard.batch_execute("ROLLBACK").await.is_ok() {
                    guard.disarm();
                }
                Err(PgError::Db(e))
            }
        };

        match &outcome {
            Ok(all_rows) => {
                for (q, rows) in queries.iter().zip(all_rows.iter()) {
                    self.record_telemetry(q.name, acq_dur, exec_dur, rows.len(), None);
                }
            }
            Err(pe) => {
                for q in queries {
                    self.record_telemetry(q.name, acq_dur, exec_dur, 0, Some(pe));
                }
            }
        }

        outcome
    }

    /// Pipelines 2 typed queries in a single `REPEATABLE READ READ ONLY` consistent snapshot.
    pub async fn pipeline2<A: FromRow, B: FromRow>(
        &self,
        q1: ReadQuery<'_>,
        q2: ReadQuery<'_>,
    ) -> Result<(Vec<A>, Vec<B>), PgError> {
        let mut results = self.pipeline(&[q1, q2]).await?.into_iter();
        let r1 = results.next().unwrap_or_default();
        let r2 = results.next().unwrap_or_default();
        let a: Vec<A> = r1.iter().map(A::from_row).collect::<Result<_, _>>()?;
        let b: Vec<B> = r2.iter().map(B::from_row).collect::<Result<_, _>>()?;
        Ok((a, b))
    }

    /// Pipelines 3 typed queries in a single `REPEATABLE READ READ ONLY` consistent snapshot.
    pub async fn pipeline3<A: FromRow, B: FromRow, C: FromRow>(
        &self,
        q1: ReadQuery<'_>,
        q2: ReadQuery<'_>,
        q3: ReadQuery<'_>,
    ) -> Result<(Vec<A>, Vec<B>, Vec<C>), PgError> {
        let mut results = self.pipeline(&[q1, q2, q3]).await?.into_iter();
        let r1 = results.next().unwrap_or_default();
        let r2 = results.next().unwrap_or_default();
        let r3 = results.next().unwrap_or_default();
        let a: Vec<A> = r1.iter().map(A::from_row).collect::<Result<_, _>>()?;
        let b: Vec<B> = r2.iter().map(B::from_row).collect::<Result<_, _>>()?;
        let c: Vec<C> = r3.iter().map(C::from_row).collect::<Result<_, _>>()?;
        Ok((a, b, c))
    }
}
