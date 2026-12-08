//! Live PostgreSQL 18 integration tests for Mithaq 0.2 production features:
//!
//! 1. Span-independent `land_<hash>` / `land_<hash>_t` function names under `no_ddl`.
//! 2. Nested `.filter(|x| other.any(...)).len()` over shared-locked selections (no figures-only panic).
//! 3. Auto-detected PostgreSQL array column casts (`integer[]`, `text[]`, `uuid[]`) for single-row
//!    and grouped (`unnest`) writes.
//! 4. Post-commit `#[message(in = Store, channel = "...")]` + `world.notify(..)` delivered to
//!    `mithaq_pg::Listener` under `.no_ddl()` and `.observed_by(..)` (zero `NotifyQueueLock` in `land_*`).
//! 5. Mithaq 0.2 `.as_written().fold(..).and_fold(..).into_list(..)` feeding `group.replace_with(..)`
//!    under `.no_ddl()` and concurrent writers.
//! 6. Native `mithaq::Date` (`DATE` columns), partial/singleton/expression `#[unique]` verification,
//!    and composite `#[reference(cols = (..), to = .., enforced)]` startup verification.
//!
//! Skipped with a note when `initdb` / `postgres` is not on `PATH`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mithaq::prelude::*;
use mithaq_pg::{Listener, Pool, PostgresStore};
use mithaq_runtime::observe::{Observer, Outcome};

fn next_uuid() -> uuid::Uuid {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    uuid::Uuid::from_u128(0x0000_0001_0000_4000_8000_0000_0000_0000u128 | (n as u128))
}

// ============================================================================
// Embedded PostgreSQL helper (reuses `mithaq_pg::pg_process::TempPg`)
// ============================================================================

struct PgTestDb {
    pg: mithaq_pg::pg_process::TempPg,
    url: String,
}

impl PgTestDb {
    fn start(tag: &str) -> Option<Self> {
        let pg = mithaq_pg::pg_process::TempPg::try_start(tag)?;
        let url = pg.url("postgres");
        Some(Self { pg, url })
    }

    fn url(&self) -> &str {
        let _ = &self.pg;
        &self.url
    }
}

async fn pg_client(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect test client");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn exec_sql(url: &str, sql: &str) {
    let client = pg_client(url).await;
    client.batch_execute(sql).await.expect("exec ddl");
}

// ============================================================================
// 1. Span-independent `land_<hash>` / `land_<hash>_t` names
// ============================================================================

mod span_stability_a {
    use super::*;

    #[store(keeper = postgres)]
    pub struct SpanStoreA;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ItemId(pub uuid::Uuid);

    #[kind(in = SpanStoreA, stored_as = "span_items", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct SpanItem {
        #[key]
        pub id: ItemId,
        pub qty: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
        TooLow,
    }

    #[derive(Request)]
    pub struct TakeReq {
        pub id: ItemId,
        pub n: i64,
    }

    #[deed]
    pub fn take_qty(world: &World<SpanStoreA>, req: TakeReq) -> Result<(), Refuse> {
        let it = world.require(SpanItem::key(req.id), Refuse::Missing)?;
        world.ensure(it.qty >= req.n, Refuse::TooLow)?;
        world.update(it, |x| x.qty -= req.n);
        Ok(())
    }

    app! {
        pub SpanStoreA {
            kinds: [SpanItem],
            deeds: [take_qty],
        }
    }
}

// Intentionally separated by blank lines so `take_qty` sits on different source line numbers.
//
//
//
//
//
//
//
//
//
//
//
//
//
//
//
mod span_stability_b {
    use super::*;

    #[store(keeper = postgres)]
    pub struct SpanStoreB;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ItemId(pub uuid::Uuid);

    #[kind(in = SpanStoreB, stored_as = "span_items", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct SpanItem {
        #[key]
        pub id: ItemId,
        pub qty: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
        TooLow,
    }

    #[derive(Request)]
    pub struct TakeReq {
        pub id: ItemId,
        pub n: i64,
    }

    #[deed]
    pub fn take_qty(world: &World<SpanStoreB>, req: TakeReq) -> Result<(), Refuse> {
        let it = world.require(SpanItem::key(req.id), Refuse::Missing)?;
        world.ensure(it.qty >= req.n, Refuse::TooLow)?;
        world.update(it, |x| x.qty -= req.n);
        Ok(())
    }

    app! {
        pub SpanStoreB {
            kinds: [SpanItem],
            deeds: [take_qty],
        }
    }
}

