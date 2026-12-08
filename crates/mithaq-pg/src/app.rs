//! Mithaq 0.2 plain PostgreSQL caller API: derived `Venue::deployment()`, `Venue::connect(pool)`
//! (fixing `Strategy::Planned`, validating the SSI isolation mix guard, and verifying Postgres
//! unique/FK constraints at startup), and `Venue::for_test(pool, strategy)`.

use std::collections::BTreeMap;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use mithaq::inspect::{register, Isolation, Registry};
use mithaq::{Answer as DeedAnswer, AppSpec, Arena, Deed, DeedOf, Out, Req, Request as DeedRequest};
use mithaq_planner::{populate_keeper_from_schema, Deployment};

pub use crate::conn::{classify_sqlstate, PgError, Pool, PoolConfig};
pub use crate::listen::{notify, validate_channel, ListenEvent, Listener, Notification};
pub use crate::read_pool::{validate_traceparent, FromRow, ReadPool, ReadQuery};
pub use crate::schema::{
    compiled_landing_fns, emit_ddl, emit_ddl_pool, match_schema, record_column_casts,
    record_column_casts_pool, verify_landing_functions, verify_landing_functions_pool,
    verify_runtime_tables, verify_runtime_tables_pool, verify_schema, verify_schema_client,
    verify_schema_pool, ObservedReference, ObservedSchema, ObservedUnique, SchemaError,
    SchemaMismatch,
};
pub use mithaq_runtime::cx::{Stats, Strategy};
pub use mithaq_runtime::keyed::{KeyedOutcome, KeyedRequest, StoredResponse};
pub use mithaq_runtime::{Fault, FaultDetail, FaultKind, InMemoryStore, MemoryApp, Seed};
use mithaq_runtime::observe::Observer;
use mithaq_runtime::outside::{OutsideStore, Outsides};
use mithaq_runtime::store::Store as _;

/// Extension trait adding `Store::deployment()`, `Store::connect(pool)`, and
/// `Store::for_test(pool, strategy)` to every `#[store]` / `app!` store.
#[allow(async_fn_in_trait)]
pub trait PostgresStore: AppSpec {
    /// Derives the PostgreSQL [`Deployment`] (`TABLES` from `stored_as`, `UNIQUES` from
    /// `#[unique]`, enforced FKs from `#[reference(.., enforced)]`), registered under the store's
    /// declared arena (`schema.arena`).
    fn deployment() -> Deployment {
        let schema = Self::schema();
        let mut dep = crate::deployment_for(schema.arena, &[], &[]);
        if let Some(keeper) = dep.keepers.get_mut(schema.arena) {
            populate_keeper_from_schema(&schema, keeper);
        }
        dep.declare_outside(&Self::catalog().kinds);
        dep
    }

    /// Emits all pre-deployable PostgreSQL DDL (`RUNTIME_TABLES` + `CREATE OR REPLACE FUNCTION`
    /// for every compiled landing function and its timed `_t` twin) so hardened production roles
    /// can run with [`Connect::no_ddl`].
    ///
    /// For schemas with non-native column types (`date`, `jsonb`, `numeric`, `inet`, enums, …)
    /// mapped to `String` fields, prefer [`PostgresStore::emit_sql_for_pool`].
    fn emit_sql() -> String {
        crate::emit_sql(&Self::catalog(), &Self::deployment())
    }

    /// Online, cast-aware [`PostgresStore::emit_sql`]: inspects live column types from `pool`
    /// first (`record_column_casts`) so emitted casts and function hashes match [`PostgresStore::connect`]
    /// 100%.
    async fn emit_sql_for_pool(pool: &Pool) -> Result<String, PgError> {
        crate::schema::emit_ddl_pool(pool, &Self::catalog(), &Self::deployment()).await
    }

