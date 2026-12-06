//! Mithaq 0.2 plain PostgreSQL caller API: derived `Venue::deployment()`, `Venue::connect(pool)`
//! (fixing `Strategy::Planned`, validating the SSI isolation mix guard, and verifying Postgres
//! unique/FK constraints at startup), and `Venue::for_test(pool, strategy)`.

use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use mithaq::inspect::{register, Isolation, Registry};
use mithaq::{Answer as DeedAnswer, AppSpec, Arena, Deed, DeedOf, Out, Req, Request as DeedRequest};
use mithaq_planner::{populate_keeper_from_schema, Deployment};

pub use crate::conn::Pool;
pub use crate::schema::{
    match_schema, record_column_casts, record_column_casts_pool, verify_schema,
    verify_schema_client, verify_schema_pool, ObservedReference, ObservedSchema, ObservedUnique,
    SchemaError, SchemaMismatch,
};
pub use mithaq_runtime::cx::{Stats, Strategy};
pub use mithaq_runtime::{Fault, InMemoryStore, MemoryApp, Seed};
use mithaq_runtime::observe::Observer;
use mithaq_runtime::outside::{OutsideStore, Outsides};

/// Extension trait adding `Store::deployment()`, `Store::connect(pool)`, and
/// `Store::for_test(pool, strategy)` to every `#[store]` / `app!` store.
#[allow(async_fn_in_trait)]
pub trait PostgresStore: AppSpec {
    /// Derives the PostgreSQL [`Deployment`] (`TABLES` from `stored_as`, `UNIQUES` from
    /// `#[unique]`, enforced FKs from `#[reference(.., enforced)]`).
    fn deployment() -> Deployment {
        let schema = Self::schema();
        let mut dep = crate::deployment(&[], &[]);
        if let Some(keeper) = dep.keepers.get_mut(schema.arena) {
            populate_keeper_from_schema(&schema, keeper);
        }
        dep.declare_outside(&Self::catalog().kinds);
        dep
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
    /// The adapters, and the service's observer, are given before the `.await`:
    ///
    /// ```ignore
    /// let app = Shop::connect(pool).with(gateway).with(objects).observed_by(Log).await?;
    /// ```
    fn connect(pool: Pool) -> Connect<Self> {
        Connect { pool, outside: Outsides::default(), observer: None, _store: PhantomData }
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
}

impl<S: AppSpec> IntoFuture for Connect<S> {
    type Output = Result<PgApp<S>, Fault>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut app = PgApp::start(self.pool, self.outside).await?;
            if let Some(o) = self.observer {
                Arc::get_mut(&mut app.cx).expect("a new application's context is its own").observer = Some(o);
            }
            Ok(app)
        })
    }
}

/// Connected PostgreSQL application handle (`Venue::connect` / `Venue::for_test`).
pub struct PgApp<S: AppSpec> {
    pool: Pool,
    cx: Arc<crate::pg::Cx>,
    registry: Registry,
    test_strategy: Option<Strategy>,
    _store: PhantomData<fn() -> S>,
}

impl<S: AppSpec> PgApp<S> {
    /// Connects `S` to `pool` with `Strategy::Planned`, SSI isolation validation, and startup
    /// PostgreSQL schema verification. An application that declares an outside store is connected
    /// with its adapters instead: [`PostgresStore::connect`] and [`Connect::with`].
    pub async fn connect(pool: Pool) -> Result<Self, Fault> {
        Self::start(pool, Outsides::default()).await
    }

    async fn start(pool: Pool, outside: Outsides) -> Result<Self, Fault> {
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
        let mut cx = cat.with_registry(|| crate::context(&cat, dep));
        cx.outside = outside;
        let cx = Arc::new(cx);
        Ok(Self {
            pool,
            cx,
            registry: cat.registry,
            test_strategy: None,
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
        let cx = Arc::new(cat.with_registry(|| crate::context(&cat, dep)));
        Self {
            pool,
            cx,
            registry: cat.registry,
            test_strategy: Some(strategy),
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
        let mut conn = self.pool.take().await;
        let (stats, out) = crate::pg::execute::<D>(&self.cx, &mut conn, &wrapped, strat).await;
        match out {
            Some(Ok(ans)) => Ok((stats, Ok(ans.plain()))),
            Some(Err(rej)) => Ok((stats, Err(rej))),
            None => {
                if let Some(why) = stats.outside_type {
                    Err(Fault::OutsideType(why))
                } else {
                    Err(Fault::Runtime(
                        stats
                            .fault
                            .unwrap_or_else(|| "deed failed without an answer".to_string()),
                    ))
                }
            }
        }
    }

    /// Returns the underlying connection [`Pool`].
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Returns the compiled runtime context.
    pub fn cx(&self) -> &Arc<crate::pg::Cx> {
        &self.cx
    }

    /// Returns the app's isolated [`Registry`].
    pub fn registry(&self) -> &Registry {
        &self.registry
    }
}

/// Convenience imports for Mithaq 0.2 PostgreSQL and in-memory applications.
pub mod prelude {
    pub use super::{Connect, Fault, InMemoryStore, MemoryApp, PgApp, Pool, PostgresStore, Seed, Stats, Strategy};
}
