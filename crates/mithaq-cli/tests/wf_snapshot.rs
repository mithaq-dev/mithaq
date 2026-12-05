//! A read whose staleness a deed accepts (`world.snapshot`) over a selection, and a read-only
//! lookup by a `#[unique]` field whose kind other deeds insert and update: each checked by
//! `mithaq-check` in `whole.miq`.
//!
//! Needs `mithaq-check`; skipped, with a line saying so, where it is not built.

use std::path::{Path, PathBuf};
use std::process::Command;

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

/// A deed that locks its payer's orders and looks a gift's recipient up by a `#[unique]` handle,
/// read only, beside deeds that insert accounts, move a handle, and write a read and an unread
/// field of an account.
mod accounts {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AccountId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OrderId(pub String);

    #[kind(in = Desk, stored_as = "accounts", ids = fresh)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        #[unique]
        pub handle: Option<String>,
        pub scope: i64,
        pub bio: String,
    }

    #[kind(in = Desk, stored_as = "orders", ids = fresh)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        #[group]
        pub payer: AccountId,
        pub beneficiary: AccountId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        NotMember,
    }

    #[derive(Request)]
    pub struct PlaceOrder {
        pub payer: AccountId,
        pub order: OrderId,
        pub gift_to: Option<String>,
    }

    #[deed]
    pub fn place_order(world: &World<Desk>, req: PlaceOrder) -> Result<(), Refuse> {
        let _own = world.lock(Order::group(req.payer));
        let to = match req.gift_to {
            Some(name) => {
                let recip = world.require(Account::by_handle(name), Refuse::NoAccount)?;
                world.ensure(recip.scope == 1, Refuse::NotMember)?;
                recip.id
            }
            None => req.payer,
        };
        world.insert(Order::new().id(req.order).payer(req.payer).beneficiary(to));
        Ok(())
    }

    #[derive(Request)]
    pub struct CreateAccount {
        pub id: AccountId,
        pub handle: Option<String>,
    }

    #[deed]
    pub fn create_account(world: &World<Desk>, req: CreateAccount) -> Result<(), Refuse> {
        world.insert(Account::new().id(req.id).handle(req.handle).scope(0).bio(String::new()));
        Ok(())
    }

    #[derive(Request)]
    pub struct ChangeHandle {
        pub account: AccountId,
        pub handle: Option<String>,
    }

    #[deed]
    pub fn change_handle(world: &World<Desk>, req: ChangeHandle) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.handle.set(req.handle));
        Ok(())
    }

    #[derive(Request)]
    pub struct SetScope {
        pub account: AccountId,
        pub scope: i64,
    }

    #[deed]
    pub fn set_scope(world: &World<Desk>, req: SetScope) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.scope.set(req.scope));
        Ok(())
    }

    #[derive(Request)]
    pub struct EditBio {
        pub account: AccountId,
        pub bio: String,
    }

    #[deed]
    pub fn edit_bio(world: &World<Desk>, req: EditBio) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.bio.set(req.bio));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Account, Order],
            deeds: [place_order, create_account, change_handle, set_scope, edit_bio],
        }
    }
}

/// Snapshot selections: decisions on a selection read stale (`is_empty`, `any`, `len`, a field of
/// the record `first` picks), and a backfill that writes per record of a stale batch, beside the
/// writers of the selections' kinds.
mod sweeps {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Yard;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct CleanupId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct MemberId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ListingId(pub String);

    #[kind(in = Yard, stored_as = "cleanups", ids = fresh)]
    pub struct Cleanup {
        #[key]
        pub id: CleanupId,
        pub tag: String,
        pub rank: i64,
        pub done_at: Option<i64>,
    }

    #[kind(in = Yard, stored_as = "members", ids = fresh)]
    pub struct Member {
        #[key]
        pub id: MemberId,
        pub level: i64,
    }

    #[kind(in = Yard, stored_as = "badges", ids = natural)]
    pub struct Badge {
        #[key]
        pub member: MemberId,
        pub level: i64,
    }