    /// Connects the application to PostgreSQL:
    /// 1. Validates the catalog SSI isolation guard (refusing mixed `serializable` + `planned` writers),
    /// 2. Verifies every declared unique constraint and enforced foreign key exists and is valid
    ///    in Postgres (`pg_catalog`),
    /// 3. Fixes the runtime strategy to `Strategy::Planned` (or `Strategy::Serializable` for deeds
    ///    marked `#[deed(isolation = serializable)]`),
    /// 4. Refuses to start ([`Fault::Outside`]) where an outside store a kind is kept in has no
    ///    adapter, or where an adapter's offer lacks a property its store's declaration promises.
    ///
    /// The adapters, and the service's observer, are given before the `.await`. Pass a pool built
    /// with [`Pool::connect`] (plaintext) or [`Pool::connect_with_tls`] (any `tokio-postgres` TLS
    /// connector):
    ///
    /// ```ignore
    /// let pool = Pool::connect_with_tls(&url, tls)?;
    /// let app = Shop::connect(pool).with(gateway).with(objects).observed_by(Log).await?;
    /// ```
    fn connect(pool: Pool) -> Connect<Self> {
        Connect { pool, outside: Outsides::default(), observer: None, no_ddl: false, _store: PhantomData }
    }

    /// Creates a test handle with an explicit [`Strategy`] (`Unprotected`, `Locking`, etc.).
    /// Non-`Planned` strategies exist only on `for_test`, never on `connect`.
    ///
    /// It verifies nothing: call [`record_column_casts_pool`] where a `String` field is over a
    /// column a text does not assign to (`date`, `jsonb`, ..) — `connect` does it itself.
    fn for_test(pool: Pool, strategy: Strategy) -> PgApp<Self> {
        PgApp::for_test(pool, strategy)
    }
}

impl<S: AppSpec> PostgresStore for S {}

/// An application being connected ([`PostgresStore::connect`]): give it the adapters of its outside
/// stores with [`Connect::with`], its observer with [`Connect::observed_by`], then `.await` it.
pub struct Connect<S: AppSpec> {
    pool: Pool,
    outside: Outsides,
    observer: Option<Arc<dyn Observer>>,
    no_ddl: bool,
    _store: PhantomData<fn() -> S>,
}

impl<S: AppSpec> Connect<S> {
    /// Adds `store` as the adapter of its arena (`OutsideStore::Arena`).
    pub fn with<O: OutsideStore>(mut self, store: O) -> Self {
        self.outside = self.outside.with(store);
        self
    }

    /// Tells `observer` of each request the application runs: one [`Outcome`](mithaq_runtime::observe::Outcome)
    /// per request (`mithaq_runtime::observe`).
    pub fn observed_by(mut self, observer: impl Observer) -> Self {
        self.observer = Some(Arc::new(observer));
        self
    }

    /// Disables all runtime DDL (`CREATE FUNCTION`, etc.) for hardened least-privilege Postgres
    /// roles, including ending deeds executed by [`PgApp::relay`].
    ///
    /// At startup, verifies that all pre-compiled landing functions (`land_<hash>` and their
    /// lock-wait observer twins `land_<hash>_t`) and required runtime tables (`mithaq_outbox`,
    /// `idempotency_keys`) already exist in PostgreSQL, failing fast with [`Fault::Schema`] if
    /// any are missing. Pre-deploy them with [`emit_sql`](crate::emit_sql), [`PgApp::emit_sql`],
    /// or cast-aware [`PgApp::emit_sql_for_pool`].
    pub fn no_ddl(mut self) -> Self {
        self.no_ddl = true;
        self
    }
}

impl<S: AppSpec> IntoFuture for Connect<S> {
    type Output = Result<PgApp<S>, Fault>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { PgApp::start(self.pool, self.outside, self.observer, self.no_ddl).await })
    }
}

/// Connected PostgreSQL application handle (`Venue::connect` / `Venue::for_test`).
pub struct PgApp<S: AppSpec> {
    pool: Pool,
    cx: Arc<crate::pg::Cx>,
    registry: Registry,
    saga_plans: Arc<BTreeMap<&'static str, mithaq_runtime::relay::SagaDecl>>,
    test_strategy: Option<Strategy>,
    no_ddl: bool,
    _store: PhantomData<fn() -> S>,
}