#[test]
fn span_independent_landing_hashes() {
    let fns_a = mithaq_pg::schema::compiled_landing_fns(
        &span_stability_a::SpanStoreA::catalog(),
        &span_stability_a::SpanStoreA::deployment(),
    );
    let fns_b = mithaq_pg::schema::compiled_landing_fns(
        &span_stability_b::SpanStoreB::catalog(),
        &span_stability_b::SpanStoreB::deployment(),
    );
    assert!(!fns_a.is_empty(), "expected at least one landing function");
    let names_a: Vec<&str> = fns_a.iter().map(|f| f.name.as_str()).collect();
    let names_b: Vec<&str> = fns_b.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        names_a, names_b,
        "land_<hash> and land_<hash>_t names must not depend on source line numbers"
    );
    for f in &fns_a {
        assert!(
            !f.create.contains(".rs:"),
            "landing function SQL must not embed source file:line spans: {}",
            f.create
        );
    }
}

// ============================================================================
// 2. Nested `.filter(|it| books.any(..)).len()` over shared-locked selection
// ============================================================================

mod shelf_app {
    use super::*;

    #[store(keeper = postgres)]
    pub struct ShelfStore;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ShelfId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct BookId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct EntryId(pub uuid::Uuid);

    #[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BookState {
        Active,
        Archived,
    }

    #[kind(in = ShelfStore, stored_as = "catalog_books", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct CatalogBook {
        #[key]
        pub id: BookId,
        pub state: BookState,
    }

    #[kind(in = ShelfStore, stored_as = "shelf_entries", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct ShelfEntry {
        #[key]
        pub id: EntryId,
        #[group]
        pub shelf_id: ShelfId,
        pub book_id: BookId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        BookMissing,
        BookArchived,
        ShelfFull,
    }

    #[derive(Request)]
    pub struct SaveBook {
        pub shelf: ShelfId,
        pub book: BookId,
        pub entry: EntryId,
        pub cap: i64,
    }

    #[deed]
    pub fn save_book(world: &World<ShelfStore>, req: SaveBook) -> Result<(), Refuse> {
        let b = world.require(CatalogBook::key(req.book), Refuse::BookMissing)?;
        world.ensure(b.state != BookState::Archived, Refuse::BookArchived)?;
        let entries = world.lock(ShelfEntry::group(req.shelf));
        if entries.filter(|e| e.book_id == req.book).is_empty() {
            let books = world.lock_shared(CatalogBook::all());
            let active_count = entries
                .filter(|e| books.any(|x| x.id == e.book_id && x.state != BookState::Archived))
                .len();
            world.ensure(active_count < req.cap, Refuse::ShelfFull)?;
            entries.insert(
                ShelfEntry::new()
                    .id(req.entry)
                    .shelf_id(req.shelf)
                    .book_id(req.book),
            );
        }
        Ok(())
    }

    app! {
        pub ShelfStore {
            kinds: [CatalogBook, ShelfEntry],
            deeds: [save_book],
        }
    }
}

#[tokio::test]
async fn nested_filter_over_shared_lock_fetches_rows_on_pg() {
    let Some(db) = PgTestDb::start("nested-filter") else { return };
    let pool = Pool::connect(db.url()).expect("pool");
    exec_sql(
        db.url(),
        "CREATE TABLE catalog_books (id uuid PRIMARY KEY, state text NOT NULL);
         CREATE TABLE shelf_entries (id uuid PRIMARY KEY, shelf_id uuid NOT NULL, book_id uuid NOT NULL);",
    )
    .await;

    let ddl = shelf_app::ShelfStore::emit_sql_for_pool(&pool)
        .await
        .expect("emit ddl");
    exec_sql(db.url(), &ddl).await;

    let app = shelf_app::ShelfStore::connect(pool.clone())
        .no_ddl()
        .await
        .expect("connect no_ddl");

    let shelf = shelf_app::ShelfId(next_uuid());
    let b1 = shelf_app::BookId(next_uuid());
    let b2 = shelf_app::BookId(next_uuid());
    let b3 = shelf_app::BookId(next_uuid());

    let client = pg_client(db.url()).await;
    client
        .execute(
            "INSERT INTO catalog_books (id, state) VALUES ($1::text::uuid, 'active'), ($2::text::uuid, 'archived'), ($3::text::uuid, 'active')",
            &[&b1.0.to_string(), &b2.0.to_string(), &b3.0.to_string()],
        )
        .await
        .unwrap();
    // Pre-populate 1 archived book in shelf; cap = 1 means 1 active book must still fit.
    let e_arch = next_uuid();
    client
        .execute(
            "INSERT INTO shelf_entries (id, shelf_id, book_id) VALUES ($1::text::uuid, $2::text::uuid, $3::text::uuid)",
            &[&e_arch.to_string(), &shelf.0.to_string(), &b2.0.to_string()],
        )
        .await
        .unwrap();

    // Save b1 -> active_count = 0 < 1 -> ok
    app.run(
        shelf_app::save_book,
        shelf_app::SaveBook {
            shelf,
            book: b1,
            entry: shelf_app::EntryId(next_uuid()),
            cap: 1,
        },
    )
    .await
    .expect("no fault")
    .expect("first active book fits despite archived entry");

    // Save b3 with cap = 1 -> active_count = 1 >= 1 -> ShelfFull
    let err = app
        .run(
            shelf_app::save_book,
            shelf_app::SaveBook {
                shelf,
                book: b3,
                entry: shelf_app::EntryId(next_uuid()),
                cap: 1,
            },
        )
        .await
        .expect("no fault")
        .unwrap_err();
    assert_eq!(err, shelf_app::Refuse::ShelfFull);
}

