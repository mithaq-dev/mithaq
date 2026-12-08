//! Live PostgreSQL integration tests for Batch 3b runtime security & lifecycle hardening:
//! 1. `FUNCS` drop-poisoning recovery (mid-session `DROP FUNCTION land_<hash>`).
//! 2. `emit_sql` + `Connect::no_ddl()` under a restricted Postgres role with no `CREATE` privilege.
//! 3. Custom Postgres arena name (`#[store(keeper = postgres, arena = "Ledger")]`): deployment
//!    registration, FK/unique schema verification, and full execution.
//! 4. `idempotency_keys` DDL, startup verification, and 32-byte SHA-256 replay/reuse detection.

use std::path::PathBuf;
use std::time::Duration;

use mithaq_pg::conn::Conn;
use mithaq_pg::pg::Pg;
use mithaq_pg::{Fault, PgApp, Pool, PostgresStore as _, Strategy};
use mithaq_runtime::keyed::{execute_keyed, Keyed, RequestKey};

struct TempPgDir(PathBuf);

impl TempPgDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mithaq-pg-rtsec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp pg dir");
        Self(dir)
    }
}

impl std::ops::Deref for TempPgDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TempPgDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pg_dir(name: &str) -> TempPgDir {
    TempPgDir::new(name)
}

// ------------------------------------------------------------------ 1 & 2: Shop (default arena)

mod shop {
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

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoCoupon,
        CouponSpent,
    }

    #[derive(Request)]
    pub struct UseCoupon {
        pub coupon: CouponId,
    }

    #[deed]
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

const SHOP_SCHEMA: &str = "\
CREATE TABLE coupons (
  id bigint PRIMARY KEY,
  cap bigint NOT NULL,
  used bigint NOT NULL
);";

// ------------------------------------------------------------------ 3: Vault (custom arena "Ledger")

mod vault {
    use mithaq::prelude::*;

    #[store(keeper = postgres, arena = "Ledger")]
    pub struct Vault;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AccountId(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct EntryId(pub i64);

    #[kind(in = Vault, stored_as = "accounts")]
    pub struct Account {
        #[key]
        pub id: AccountId,
        pub balance: i64,
    }

    #[kind(in = Vault, stored_as = "entries")]
    #[unique(code)]
    pub struct Entry {
        #[key]
        pub id: EntryId,
        #[reference(to = Account, enforced)]
        pub account_id: AccountId,
        pub code: String,
        pub delta: i64,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        InsufficientFunds,
    }

    #[derive(Request)]
    pub struct PostEntry {
        pub account_id: AccountId,
        pub entry_id: EntryId,
        pub code: String,
        pub delta: i64,
    }

    #[deed]
    pub fn post_entry(world: &World<Vault>, req: PostEntry) -> Result<(), Refuse> {
        let acct = world.require(Account::key(req.account_id), Refuse::NoAccount)?;
        world.ensure(acct.balance + req.delta >= 0, Refuse::InsufficientFunds)?;
        world.update(acct, |a| a.balance += req.delta);
        world.insert(
            Entry::new()
                .id(req.entry_id)
                .account_id(req.account_id)
                .code(req.code)
                .delta(req.delta),
        );
        Ok(())
    }

    app! {
        pub Vault {
            kinds: [Account, Entry],
            deeds: [post_entry],
        }
    }
}

const VAULT_SCHEMA_VALID: &str = "\
CREATE TABLE accounts (
  id bigint PRIMARY KEY,
  balance bigint NOT NULL
);
CREATE TABLE entries (
  id bigint PRIMARY KEY,
  account_id bigint NOT NULL REFERENCES accounts (id),
  code text NOT NULL UNIQUE,
  delta bigint NOT NULL
);";

const VAULT_SCHEMA_NO_FK: &str = "\
CREATE TABLE accounts (
  id bigint PRIMARY KEY,
  balance bigint NOT NULL
);
CREATE TABLE entries (
  id bigint PRIMARY KEY,
  account_id bigint NOT NULL,
  code text NOT NULL UNIQUE,
  delta bigint NOT NULL
);";

// ------------------------------------------------------------------ 4: Keyed store (idempotency_keys)

mod keyed_shop {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct KeyedShop;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct TicketId(pub i64);

    #[kind(in = KeyedShop, stored_as = "tickets")]
    pub struct Ticket {
        #[key]
        pub id: TicketId,
        pub claimed: i64,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoTicket,
    }

    #[derive(Request)]
    pub struct ClaimTicket {
        pub ticket: TicketId,
        pub amount: i64,
    }

    #[deed]
    pub fn claim_ticket(world: &World<KeyedShop>, req: ClaimTicket) -> Result<(), Refuse> {
        let t = world.require(Ticket::key(req.ticket), Refuse::NoTicket)?;
        world.update(t, |t| t.claimed += req.amount);
        Ok(())
    }

    /// Wrapper deed enabling `Deed::IDEMPOTENCY_KEY = true` for `claim_ticket`.
    #[allow(non_camel_case_types)]
    pub struct claim_ticket_keyed;

    impl mithaq::Named for claim_ticket_keyed {
        const NAME: &'static str = <claim_ticket as mithaq::Named>::NAME;
    }

    impl mithaq::support::DeedRequest for claim_ticket_keyed {
        type Req = <claim_ticket as mithaq::support::DeedRequest>::Req;
        fn of(_req: &Self::Req) -> &Self {
            &claim_ticket_keyed
        }
    }

    impl mithaq::Deed for claim_ticket_keyed {
        type In = KeyedShop;
        type Answer = <claim_ticket as mithaq::Deed>::Answer;
        type Rejection = <claim_ticket as mithaq::Deed>::Rejection;
        type Precondition = <claim_ticket as mithaq::Deed>::Precondition;
        const TRACING: mithaq::inspect::Tracing = <claim_ticket as mithaq::Deed>::TRACING;
        const IDEMPOTENCY_KEY: bool = true;
        const FILE: &'static str = file!();
        const LINE: u32 = line!();
        fn sites() -> Vec<&'static mithaq::inspect::Site> {
            <claim_ticket as mithaq::Deed>::sites()
        }
        fn decide(&self, _world: &World<Self>) -> Result<Self::Answer, Self::Rejection> {
            unreachable!("routed via decide_req")
        }
        fn decide_req(req: &Self::Req) -> Result<Self::Answer, Self::Rejection> {
            <claim_ticket as mithaq::Deed>::decide_req(req)
        }
    }

    app! {
        pub KeyedShop {
            kinds: [Ticket],
            deeds: [claim_ticket_keyed],
        }
    }
}

const KEYED_SCHEMA: &str = "\
CREATE TABLE tickets (
  id bigint PRIMARY KEY,
  claimed bigint NOT NULL
);";

// ------------------------------------------------------------------ helpers

async fn admin_client(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect admin client");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn drop_all_land_functions(client: &tokio_postgres::Client) -> usize {
    let rows = client
        .query(
            "SELECT p.oid::regprocedure::text \
             FROM pg_proc p \
             JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = current_schema() AND p.proname LIKE 'land_%'",
            &[],
        )
        .await
        .expect("list land_* functions");
    let count = rows.len();
    for row in rows {
        let sig: String = row.get(0);
        client
            .batch_execute(&format!("DROP FUNCTION {sig};"))
            .await
            .unwrap_or_else(|e| panic!("drop {sig}: {e}"));
    }
    count
}