impl<S: AppSpec> PgApp<S> {
    /// Emits all pre-deployable PostgreSQL DDL (`RUNTIME_TABLES` + `CREATE OR REPLACE FUNCTION`
    /// for every compiled landing function and its timed `_t` twin) for `S`.
    pub fn emit_sql() -> String {
        S::emit_sql()
    }

    /// Online, cast-aware [`PgApp::emit_sql`]: inspects live column types from `pool` first so
    /// Postgres `date`/`jsonb`/`numeric`/`inet`/enum column casts match live [`PgApp::connect`]
    /// function hashes 100%.
    pub async fn emit_sql_for_pool(pool: &Pool) -> Result<String, PgError> {
        S::emit_sql_for_pool(pool).await
    }

    /// Connects `S` to `pool` with `Strategy::Planned`, SSI isolation validation, and startup
    /// PostgreSQL schema verification. An application that declares an outside store is connected
    /// with its adapters instead: [`PostgresStore::connect`] and [`Connect::with`].
    pub async fn connect(pool: Pool) -> Result<Self, Fault> {
        Self::start(pool, Outsides::default(), None, false).await
    }

    async fn start(pool: Pool, outside: Outsides, observer: Option<Arc<dyn Observer>>, no_ddl: bool) -> Result<Self, Fault> {
        let cat = S::catalog();
        cat.check_isolation().map_err(Fault::Isolation)?;
        outside.check(&cat.kinds).map_err(Fault::Outside)?;
        let dep = S::deployment();
        // Register kinds globally so async execution across Tokio worker threads always resolves
        // `kind_info` (the schema check reads each kind's fields).
        for k in &cat.kinds {
            register(k);
        }
        verify_schema_pool(&dep, &pool)
            .await
            .map_err(|e| Fault::Schema(e.to_string()))?;
        // A text field over a column a text does not assign to (`date`, `jsonb`, `numeric`, ..) is
        // cast to it: read from the live schema, once, before any statement is built.
        record_column_casts_pool(&dep, &pool)
            .await
            .map_err(|e| Fault::Schema(e.to_string()))?;
        let (mut cx, saga_plans, landing_fns, has_outbox, has_idempotency) = cat.with_registry(|| {
            let (cx, saga_plans) = crate::context_with_sagas(&cat, dep);
            let (fns, has_outbox, has_idempotency, _dynamic_skipped) =
                crate::schema::analyze_catalog_for_ddl(&cat, &cx);
            (cx, saga_plans, fns, has_outbox, has_idempotency)
        });
        verify_runtime_tables_pool(&pool, no_ddl && has_outbox, has_idempotency)
            .await
            .map_err(|e| Fault::Schema(e.to_string()))?;
        if no_ddl {
            // Verifies both untimed (`land_<hash>`) and timed (`land_<hash>_t`) functions in
            // `pg_proc` so lock-wait observers attached via `Connect::observed_by` OR
            // `PgApp::observed_by` never require runtime `CREATE FUNCTION`.
            let fn_names: Vec<String> = landing_fns.into_iter().map(|f| f.name).collect();
            verify_landing_functions_pool(&pool, &fn_names)
                .await
                .map_err(|e| Fault::Schema(e.to_string()))?;
        }
        cx.outside = outside;
        cx.observer = observer;
        let cx = Arc::new(cx);
        Ok(Self {
            pool,
            cx,
            registry: cat.registry,
            saga_plans: Arc::new(saga_plans),
            test_strategy: None,
            no_ddl,
            _store: PhantomData,
        })
    }

    /// Tells `observer` of each request this handle runs ([`Connect::observed_by`] for
    /// `connect`): `Shop::for_test(pool, strategy).observed_by(Log)`.
    ///
    /// # Panics
    ///
    /// Where the handle's context is already shared (a clone of [`PgApp::cx`] is held).
    pub fn observed_by(mut self, observer: impl Observer) -> Self {
        Arc::get_mut(&mut self.cx).expect("observed_by: the handle's context is already shared").observer = Some(Arc::new(observer));
        self
    }