// ============================================================================
// 3. Auto-detected PG array column casts (`integer[]`, `text[]`, `uuid[]`)
// ============================================================================

mod array_app {
    use super::*;

    #[store(keeper = postgres)]
    pub struct ArrayStore;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ConfigId(pub uuid::Uuid);

    #[kind(in = ArrayStore, stored_as = "tier_configs", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct TierConfig {
        #[key]
        pub id: ConfigId,
        pub thresholds: String,
        pub labels: String,
        pub member_ids: Option<String>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
        Mismatch,
    }

    #[derive(Request)]
    pub struct CreateConfig {
        pub id: ConfigId,
        pub thresholds: String,
        pub labels: String,
        pub member_ids: Option<String>,
    }

    #[deed]
    pub fn create_config(world: &World<ArrayStore>, req: CreateConfig) -> Result<(), Refuse> {
        world.insert(
            TierConfig::new()
                .id(req.id)
                .thresholds(req.thresholds)
                .labels(req.labels)
                .member_ids(req.member_ids),
        );
        Ok(())
    }

    #[derive(Request)]
    pub struct UpdateConfig {
        pub id: ConfigId,
        pub expected_thresholds: String,
        pub new_thresholds: String,
        pub new_labels: String,
    }

    #[deed]
    pub fn update_config(world: &World<ArrayStore>, req: UpdateConfig) -> Result<(), Refuse> {
        let cfg = world.require(TierConfig::key(req.id), Refuse::Missing)?;
        world.ensure(cfg.thresholds == req.expected_thresholds, Refuse::Mismatch)?;
        world.update(cfg, |c| {
            c.thresholds.set(req.new_thresholds);
            c.labels.set(req.new_labels);
        });
        Ok(())
    }

    #[derive(Item, Clone)]
    pub struct BatchRow {
        pub id: ConfigId,
        pub thresholds: String,
        pub labels: String,
    }

    #[derive(Request)]
    pub struct BatchCreate {
        pub rows: Vec<BatchRow>,
    }

    #[deed]
    pub fn batch_create(world: &World<ArrayStore>, req: BatchCreate) -> Result<(), Refuse> {
        world.insert_each(req.rows, |r| {
            TierConfig::new()
                .id(r.id)
                .thresholds(r.thresholds)
                .labels(r.labels)
                .member_ids(None)
        });
        Ok(())
    }

    app! {
        pub ArrayStore {
            kinds: [TierConfig],
            deeds: [create_config, update_config, batch_create],
        }
    }
}

#[tokio::test]
async fn postgres_array_columns_work_end_to_end() {
    let Some(db) = PgTestDb::start("pg-arrays") else { return };
    let pool = Pool::connect(db.url()).expect("pool");
    exec_sql(
        db.url(),
        "CREATE TABLE tier_configs (
            id uuid PRIMARY KEY,
            thresholds integer[] NOT NULL,
            labels text[] NOT NULL,
            member_ids uuid[]
        );",
    )
    .await;

    let ddl = array_app::ArrayStore::emit_sql_for_pool(&pool)
        .await
        .expect("emit ddl");
    exec_sql(db.url(), &ddl).await;

    let app = array_app::ArrayStore::connect(pool.clone())
        .no_ddl()
        .await
        .expect("connect no_ddl");

    let id = array_app::ConfigId(next_uuid());
    let u1 = next_uuid();
    let u2 = next_uuid();

    // Insert with integer[], text[], uuid[]
    app.run(
        array_app::create_config,
        array_app::CreateConfig {
            id,
            thresholds: "{10,20,30}".into(),
            labels: "{bronze,silver,gold}".into(),
            member_ids: Some(format!("{{{u1},{u2}}}")),
        },
    )
    .await
    .expect("no fault")
    .expect("insert array columns");

    // Read + predicate check + update
    app.run(
        array_app::update_config,
        array_app::UpdateConfig {
            id,
            expected_thresholds: "{10,20,30}".into(),
            new_thresholds: "{5,15,25,50}".into(),
            new_labels: "{starter,pro,elite,master}".into(),
        },
    )
    .await
    .expect("no fault")
    .expect("update array columns");

    // Grouped multi-row `unnest` insert into array columns
    let b1 = array_app::ConfigId(next_uuid());
    let b2 = array_app::ConfigId(next_uuid());
    app.run(
        array_app::batch_create,
        array_app::BatchCreate {
            rows: vec![
                array_app::BatchRow {
                    id: b1,
                    thresholds: "{1,2}".into(),
                    labels: "{a,b}".into(),
                },
                array_app::BatchRow {
                    id: b2,
                    thresholds: "{3,4,5}".into(),
                    labels: "{c,d,e}".into(),
                },
            ],
        },
    )
    .await
    .expect("no fault")
    .expect("batch insert array columns");

    let client = pg_client(db.url()).await;
    let row = client
        .query_one(
            "SELECT thresholds, labels, member_ids::text FROM tier_configs WHERE id = $1::text::uuid",
            &[&id.0.to_string()],
        )
        .await
        .unwrap();
    let th: Vec<i32> = row.get(0);
    let lb: Vec<String> = row.get(1);
    let mids: Option<String> = row.get(2);
    assert_eq!(th, vec![5, 15, 25, 50]);
    assert_eq!(lb, vec!["starter", "pro", "elite", "master"]);
    assert_eq!(mids, Some(format!("{{{u1},{u2}}}")));
}