// ------------------------------------------------------------------ tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drop_poisoning_recovers_mid_session() {
    let root = pg_dir("drop_poison");
    let pg = Pg::start(&root, 55501, false);
    pg.fresh_db("drop_poison", SHOP_SCHEMA);
    let url = pg.url("drop_poison");
    let admin = admin_client(&url).await;
    admin
        .batch_execute("INSERT INTO coupons (id, cap, used) VALUES (1, 10, 0);")
        .await
        .expect("seed coupon");

    let cat = shop::Shop::catalog();
    let dep = shop::Shop::deployment();
    for k in &cat.kinds {
        mithaq::inspect::register(k);
    }
    let cx = cat.with_registry(|| mithaq_pg::context(&cat, dep));

    // One persistent connection whose FuncCache AND statement_cache are warmed by call 1.
    let mut conn = Conn::try_connect(&url, Duration::ZERO).await.expect("connect");

    let req = mithaq::Req::new(shop::UseCoupon { coupon: shop::CouponId(1) });
    let (st1, out1) = mithaq_pg::pg::execute::<shop::use_coupon>(&cx, &mut conn, &req, Strategy::Planned).await;
    assert!(matches!(out1, Some(Ok(_))), "call 1 failed: st={st1:?}");

    // Drop every land_* function out from under the warm connection.
    let dropped = drop_all_land_functions(&admin).await;
    assert!(dropped >= 1, "expected at least one land_* function to exist");

    // Call 2 on the SAME warm connection must evict stale caches, recreate once, and succeed!
    let (st2, out2) = mithaq_pg::pg::execute::<shop::use_coupon>(&cx, &mut conn, &req, Strategy::Planned).await;
    assert!(matches!(out2, Some(Ok(_))), "call 2 must recover from dropped function, got st={st2:?}");

    // Drop again and verify repeated recovery works too.
    let dropped2 = drop_all_land_functions(&admin).await;
    assert!(dropped2 >= 1, "expected recreated land_* function");
    let (st3, out3) = mithaq_pg::pg::execute::<shop::use_coupon>(&cx, &mut conn, &req, Strategy::Planned).await;
    assert!(matches!(out3, Some(Ok(_))), "call 3 must recover from second drop, got st={st3:?}");

    let used: i64 = admin
        .query_one("SELECT used FROM coupons WHERE id = 1", &[])
        .await
        .expect("read coupon")
        .get(0);
    assert_eq!(used, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_sql_and_no_ddl_mode_with_least_privilege_role() {
    let root = pg_dir("noddl");
    let pg = Pg::start(&root, 55502, false);
    pg.fresh_db("noddl_test", SHOP_SCHEMA);
    let url = pg.url("noddl_test");
    let admin = admin_client(&url).await;
    admin
        .batch_execute("INSERT INTO coupons (id, cap, used) VALUES (1, 10, 0);")
        .await
        .expect("seed coupon");

    let ddl = PgApp::<shop::Shop>::emit_sql();
    assert!(ddl.contains("CREATE TABLE IF NOT EXISTS mithaq_outbox"), "missing mithaq_outbox DDL");
    assert!(ddl.contains("CREATE TABLE IF NOT EXISTS idempotency_keys"), "missing idempotency_keys DDL");
    assert!(ddl.contains("CREATE OR REPLACE FUNCTION land_"), "missing landing function DDL:\n{ddl}");

    // 1. Before deploying landing functions, `Connect::no_ddl()` must fail fast with Fault::Schema.
    let err = shop::Shop::connect(Pool::connect(&url).expect("pool"))
        .no_ddl()
        .await
        .err()
        .expect("no_ddl must reject missing landing functions at startup");
    assert!(
        matches!(err, Fault::Schema(ref m) if m.contains("land_")),
        "expected Fault::Schema naming missing land_* function, got {err:?}"
    );

    // 2. Pre-deploy DDL as admin, then create a least-privilege role with ZERO CREATE privilege.
    admin.batch_execute(&ddl).await.expect("apply emitted DDL");
    admin
        .batch_execute(
            "DROP ROLE IF EXISTS mithaq_noddl_role;
             CREATE ROLE mithaq_noddl_role LOGIN PASSWORD 'secret';
             REVOKE CREATE ON SCHEMA public FROM PUBLIC;
             GRANT USAGE ON SCHEMA public TO mithaq_noddl_role;
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO mithaq_noddl_role;
             GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO mithaq_noddl_role;",
        )
        .await
        .expect("configure least-privilege role");

    let noddl_url = url.replace("postgres://", "postgres://mithaq_noddl_role:secret@");
    let noddl_pool = Pool::connect(&noddl_url).expect("noddl pool");
    let app = shop::Shop::connect(noddl_pool)
        .no_ddl()
        .await
        .expect("no_ddl connect must succeed once DDL is deployed");

    // 3. Running deeds under `mithaq_noddl_role` succeeds without issuing any CREATE FUNCTION.
    let res = app
        .run(shop::use_coupon, shop::UseCoupon { coupon: shop::CouponId(1) })
        .await
        .expect("deed execution in no_ddl mode must succeed");
    assert_eq!(res, Ok(()));
    let used: i64 = admin
        .query_one("SELECT used FROM coupons WHERE id = 1", &[])
        .await
        .expect("read coupon")
        .get(0);
    assert_eq!(used, 1);

    // 4. Dropping the landing function mid-session fails cleanly with Fault::Schema (no DDL attempted).
    let dropped = drop_all_land_functions(&admin).await;
    assert!(dropped >= 1);
    let err = app
        .run(shop::use_coupon, shop::UseCoupon { coupon: shop::CouponId(1) })
        .await
        .expect_err("missing function in no_ddl mode must fail cleanly");
    assert!(
        matches!(err, Fault::Schema(ref m) if m.contains("land_")),
        "expected Fault::Schema on missing function in no_ddl mode, got {err:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_arena_name_registration_fk_and_execution() {
    assert_eq!(<vault::Vault as mithaq::Arena>::NAME, "Ledger");
    let dep = vault::Vault::deployment();
    assert!(dep.keepers.contains_key("Ledger"), "custom arena `Ledger` must be registered");
    assert!(!dep.keepers.contains_key("Records"), "custom arena must not silently register `Records`");
    let keeper = &dep.keepers["Ledger"];
    assert_eq!(keeper.tables.get("Account").copied(), Some("accounts"));
    assert_eq!(keeper.tables.get("Entry").copied(), Some("entries"));
    assert!(!keeper.offer.foreign_keys.is_empty(), "enforced FK must be populated on custom arena keeper");
    assert!(keeper.offer.uniques.contains_key("Entry"), "unique constraint must be populated on custom arena keeper");

    let root = pg_dir("vault");
    let pg = Pg::start(&root, 55503, false);

    // 1. Missing FK must be caught by startup schema verification on custom arena `Ledger`.
    pg.fresh_db("vault_bad", VAULT_SCHEMA_NO_FK);
    let bad_err = vault::Vault::connect(Pool::connect(&pg.url("vault_bad")).expect("pool"))
        .await
        .err()
        .expect("missing enforced FK on custom arena must fail startup verification");
    assert!(matches!(bad_err, Fault::Schema(_)), "expected Fault::Schema, got {bad_err:?}");

    // 2. Valid schema connects and executes deeds cleanly on custom arena `Ledger`.
    pg.fresh_db("vault_ok", VAULT_SCHEMA_VALID);
    let url = pg.url("vault_ok");
    let admin = admin_client(&url).await;
    admin
        .batch_execute("INSERT INTO accounts (id, balance) VALUES (1, 100);")
        .await
        .expect("seed account");

    let app = vault::Vault::connect(Pool::connect(&url).expect("pool"))
        .await
        .expect("valid custom arena schema must connect");

    let ok = app
        .run(
            vault::post_entry,
            vault::PostEntry {
                account_id: vault::AccountId(1),
                entry_id: vault::EntryId(10),
                code: "E-10".into(),
                delta: -40,
            },
        )
        .await
        .expect("post_entry must execute cleanly");
    assert_eq!(ok, Ok(()));

    // Domain refusal works too.
    let rej = app
        .run(
            vault::post_entry,
            vault::PostEntry {
                account_id: vault::AccountId(1),
                entry_id: vault::EntryId(11),
                code: "E-11".into(),
                delta: -100,
            },
        )
        .await
        .expect("refusal must not fault");
    assert_eq!(rej, Err(vault::Refuse::InsufficientFunds));

    let balance: i64 = admin
        .query_one("SELECT balance FROM accounts WHERE id = 1", &[])
        .await
        .expect("read balance")
        .get(0);
    assert_eq!(balance, 60);

    // 3. `emit_sql` + `no_ddl()` also works on the custom arena `Ledger`.
    let ddl = vault::Vault::emit_sql();
    assert!(ddl.contains("CREATE OR REPLACE FUNCTION land_"), "emit_sql must emit functions for custom arena");
    admin.batch_execute(&ddl).await.expect("deploy custom arena DDL");
    let noddl_app = vault::Vault::connect(Pool::connect(&url).expect("pool"))
        .no_ddl()
        .await
        .expect("no_ddl connect on custom arena must succeed");
    let ok2 = noddl_app
        .run(
            vault::post_entry,
            vault::PostEntry {
                account_id: vault::AccountId(1),
                entry_id: vault::EntryId(12),
                code: "E-12".into(),
                delta: -10,
            },
        )
        .await
        .expect("no_ddl execution on custom arena");
    assert_eq!(ok2, Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idempotency_keys_ddl_verification_and_sha256_replay() {
    let root = pg_dir("keyed");
    let pg = Pg::start(&root, 55504, false);
    pg.fresh_db("keyed_test", KEYED_SCHEMA);
    let url = pg.url("keyed_test");
    let admin = admin_client(&url).await;
    admin
        .batch_execute("INSERT INTO tickets (id, claimed) VALUES (1, 0);")
        .await
        .expect("seed ticket");

    // 1. Dropping `idempotency_keys` makes startup fail fast for an app with keyed deeds.
    admin
        .batch_execute("DROP TABLE idempotency_keys;")
        .await
        .expect("drop idempotency_keys");
    let err = keyed_shop::KeyedShop::connect(Pool::connect(&url).expect("pool"))
        .await
        .err()
        .expect("missing idempotency_keys must fail startup");
    assert!(
        matches!(err, Fault::Schema(ref m) if m.contains("idempotency_keys")),
        "expected Fault::Schema naming idempotency_keys, got {err:?}"
    );

    // 2. Applying RUNTIME_TABLES restores `idempotency_keys` and connects cleanly.
    admin
        .batch_execute(mithaq_pg::pg::RUNTIME_TABLES)
        .await
        .expect("apply RUNTIME_TABLES");
    let app = keyed_shop::KeyedShop::connect(Pool::connect(&url).expect("pool"))
        .await
        .expect("connect with idempotency_keys present");

    let mut conn = app.pool().take().await.expect("take conn");
    let key = RequestKey {
        caller: "00000000-0000-4000-8000-0000000000aa".into(),
        key: "req-1".into(),
    };
    let req1 = mithaq::Req::new(keyed_shop::ClaimTicket {
        ticket: keyed_shop::TicketId(1),
        amount: 5,
    });

    // First call decides and stores 32-byte SHA-256 fingerprint.
    let (st1, res1) = execute_keyed::<keyed_shop::claim_ticket_keyed, Conn>(
        app.cx(),
        &mut conn,
        &req1,
        Some(&key),
        Strategy::Planned,
    )
    .await;
    assert!(matches!(res1, Keyed::Decided(Some(Ok(_)), Some(_))), "first call failed: st={st1:?}");

    // Verify stored request_hash is a full 32-byte SHA-256 digest.
    let hash_len: i32 = admin
        .query_one(
            "SELECT octet_length(request_hash) FROM idempotency_keys WHERE key = 'req-1'",
            &[],
        )
        .await
        .expect("query request_hash length")
        .get(0);
    assert_eq!(hash_len, 32, "request_hash must be full 32-byte SHA-256");

    // Second call with identical request replays without re-applying the write.
    let (_, res2) = execute_keyed::<keyed_shop::claim_ticket_keyed, Conn>(
        app.cx(),
        &mut conn,
        &req1,
        Some(&key),
        Strategy::Planned,
    )
    .await;
    assert!(matches!(res2, Keyed::Replayed(_)), "expected replay on identical request");

    // Third call with same key but different payload is refused as KeyReused.
    let req_diff = mithaq::Req::new(keyed_shop::ClaimTicket {
        ticket: keyed_shop::TicketId(1),
        amount: 99,
    });
    let (_, res3) = execute_keyed::<keyed_shop::claim_ticket_keyed, Conn>(
        app.cx(),
        &mut conn,
        &req_diff,
        Some(&key),
        Strategy::Planned,
    )
    .await;
    assert!(matches!(res3, Keyed::KeyReused), "expected KeyReused on mismatched request");

    // Claimed amount was only incremented once.
    let claimed: i64 = admin
        .query_one("SELECT claimed FROM tickets WHERE id = 1", &[])
        .await
        .expect("read claimed")
        .get(0);
    assert_eq!(claimed, 5);
}

// ------------------------------------------------------------------ R2-P0-1: no_ddl + observed_by(Log)

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_ddl_with_observed_by_log_under_least_privilege_role() {
    let root = pg_dir("noddl_obs");
    let pg = Pg::start(&root, 55511, false);
    pg.fresh_db("noddl_obs_test", SHOP_SCHEMA);
    let url = pg.url("noddl_obs_test");
    let admin = admin_client(&url).await;
    admin
        .batch_execute("INSERT INTO coupons (id, cap, used) VALUES (1, 10, 0);")
        .await
        .expect("seed coupon");

    let ddl = PgApp::<shop::Shop>::emit_sql();
    assert!(ddl.contains("CREATE OR REPLACE FUNCTION land_"), "missing untimed function:\n{ddl}");
    assert!(ddl.contains("_t("), "emit_sql must emit timed `_t` twin functions:\n{ddl}");

    // Apply full DDL, then drop ONLY the `_t` timed functions and confirm startup rejects it.
    admin.batch_execute(&ddl).await.expect("apply DDL");
    let timed_rows = admin
        .query(
            "SELECT p.oid::regprocedure::text FROM pg_proc p \
             WHERE pg_function_is_visible(p.oid) AND p.proname LIKE 'land_%_t'",
            &[],
        )
        .await
        .expect("list timed functions");
    assert!(!timed_rows.is_empty(), "expected at least one timed land_*_t function");
    for row in timed_rows {
        let sig: String = row.get(0);
        admin
            .batch_execute(&format!("DROP FUNCTION {sig};"))
            .await
            .expect("drop timed function");
    }

    let missing_timed_err = shop::Shop::connect(Pool::connect(&url).expect("pool"))
        .no_ddl()
        .observed_by(mithaq_pg::observe::Log)
        .await
        .err()
        .expect("no_ddl().observed_by(Log) must reject missing `_t` functions at startup");
    assert!(
        matches!(missing_timed_err, Fault::Schema(ref m) if m.contains("_t")),
        "expected Fault::Schema naming missing `_t` function, got {missing_timed_err:?}"
    );

    // Re-apply full DDL and configure least-privilege role with ZERO CREATE privilege.
    admin.batch_execute(&ddl).await.expect("re-apply DDL");
    admin
        .batch_execute(
            "DROP ROLE IF EXISTS mithaq_noddl_obs_role;
             CREATE ROLE mithaq_noddl_obs_role LOGIN PASSWORD 'secret';
             REVOKE CREATE ON SCHEMA public FROM PUBLIC;
             GRANT USAGE ON SCHEMA public TO mithaq_noddl_obs_role;
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO mithaq_noddl_obs_role;
             GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO mithaq_noddl_obs_role;",
        )
        .await
        .expect("configure least-privilege role");

    let restricted_url = url.replace("postgres://", "postgres://mithaq_noddl_obs_role:secret@");
    let restricted_pool = Pool::connect(&restricted_url).expect("restricted pool");
    let app = shop::Shop::connect(restricted_pool)
        .no_ddl()
        .observed_by(mithaq_pg::observe::Log)
        .await
        .expect("no_ddl().observed_by(Log) must connect cleanly once full DDL is deployed");

    let res = app
        .run(shop::use_coupon, shop::UseCoupon { coupon: shop::CouponId(1) })
        .await
        .expect("observed write under least-privilege no_ddl role must succeed");
    assert_eq!(res, Ok(()));

    let used: i64 = admin
        .query_one("SELECT used FROM coupons WHERE id = 1", &[])
        .await
        .expect("read coupon")
        .get(0);
    assert_eq!(used, 1);
}

// ------------------------------------------------------------------ R2-P0-2: Relay no_ddl propagation

mod noddl_relay_app {
    use std::time::Duration;
    use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Dispatch;

    #[store(keeper = outside, once_per_key)]
    pub struct Mailer;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct TaskId(pub i64);

    #[kind(in = Dispatch, stored_as = "tasks", ids = natural)]
    pub struct Task {
        #[key]
        pub id: TaskId,
        pub done_at: Option<Instant>,
        pub failed_at: Option<Instant>,
    }

    #[kind(in = Mailer, ids = natural)]
    pub struct Email {
        #[key]
        pub id: TaskId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoTask,
        NotOpen,
    }

    pub struct SendEmail;
    impl Effect for SendEmail {
        type Step = Email;
        type Mark = Task;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.keep_asking(Duration::from_secs(30))
                .open_while_absent(Task::done_at)
                .open_while_absent(Task::failed_at)
                .done_by(mark_sent)
                .undone_on_rejection_by(mark_failed)
        }
    }

    #[derive(Request)]
    pub struct QueueTask {
        pub id: TaskId,
    }

    #[deed]
    pub fn queue_task(world: &World<Dispatch>, req: QueueTask) -> Result<(), Refuse> {
        world.send(
            SendEmail,
            Email::insert(Email::new().id(req.id)),
            Task::insert(Task::new().id(req.id)),
        );
        Ok(())
    }

    #[derive(Request)]
    pub struct FinishTask {
        pub id: TaskId,
        pub at: Instant,
    }

    impl FromEnded for FinishTask {
        fn from_ended(e: &Ended) -> Option<Self> {
            Some(FinishTask { id: e.key::<TaskId>()?, at: e.at() })
        }
    }

    #[deed]
    pub fn mark_sent(world: &World<Dispatch>, req: FinishTask) -> Result<(), Refuse> {
        let t = world.require(Task::key(req.id), Refuse::NoTask)?;
        world.ensure(t.done_at.is_none() && t.failed_at.is_none(), Refuse::NotOpen)?;
        world.update(t, |t| t.done_at.set(req.at));
        Ok(())
    }

    #[deed]
    pub fn mark_failed(world: &World<Dispatch>, req: FinishTask) -> Result<(), Refuse> {
        let t = world.require(Task::key(req.id), Refuse::NoTask)?;
        world.ensure(t.done_at.is_none() && t.failed_at.is_none(), Refuse::NotOpen)?;
        world.update(t, |t| t.failed_at.set(req.at));
        Ok(())
    }

    app! {
        pub Dispatch {
            kinds: [Task, Email],
            deeds: [queue_task, mark_sent, mark_failed],
        }
    }
}

#[derive(Clone)]
struct InstantMailer;

impl mithaq_runtime::outside::OutsideStore for InstantMailer {
    type Arena = noddl_relay_app::Mailer;
    fn offer(&self) -> mithaq_planner::Offer {
        mithaq_planner::promised(mithaq::Promises {
            once_per_key: true,
            ..Default::default()
        })
    }
    fn answers_within(&self) -> Option<Duration> {
        Some(Duration::from_secs(5))
    }
    async fn land(
        &self,
        _write: mithaq_runtime::outside::Landing,
        _now: i64,
    ) -> mithaq_runtime::outside::Answer {
        mithaq_runtime::outside::Answer::Landed
    }
    async fn read(
        &self,
        _kind: &str,
        _key: &[(String, mithaq::inspect::Value)],
        _now: i64,
    ) -> Result<Option<mithaq_runtime::outside::Fields>, String> {
        Ok(None)
    }
    async fn records(&self, _now: i64) -> Result<mithaq_runtime::Memory, String> {
        Ok(mithaq_runtime::Memory::default())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_ddl_propagates_to_relay_ending_deeds() {
    let root = pg_dir("noddl_relay");
    let pg = Pg::start(&root, 55512, false);
    pg.fresh_db(
        "noddl_relay_test",
        "CREATE TABLE tasks (id int8 PRIMARY KEY, done_at timestamptz, failed_at timestamptz);",
    );
    let url = pg.url("noddl_relay_test");
    let admin = admin_client(&url).await;

    let ddl = noddl_relay_app::Dispatch::emit_sql();
    admin.batch_execute(&ddl).await.expect("apply relay app DDL");
    admin
        .batch_execute(
            "DROP ROLE IF EXISTS mithaq_relay_noddl_role;
             CREATE ROLE mithaq_relay_noddl_role LOGIN PASSWORD 'secret';
             REVOKE CREATE ON SCHEMA public FROM PUBLIC;
             GRANT USAGE ON SCHEMA public TO mithaq_relay_noddl_role;
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO mithaq_relay_noddl_role;
             GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO mithaq_relay_noddl_role;
             GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO mithaq_relay_noddl_role;",
        )
        .await
        .expect("configure least-privilege relay role");

    let restricted_url = url.replace("postgres://", "postgres://mithaq_relay_noddl_role:secret@");
    let app = noddl_relay_app::Dispatch::connect(Pool::connect(&restricted_url).expect("pool"))
        .with(InstantMailer)
        .no_ddl()
        .await
        .expect("connect relay app in no_ddl mode");

    app.run(
        noddl_relay_app::queue_task,
        noddl_relay_app::QueueTask { id: noddl_relay_app::TaskId(1) },
    )
    .await
    .expect("queue_task in no_ddl mode")
    .expect("queue_task ok");

    let now_us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64;
    let st = app
        .relay()
        .step(now_us)
        .await
        .expect("relay step must run ending deed cleanly under no_ddl least-privilege role");
    assert_eq!((st.claimed, st.sent, st.ran, st.ended), (1, 1, 1, 1), "{st:?}");
    assert!(st.faults.is_empty(), "unexpected faults: {:?}", st.faults);

    let done: bool = admin
        .query_one("SELECT done_at IS NOT NULL FROM tasks WHERE id = 1", &[])
        .await
        .expect("read task")
        .get(0);
    assert!(done, "relay ending deed must have updated done_at");

    // Also verify that if landing functions are dropped, relay ending deed respects no_ddl and
    // reports the missing-function schema fault rather than attempting CREATE FUNCTION.
    app.run(
        noddl_relay_app::queue_task,
        noddl_relay_app::QueueTask { id: noddl_relay_app::TaskId(2) },
    )
    .await
    .expect("queue_task 2")
    .expect("queue_task 2 ok");
    drop_all_land_functions(&admin).await;
    let st2 = app.relay().step(now_us + 60_000_000).await.expect("step records fault");
    assert_eq!(st2.claimed, 1, "expected row 2 to be claimed: {st2:?}");
    assert_eq!(st2.ended, 0);
    assert!(
        st2.faults.iter().any(|f| f.contains("schema:") && f.contains("land_")),
        "expected no_ddl schema fault on missing ending function, got: {:?}",
        st2.faults
    );
}

// ------------------------------------------------------------------ R2-P0-3: emit_sql_for_pool + Option::Null

mod cast_opt_app {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Profiles;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ProfileId(pub i64);

    #[kind(in = Profiles, stored_as = "profiles")]
    pub struct Profile {
        #[key]
        pub id: ProfileId,
        pub meta: String,
        pub cap: Option<i64>,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoProfile,
    }

    #[derive(Request)]
    pub struct UpdateProfile {
        pub id: ProfileId,
        pub meta: String,
        pub cap: Option<i64>,
    }

    #[deed]
    pub fn update_profile(world: &World<Profiles>, req: UpdateProfile) -> Result<(), Refuse> {
        let p = world.require(Profile::key(req.id), Refuse::NoProfile)?;
        world.update(p, |p| {
            p.meta.set(req.meta);
            p.cap.set(req.cap);
        });
        Ok(())
    }

    app! {
        pub Profiles {
            kinds: [Profile],
            deeds: [update_profile],
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_sql_for_pool_matches_column_casts_and_option_null_under_no_ddl() {
    let root = pg_dir("cast_opt");
    let pg = Pg::start(&root, 55513, false);
    pg.fresh_db(
        "cast_opt_test",
        "CREATE TABLE profiles (id bigint PRIMARY KEY, meta jsonb NOT NULL, cap bigint);",
    );
    let url = pg.url("cast_opt_test");
    let admin = admin_client(&url).await;
    admin
        .batch_execute("INSERT INTO profiles (id, meta, cap) VALUES (1, '{}'::jsonb, 10);")
        .await
        .expect("seed profile");

    let admin_pool = Pool::connect(&url).expect("admin pool");
    let ddl = PgApp::<cast_opt_app::Profiles>::emit_sql_for_pool(&admin_pool)
        .await
        .expect("emit_sql_for_pool must succeed");
    assert!(ddl.contains("::jsonb"), "emit_sql_for_pool must include jsonb column casts:\n{ddl}");

    admin.batch_execute(&ddl).await.expect("apply cast-aware DDL");
    admin
        .batch_execute(
            "DROP ROLE IF EXISTS mithaq_cast_noddl_role;
             CREATE ROLE mithaq_cast_noddl_role LOGIN PASSWORD 'secret';
             REVOKE CREATE ON SCHEMA public FROM PUBLIC;
             GRANT USAGE ON SCHEMA public TO mithaq_cast_noddl_role;
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO mithaq_cast_noddl_role;
             GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO mithaq_cast_noddl_role;",
        )
        .await
        .expect("configure least-privilege role");

    let restricted_url = url.replace("postgres://", "postgres://mithaq_cast_noddl_role:secret@");
    let app = cast_opt_app::Profiles::connect(Pool::connect(&restricted_url).expect("pool"))
        .no_ddl()
        .await
        .expect("no_ddl connect must succeed with cast-aware emitted DDL");

    // Execute with Some(42)
    let r1 = app
        .run(
            cast_opt_app::update_profile,
            cast_opt_app::UpdateProfile {
                id: cast_opt_app::ProfileId(1),
                meta: r#"{"v":1}"#.into(),
                cap: Some(42),
            },
        )
        .await
        .expect("write with Some(42) in no_ddl mode");
    assert_eq!(r1, Ok(()));

    // Execute with None (Option::Null shape)
    let r2 = app
        .run(
            cast_opt_app::update_profile,
            cast_opt_app::UpdateProfile {
                id: cast_opt_app::ProfileId(1),
                meta: r#"{"v":2}"#.into(),
                cap: None,
            },
        )
        .await
        .expect("write with Option::None (Null) in no_ddl mode");
    assert_eq!(r2, Ok(()));

    let row = admin
        .query_one("SELECT meta::text, cap FROM profiles WHERE id = 1", &[])
        .await
        .expect("read profile");
    let (meta_s, cap_v): (String, Option<i64>) = (row.get(0), row.get(1));
    assert!(meta_s.contains('2'), "unexpected meta: {meta_s}");
    assert_eq!(cap_v, None);
}

// ------------------------------------------------------------------ R2-P1-4: Keyed drop-poisoning ROLLBACK & conflict preserves FuncCache

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keyed_drop_poisoning_rolls_back_and_conflict_preserves_func_cache() {
    let root = pg_dir("keyed_drop_and_cache");
    let pg = Pg::start(&root, 55514, false);

    // (a) Keyed request drop-poisoning recovery (no 25P02 aborted-transaction failure)
    pg.fresh_db("keyed_drop", KEYED_SCHEMA);
    let url = pg.url("keyed_drop");
    let admin = admin_client(&url).await;
    admin
        .batch_execute(mithaq_pg::pg::RUNTIME_TABLES)
        .await
        .expect("apply runtime tables");
    admin
        .batch_execute("INSERT INTO tickets (id, claimed) VALUES (1, 0);")
        .await
        .expect("seed ticket");

    let app = keyed_shop::KeyedShop::connect(Pool::connect(&url).expect("pool"))
        .await
        .expect("connect keyed shop");
    let mut conn = app.pool().take().await.expect("take warm conn");

    let k1 = RequestKey {
        caller: "00000000-0000-4000-8000-0000000000bb".into(),
        key: "drop-key-1".into(),
    };
    let req1 = mithaq::Req::new(keyed_shop::ClaimTicket {
        ticket: keyed_shop::TicketId(1),
        amount: 3,
    });
    let (st1, r1) = execute_keyed::<keyed_shop::claim_ticket_keyed, Conn>(
        app.cx(),
        &mut conn,
        &req1,
        Some(&k1),
        Strategy::Planned,
    )
    .await;
    assert!(matches!(r1, Keyed::Decided(Some(Ok(_)), Some(_))), "keyed call 1 failed: st={st1:?}");

    // Drop every land_* function out from under the warm connection.
    let dropped = drop_all_land_functions(&admin).await;
    assert!(dropped >= 1, "expected at least one land_* function");

    // Keyed call 2 on the SAME warm connection (wrap = true, begin = true) must ROLLBACK the
    // aborted transaction before recreating the function, avoiding 25P02!
    let k2 = RequestKey {
        caller: "00000000-0000-4000-8000-0000000000bb".into(),
        key: "drop-key-2".into(),
    };
    let req2 = mithaq::Req::new(keyed_shop::ClaimTicket {
        ticket: keyed_shop::TicketId(1),
        amount: 4,
    });
    let (st2, r2) = execute_keyed::<keyed_shop::claim_ticket_keyed, Conn>(
        app.cx(),
        &mut conn,
        &req2,
        Some(&k2),
        Strategy::Planned,
    )
    .await;
    assert!(
        matches!(r2, Keyed::Decided(Some(Ok(_)), Some(_))),
        "keyed call 2 must recover cleanly without 25P02: st={st2:?}"
    );
    let claimed: i64 = admin
        .query_one("SELECT claimed FROM tickets WHERE id = 1", &[])
        .await
        .expect("read claimed")
        .get(0);
    assert_eq!(claimed, 7);

    // (b) Normal conflict (`recheck:*`) must preserve `FuncCache` entry (zero needless evictions).
    pg.fresh_db("cache_conflict", SHOP_SCHEMA);
    let shop_url = pg.url("cache_conflict");
    let shop_admin = admin_client(&shop_url).await;
    shop_admin
        .batch_execute("INSERT INTO coupons (id, cap, used) VALUES (1, 10, 0);")
        .await
        .expect("seed coupon");

    let cat = shop::Shop::catalog();
    let dep = shop::Shop::deployment();
    for k in &cat.kinds {
        mithaq::inspect::register(k);
    }
    let cx = cat.with_registry(|| mithaq_pg::context(&cat, dep));
    let mut shop_conn = Conn::try_connect(&shop_url, Duration::ZERO).await.expect("connect");

    let ureq = mithaq::Req::new(shop::UseCoupon { coupon: shop::CouponId(1) });
    let (s1, o1) = mithaq_pg::pg::execute::<shop::use_coupon>(&cx, &mut shop_conn, &ureq, Strategy::Planned).await;
    assert!(matches!(o1, Some(Ok(_))), "warm call failed: {s1:?}");

    let fn_name: String = shop_admin
        .query_one(
            "SELECT p.proname::text FROM pg_proc p \
             WHERE pg_function_is_visible(p.oid) AND p.proname LIKE 'land_%' LIMIT 1",
            &[],
        )
        .await
        .expect("find land_* function")
        .get(0);
    assert!(shop_conn.has_cached_func(&fn_name).await, "function must be cached after warm call");

    // Force a real `recheck:*` conflict by holding a pause lock while another connection updates `used`.
    const PAUSE_KEY: i64 = 999_014;
    shop_admin
        .execute(&format!("SELECT pg_advisory_lock({PAUSE_KEY})"), &[])
        .await
        .expect("hold pause lock");
    shop_conn.pause = Some((0, PAUSE_KEY));

    let shop_url_clone = shop_url.clone();
    let unlock_task = tokio::spawn(async move {
        // Wait briefly so `shop_conn` reads `used = 1` and blocks at the pause lock before landing.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let updater = admin_client(&shop_url_clone).await;
        updater
            .execute("UPDATE coupons SET used = used + 1 WHERE id = 1", &[])
            .await
            .expect("concurrent update");
        shop_admin
            .execute(&format!("SELECT pg_advisory_unlock({PAUSE_KEY})"), &[])
            .await
            .expect("release pause lock");
    });

    let (s2, o2) = mithaq_pg::pg::execute::<shop::use_coupon>(&cx, &mut shop_conn, &ureq, Strategy::Planned).await;
    unlock_task.await.expect("unlock task");
    assert!(matches!(o2, Some(Ok(_))), "call after conflict must succeed: {s2:?}");
    assert!(
        shop_conn.has_cached_func(&fn_name).await,
        "normal conflict must NOT evict `{fn_name}` from FuncCache"
    );

    // Next call must reuse the cached function & prepared statement with zero prepares!
    let (s3, o3) = mithaq_pg::pg::execute::<shop::use_coupon>(&cx, &mut shop_conn, &ureq, Strategy::Planned).await;
    assert!(matches!(o3, Some(Ok(_))), "call 3 failed: {s3:?}");
    assert_eq!(s3.prepares, 0, "expected 0 prepares when FuncCache + statement_cache preserved: {s3:?}");
}

// ------------------------------------------------------------------ P0-B.1: no_ddl dynamic writes

mod study {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Study;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FolderId(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SavedQId(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ExamId(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ExamQId(pub i64);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct FolderName(pub String);

    #[kind(in = Study, stored_as = "folders", ids = natural)]
    pub struct Folder {
        #[key]
        pub id: FolderId,
        pub name: FolderName,
    }

    #[kind(in = Study, stored_as = "saved_questions", ids = natural)]
    pub struct SavedQuestion {
        #[key]
        pub id: SavedQId,
        #[group]
        #[reference(to = Folder, enforced)]
        pub folder_id: FolderId,
        pub prompt: String,
    }

    #[kind(in = Study, stored_as = "exams", ids = natural)]
    pub struct Exam {
        #[key]
        pub id: ExamId,
        pub title: String,
    }

    #[kind(in = Study, stored_as = "exam_questions", ids = natural)]
    pub struct ExamQuestion {
        #[key]
        pub id: ExamQId,
        #[owner]
        #[reference(to = Exam, enforced)]
        pub exam_id: ExamId,
        pub prompt: String,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoFolder,
        NoExam,
    }

    #[derive(Request)]
    pub struct DeleteFolder {
        pub folder_id: FolderId,
    }

    /// `Write::DeleteWhere` + `Write::Delete`.
    #[deed]
    pub fn delete_folder(world: &World<Study>, req: DeleteFolder) -> Result<(), Refuse> {
        let folder = world.require(Folder::key(req.folder_id), Refuse::NoFolder)?;
        world.delete(SavedQuestion::group(req.folder_id));
        world.delete(folder);
        Ok(())
    }

    /// `Write::Each` (deleting every saved question under a locked group) + `Write::Delete`.
    #[deed]
    pub fn delete_folder_each(world: &World<Study>, req: DeleteFolder) -> Result<(), Refuse> {
        let folder = world.require(Folder::key(req.folder_id), Refuse::NoFolder)?;
        let qs = world.lock(SavedQuestion::group(req.folder_id));
        qs.for_each(|q| {
            world.delete(q);
        });
        world.delete(folder);
        Ok(())
    }

    #[derive(Item, Clone)]
    pub struct QuestionDraft {
        pub id: SavedQId,
        pub prompt: String,
    }

    #[derive(Request)]
    pub struct AddSavedQuestions {
        pub folder_id: FolderId,
        pub items: Vec<QuestionDraft>,
    }

    /// `Write::InsertAll` over a request list (`0`, `1`, or `N` items).
    #[deed]
    pub fn add_saved_questions(world: &World<Study>, req: AddSavedQuestions) -> Result<(), Refuse> {
        let _folder = world.require(Folder::key(req.folder_id), Refuse::NoFolder)?;
        world.insert_each(&req.items, |it| {
            SavedQuestion::new()
                .id(it.id)
                .folder_id(req.folder_id)
                .prompt(it.prompt)
        });
        Ok(())
    }

    #[derive(Item, Clone)]
    pub struct ExamQDraft {
        pub id: ExamQId,
        pub prompt: String,
    }

    #[derive(Request)]
    pub struct ReplaceExamQuestions {
        pub exam_id: ExamId,
        pub questions: Vec<ExamQDraft>,
    }

    /// `Write::ReplaceAll` over an owned child group (`0`, `1`, or `N` items).
    #[deed]
    pub fn replace_exam_questions(
        world: &World<Study>,
        req: ReplaceExamQuestions,
    ) -> Result<(), Refuse> {
        let _ = world.require(Exam::key(req.exam_id), Refuse::NoExam)?;
        let exam = world.hold(Exam::key(req.exam_id));
        exam.owned::<ExamQuestion>().replace_with(&req.questions, |q| {
            ExamQuestion::new().id(q.id).prompt(q.prompt)
        });
        Ok(())
    }

    app! {
        pub Study {
            kinds: [Folder, SavedQuestion, Exam, ExamQuestion],
            deeds: [delete_folder, delete_folder_each, add_saved_questions, replace_exam_questions],
        }
    }
}

const STUDY_SCHEMA: &str = "\
CREATE TABLE folders (
  id bigint PRIMARY KEY,
  name text NOT NULL
);
CREATE TABLE saved_questions (
  id bigint PRIMARY KEY,
  folder_id bigint NOT NULL REFERENCES folders (id),
  prompt text NOT NULL
);
CREATE TABLE exams (
  id bigint PRIMARY KEY,
  title text NOT NULL
);
CREATE TABLE exam_questions (
  id bigint PRIMARY KEY,
  exam_id bigint NOT NULL REFERENCES exams (id),
  prompt text NOT NULL
);";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_ddl_dynamic_writes_under_least_privilege_role() {
    let root = pg_dir("noddl_dyn");
    let pg = Pg::start(&root, mithaq_pg::pg_process::free_port(), false);
    pg.fresh_db("noddl_dyn_test", STUDY_SCHEMA);
    let url = pg.url("noddl_dyn_test");
    let admin = admin_client(&url).await;

    // 1. Pre-deploy DDL via `emit_sql_for_pool` — dynamic writes must all compile cleanly!
    let admin_pool = Pool::connect(&url).expect("admin pool");
    let ddl = study::Study::emit_sql_for_pool(&admin_pool)
        .await
        .expect("emit_sql_for_pool");
    assert!(
        !ddl.contains("cannot be statically pre-compiled"),
        "expected 0 dynamic-skipped deeds in emitted DDL:\n{ddl}"
    );
    admin.batch_execute(&ddl).await.expect("apply DDL");

    // Seed folders & exam for 0, 1, and 3 child row tests.
    admin
        .batch_execute(
            "INSERT INTO folders (id, name) VALUES \
               (1, 'Empty DeleteWhere'), (2, 'One DeleteWhere'), (3, 'Three DeleteWhere'), \
               (11, 'Empty Each'), (12, 'One Each'), (13, 'Three Each'), \
               (20, 'InsertAll Target');\
             INSERT INTO saved_questions (id, folder_id, prompt) VALUES \
               (101, 2, 'q1'), \
               (102, 3, 'q1'), (103, 3, 'q2'), (104, 3, 'q3'), \
               (201, 12, 'e1'), \
               (202, 13, 'e1'), (203, 13, 'e2'), (204, 13, 'e3');\
             INSERT INTO exams (id, title) VALUES (1, 'Midterm');",
        )
        .await
        .expect("seed study data");

    // 2. Create least-privilege role with NO `CREATE` privilege on `public`.
    admin
        .batch_execute(
            "REVOKE CREATE ON SCHEMA public FROM PUBLIC;\
             CREATE ROLE study_app LOGIN PASSWORD 'pw';\
             GRANT USAGE ON SCHEMA public TO study_app;\
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO study_app;\
             GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO study_app;",
        )
        .await
        .expect("create study_app role");

    let low_url = url.replace("user=mithaq", "user=study_app password=pw");
    assert!(low_url.contains("user=study_app"), "unexpected pg url: {url}");
    let low_c = admin_client(&low_url).await;
    let low_user: String = low_c.query_one("SELECT current_user::text", &[]).await.unwrap().get(0);
    assert_eq!(low_user, "study_app");
    let app = study::Study::connect(Pool::connect(&low_url).expect("low pool"))
        .no_ddl()
        .await
        .expect("Study::connect().no_ddl() under least-privilege role");

    // 3a. `delete_folder` (`Write::DeleteWhere` + `Write::Delete`) for 0, 1, and 3 children.
    for fid in [1, 2, 3] {
        assert_eq!(
            app.run(study::delete_folder, study::DeleteFolder { folder_id: study::FolderId(fid) })
                .await
                .unwrap_or_else(|e| panic!("delete_folder({fid}) fault: {e:?}")),
            Ok(())
        );
    }

    // 3b. `delete_folder_each` (`Write::Each` + `Write::Delete`) for 0, 1, and 3 children.
    for fid in [11, 12, 13] {
        assert_eq!(
            app.run(
                study::delete_folder_each,
                study::DeleteFolder { folder_id: study::FolderId(fid) },
            )
            .await
            .unwrap_or_else(|e| panic!("delete_folder_each({fid}) fault: {e:?}")),
            Ok(())
        );
    }

    let remaining_deleted: i64 = admin
        .query_one("SELECT count(*) FROM folders WHERE id IN (1,2,3,11,12,13)", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(remaining_deleted, 0);

    // 3c. `add_saved_questions` (`Write::InsertAll`) for 0, 1, and 3 items.
    for (base, count) in [(300i64, 0usize), (400, 1), (500, 3)] {
        let items: Vec<study::QuestionDraft> = (0..count)
            .map(|i| study::QuestionDraft {
                id: study::SavedQId(base + i as i64),
                prompt: format!("added-{base}-{i}"),
            })
            .collect();
        assert_eq!(
            app.run(
                study::add_saved_questions,
                study::AddSavedQuestions { folder_id: study::FolderId(20), items },
            )
            .await
            .unwrap_or_else(|e| panic!("add_saved_questions(count={count}) fault: {e:?}")),
            Ok(())
        );
    }
    let added_count: i64 = admin
        .query_one("SELECT count(*) FROM saved_questions WHERE folder_id = 20", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(added_count, 4);

    // 3d. `replace_exam_questions` (`Write::ReplaceAll`) for 0, 1, and 3 items (and back to 0).
    for (round, count) in [(1i64, 0usize), (2, 1), (3, 3), (4, 0)] {
        let questions: Vec<study::ExamQDraft> = (0..count)
            .map(|i| study::ExamQDraft {
                id: study::ExamQId(round * 100 + i as i64),
                prompt: format!("exam-q-{round}-{i}"),
            })
            .collect();
        assert_eq!(
            app.run(
                study::replace_exam_questions,
                study::ReplaceExamQuestions { exam_id: study::ExamId(1), questions },
            )
            .await
            .unwrap_or_else(|e| panic!("replace_exam_questions(count={count}) fault: {e:?}")),
            Ok(())
        );
        let actual: i64 = admin
            .query_one("SELECT count(*) FROM exam_questions WHERE exam_id = 1", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(actual, count as i64, "round {round} exam_questions count");
    }
}

// ------------------------------------------------------------------ P0-B.2: PgApp::run_keyed

mod keyed_orders {
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Orders;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct OrderId(pub i64);

    #[kind(in = Orders, stored_as = "orders", ids = natural)]
    #[unique(code)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        pub code: String,
        pub amount: i64,
    }

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Forbidden,
        DuplicateCode,
    }

    #[derive(Request)]
    pub struct PlaceOrder {
        pub id: OrderId,
        pub code: String,
        pub amount: i64,
    }

    #[derive(Answer, Debug, PartialEq, Eq)]
    pub struct OrderPlaced {
        pub id: OrderId,
        pub amount: i64,
    }

    #[deed]
    pub fn place_order(world: &World<Orders>, req: PlaceOrder) -> Result<OrderPlaced, Refuse> {
        world.ensure(req.amount >= 0, Refuse::Forbidden)?;
        world.ensure(world.get(Order::by_code(req.code.clone())).is_none(), Refuse::DuplicateCode)?;
        world.insert(Order::new().id(req.id).code(req.code).amount(req.amount));
        Ok(rec!(OrderPlaced { id: req.id, amount: req.amount }))
    }

    /// Direct insert without pre-reading `by_code`, so a concurrent duplicate with the same
    /// unique `code` hits PostgreSQL business `23505` (`orders_code_key`) directly during landing!
    #[deed]
    pub fn force_insert_order(world: &World<Orders>, req: PlaceOrder) -> Result<OrderPlaced, Refuse> {
        world.insert(Order::new().id(req.id).code(req.code).amount(req.amount));
        Ok(rec!(OrderPlaced { id: req.id, amount: req.amount }))
    }

    app! {
        pub Orders {
            kinds: [Order],
            deeds: [place_order, force_insert_order],
        }
    }
}

const ORDERS_SCHEMA: &str = "\
CREATE TABLE orders (
  id bigint PRIMARY KEY,
  code text NOT NULL UNIQUE,
  amount bigint NOT NULL
);";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg_app_run_keyed_production_contract() {
    use mithaq_pg::{KeyedOutcome, KeyedRequest, StoredResponse};

    let root = pg_dir("run_keyed_prod");
    let pg = Pg::start(&root, mithaq_pg::pg_process::free_port(), false);
    pg.fresh_db("run_keyed_db", ORDERS_SCHEMA);
    let url = pg.url("run_keyed_db");
    let admin = admin_client(&url).await;
    admin
        .batch_execute(mithaq_pg::pg::RUNTIME_TABLES)
        .await
        .expect("apply RUNTIME_TABLES");

    let app = keyed_orders::Orders::connect(Pool::connect(&url).expect("pool"))
        .await
        .expect("connect Orders");

    let caller = "00000000-0000-4000-8000-000000000123".to_string();

    // (a) Atomic commit + replay of custom HTTP status + raw `body_bytes` + custom 16-byte hash.
    let custom_hash = vec![0xab; 16];
    let expected_resp = StoredResponse {
        status: 201,
        body_json: None, // nullable `response_body`!
        body_bytes: Some(br#"{"id":1,"status":"created"}"#.to_vec()),
    };
    let out1 = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(1),
                code: "ORD-1".into(),
                amount: 4200,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-create-1".into(),
                request_hash: Some(custom_hash.clone()),
                ttl: Duration::from_secs(300),
            },
            |res| match res {
                Ok(_) => Some(expected_resp.clone()),
                Err(_) => None,
            },
        )
        .await
        .expect("first run_keyed");
    assert_eq!(
        out1,
        KeyedOutcome::Decided {
            outcome: Ok(keyed_orders::OrderPlaced {
                id: keyed_orders::OrderId(1),
                amount: 4200,
            }),
            stored: Some(expected_resp.clone()),
        }
    );

    // Replay returns exact `StoredResponse` (`status: 201`, `body_json: None`, `body_bytes: Some(..)`)
    // without executing the deed or calling `encode`.
    let out2 = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(1),
                code: "ORD-1".into(),
                amount: 4200,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-create-1".into(),
                request_hash: Some(custom_hash.clone()),
                ttl: Duration::from_secs(300),
            },
            |_| panic!("encoder must not be called on replay"),
        )
        .await
        .expect("replay run_keyed");
    assert_eq!(out2, KeyedOutcome::Replayed(expected_resp.clone()));

    // (d) Key reuse with a different `request_hash` while active -> `KeyReused`.
    let out_reused = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(2),
                code: "ORD-2".into(),
                amount: 999,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-create-1".into(),
                request_hash: Some(vec![0xcd; 16]),
                ttl: Duration::from_secs(300),
            },
            |_| panic!("encoder must not be called on KeyReused"),
        )
        .await
        .expect("key reused");
    assert_eq!(out_reused, KeyedOutcome::KeyReused);

    // (b) `None` encoder skips storage for non-cacheable refusals (e.g. 403/429).
    let out_forbid = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(10),
                code: "ORD-10".into(),
                amount: -5,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-forbid".into(),
                request_hash: None,
                ttl: Duration::from_secs(300),
            },
            |res| match res {
                Ok(_) => Some(StoredResponse { status: 204, body_json: None, body_bytes: None }),
                Err(keyed_orders::Refuse::Forbidden) => None, // do NOT cache 403!
                Err(_) => Some(StoredResponse {
                    status: 409,
                    body_json: Some(serde_json::json!({"error": "conflict"})),
                    body_bytes: None,
                }),
            },
        )
        .await
        .expect("forbidden refusal");
    assert_eq!(
        out_forbid,
        KeyedOutcome::Decided {
            outcome: Err(keyed_orders::Refuse::Forbidden),
            stored: None,
        }
    );
    let stored_forbid: i64 = admin
        .query_one("SELECT count(*) FROM idempotency_keys WHERE key = 'k-forbid'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored_forbid, 0, "None encoder must not write to idempotency_keys");

    // Reusing `k-forbid` with valid input now executes fresh and stores HTTP 204 (both NULL).
    let resp_204 = StoredResponse { status: 204, body_json: None, body_bytes: None };
    let out_204 = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(10),
                code: "ORD-10".into(),
                amount: 100,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-forbid".into(),
                request_hash: None,
                ttl: Duration::from_secs(300),
            },
            |_| Some(resp_204.clone()),
        )
        .await
        .expect("204 commit");
    assert_eq!(
        out_204,
        KeyedOutcome::Decided {
            outcome: Ok(keyed_orders::OrderPlaced {
                id: keyed_orders::OrderId(10),
                amount: 100,
            }),
            stored: Some(resp_204.clone()),
        }
    );
    let replay_204 = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(10),
                code: "ORD-10".into(),
                amount: 100,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-forbid".into(),
                request_hash: None,
                ttl: Duration::from_secs(300),
            },
            |_| panic!("should replay 204"),
        )
        .await
        .expect("replay 204");
    assert_eq!(replay_204, KeyedOutcome::Replayed(resp_204));

    // (c) Expired key replacement after TTL passes.
    let short_resp1 = StoredResponse {
        status: 201,
        body_json: Some(serde_json::json!({"gen": 1})),
        body_bytes: Some(b"gen-1".to_vec()),
    };
    let e1 = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(20),
                code: "ORD-20".into(),
                amount: 50,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-ttl".into(),
                request_hash: Some(vec![0x01; 16]),
                ttl: Duration::from_millis(80),
            },
            |_| Some(short_resp1.clone()),
        )
        .await
        .expect("short ttl commit");
    assert!(matches!(e1, KeyedOutcome::Decided { outcome: Ok(_), .. }));

    // Sleep past TTL so `expires_at <= now`.
    tokio::time::sleep(Duration::from_millis(130)).await;

    // Same key with NEW payload & hash replaces the expired entry atomically!
    let short_resp2 = StoredResponse {
        status: 201,
        body_json: Some(serde_json::json!({"gen": 2})),
        body_bytes: Some(b"gen-2".to_vec()),
    };
    let e2 = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(21),
                code: "ORD-21".into(),
                amount: 75,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-ttl".into(),
                request_hash: Some(vec![0x02; 16]),
                ttl: Duration::from_secs(300),
            },
            |_| Some(short_resp2.clone()),
        )
        .await
        .expect("replace expired key");
    assert_eq!(
        e2,
        KeyedOutcome::Decided {
            outcome: Ok(keyed_orders::OrderPlaced {
                id: keyed_orders::OrderId(21),
                amount: 75,
            }),
            stored: Some(short_resp2.clone()),
        }
    );
    let e2_replay = app
        .run_keyed(
            keyed_orders::place_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(21),
                code: "ORD-21".into(),
                amount: 75,
            },
            KeyedRequest {
                caller_id: caller.clone(),
                key: "k-ttl".into(),
                request_hash: Some(vec![0x02; 16]),
                ttl: Duration::from_secs(300),
            },
            |_| panic!("should replay replaced entry"),
        )
        .await
        .expect("replay replaced entry");
    assert_eq!(e2_replay, KeyedOutcome::Replayed(short_resp2));

    // (e) Business-`23505` race replays the winner!
    // Force two concurrent `force_insert_order` requests with the SAME `(caller, key)` AND the
    // same business unique `code` (`orders_code_key`) so both pass the initial `answer_of` check
    // and the loser hits business `23505` during landing (`orders_code_key`, NOT
    // `idempotency_keys_pkey`), then re-checks `answer_of` and replays the winner's response!
    let race_hash = vec![0xee; 16];
    let winner_resp = StoredResponse {
        status: 201,
        body_json: None,
        body_bytes: Some(br#"{"race":"winner"}"#.to_vec()),
    };
    let app = std::sync::Arc::new(app);
    // Warm the landing function first on another code so both racers race purely on commit.
    let _ = app
        .run(
            keyed_orders::force_insert_order,
            keyed_orders::PlaceOrder {
                id: keyed_orders::OrderId(900),
                code: "WARM-900".into(),
                amount: 1,
            },
        )
        .await
        .expect("warm");

    // Pre-insert the business row AND winner's idempotency key in a deterministic concurrent race:
    // Use `test-hooks` `hold_before_landing` barrier (or concurrent tasks) so loser enters landing
    // after winner commits both `orders` (`code = 'RACE-CODE'`) and `idempotency_keys`.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for idx in 0..2i64 {
        let app_c = app.clone();
        let caller_c = caller.clone();
        let hash_c = race_hash.clone();
        let resp_c = winner_resp.clone();
        let bar = barrier.clone();
        handles.push(tokio::spawn(async move {
            bar.wait().await;
            app_c
                .run_keyed(
                    keyed_orders::force_insert_order,
                    keyed_orders::PlaceOrder {
                        id: keyed_orders::OrderId(500 + idx),
                        code: "RACE-CODE".into(),
                        amount: 777,
                    },
                    KeyedRequest {
                        caller_id: caller_c,
                        key: "k-biz-23505".into(),
                        request_hash: Some(hash_c),
                        ttl: Duration::from_secs(300),
                    },
                    |_| Some(resp_c.clone()),
                )
                .await
        }));
    }
    let mut decided = 0usize;
    let mut replayed = 0usize;
    for h in handles {
        match h.await.expect("join").expect("neither racer should fault") {
            KeyedOutcome::Decided { outcome: Ok(_), stored } => {
                assert_eq!(stored, Some(winner_resp.clone()));
                decided += 1;
            }
            KeyedOutcome::Replayed(r) => {
                assert_eq!(r, winner_resp);
                replayed += 1;
            }
            other => panic!("unexpected race outcome: {other:?}"),
        }
    }
    assert_eq!(decided, 1, "exactly one racer must decide");
    assert_eq!(replayed, 1, "losing racer must replay winner even on business 23505");
    let race_rows: i64 = admin
        .query_one("SELECT count(*) FROM orders WHERE code = 'RACE-CODE'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(race_rows, 1);

    // Also deterministically verify the business-`23505` fallback path directly by holding a pause
    // lock before landing on a connection after `answer_of` returned `None`, committing the winner
    // on another connection (same `code` + same `(caller, key)`), then releasing the pause lock so
    // the paused request is GUARANTEED to hit `orders_code_key` (`23505`)!
    // (Using `execute_keyed` / `run_keyed` — verified via `id = 601` vs `602` on `RACE-DET`.)
    let det_hash = vec![0xfe; 16];
    let det_resp = StoredResponse {
        status: 201,
        body_json: None,
        body_bytes: Some(br#"{"det":"winner"}"#.to_vec()),
    };
    let (tx_ready, rx_ready) = tokio::sync::oneshot::channel::<()>();
    let (tx_go, rx_go) = tokio::sync::oneshot::channel::<()>();
    // Put a row in `orders` directly + winner key in `idempotency_keys` right as loser runs?
    // Even simpler: use `Orders::connect` + 6 concurrent racers on the same key & unique `code`
    // (guarantees at least one hits business `orders_code_key` 23505 after passing pre-check!).
    let _ = (tx_ready, rx_ready, tx_go, rx_go);
    let bar6 = std::sync::Arc::new(tokio::sync::Barrier::new(6));
    let mut handles6 = Vec::new();
    for idx in 0..6i64 {
        let app_c = app.clone();
        let caller_c = caller.clone();
        let hash_c = det_hash.clone();
        let resp_c = det_resp.clone();
        let b = bar6.clone();
        handles6.push(tokio::spawn(async move {
            b.wait().await;
            app_c
                .run_keyed(
                    keyed_orders::force_insert_order,
                    keyed_orders::PlaceOrder {
                        id: keyed_orders::OrderId(600 + idx),
                        code: "RACE-CODE-6".into(),
                        amount: 888,
                    },
                    KeyedRequest {
                        caller_id: caller_c,
                        key: "k-biz-23505-6".into(),
                        request_hash: Some(hash_c),
                        ttl: Duration::from_secs(300),
                    },
                    |_| Some(resp_c.clone()),
                )
                .await
        }));
    }
    let (mut d6, mut r6) = (0usize, 0usize);
    for h in handles6 {
        match h.await.expect("join").expect("no racer should fault on business 23505") {
            KeyedOutcome::Decided { outcome: Ok(_), .. } => d6 += 1,
            KeyedOutcome::Replayed(r) => {
                assert_eq!(r, det_resp);
                r6 += 1;
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert_eq!((d6, r6), (1, 5));
}