    #[kind(in = Yard, stored_as = "listings", ids = fresh)]
    pub struct Listing {
        #[key]
        pub id: ListingId,
        pub tag: String,
        pub rank: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Busy,
        Owed,
        None,
    }

    #[derive(Request)]
    pub struct List {
        pub id: ListingId,
        pub tag: String,
    }

    /// Case A, `is_empty`: lists only while no cleanup is owed, as last seen.
    #[deed]
    pub fn list_when_clear(world: &World<Yard>, req: List) -> Result<(), Refuse> {
        let owed = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()), "an idempotent sweep tolerates a stale view");
        world.ensure(owed.is_empty(), Refuse::Busy)?;
        world.insert(Listing::new().id(req.id).tag(req.tag).rank(0));
        Ok(())
    }

    /// Case A, `any`: refuses a tag a cleanup is owed for, as last seen.
    #[deed]
    pub fn list_unless_owed(world: &World<Yard>, req: List) -> Result<(), Refuse> {
        let owed = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()), "an idempotent sweep tolerates a stale view");
        if owed.any(|r| r.tag == req.tag) {
            return Err(Refuse::Owed);
        }
        world.insert(Listing::new().id(req.id).tag(req.tag).rank(0));
        Ok(())
    }

    /// Case A, `len`: lists while fewer than three cleanups are owed, as last seen.
    #[deed]
    pub fn list_under_three(world: &World<Yard>, req: List) -> Result<(), Refuse> {
        let owed = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()), "an idempotent sweep tolerates a stale view");
        world.ensure(owed.len() < 3, Refuse::Busy)?;
        world.insert(Listing::new().id(req.id).tag(req.tag).rank(0));
        Ok(())
    }

    /// Case A, `first`: lists at the rank of the first owed cleanup, as last seen.
    #[deed]
    pub fn list_at_first(world: &World<Yard>, req: List) -> Result<(), Refuse> {
        let owed = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()), "an idempotent sweep tolerates a stale view");
        let top = owed.first(Cleanup::rank).ok_or(Refuse::None)?;
        world.insert(Listing::new().id(req.id).tag(req.tag).rank(top.rank));
        Ok(())
    }

    /// The same, the one record read as a snapshot: the rank is copied stale.
    #[deed]
    pub fn list_at_top(world: &World<Yard>, req: List) -> Result<(), Refuse> {
        let top = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()).order_by(Cleanup::rank).first(), "an idempotent sweep tolerates a stale view").ok_or(Refuse::None)?;
        world.insert(Listing::new().id(req.id).tag(req.tag).rank(top.rank));
        Ok(())
    }

    #[derive(Request)]
    pub struct Close {
        pub id: CleanupId,
        pub at: i64,
    }

    #[deed]
    pub fn close_cleanup(world: &World<Yard>, req: Close) -> Result<(), Refuse> {
        let c = world.require(Cleanup::key(req.id), Refuse::None)?;
        world.update(c, |c| c.done_at.set(Some(req.at)));
        Ok(())
    }

    #[derive(Request)]
    pub struct Open {
        pub id: CleanupId,
        pub tag: String,
        pub rank: i64,
    }

    #[deed]
    pub fn open_cleanup(world: &World<Yard>, req: Open) -> Result<(), Refuse> {
        world.insert(Cleanup::new().id(req.id).tag(req.tag).rank(req.rank).done_at(None));
        Ok(())
    }

    #[derive(Request)]
    pub struct Backfill {
        pub after: i64,
        pub limit: i64,
    }

    /// Case B: a badge for each member of a stale batch, idempotent.
    #[deed]
    pub fn backfill(world: &World<Yard>, req: Backfill) -> Result<(), Refuse> {
        let batch = world.snapshot(Member::filter(|a| a.level > req.after).order_by(Member::level).limit(req.limit), "a periodic backfill tolerates a stale batch");
        batch.for_each(|a| {
            world.insert_or_skip(Badge::new().member(a.id).level(1));
        });
        Ok(())
    }

    #[derive(Request)]
    pub struct SetLevel {
        pub id: MemberId,
        pub level: i64,
    }

    #[deed]
    pub fn set_level(world: &World<Yard>, req: SetLevel) -> Result<(), Refuse> {
        let a = world.require(Member::key(req.id), Refuse::None)?;
        world.update(a, |a| a.level.set(req.level));
        Ok(())
    }

    app! {
        pub Yard {
            kinds: [Cleanup, Member, Badge, Listing],
            deeds: [list_when_clear, list_unless_owed, list_under_three, list_at_first, list_at_top, close_cleanup, open_cleanup, backfill, set_level],
        }
    }
}