// ============================================================================
// 4. Post-commit `#[message]` bells with `Listener`, `.no_ddl()`, `.observed_by()`
// ============================================================================

mod bell_app {
    use super::*;

    #[store(keeper = postgres)]
    pub struct BellStore;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AlertId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AccountId(pub uuid::Uuid);

    // Intentionally shares the `"alerts"` name with the `AlertBell` channel to verify
    // `record_column_casts` / `verify_schema` never let the message kind shadow the real table.
    #[kind(in = BellStore, stored_as = "alerts", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct AlertRow {
        #[key]
        pub id: AlertId,
        pub recipient: AccountId,
        pub body: String,
    }

    #[message(in = BellStore, channel = "alerts")]
    pub struct AlertBell {
        pub recipient: AccountId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        EmptyBody,
    }

    #[derive(Request)]
    pub struct PostAlert {
        pub id: AlertId,
        pub recipient: AccountId,
        pub body: String,
    }

    #[deed]
    pub fn post_alert(world: &World<BellStore>, req: PostAlert) -> Result<(), Refuse> {
        world.ensure(req.body != "", Refuse::EmptyBody)?;
        world.insert(
            AlertRow::new()
                .id(req.id)
                .recipient(req.recipient)
                .body(req.body),
        );
        world.notify(AlertBell::new().recipient(req.recipient));
        Ok(())
    }

    app! {
        pub BellStore {
            kinds: [AlertRow, AlertBell],
            deeds: [post_alert],
        }
    }
}

struct NoopObserver;
impl Observer for NoopObserver {
    fn decided(&self, _o: &Outcome<'_>) {}
}

#[tokio::test]
async fn post_commit_message_bells_deliver_to_listener_under_no_ddl_and_observer() {
    let Some(db) = PgTestDb::start("pg-bells") else { return };
    let pool = Pool::connect(db.url()).expect("pool");
    exec_sql(
        db.url(),
        "CREATE TABLE alerts (id uuid PRIMARY KEY, recipient uuid NOT NULL, body text NOT NULL);",
    )
    .await;

    let ddl = bell_app::BellStore::emit_sql_for_pool(&pool)
        .await
        .expect("emit ddl");
    // Verify emitted landing function does NOT call pg_notify inside the business commit;
    // instead it returns `_bells` for post-commit `ring`.
    assert!(
        !ddl.contains("PERFORM pg_notify"),
        "land_* functions must not call pg_notify inside the business commit:\n{ddl}"
    );
    exec_sql(db.url(), &ddl).await;

    let app = bell_app::BellStore::connect(pool.clone())
        .no_ddl()
        .observed_by(NoopObserver)
        .await
        .expect("connect no_ddl + observer");

    let mut listener = Listener::connect(db.url(), &["alerts"])
        .await
        .expect("listener");

    let recipient = bell_app::AccountId(next_uuid());

    // Refused deed must NOT notify.
    let err = app
        .run(
            bell_app::post_alert,
            bell_app::PostAlert {
                id: bell_app::AlertId(next_uuid()),
                recipient,
                body: String::new(),
            },
        )
        .await
        .expect("no fault")
        .unwrap_err();
    assert_eq!(err, bell_app::Refuse::EmptyBody);
    let no_msg = tokio::time::timeout(Duration::from_millis(120), listener.recv()).await;
    assert!(no_msg.is_err(), "refused deed must not emit a notification");

    // Committed deed delivers exact payload to Listener.
    app.run(
        bell_app::post_alert,
        bell_app::PostAlert {
            id: bell_app::AlertId(next_uuid()),
            recipient,
            body: "hello".into(),
        },
    )
    .await
    .expect("no fault")
    .expect("commit alert");

    let n = tokio::time::timeout(Duration::from_secs(3), listener.recv())
        .await
        .expect("timeout waiting for bell")
        .expect("listener notification");
    assert_eq!(n.channel, "alerts");
    assert_eq!(n.payload, recipient.0.to_string());
}

// ============================================================================
// 5. v0.2 `.as_written().fold(..).and_fold(..).into_list(..)` + `replace_with`
// ============================================================================

mod calendar_app {
    use super::*;

