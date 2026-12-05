//! Mithaq 0.2 plain PostgreSQL caller API: derived `Venue::deployment()`, `Venue::connect(pool)`
//! (fixing `Strategy::Planned`, validating the SSI isolation mix guard, and verifying Postgres
//! unique/FK constraints at startup), and `Venue::for_test(pool, strategy)`.

use std::marker::PhantomData;
use std::sync::Arc;

use mithaq::inspect::{register, Isolation, Registry};
use mithaq::{Answer as DeedAnswer, AppSpec, Deed, Out, Req, Request as DeedRequest};
use mithaq_planner::{populate_keeper_from_schema, Deployment};

pub use crate::conn::Pool;
pub use crate::schema::{
    match_schema, record_column_casts, record_column_casts_pool, verify_schema,
    verify_schema_client, verify_schema_pool, ObservedReference, ObservedSchema, ObservedUnique,
    SchemaError, SchemaMismatch,
};
pub use mithaq_runtime::cx::{Stats, Strategy};
pub use mithaq_runtime::{Fault, InMemoryStore, MemoryApp, Seed};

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
        dep
    }

    /// Connects the application to PostgreSQL:
    /// 1. Validates the catalog SSI isolation guard (refusing mixed `serializable` + `planned` writers),
    /// 2. Verifies every declared unique constraint and enforced foreign key exists and is valid
    ///    in Postgres (`pg_catalog`),
    /// 3. Fixes the runtime strategy to `Strategy::Planned` (or `Strategy::Serializable` for deeds
    ///    marked `#[deed(isolation = serializable)]`).
    async fn connect(pool: Pool) -> Result<PgApp<Self>, Fault> {
        PgApp::connect(pool).await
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
    /// PostgreSQL schema verification.
    pub async fn connect(pool: Pool) -> Result<Self, Fault> {
        let cat = S::catalog();
        cat.check_isolation().map_err(Fault::Isolation)?;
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
        let cx = Arc::new(cat.with_registry(|| crate::context(&cat, dep)));
        Ok(Self {
            pool,
            cx,
            registry: cat.registry,
            test_strategy: None,
            _store: PhantomData,
        })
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

    /// Runs a deed with a plain request and returns the plain answer or domain rejection.
    pub async fn run<D, R, A>(
        &self,
        deed: D,
        req: R,
    ) -> Result<Result<A, D::Rejection>, Fault>
    where
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
        let (_, outcome) = self.run_with_stats(deed, req).await?;
        Ok(outcome)
    }

    /// Runs a deed with a plain request and returns `(Stats, Result<A, D::Rejection>)`.
    pub async fn run_with_stats<D, R, A>(
        &self,
        _deed: D,
        req: R,
    ) -> Result<(Stats, Result<A, D::Rejection>), Fault>
    where
        D: Deed<In = S, Req = Req<R>, Answer = Out<A>>,
        R: DeedRequest + 'static,
        A: DeedAnswer,
    {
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
    pub use super::{Fault, InMemoryStore, MemoryApp, PgApp, Pool, PostgresStore, Seed, Stats, Strategy};
}