    /// Builds a test handle over `pool` using an explicit [`Strategy`].
    pub fn for_test(pool: Pool, strategy: Strategy) -> Self {
        let cat = S::catalog();
        let dep = S::deployment();
        for k in &cat.kinds {
            register(k);
        }
        let (cx, saga_plans) = cat.with_registry(|| crate::context_with_sagas(&cat, dep));
        let cx = Arc::new(cx);
        Self {
            pool,
            cx,
            registry: cat.registry,
            saga_plans: Arc::new(saga_plans),
            test_strategy: Some(strategy),
            no_ddl: false,
            _store: PhantomData,
        }
    }

    /// Runs a deed of the application (one its `app!` lists: [`DeedOf`]) with a plain request and
    /// returns the plain answer or domain rejection. The deed decides in the application's own
    /// store, or in an outside store the application was started with an adapter for
    /// ([`Connect::with`]):
    ///
    /// ```ignore
    /// // retouch(world: &World<Media>, ..) replaces an object at the version it read
    /// let app = Shop::connect(pool).with(objects).await?;
    /// app.run(retouch, Retouch { key, blob }).await?;
    /// ```
    ///
    /// A deed not listed in the application's `app!` does not compile; one deciding in an outside
    /// store with no adapter here is [`Fault::Outside`], naming the store.
    pub async fn run<D, R, A>(
        &self,
        deed: D,
        req: R,
    ) -> Result<Result<A, D::Rejection>, Fault>
    where
        D: DeedOf<S> + Deed<Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        let (_, outcome) = self.run_with_stats(deed, req).await?;
        Ok(outcome)
    }

    /// [`PgApp::run`], returning `(Stats, Result<A, D::Rejection>)`.
    pub async fn run_with_stats<D, R, A>(
        &self,
        _deed: D,
        req: R,
    ) -> Result<(Stats, Result<A, D::Rejection>), Fault>
    where
        D: DeedOf<S> + Deed<Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        let arena = <D::In as Arena>::NAME;
        if arena != <S as Arena>::NAME && self.cx.outside.get(arena).is_err() {
            return Err(Fault::Outside(format!("the deed `{}` decides in the outside store `{arena}`, and this application has no adapter keeping it: start it `.with(..)` an adapter whose `Arena` is `{arena}`", D::NAME)));
        }
        let strat = self.test_strategy.unwrap_or(match D::ISOLATION {
            Isolation::Planned => Strategy::Planned,
            Isolation::Serializable => Strategy::Serializable,
        });
        let wrapped = Req::new(req);
        let mut conn = self.pool.take().await.map_err(Fault::from)?;
        conn.set_no_ddl(self.no_ddl);
        let (stats, out) = crate::pg::execute::<D>(&self.cx, &mut conn, &wrapped, strat).await;
        match out {
            Some(Ok(ans)) => Ok((stats, Ok(ans.plain()))),
            Some(Err(rej)) => Ok((stats, Err(rej))),
            None => Err(fault_from_stats(stats)),
        }
    }

    /// Runs a deed under an application-level idempotency key (`Idempotency-Key`), matching
    /// production HTTP idempotency contracts:
    ///
    /// 1. Looks up active (unexpired) `(caller_id, key)` in `idempotency_keys`. If found with a
    ///    matching `request_hash`, returns [`KeyedOutcome::Replayed`] without running the deed;
    ///    if found with a different `request_hash`, returns [`KeyedOutcome::KeyReused`].
    /// 2. Otherwise executes the deed. Before committing a writing landing, invokes `encode` on
    ///    `&Ok(answer)`:
    ///    - Returning `Some(StoredResponse { status, body_json, body_bytes })` inserts (or
    ///      atomically replaces an expired entry for) `(caller_id, key)` inside the **same**
    ///      database transaction as the deed's business writes.
    ///    - Returning `None` skips storing in `idempotency_keys` (for non-cacheable responses
    ///      such as `401`/`402`/`403`/`429`/`5xx`).
    ///    (`encode` takes `FnMut` rather than `FnOnce` because a conflict retry rolls back the
    ///    first attempt and re-encodes the newly decided outcome atomically.)
    /// 3. On a concurrent race against `idempotency_keys_pkey` **or** a business unique
    ///    constraint (`23505`), re-checks `idempotency_keys` so the losing duplicate replays the
    ///    winner's committed response instead of surfacing a fault or spurious refusal.
    ///
    /// When `keyed.request_hash` is `None`, defaults to the 32-byte SHA-256 fingerprint of
    /// `(D::NAME, caller_id, req)`.
    pub async fn run_keyed<D, R, A, F>(
        &self,
        deed: D,
        req: R,
        keyed: KeyedRequest,
        encode: F,
    ) -> Result<KeyedOutcome<A, D::Rejection>, Fault>
    where
        D: DeedOf<S> + Deed<Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
        F: FnMut(&Result<A, D::Rejection>) -> Option<StoredResponse> + Send,
    {
        let (_, outcome) = self.run_keyed_with_stats(deed, req, keyed, encode).await?;
        Ok(outcome)
    }

    /// [`PgApp::run_keyed`], also returning execution [`Stats`].
    pub async fn run_keyed_with_stats<D, R, A, F>(
        &self,
        _deed: D,
        req: R,
        keyed: KeyedRequest,
        encode: F,
    ) -> Result<(Stats, KeyedOutcome<A, D::Rejection>), Fault>
    where
        D: DeedOf<S> + Deed<Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
        F: FnMut(&Result<A, D::Rejection>) -> Option<StoredResponse> + Send,
    {
        let arena = <D::In as Arena>::NAME;
        if arena != <S as Arena>::NAME && self.cx.outside.get(arena).is_err() {
            return Err(Fault::Outside(format!(
                "the deed `{}` decides in the outside store `{arena}`, and this application has no adapter keeping it: start it `.with(..)` an adapter whose `Arena` is `{arena}`",
                D::NAME
            )));
        }
        if keyed.key.is_empty() || keyed.key.chars().count() > 255 {
            return Err(Fault::OutsideType("Idempotency-Key: 1 to 255 characters".into()));
        }
        if crate::conn::parse_uuid(&keyed.caller_id).is_err() {
            return Err(Fault::OutsideType(
                "idempotency caller_id must be a valid UUID".into(),
            ));
        }
        let strat = self.test_strategy.unwrap_or(match D::ISOLATION {
            Isolation::Planned => Strategy::Planned,
            Isolation::Serializable => Strategy::Serializable,
        });
        let wrapped = Req::new(req);
        let fp = match keyed.request_hash {
            Some(h) => h,
            None => mithaq_runtime::keyed::fingerprint(D::NAME, &keyed.caller_id, &wrapped),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0);
        let ttl_us = keyed.ttl.as_micros().min(i64::MAX as u128) as i64;
        let expires_at = now.saturating_add(ttl_us);

        let mut conn = self.pool.take().await.map_err(Fault::from)?;
        conn.set_no_ddl(self.no_ddl);

        match conn.answer_of(&keyed.caller_id, &keyed.key, now).await {
            Err(e) => return Err(Fault::Runtime(format!("answers store: {e}"))),
            Ok(Some((stored_fp, ans))) => {
                return if stored_fp == fp {
                    Ok((
                        Stats { outcome: "replayed".into(), ..Default::default() },
                        KeyedOutcome::Replayed(ans.into()),
                    ))
                } else {
                    Ok((
                        Stats { outcome: "refused keyReused".into(), ..Default::default() },
                        KeyedOutcome::KeyReused,
                    ))
                };
            }
            Ok(None) => {}
        }

        let ctx = mithaq_runtime::keyed::KeyCtx {
            caller: keyed.caller_id.clone(),
            key: keyed.key.clone(),
            fingerprint: fp.clone(),
            now,
            expires_at,
        };
        let src = KeyedReqSource::<D, A, F> {
            req: &wrapped,
            encode: std::sync::Mutex::new(encode),
            last_encoded: std::sync::Mutex::new(None),
            _a: PhantomData,
        };
        conn.set_key(Some(ctx.clone()));
        let (mut stats, out) = mithaq_runtime::cx::execute_with::<
            D,
            crate::conn::Conn,
            KeyedReqSource<'_, D, A, F>,
            mithaq_runtime::cx::TypedOutcome,
        >(&self.cx, &mut conn, &src, strat)
        .await;
        conn.set_key(None);
        let carried = conn.answer_carried();
        conn.carry_answer(None);

        let last_encoded = src.last_encoded.lock().unwrap_or_else(|e| e.into_inner()).take();
        let answered_elsewhere = stats
            .fault
            .as_deref()
            .is_some_and(|f| f.contains(mithaq_runtime::keyed::ANSWERED_ELSEWHERE));
        let is_unique_23505 = stats
            .fault_detail
            .as_ref()
            .and_then(|d| d.sqlstate.as_deref())
            == Some("23505")
            || stats.fault.as_deref().is_some_and(|f| f.contains("23505"));

        match out {
            Some(Ok(ans)) if carried => {
                let plain = ans.plain();
                let stored = match last_encoded {
                    Some(opt) => opt,
                    None => {
                        let outcome: Result<A, D::Rejection> = Ok(ans.plain());
                        (src.encode.lock().unwrap_or_else(|e| e.into_inner()))(&outcome)
                    }
                };
                Ok((stats, KeyedOutcome::Decided { outcome: Ok(plain), stored }))
            }
            Some(res) => {
                let outcome: Result<A, D::Rejection> = match res {
                    Ok(ans) => Ok(ans.plain()),
                    Err(rej) => Err(rej),
                };
                // If `encode_keyed_ok` already ran during a committed write landing and returned
                // `None`, the deed intentionally opted out of caching this outcome.
                if matches!(&outcome, Ok(_)) && matches!(last_encoded, Some(None)) {
                    return Ok((stats, KeyedOutcome::Decided { outcome, stored: None }));
                }
                let encoded = (src.encode.lock().unwrap_or_else(|e| e.into_inner()))(&outcome);
                if let Some(resp) = encoded {
                    let row = mithaq_runtime::keyed::row_with(&ctx, resp.clone().into());
                    match conn.keep_answer(&row).await {
                        Ok(true) => {
                            return Ok((
                                stats,
                                KeyedOutcome::Decided { outcome, stored: Some(resp) },
                            ));
                        }
                        Ok(false) => {
                            // Another request won `(caller_id, key)` concurrently: replay winner.
                        }
                        Err(e) => return Err(Fault::Runtime(format!("answers store: {e}"))),
                    }
                } else {
                    // Encoder opted out of storing (e.g. 401/403/429). Still check whether a
                    // concurrent request under the same key already committed (e.g. after a
                    // business-unique race that caused our retry to observe the winner's row).
                    match conn.answer_of(&keyed.caller_id, &keyed.key, now).await {
                        Ok(Some((stored_fp, ans))) => {
                            stats.fault = None;
                            stats.fault_detail = None;
                            return if stored_fp == fp {
                                stats.outcome = "replayed".into();
                                Ok((stats, KeyedOutcome::Replayed(ans.into())))
                            } else {
                                stats.outcome = "refused keyReused".into();
                                Ok((stats, KeyedOutcome::KeyReused))
                            };
                        }
                        Ok(None) => {
                            return Ok((stats, KeyedOutcome::Decided { outcome, stored: None }));
                        }
                        Err(e) => return Err(Fault::Runtime(format!("answers store: {e}"))),
                    }
                }
                match conn.answer_of(&keyed.caller_id, &keyed.key, now).await {
                    Ok(Some((stored_fp, ans))) => {
                        stats.fault = None;
                        stats.fault_detail = None;
                        if stored_fp == fp {
                            stats.outcome = "replayed".into();
                            Ok((stats, KeyedOutcome::Replayed(ans.into())))
                        } else {
                            stats.outcome = "refused keyReused".into();
                            Ok((stats, KeyedOutcome::KeyReused))
                        }
                    }
                    Ok(None) => Err(Fault::Runtime(
                        "answers store: the key's answer vanished (purged)".into(),
                    )),
                    Err(e) => Err(Fault::Runtime(format!("answers store: {e}"))),
                }
            }
            None => {
                if answered_elsewhere || is_unique_23505 {
                    match conn.answer_of(&keyed.caller_id, &keyed.key, now).await {
                        Ok(Some((stored_fp, ans))) => {
                            stats.fault = None;
                            stats.fault_detail = None;
                            return if stored_fp == fp {
                                stats.outcome = "replayed".into();
                                Ok((stats, KeyedOutcome::Replayed(ans.into())))
                            } else {
                                stats.outcome = "refused keyReused".into();
                                Ok((stats, KeyedOutcome::KeyReused))
                            };
                        }
                        Ok(None) if answered_elsewhere => {
                            return Err(Fault::Runtime(
                                "answers store: the key's answer vanished (purged)".into(),
                            ));
                        }
                        Ok(None) => {}
                        Err(e) => return Err(Fault::Runtime(format!("answers store: {e}"))),
                    }
                }
                Err(fault_from_stats(stats))
            }
        }
    }

    /// Returns the underlying connection [`Pool`].
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Returns a [`ReadPool`] sharing this application's connection pool with safe read-only
    /// defaults (`BEGIN READ ONLY` + `statement_timeout = 4s`).
    pub fn reader(&self) -> ReadPool {
        ReadPool::new(self.pool.clone())
    }

    /// Returns the compiled runtime context.
    pub fn cx(&self) -> &Arc<crate::pg::Cx> {
        &self.cx
    }

    /// Returns the app's isolated [`Registry`].
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Returns the cached saga declarations extracted at startup for [`PgApp::relay`].
    pub(crate) fn saga_plans(&self) -> &Arc<BTreeMap<&'static str, mithaq_runtime::relay::SagaDecl>> {
        &self.saga_plans
    }

    /// Returns whether this handle was started with [`Connect::no_ddl`].
    pub(crate) fn is_no_ddl(&self) -> bool {
        self.no_ddl
    }
}