    #[store(keeper = postgres)]
    pub struct CalendarStore;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AccountId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct GrantId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct PauseId(pub uuid::Uuid);

    #[kind(in = CalendarStore, stored_as = "accounts", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct Account {
        #[key]
        pub id: AccountId,
    }

    #[kind(in = CalendarStore, stored_as = "credit_grants", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct CreditGrant {
        #[key]
        pub id: GrantId,
        #[owner]
        #[reference(to = Account, enforced)]
        pub account_id: AccountId,
        pub seconds: i64,
        pub granted_at: Instant,
    }

    #[kind(in = CalendarStore, stored_as = "pause_events", ids = fresh)]
    #[derive(Clone, Debug)]
    pub struct PauseEvent {
        #[key]
        pub id: PauseId,
        #[owner]
        #[reference(to = Account, enforced)]
        pub account_id: AccountId,
        pub paused_at: Instant,
        pub resumed_at: Instant,
    }

    #[kind(in = CalendarStore, stored_as = "coverage_windows", ids = natural)]
    #[derive(Clone, Debug)]
    pub struct CoverageWindow {
        #[key]
        #[owner]
        #[reference(to = Account, enforced)]
        pub account_id: AccountId,
        #[key]
        pub grant_id: GrantId,
        pub starts_at: Instant,
        pub ends_at: Instant,
    }

    #[derive(Item, Clone, Debug)]
    pub struct WindowRow {
        pub grant_id: GrantId,
        pub starts_at: Instant,
        pub ends_at: Instant,
    }

    #[derive(Default)]
    struct LedgerAcc {
        grants: Vec<(GrantId, i64, Instant)>,
        pauses: Vec<(Instant, Instant)>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NonPositive,
    }

    #[derive(Request)]
    pub struct AddCredit {
        pub account: AccountId,
        pub grant: GrantId,
        pub seconds: i64,
        pub at: Instant,
    }

    #[deed]
    pub fn add_credit(world: &World<CalendarStore>, req: AddCredit) -> Result<(), Refuse> {
        world.ensure(req.seconds > 0, Refuse::NonPositive)?;
        let acct = world.hold(Account::key(req.account));
        let grants = acct.owned::<CreditGrant>();
        let pauses = acct.owned::<PauseEvent>();
        let windows = acct.owned::<CoverageWindow>();

        grants.insert(
            CreditGrant::new()
                .id(req.grant)
                .seconds(req.seconds)
                .granted_at(req.at),
        );

        let computed = grants
            .as_written()
            .fold(LedgerAcc::default(), |mut acc, g| {
                if let (Some(id), Some(secs), Some(at)) = (
                    g.field_opt(CreditGrant::id),
                    g.field_opt(CreditGrant::seconds),
                    g.field_opt(CreditGrant::granted_at),
                ) {
                    acc.grants.push((id, secs, at));
                }
                acc
            })
            .and_fold(&pauses, |mut acc, p| {
                if let (Some(s), Some(e)) = (
                    p.field_opt(PauseEvent::paused_at),
                    p.field_opt(PauseEvent::resumed_at),
                ) {
                    acc.pauses.push((s, e));
                }
                acc
            })
            .into_list("compute_windows", &[], |mut acc, _| {
                acc.grants.sort_by_key(|(id, _, at)| (at.0, id.0));
                let pause_shift: i64 = acc.pauses.iter().map(|(s, e)| (e.0 - s.0).max(0)).sum();
                let mut cursor = 0i64;
                let mut out = Vec::new();
                for (id, secs, at) in acc.grants {
                    let start = cursor.max(at.0);
                    let end = start + secs * 1_000_000 + pause_shift;
                    cursor = end;
                    out.push(WindowRow {
                        grant_id: id,
                        starts_at: Instant::from_micros(start),
                        ends_at: Instant::from_micros(end),
                    });
                }
                out
            });

        windows.replace_with(&computed, |w| {
            CoverageWindow::new()
                .grant_id(w.grant_id)
                .starts_at(w.starts_at)
                .ends_at(w.ends_at)
        });
        Ok(())
    }

    #[derive(Request)]
    pub struct RecordPause {
        pub account: AccountId,
        pub pause: PauseId,
        pub paused_at: Instant,
        pub resumed_at: Instant,
    }

    #[deed]
    pub fn record_pause(world: &World<CalendarStore>, req: RecordPause) -> Result<(), Refuse> {
        world.ensure(req.resumed_at >= req.paused_at, Refuse::NonPositive)?;
        let acct = world.hold(Account::key(req.account));
        let pauses = acct.owned::<PauseEvent>();
        pauses.insert(
            PauseEvent::new()
                .id(req.pause)
                .paused_at(req.paused_at)
                .resumed_at(req.resumed_at),
        );
        Ok(())
    }

    app! {
        pub CalendarStore {
            kinds: [Account, CreditGrant, PauseEvent, CoverageWindow],
            deeds: [add_credit, record_pause],
        }
    }
}