fn no_checker() -> bool {
    let missing = mithaq_cli::checker_path().is_none();
    if missing {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
    }
    missing
}

/// Exports `catalog` into a fresh directory of the test's own, and runs `miq check` on it with `args`.
fn check(name: &str, catalog: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment, args: &[&str]) -> (i32, String) {
    let x = catalog.with_registry(|| mithaq_cli::export(catalog, dep)).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out.iter().map(|e| &e.code).collect::<Vec<_>>());
    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_miq")).arg("check").args(args).arg(dir.to_str().unwrap()).output().expect("miq runs");
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn passes(name: &str, catalog: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment, deeds: &[&str]) -> String {
    let (code, out) = check(name, catalog, dep, &[]);
    assert!(!out.contains("M0100"), "{name}: no WellFormedness refusal:\n{out}");
    for d in deeds.iter().chain(&["whole"]) {
        assert!(out.contains(&format!("ok       {d}\n")), "{d} passes:\n{out}");
    }
    assert_eq!(code, 0, "{out}");
    out
}

/// A read-only lookup by a `#[unique]` handle under another kind's lock, beside deeds that insert
/// the kind, move the handle and write the read field: each passes in the whole design.
#[test]
fn a_read_only_unique_lookup_passes_beside_inserts_and_handle_moves() {
    if no_checker() {
        return;
    }
    passes("wf-accounts", &accounts::Desk::catalog(), &accounts::Desk::deployment(), &["place_order", "create_account", "change_handle", "set_scope", "edit_bio"]);
}

/// Each decision on a snapshot selection passes beside the selection's writers and is listed as
/// an accepted anomaly; `--deny-anomalies Cleanup` refuses them. The backfill passes too, but
/// protected (IR 1.0 has no tolerated `each`): it is listed nowhere.
#[test]
fn snapshot_selections_pass_as_accepted_anomalies() {
    if no_checker() {
        return;
    }
    let (cat, dep) = (sweeps::Yard::catalog(), sweeps::Yard::deployment());
    let deeds = ["list_when_clear", "list_unless_owed", "list_under_three", "list_at_first", "list_at_top", "close_cleanup", "open_cleanup", "backfill", "set_level"];
    let out = passes("wf-sweeps", &cat, &dep, &deeds);
    for d in &deeds[..5] {
        assert!(out.contains(&format!("  {d}: reads Cleanup (stale): \"an idempotent sweep tolerates a stale view\"")), "{d}'s snapshot is listed:\n{out}");
    }
    // the one-record snapshot copies its rank stale; the pick of a snapshot selection does not
    assert!(out.contains("  list_at_top: writes Listing.rank from Cleanup as read"), "{out}");
    assert!(!out.contains("list_at_first: writes"), "{out}");
    assert!(!out.contains("backfill:"), "the backfill tolerates nothing:\n{out}");

    let (code, denied) = check("wf-sweeps-deny", &cat, &dep, &["--deny-anomalies", "Cleanup"]);
    assert_eq!(code, 1, "{denied}");
    assert!(denied.contains("6 accepted anomalies are of a kind --deny-anomalies names (Cleanup)"), "{denied}");
    let (code, other) = check("wf-sweeps-deny-other", &cat, &dep, &["--deny-anomalies", "Member"]);
    assert_eq!(code, 0, "{other}");
}