/// Convenience imports for Mithaq 0.2 PostgreSQL and in-memory applications.
pub mod prelude {
    pub use super::{
        Connect, Fault, FaultDetail, FaultKind, FromRow, InMemoryStore, KeyedOutcome, KeyedRequest,
        ListenEvent, Listener, MemoryApp, Notification, PgApp, PgError, Pool, PoolConfig,
        PostgresStore, ReadPool, ReadQuery, Seed, Stats, StoredResponse, Strategy,
    };
}

fn fault_from_stats(stats: Stats) -> Fault {
    if let Some(why) = stats.outside_type {
        Fault::OutsideType(why)
    } else {
        let msg = stats
            .fault
            .unwrap_or_else(|| "deed failed without an answer".to_string());
        if msg.contains("schema: ") {
            Fault::Schema(msg)
        } else if let Some(mut detail) = stats.fault_detail {
            if detail.message.is_empty() {
                detail.message = msg;
            }
            Fault::Store(detail)
        } else {
            Fault::Runtime(msg)
        }
    }
}

struct KeyedReqSource<'a, D: Deed, A, F> {
    req: &'a D::Req,
    encode: std::sync::Mutex<F>,
    last_encoded: std::sync::Mutex<Option<Option<StoredResponse>>>,
    _a: PhantomData<fn() -> A>,
}

impl<D, A, F> mithaq_runtime::cx::ReqSource<D> for KeyedReqSource<'_, D, A, F>
where
    D: Deed<Answer = Out<A>>,
    A: DeedAnswer,
    F: FnMut(&Result<A, D::Rejection>) -> Option<StoredResponse>,
{
    fn with_req<T>(&self, f: impl FnOnce(&D::Req) -> T) -> T {
        f(self.req)
    }

    fn encode_keyed_ok(
        &self,
        key: &mithaq_runtime::keyed::KeyCtx,
        ok: &D::Answer,
    ) -> Option<Option<mithaq_runtime::keyed::AnswerRow>> {
        let outcome: Result<A, D::Rejection> = Ok(ok.plain());
        let encoded = (self.encode.lock().unwrap_or_else(|e| e.into_inner()))(&outcome);
        *self.last_encoded.lock().unwrap_or_else(|e| e.into_inner()) = Some(encoded.clone());
        Some(encoded.map(|resp| mithaq_runtime::keyed::row_with(key, resp.into())))
    }
}