#[tokio::test]
async fn v2_fold_into_list_replaces_group_concurrently_under_no_ddl() {
    let Some(db) = PgTestDb::start("pg-fold-replace") else { return };
    let pool = Pool::connect(db.url()).expect("pool");
    exec_sql(
        db.url(),
        "CREATE TABLE accounts (
            id uuid PRIMARY KEY
        );
        CREATE TABLE credit_grants (
            id uuid PRIMARY KEY,
            account_id uuid NOT NULL REFERENCES accounts(id),
            seconds bigint NOT NULL,
            granted_at timestamptz NOT NULL
        );
        CREATE TABLE pause_events (
            id uuid PRIMARY KEY,
            account_id uuid NOT NULL REFERENCES accounts(id),
            paused_at timestamptz NOT NULL,
            resumed_at timestamptz NOT NULL
        );
        CREATE TABLE coverage_windows (
            account_id uuid NOT NULL REFERENCES accounts(id),
            grant_id uuid NOT NULL,
            starts_at timestamptz NOT NULL,
            ends_at timestamptz NOT NULL,
            PRIMARY KEY (account_id, grant_id)
        );",
    )
    .await;

    let ddl = calendar_app::CalendarStore::emit_sql_for_pool(&pool)
        .await
        .expect("emit ddl");
    exec_sql(db.url(), &ddl).await;

    let app = Arc::new(
        calendar_app::CalendarStore::connect(pool.clone())
            .no_ddl()
            .await
            .expect("connect no_ddl"),
    );

    let account = calendar_app::AccountId(next_uuid());
    let base = Instant::from_secs(1_750_000_000);

    // Seed the owning account and one 60-second pause event
    let client = pg_client(db.url()).await;
    client
        .execute(
            "INSERT INTO accounts (id) VALUES ($1::text::uuid)",
            &[&account.0.to_string()],
        )
        .await
        .unwrap();
    client
        .execute(
            "INSERT INTO pause_events (id, account_id, paused_at, resumed_at)
             VALUES ($1::text::uuid, $2::text::uuid, to_timestamp($3::double precision), to_timestamp($4::double precision))",
            &[
                &next_uuid().to_string(),
                &account.0.to_string(),
                &(1_750_000_000.0f64),
                &(1_750_000_060.0f64),
            ],
        )
        .await
        .unwrap();

    // Run 3 concurrent credit grants for the same account; all 3 must serialize cleanly and
    // produce 3 non-overlapping coverage windows reflecting all 3 grants + pause shift.
    let mut handles = Vec::new();
    for i in 0..3i64 {
        let app = Arc::clone(&app);
        handles.push(tokio::spawn(async move {
            app.run(
                calendar_app::add_credit,
                calendar_app::AddCredit {
                    account,
                    grant: calendar_app::GrantId(next_uuid()),
                    seconds: 100 * (i + 1),
                    at: base.add_secs(i),
                },
            )
            .await
        }));
    }
    for h in handles {
        h.await.unwrap().expect("no fault").expect("concurrent add_credit");
    }

    let rows = client
        .query(
            "SELECT (extract(epoch FROM starts_at))::bigint, (extract(epoch FROM ends_at))::bigint
             FROM coverage_windows WHERE account_id = $1::text::uuid ORDER BY starts_at",
            &[&account.0.to_string()],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 3, "expected all 3 rebuilt coverage windows");
    let first_start: i64 = rows[0].get(0);
    let last_end: i64 = rows[2].get(1);
    // Total duration = (100 + 200 + 300) + 3 * 60 pause shift = 780s from base
    assert_eq!(first_start, 1_750_000_000);
    assert_eq!(last_end, 1_750_000_000 + 780);
}

// ============================================================================
// 6. Native `mithaq::Date`, partial/singleton/expression `#[unique]`, composite `#[reference]`
// ============================================================================

mod schema_app {
    use super::*;

    #[store(keeper = postgres)]
    pub struct SchemaStore;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct RecId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OwnerId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ExpiryDate(pub Date);

    #[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
    pub enum CheckoutState {
        Open,
        Closed,
    }

    #[opaque]
    pub fn lower(s: String) -> String {
        s.to_ascii_lowercase()
    }

    #[kind(in = SchemaStore, stored_as = "promo_codes", ids = fresh)]
    #[unique(by = lower(code))]
    #[derive(Clone, Debug)]
    pub struct PromoCode {
        #[key]
        pub id: RecId,
        pub code: String,
        pub expires_on: Option<ExpiryDate>,
    }

    #[kind(in = SchemaStore, stored_as = "catalog_items", ids = fresh)]
    #[unique(when = is_featured)]
    #[derive(Clone, Debug)]
    pub struct CatalogItem {
        #[key]
        pub id: RecId,
        pub is_featured: bool,
    }