/// The control: the same export with each snapshot's decision resting at the commit instead of
/// on its declared gap (`anomaly` made `atCommit`): the deeds that decide on the snapshot unlocked
/// are refused at that precondition (`Isolation`, lack `restsAtCommit`).
#[test]
fn snapshot_selections_without_the_gap_are_refused() {
    if no_checker() {
        return;
    }
    let (cat, dep) = (sweeps::Yard::catalog(), sweeps::Yard::deployment());
    let x = cat.with_registry(|| mithaq_cli::export(&cat, &dep)).expect("exports");
    let checker = mithaq_cli::checker_path().expect("mithaq-check");
    let answers = mithaq_cli::check_batch(&checker, &x.whole.replace(", [anomaly])", ", [atCommit])")).expect("mithaq-check answers");
    let (by_deed, _) = mithaq_cli::refusals_by_deed(&answers[0], x.deeds.len());
    for d in ["list_when_clear", "list_unless_owed", "list_under_three", "list_at_top"] {
        let i = x.deeds.iter().position(|x| x == d).unwrap_or_else(|| panic!("{d} is exported"));
        let lacks: Vec<&str> = by_deed[i].iter().filter_map(|r| r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str())).collect();
        assert!(lacks.contains(&"restsAtCommit"), "{d} is refused without its gap: {:?}", by_deed[i]);
    }
}

/// The Postgres part: `place_order` of a gift to handle `bob` is held inside its commit, its lock
/// on `bob`'s group taken. A writer that can change what the lookup found waits for it; one that
/// cannot does not.
///
/// Needs `initdb` on `PATH`; skipped with a note where it is missing.
mod on_postgres {
    use std::future::Future;
    use std::sync::Arc;
    use std::time::Duration;

    use mithaq::{Out, Req};
    use mithaq_pg::pg::{execute, Conn, Cx, Pg, Strategy};
    use mithaq_pg::PostgresStore;

    use super::accounts::*;

    const SCHEMA: &str = "
CREATE TABLE accounts (id uuid PRIMARY KEY, handle text UNIQUE, scope int8 NOT NULL, bio text NOT NULL);
CREATE TABLE orders (id uuid PRIMARY KEY, payer uuid NOT NULL, beneficiary uuid NOT NULL);";
    const KEY: i64 = 4_242_424_271;
    const WAITING: &str = "SELECT count(DISTINCT pid) FROM pg_locks WHERE NOT granted";

    fn id(n: u128) -> String {
        format!("00000000-0000-0000-0000-{n:012}")
    }