    #[kind(in = SchemaStore, stored_as = "work_orders", ids = fresh)]
    #[unique(owner_id, when = finished_at.is_none())]
    #[derive(Clone, Debug)]
    pub struct WorkOrder {
        #[key]
        pub id: RecId,
        pub owner_id: OwnerId,
        pub finished_at: Option<Instant>,
    }

    #[kind(in = SchemaStore, stored_as = "checkouts", ids = fresh)]
    #[unique(buyer_id, when = status == CheckoutState::Open && reason.is_none())]
    #[derive(Clone, Debug)]
    pub struct Checkout {
        #[key]
        pub id: RecId,
        pub buyer_id: OwnerId,
        pub status: CheckoutState,
        pub reason: Option<String>,
    }

    #[kind(in = SchemaStore, stored_as = "item_variants", ids = natural)]
    #[derive(Clone, Debug)]
    pub struct ItemVariant {
        #[key]
        pub item_id: RecId,
        #[key]
        pub variant: String,
    }

    #[kind(in = SchemaStore, stored_as = "order_lines", ids = fresh)]
    #[reference(cols = (item_id, variant), to = ItemVariant, enforced)]
    #[derive(Clone, Debug)]
    pub struct OrderLine {
        #[key]
        pub id: RecId,
        pub item_id: RecId,
        pub variant: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
        Expired,
    }

    #[derive(Request)]
    pub struct CreatePromo {
        pub id: RecId,
        pub code: String,
        pub expires_on: Option<ExpiryDate>,
    }

    #[deed]
    pub fn create_promo(world: &World<SchemaStore>, req: CreatePromo) -> Result<(), Refuse> {
        world.insert(
            PromoCode::new()
                .id(req.id)
                .code(req.code)
                .expires_on(req.expires_on),
        );
        Ok(())
    }

    #[derive(Request)]
    pub struct CheckPromo {
        pub id: RecId,
        pub today: ExpiryDate,
    }

    #[deed]
    pub fn check_promo(world: &World<SchemaStore>, req: CheckPromo) -> Result<(), Refuse> {
        let p = world.require(PromoCode::key(req.id), Refuse::NotFound)?;
        if let Some(exp) = p.expires_on {
            world.ensure(exp >= req.today, Refuse::Expired)?;
        }
        Ok(())
    }

    app! {
        pub SchemaStore {
            kinds: [PromoCode, CatalogItem, WorkOrder, Checkout, ItemVariant, OrderLine],
            deeds: [create_promo, check_promo],
        }
    }
}

#[tokio::test]
async fn date_type_unique_shapes_and_composite_fk_verify_and_run_on_pg() {
    let Some(db) = PgTestDb::start("pg-schema-date") else { return };
    let pool = Pool::connect(db.url()).expect("pool");
    exec_sql(
        db.url(),
        "CREATE TABLE promo_codes (
            id uuid PRIMARY KEY,
            code text NOT NULL,
            expires_on date
        );
        CREATE UNIQUE INDEX promo_codes_lower_code_uidx ON promo_codes (lower(code));

        CREATE TABLE catalog_items (
            id uuid PRIMARY KEY,
            is_featured boolean NOT NULL
        );
        CREATE UNIQUE INDEX catalog_items_one_featured_uidx ON catalog_items ((true)) WHERE is_featured;

        CREATE TABLE work_orders (
            id uuid PRIMARY KEY,
            owner_id uuid NOT NULL,
            finished_at timestamptz
        );
        CREATE UNIQUE INDEX work_orders_one_open_uidx ON work_orders (owner_id) WHERE finished_at IS NULL;

        CREATE TABLE checkouts (
            id uuid PRIMARY KEY,
            buyer_id uuid NOT NULL,
            status text NOT NULL,
            reason text
        );
        CREATE UNIQUE INDEX checkouts_one_open_uidx ON checkouts (buyer_id) WHERE status = 'open' AND reason IS NULL;

        CREATE TABLE item_variants (
            item_id uuid NOT NULL,
            variant text NOT NULL,
            PRIMARY KEY (item_id, variant)
        );
        CREATE TABLE order_lines (
            id uuid PRIMARY KEY,
            item_id uuid NOT NULL,
            variant text NOT NULL,
            FOREIGN KEY (item_id, variant) REFERENCES item_variants (item_id, variant)
        );",
    )
    .await;

    let ddl = schema_app::SchemaStore::emit_sql_for_pool(&pool)
        .await
        .expect("emit ddl");
    exec_sql(db.url(), &ddl).await;

    // 1. All 4 unique shapes + composite FK + Date pass `verify_schema` + `no_ddl`.
    let app = schema_app::SchemaStore::connect(pool.clone())
        .no_ddl()
        .await
        .expect("connect verifies all unique shapes and composite FK");

    // 2. Native `mithaq::Date` insert + ordered comparison (`>=`) against Postgres `DATE`.
    let promo_id = schema_app::RecId(next_uuid());
    let exp = schema_app::ExpiryDate(Date::from_ymd(2026, 12, 31));
    assert_eq!(exp.0.to_ymd(), (2026, 12, 31));
    assert_eq!(exp.0.to_string(), "2026-12-31");

    app.run(
        schema_app::create_promo,
        schema_app::CreatePromo {
            id: promo_id,
            code: "WINTER26".into(),
            expires_on: Some(exp),
        },
    )
    .await
    .expect("no fault")
    .expect("insert native Date");

    // On 2026-12-31 -> still valid
    app.run(
        schema_app::check_promo,
        schema_app::CheckPromo {
            id: promo_id,
            today: schema_app::ExpiryDate(Date::from_ymd(2026, 12, 31)),
        },
    )
    .await
    .expect("no fault")
    .expect("valid on expiry day");

    // On 2027-01-01 -> refused as Expired
    let err = app
        .run(
            schema_app::check_promo,
            schema_app::CheckPromo {
                id: promo_id,
                today: schema_app::ExpiryDate(Date::from_ymd(2027, 1, 1)),
            },
        )
        .await
        .expect("no fault")
        .unwrap_err();
    assert_eq!(err, schema_app::Refuse::Expired);

    // 3. Dropping the singleton partial unique index must fail `verify_schema`.
    exec_sql(db.url(), "DROP INDEX catalog_items_one_featured_uidx;").await;
    let err = schema_app::SchemaStore::connect(pool.clone())
        .no_ddl()
        .await
        .err()
        .expect("dropping singleton partial unique must fail startup verification");
    assert!(
        err.to_string().contains("catalog_items"),
        "expected catalog_items schema mismatch, got: {err}"
    );
    exec_sql(
        db.url(),
        "CREATE UNIQUE INDEX catalog_items_one_featured_uidx ON catalog_items ((true)) WHERE is_featured;",
    )
    .await;

    // 4. Dropping the compound partial unique index must fail `verify_schema`.
    exec_sql(db.url(), "DROP INDEX checkouts_one_open_uidx;").await;
    let err = schema_app::SchemaStore::connect(pool.clone())
        .no_ddl()
        .await
        .err()
        .expect("dropping compound partial unique must fail startup verification");
    assert!(
        err.to_string().contains("checkouts"),
        "expected checkouts schema mismatch, got: {err}"
    );
    exec_sql(
        db.url(),
        "CREATE UNIQUE INDEX checkouts_one_open_uidx ON checkouts (buyer_id) WHERE status = 'open' AND reason IS NULL;",
    )
    .await;

    // 5. Dropping the composite FK must fail `verify_schema`.
    exec_sql(
        db.url(),
        "ALTER TABLE order_lines DROP CONSTRAINT order_lines_item_id_variant_fkey;",
    )
    .await;
    let err = schema_app::SchemaStore::connect(pool.clone())
        .no_ddl()
        .await
        .err()
        .expect("dropping composite FK must fail startup verification");
    assert!(
        err.to_string().contains("order_lines"),
        "expected order_lines FK mismatch, got: {err}"
    );
}

#[test]
fn all_production_feature_apps_verify_in_lean_checker() {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let apps: Vec<(&str, mithaq::inspect::Catalog, mithaq_planner::Deployment)> = vec![
        (
            "span_stability_a",
            span_stability_a::SpanStoreA::catalog(),
            span_stability_a::SpanStoreA::deployment(),
        ),
        (
            "shelf_app",
            shelf_app::ShelfStore::catalog(),
            shelf_app::ShelfStore::deployment(),
        ),
        (
            "array_app",
            array_app::ArrayStore::catalog(),
            array_app::ArrayStore::deployment(),
        ),
        (
            "bell_app",
            bell_app::BellStore::catalog(),
            bell_app::BellStore::deployment(),
        ),
        (
            "calendar_app",
            calendar_app::CalendarStore::catalog(),
            calendar_app::CalendarStore::deployment(),
        ),
        (
            "schema_app",
            schema_app::SchemaStore::catalog(),
            schema_app::SchemaStore::deployment(),
        ),
    ];
    for (name, cat, dep) in apps {
        let exported = mithaq_cli::export(&cat, &dep)
            .unwrap_or_else(|e| panic!("{name}: export failed: {e:?}"));
        let answer = mithaq_cli::check_batch(&checker, &exported.whole)
            .unwrap_or_else(|e| panic!("{name}: mithaq-check failed: {e}"))
            .remove(0);
        let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, exported.deeds.len());
        assert!(
            by_deed.iter().all(Vec::is_empty) && rest.is_empty(),
            "{name}: Lean checker refused: by_deed={by_deed:?} rest={rest:?}\nIR:\n{}",
            exported.whole
        );
    }
}