    /// `first` reads and decides, then waits after the last statement of its commit (its locks
    /// held) while `second` runs; with `blocked`, `second` must be seen waiting on a lock first.
    async fn held<A: 'static, B: 'static, FA, FB>(url: &str, blocked: bool, first: impl FnOnce(Conn) -> FA + 'static, second: impl FnOnce(Conn) -> FB + 'static) -> (A, B)
    where
        FA: Future<Output = A> + 'static,
        FB: Future<Output = B> + 'static,
    {
        let (mut a, b) = (Conn::connect(url, Duration::ZERO).await, Conn::connect(url, Duration::ZERO).await);
        let (test, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
        tokio::spawn(driver);
        test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
        a.pause = Some((usize::MAX, KEY));
        let first = tokio::task::spawn_local(first(a));
        let waiting = |n: i64| {
            let test = &test;
            async move {
                while test.query_one(WAITING, &[]).await.expect("pg_locks").get::<_, i64>(0) < n {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        };
        // T1: the first request has decided and waits inside its commit
        tokio::time::timeout(Duration::from_secs(10), waiting(1)).await.expect("the first request never reached its commit");
        // T2: the second request runs
        let second = tokio::task::spawn_local(second(b));
        if blocked {
            tokio::time::timeout(Duration::from_secs(10), waiting(2)).await.expect("the second request did not wait for the first's lock");
            assert!(!second.is_finished(), "the second request committed under the first's lock");
        } else {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !second.is_finished() {
                    tokio::time::sleep(Duration::from_millis(2)).await
                }
            })
            .await
            .expect("the second request waited, though it changes nothing the first read");
        }
        // T3: the first request commits
        test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
        (first.await.expect("the first request panicked"), second.await.expect("the second request panicked"))
    }

    macro_rules! run {
        ($d:ty, $cx:expr, $conn:expr, $req:expr) => {{
            let (_, out): (_, Option<Result<Out<()>, _>>) = execute::<$d>(&$cx, &mut $conn, &Req::new($req), Strategy::Planned).await;
            out.map(|r| r.map(|o| o.plain()))
        }};
    }

    /// One writer against the held `place_order`.
    #[derive(Clone, Copy, Debug)]
    enum Writer {
        /// account 3 is created with handle `bob` (absent before): the lookup could find it
        CreateBob,
        /// account 2 (`ann`) moves to `bob`
        MoveToBob,
        /// account 1 (`bob`) moves away
        MoveBobAway,
        /// account 1's scope, read by the lookup
        ScopeOfBob,
        /// account 1's bio, never read
        BioOfBob,
        /// account 2's scope: another handle's group
        ScopeOfAnn,
    }

    /// The sweeps run on Postgres: each snapshot selection holds the records `world.get` would read
    /// (the owed cleanups; the batch of members above `after`, in level order, `limit` of them).
    #[test]
    fn snapshot_selections_read_the_records_get_reads() {
        use super::sweeps::*;
        if std::process::Command::new("initdb").arg("--version").output().is_err() {
            eprintln!("skipped: initdb is not on PATH");
            return;
        }
        let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sweeps-pg");
        std::fs::create_dir_all(&root).unwrap();
        let pg = Pg::start(&root.canonicalize().unwrap(), 55472, false);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let cx: Arc<Cx> = Arc::new(mithaq_pg::context(&Yard::catalog(), Yard::deployment()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pg.fresh_db(
                "sweeps",
                &format!(
                    "CREATE TABLE cleanups (id uuid PRIMARY KEY, tag text NOT NULL, rank int8 NOT NULL, done_at int8);
CREATE TABLE members (id uuid PRIMARY KEY, level int8 NOT NULL);
CREATE TABLE badges (member uuid PRIMARY KEY, level int8 NOT NULL);
CREATE TABLE listings (id uuid PRIMARY KEY, tag text NOT NULL, rank int8 NOT NULL);
INSERT INTO cleanups VALUES ('{}', 'x', 5, NULL), ('{}', 'y', 2, NULL), ('{}', 'z', 1, 7);
INSERT INTO members VALUES ('{}', 1), ('{}', 2), ('{}', 3), ('{}', 4), ('{}', 5);",
                    id(1),
                    id(2),
                    id(3),
                    id(11),
                    id(12),
                    id(13),
                    id(14),
                    id(15)
                ),
            );
            let url = pg.url("sweeps");
            let count = |sql: &str| -> i64 {
                rt.block_on(async {
                    let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
                    tokio::spawn(conn);
                    db.query_one(sql, &[]).await.expect("the query").get(0)
                })
            };
            let list = |n: u128, tag: &str| List { id: ListingId(id(n)), tag: tag.into() };
            let cx = cx.clone();
            let url2 = url.clone();
            tokio::task::LocalSet::new().block_on(&rt, async move {
                let mut k = Conn::connect(&url2, Duration::ZERO).await;
                // two cleanups are owed (x and y); z is done
                assert_eq!(run!(list_when_clear, cx, k, list(20, "q")), Some(Err(Refuse::Busy)));
                assert_eq!(run!(list_unless_owed, cx, k, list(21, "x")), Some(Err(Refuse::Owed)));
                assert_eq!(run!(list_unless_owed, cx, k, list(22, "z")), Some(Ok(())));
                assert_eq!(run!(list_under_three, cx, k, list(23, "q")), Some(Ok(())));
                // the first owed by rank is y, rank 2 (z, rank 1, is done)
                assert_eq!(run!(list_at_first, cx, k, list(24, "q")), Some(Ok(())));
                assert_eq!(run!(list_at_top, cx, k, list(25, "q")), Some(Ok(())));
                // members above level 1, two of them in level order: levels 2 and 3; again, nothing new
                assert_eq!(run!(backfill, cx, k, Backfill { after: 1, limit: 2 }), Some(Ok(())));
                assert_eq!(run!(backfill, cx, k, Backfill { after: 1, limit: 2 }), Some(Ok(())));
            });
            assert_eq!(count("SELECT count(*) FROM listings"), 4);
            assert_eq!(count(&format!("SELECT rank FROM listings WHERE id = '{}'", id(24))), 2);
            assert_eq!(count(&format!("SELECT rank FROM listings WHERE id = '{}'", id(25))), 2);
            assert_eq!(count("SELECT count(*) FROM badges"), 2);
            assert_eq!(count(&format!("SELECT count(*) FROM badges WHERE member IN ('{}', '{}')", id(12), id(13))), 2);
        }));
        pg.stop();
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    #[test]
    fn the_writers_of_the_looked_up_handle_wait_for_its_lock() {
        if std::process::Command::new("initdb").arg("--version").output().is_err() {
            eprintln!("skipped: initdb is not on PATH");
            return;
        }
        let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("unique-lookup-pg");
        std::fs::create_dir_all(&root).unwrap();
        let pg = Pg::start(&root.canonicalize().unwrap(), 55471, false);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let cx: Arc<Cx> = Arc::new(mithaq_pg::context(&Desk::catalog(), Desk::deployment()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (w, blocked) in [
                (Writer::CreateBob, true),
                (Writer::MoveToBob, true),
                (Writer::MoveBobAway, true),
                (Writer::ScopeOfBob, true),
                (Writer::BioOfBob, false),
                (Writer::ScopeOfAnn, false),
            ] {
                let seed = format!("INSERT INTO accounts VALUES ('{}', 'bob', 1, ''), ('{}', 'ann', 1, '');", id(1), id(2));
                pg.fresh_db("lookup", &format!("{SCHEMA}\n{seed}"));
                let url = pg.url("lookup");
                let (c1, c2) = (cx.clone(), cx.clone());
                let place = move |mut k: Conn| async move {
                    run!(place_order, c1, k, PlaceOrder { payer: AccountId(id(9)), order: OrderId(id(50)), gift_to: Some("bob".to_string()) })
                };
                let other = move |mut k: Conn| async move {
                    let bob = || Some("bob".to_string());
                    match w {
                        Writer::CreateBob => run!(create_account, c2, k, CreateAccount { id: AccountId(id(3)), handle: bob() }),
                        Writer::MoveToBob => run!(change_handle, c2, k, ChangeHandle { account: AccountId(id(2)), handle: bob() }),
                        Writer::MoveBobAway => run!(change_handle, c2, k, ChangeHandle { account: AccountId(id(1)), handle: Some("cy".to_string()) }),
                        Writer::ScopeOfBob => run!(set_scope, c2, k, SetScope { account: AccountId(id(1)), scope: 0 }),
                        Writer::BioOfBob => run!(edit_bio, c2, k, EditBio { account: AccountId(id(1)), bio: "hi".into() }),
                        Writer::ScopeOfAnn => run!(set_scope, c2, k, SetScope { account: AccountId(id(2)), scope: 0 }),
                    }
                };
                let (a, b) = tokio::task::LocalSet::new().block_on(&rt, held(&url, blocked, place, other));
                // the order lands for the account it found; the writer after it, except a second
                // `bob`, which the handle's unique key refuses
                assert_eq!(a, Some(Ok(())), "{w:?}");
                match w {
                    Writer::CreateBob | Writer::MoveToBob => assert!(!matches!(b, Some(Ok(()))), "{w:?}: a second `bob` is refused: {b:?}"),
                    _ => assert_eq!(b, Some(Ok(())), "{w:?}"),
                }
            }
        }));
        pg.stop();
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }
}
