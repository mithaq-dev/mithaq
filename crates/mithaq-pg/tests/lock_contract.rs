//! The store's lock contract, on a live Postgres: for each lock form the landing takes, a holder is
//! paused inside its commit with its locks held, and the test reads what Postgres holds for it
//! (`pg_locks` for advisory locks, `SKIP LOCKED` probes for row locks), then runs a writer that
//! must wait (it shows in `pg_locks` as not granted) and one that must not.
//!
//! The forms, by row of the lock plan's mapping table (`UNIFIED-LOCK-PLAN-ARCH.md` §4):
//!
//! | holder | its lock | writers that must wait | rows |
//! |---|---|---|---|
//! | `hold_whole` (`Article::all()`) | `Article` exclusive | insert, set, delete, delete-where (`Article` shared) | 9 |
//! | `hold_group` (`Article::group(owner)`) | `Article\|owner` exclusive | insert of the owner, set/delete of its record (stored group), delete-where of the owner, a move into the owner | 6, 7, 11, 12, 16 |
//! | `hold_key` (`world.hold(Article::key(a))`) | `Article#row\|a` exclusive | set, delete of that article | 3, 4 |
//! | `hold_code` (a selection pinned by `code ==`) | `Article\|code` exclusive | insert of the code, set/delete of a record of it, delete-where | 6, 7, 11, 16 |
//! | `add_note` (a region owner held, the owner absent) | `Holder\|h` exclusive, no `Note` lock | another `add_note` of the holder | 24, I7 |
//! | `hold_a(a)` / `hold_pair(a, b)` (pinned optional fields) | `Pair\|a` / `Pair\|a\|b` exclusive | an insert naming them; not an insert of `(NULL, a)` / `(a, NULL)` | 6, 7, D3 |
//! | `put_pair(NULL, a)` (paused writer) | `Pair\|<none>\|a`, `Pair\|<none>` shared, not `Pair\|a` | none | 7, D3 |
//! | `hold_stock` (`world.lock_shared`) | the row `FOR SHARE` | a set of that record | 2 |
//! | `peek_stock` (`world.hold`) | `Stock#row\|id` shared | `restock` naming it (a group write, per item) | 3, 17 |
//! | a session holding `Pair\|a\|<none>` | the key itself | the same key; not `Pair\|<none>\|a`, not `Pair\|a` | D3 |
//!
//! Skipped with a note where `initdb` is not on `PATH`.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use mithaq::prelude::*;
use mithaq::{Out, Req};
use mithaq_pg::pg::{execute, Conn, Cx, Pg, Strategy};
use mithaq_pg::prelude::*;

mod desk {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ArticleId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct TotalId(pub String);

    #[kind(in = Desk, stored_as = "articles", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Article {
        #[key]
        pub id: ArticleId,
        #[group]
        pub owner: i64,
        pub code: String,
        pub quantity: i64,
    }

    #[kind(in = Desk, stored_as = "totals", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Total {
        #[key]
        pub id: TotalId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Taken,
        Gone,
    }

    #[derive(Request)]
    pub struct HoldWhole {
        pub total: TotalId,
        pub min: i64,
    }

    #[deed]
    pub fn hold_whole(world: &World<Desk>, req: HoldWhole) -> Result<(), Refuse> {
        let above = world.lock(Article::all()).filter(|s| s.quantity > req.min);
        world.insert(Total::new().id(req.total).value(above.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct HoldGroup {
        pub total: TotalId,
        pub owner: i64,
        pub min: i64,
    }

    #[deed]
    pub fn hold_group(world: &World<Desk>, req: HoldGroup) -> Result<(), Refuse> {
        let own = world.lock(Article::group(req.owner));
        let above = own.filter(|s| s.quantity > req.min);
        world.insert(Total::new().id(req.total).value(above.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct HoldKey {
        pub total: TotalId,
        pub article: ArticleId,
    }

    #[deed]
    pub fn hold_key(world: &World<Desk>, req: HoldKey) -> Result<(), Refuse> {
        let _ = world.hold(Article::key(req.article));
        let article = world.require(Article::key(req.article), Refuse::Gone)?;
        world.insert(Total::new().id(req.total).value(article.quantity));
        Ok(())
    }

    #[derive(Request)]
    pub struct HoldCode {
        pub total: TotalId,
        pub code: String,
    }

    #[deed]
    pub fn hold_code(world: &World<Desk>, req: HoldCode) -> Result<(), Refuse> {
        let found = world.get(Article::filter(|s| s.code == req.code));
        world.ensure(found.is_empty(), Refuse::Taken)?;
        world.insert(Total::new().id(req.total).value(0));
        Ok(())
    }

    #[derive(Request)]
    pub struct PutArticle {
        pub article: ArticleId,
        pub owner: i64,
        pub code: String,
        pub quantity: i64,
    }

    #[deed]
    pub fn put_article(world: &World<Desk>, req: PutArticle) -> Result<(), Refuse> {
        world.insert(Article::new().id(req.article).owner(req.owner).code(req.code).quantity(req.quantity));
        Ok(())
    }

    #[derive(Request)]
    pub struct SetArticle {
        pub article: ArticleId,
        pub quantity: i64,
    }

    #[deed]
    pub fn set_article(world: &World<Desk>, req: SetArticle) -> Result<(), Refuse> {
        let article = world.require(Article::key(req.article), Refuse::Gone)?;
        world.update(article, |a| a.quantity.set(req.quantity));
        Ok(())
    }

    #[derive(Request)]
    pub struct MoveArticle {
        pub article: ArticleId,
        pub owner: i64,
    }

    /// Moves an article to another owner: its old group and its new one.
    #[deed]
    pub fn move_article(world: &World<Desk>, req: MoveArticle) -> Result<(), Refuse> {
        let article = world.require(Article::key(req.article), Refuse::Gone)?;
        world.update(article, |a| a.owner.set(req.owner));
        Ok(())
    }

    #[derive(Request)]
    pub struct DropArticle {
        pub article: ArticleId,
    }

    #[deed]
    pub fn drop_article(world: &World<Desk>, req: DropArticle) -> Result<(), Refuse> {
        world.delete(Article::key(req.article));
        Ok(())
    }

    #[derive(Request)]
    pub struct ClearArticle {
        pub owner: i64,
        pub quantity: i64,
    }

    #[deed]
    pub fn clear_article(world: &World<Desk>, req: ClearArticle) -> Result<(), Refuse> {
        world.delete(Article::filter(|s| s.owner == req.owner && s.quantity == req.quantity));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Article, Total],
            deeds: [hold_whole, hold_group, hold_key, hold_code, put_article, set_article, move_article, drop_article, clear_article],
        }
    }

    pub const SCHEMA: &str = "
CREATE TABLE articles (id uuid PRIMARY KEY, owner int8 NOT NULL, code text NOT NULL, quantity int8 NOT NULL);
CREATE TABLE totals (id uuid PRIMARY KEY, value int8 NOT NULL);";
}

mod notes {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Shelf;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct HolderId(pub String);

    #[kind(in = Shelf, stored_as = "holders")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Holder {
        #[key]
        pub id: HolderId,
    }

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoteId(pub String);

    #[kind(in = Shelf, stored_as = "notes", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        #[owner]
        #[reference(to = Holder)]
        pub holder: HolderId,
        pub title: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Taken,
        Gone,
    }

    #[derive(Request)]
    pub struct AddNote {
        pub holder: HolderId,
        pub note: NoteId,
        pub title: String,
    }

    #[deed]
    pub fn add_note(world: &World<Shelf>, req: AddNote) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        world.ensure(notes.filter(|n| n.title == req.title).is_empty(), Refuse::Taken)?;
        notes.insert(Note::new().id(req.note).title(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteNote {
        pub holder: HolderId,
        pub note: NoteId,
    }

    #[deed]
    pub fn delete_note(world: &World<Shelf>, req: DeleteNote) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        let found = notes.get(req.note).ok_or(Refuse::Gone)?;
        world.delete(found);
        Ok(())
    }

    app! {
        pub Shelf {
            kinds: [Holder, Note],
            deeds: [add_note, delete_note],
        }
    }

    pub const SCHEMA: &str = "
CREATE TABLE holders (id uuid PRIMARY KEY);
CREATE TABLE notes (id uuid PRIMARY KEY, holder uuid NOT NULL, title text NOT NULL);";
}

/// A whole kind held shared (`world.lock_shared(Listing::all())`) and a writer of the kind.
mod listings {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Catalog;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ListingId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct TallyId(pub String);

    #[kind(in = Catalog, stored_as = "listings", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Listing {
        #[key]
        pub id: ListingId,
        pub media: i64,
    }

    #[kind(in = Catalog, stored_as = "tallies", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Tally {
        #[key]
        pub id: TallyId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        InUse,
    }

    #[derive(Request)]
    pub struct CountListings {
        pub tally: TallyId,
        pub media: i64,
    }

    /// Records a tally with the whole kind held shared, where no listing names the media.
    #[deed]
    pub fn count_listings(world: &World<Catalog>, req: CountListings) -> Result<(), Refuse> {
        let all = world.lock_shared(Listing::all());
        world.ensure(!all.any(|l| l.media == req.media), Refuse::InUse)?;
        world.insert(Tally::new().id(req.tally).value(0));
        Ok(())
    }

    #[derive(Request)]
    pub struct PutListing {
        pub listing: ListingId,
        pub media: i64,
    }

    #[deed]
    pub fn put_listing(world: &World<Catalog>, req: PutListing) -> Result<(), Refuse> {
        world.insert(Listing::new().id(req.listing).media(req.media));
        Ok(())
    }

    app! {
        pub Catalog {
            kinds: [Listing, Tally],
            deeds: [count_listings, put_listing],
        }
    }

    pub const SCHEMA: &str = "
CREATE TABLE listings (id uuid PRIMARY KEY, media int8 NOT NULL);
CREATE TABLE tallies (id uuid PRIMARY KEY, value int8 NOT NULL);";
}

const KEY: i64 = 4_242_424_301;
const WAITING: &str = "SELECT count(DISTINCT pid) FROM pg_locks WHERE NOT granted";

fn id(n: u128) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

/// What Postgres holds for the paused holder: its advisory locks (`(id, exclusive)`) and, per
/// probed row, the strongest row lock (`UPDATE`, `NO KEY UPDATE`, `SHARE`, `KEY SHARE`, `none`).
#[derive(Debug, Default)]
struct Held {
    advisory: BTreeSet<(i64, bool)>,
    rows: Vec<(String, &'static str)>,
    /// What the blocked writer waits on: `(locktype, mode, advisory id)`.
    waits: Vec<(String, String, Option<i64>)>,
}

/// The advisory id the store names a lock by: `hashtext(concat_ws('|', label, parts..))`.
async fn lock_id(db: &tokio_postgres::Client, parts: &[&str]) -> i64 {
    let ps: Vec<String> = parts.iter().map(|p| format!("'{}'", p.replace('\'', "''"))).collect();
    db.query_one(&format!("SELECT hashtext(concat_ws('|', {}))::int8", ps.join(", ")), &[]).await.expect("hashtext").get(0)
}

/// The strongest row lock another transaction holds on `table`'s record `id`, by which `SKIP
/// LOCKED` probe skips it.
async fn row_mode(db: &tokio_postgres::Client, table: &str, key: &str) -> &'static str {
    for (probe, held) in [("KEY SHARE", "UPDATE"), ("SHARE", "NO KEY UPDATE"), ("NO KEY UPDATE", "SHARE"), ("UPDATE", "KEY SHARE")] {
        db.batch_execute("BEGIN").await.unwrap();
        let n = db.query(&format!("SELECT 1 FROM {table} WHERE id::text = '{key}' FOR {probe} SKIP LOCKED"), &[]).await.expect("probe").len();
        db.batch_execute("ROLLBACK").await.unwrap();
        if n == 0 {
            return held;
        }
    }
    "none"
}

/// `holder` runs and pauses inside its commit after its last statement, its locks held; the test
/// reads what it holds (`rows`: the records to probe), then runs `writer`, which must wait for the
/// holder (`blocked`) or finish while it is held. Answers what the holder held.
async fn contract<FA, FB>(url: &str, rows: &[(&str, String)], blocked: bool, holder: impl FnOnce(Conn) -> FA + 'static, writer: impl FnOnce(Conn) -> FB + 'static) -> Held
where
    FA: Future<Output = ()> + 'static,
    FB: Future<Output = ()> + 'static,
{
    let (mut a, b) = (Conn::connect(url, Duration::ZERO).await, Conn::connect(url, Duration::ZERO).await);
    let (test, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(driver);
    let (probe, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(driver);
    test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
    a.pause = Some((usize::MAX, KEY));
    let first = tokio::task::spawn_local(holder(a));
    let waiting = |n: i64| {
        let test = &test;
        async move {
            while test.query_one(WAITING, &[]).await.expect("pg_locks").get::<_, i64>(0) < n {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    };
    // T1: the holder has taken its locks and waits on the test's key
    tokio::time::timeout(Duration::from_secs(10), waiting(1)).await.expect("the holder never reached its commit");
    let pid: i32 = test.query_one("SELECT pid FROM pg_locks WHERE NOT granted LIMIT 1", &[]).await.expect("the holder's pid").get(0);
    let mut held = Held::default();
    for r in test
        .query("SELECT (classid::int8 << 32) | objid::int8, mode = 'ExclusiveLock' FROM pg_locks WHERE pid = $1 AND granted AND locktype = 'advisory' AND objsubid = 1", &[&pid])
        .await
        .expect("pg_locks")
    {
        held.advisory.insert((r.get(0), r.get(1)));
    }
    for (table, key) in rows {
        held.rows.push((format!("{table} {key}"), row_mode(&probe, table, key).await));
    }
    // T2: the writer runs
    let second = tokio::task::spawn_local(writer(b));
    if blocked {
        tokio::time::timeout(Duration::from_secs(10), waiting(2)).await.expect("the writer did not wait for the holder's lock");
        assert!(!second.is_finished(), "the writer committed under the holder's lock");
        for r in test
            .query("SELECT locktype, mode, CASE WHEN locktype = 'advisory' THEN (classid::int8 << 32) | objid::int8 END FROM pg_locks WHERE NOT granted AND pid <> $1", &[&pid])
            .await
            .expect("pg_locks")
        {
            held.waits.push((r.get(0), r.get(1), r.get(2)));
        }
    } else {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !second.is_finished() {
                tokio::time::sleep(Duration::from_millis(2)).await
            }
        })
        .await
        .expect("the writer waited for a holder it does not conflict with");
    }
    // T3: the holder commits
    test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
    first.await.expect("the holder panicked");
    second.await.expect("the writer panicked");
    held
}

macro_rules! run {
    ($d:ty, $cx:expr, $conn:expr, $req:expr) => {{
        let (stats, out): (_, Option<Result<Out<()>, _>>) = execute::<$d>(&$cx, &mut $conn, &Req::new($req), Strategy::Planned).await;
        let _ = out.unwrap_or_else(|| panic!("{}: a fault, not an answer: {:?}", stringify!($d), stats.fault));
    }};
}

#[test]
fn every_lock_form_is_taken_and_waited_for_on_postgres() {
    use desk::*;
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lock-contract-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55491, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let cx: Arc<Cx> = Arc::new(mithaq_pg::context(&Desk::catalog(), Desk::deployment()));
    // article 1: owner 7, code "a", quantity 5; article 2: owner 8, code "b", quantity 5
    let seed = format!("INSERT INTO articles VALUES ('{}', 7, 'a', 5), ('{}', 8, 'b', 5);", id(1), id(2));
    let a = |n: u128| ArticleId(id(n));
    let t = |n: u128| TotalId(id(100 + n));

    type Run = Box<dyn FnOnce(Arc<Cx>, Conn) -> std::pin::Pin<Box<dyn Future<Output = ()>>>>;
    macro_rules! req {
        ($d:ident, $r:expr) => {{
            let r = $r;
            Box::new(move |c: Arc<Cx>, mut k: Conn| Box::pin(async move { run!($d, c, k, r) }) as std::pin::Pin<Box<dyn Future<Output = ()>>>) as Run
        }};
    }
    let holders: Vec<(&str, Box<dyn Fn() -> Run>)> = vec![
        ("hold_whole", Box::new(move || req!(hold_whole, HoldWhole { total: t(1), min: 0 }))),
        ("hold_group", Box::new(move || req!(hold_group, HoldGroup { total: t(2), owner: 7, min: 0 }))),
        ("hold_key", Box::new(move || req!(hold_key, HoldKey { total: t(3), article: a(1) }))),
        ("hold_code", Box::new(move || req!(hold_code, HoldCode { total: t(4), code: "c".into() }))),
    ];
    // each writer twice: on what the holders hold (owner 7, article 1, code "c"), and on what none
    // of them but `hold_whole` holds (owner 8, article 2, code "b")
    let writers: Vec<(&str, Box<dyn Fn(bool) -> Run>)> = vec![
        ("put_article", Box::new(move |on: bool| req!(put_article, PutArticle { article: a(if on { 3 } else { 4 }), owner: if on { 7 } else { 8 }, code: if on { "c".into() } else { "b".into() }, quantity: 9 }))),
        ("set_article", Box::new(move |on: bool| req!(set_article, SetArticle { article: a(if on { 1 } else { 2 }), quantity: 9 }))),
        ("move_article", Box::new(move |on: bool| req!(move_article, MoveArticle { article: a(2), owner: if on { 7 } else { 9 } }))),
        ("drop_article", Box::new(move |on: bool| req!(drop_article, DropArticle { article: a(if on { 1 } else { 2 }) }))),
        ("clear_article", Box::new(move |on: bool| req!(clear_article, ClearArticle { owner: if on { 7 } else { 8 }, quantity: 5 }))),
    ];
    let mut report = Vec::new();
    for (h, hold) in &holders {
        for (w, write) in &writers {
            for on in [true, false] {
                pg.fresh_db("contract", &format!("{}\n{seed}", desk::SCHEMA));
                let url = pg.url("contract");
                let (c1, c2) = (cx.clone(), cx.clone());
                let (hr, wr) = (hold(), write(on));
                let want = expected_wait(h, w, on);
                let blocked = want.is_some();
                let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    tokio::task::LocalSet::new().block_on(&rt, contract(&url, &[("articles", id(1)), ("articles", id(2))], blocked, move |k| hr(c1, k), move |k| wr(c2, k)))
                }));
                let held = match got {
                    Ok(h) => h,
                    Err(e) => {
                        let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                        report.push(format!("FAIL {h} x {w} ({}): {msg}", if on { "same" } else { "other" }));
                        continue;
                    }
                };
                // the holder's advisory locks, named
                let named = rt.block_on(async {
                    let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
                    tokio::spawn(conn);
                    let mut out = Vec::new();
                    for (parts, ex) in names(h) {
                        let k = lock_id(&db, &parts).await;
                        out.push((parts.join("|"), ex, held.advisory.contains(&(k, ex))));
                    }
                    out
                });
                for (name, ex, has) in &named {
                    if !has {
                        report.push(format!("FAIL {h}: does not hold {name} ({})", if *ex { "exclusive" } else { "shared" }));
                    }
                }
                let waits = rt.block_on(async {
                    let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
                    tokio::spawn(conn);
                    let mut out = Vec::new();
                    for (ty, mode, k) in &held.waits {
                        let mut name = String::new();
                        for cand in candidates(h) {
                            if Some(lock_id(&db, &cand).await) == *k {
                                name = cand.join("|");
                            }
                        }
                        out.push(format!("{ty} {mode} {name}"));
                    }
                    out
                });
                let side = if on { "same" } else { "other" };
                if waits != want.iter().map(|x| x.to_string()).collect::<Vec<_>>() {
                    report.push(format!("FAIL {h} x {w} ({side}): the writer waits on {waits:?}, expected {want:?}"));
                }
                for (row, mode) in &held.rows {
                    let want = row_lock(h, row);
                    if *mode != want {
                        report.push(format!("FAIL {h}: {row} held {mode}, expected {want}"));
                    }
                }
            }
        }
    }
    for r in &report {
        eprintln!("{r}");
    }
    pg.stop();
    assert!(report.is_empty(), "{} contract rows failed", report.len());
}

/// The lock names a holder or a writer of `desk` may take, to read `pg_locks` back by.
fn candidates(_h: &str) -> Vec<Vec<&'static str>> {
    let (a1, a2) = (Box::leak(id(1).into_boxed_str()) as &str, Box::leak(id(2).into_boxed_str()) as &str);
    vec![vec!["Article"], vec!["Article", "7"], vec!["Article", "8"], vec!["Article", "9"], vec!["Article", "a"], vec!["Article", "b"], vec!["Article", "c"], vec!["Article#row", a1], vec!["Article#row", a2], vec!["Article", a1], vec!["Article", a2]]
}

/// The lock writer `w` must wait on while holder `h` holds its own (`on`: the writer writes what
/// the holder holds), as `pg_locks` shows it; `None`: the writer must not wait.
fn expected_wait(h: &str, w: &str, on: bool) -> Option<&'static str> {
    const ROW1: &str = "advisory ExclusiveLock Article#row|00000000-0000-0000-0000-000000000001";
    match (h, w, on) {
        // row 9: the whole kind; every writer takes `Article` shared, on any record
        ("hold_whole", _, _) => Some("advisory ShareLock Article"),
        // rows 7 (insert: its new values), 11 (set, delete: the stored group), 12 (a move: the new
        // group), 16 / pinned values (a delete-where of the owner): `Article|7` shared
        ("hold_group", _, true) => Some("advisory ShareLock Article|7"),
        // row 4 (a set or delete by key of a held kind) and row 14 (a delete-where: per selected
        // record): `Article#row|<key>` exclusive
        ("hold_key", "set_article" | "drop_article" | "clear_article", true) => Some(ROW1),
        // row 7: an insert of the held code takes the code's group shared
        ("hold_code", "put_article", true) => Some("advisory ShareLock Article|c"),
        // the rest write nothing the holder holds: an insert of another key, a move of another
        // record, and any write of an article whose code is not "c" (no stored article has it)
        _ => None,
    }
}

/// The advisory locks holder `h` must hold, by name parts, and whether exclusively.
fn names(h: &str) -> Vec<(Vec<&'static str>, bool)> {
    match h {
        // row 9
        "hold_whole" => vec![(vec!["Article"], true)],
        // row 6, and `Article` shared beside it (a whole-kind holder's writers' intent, I3)
        "hold_group" => vec![(vec!["Article", "7"], true), (vec!["Article"], false)],
        // row 3: the read record held shared, and `Article` shared beside it (`WholeShared`)
        "hold_key" => vec![(vec!["Article#row", Box::leak(id(1).into_boxed_str())], false), (vec!["Article"], false)],
        // row 6: the selection pinned by `code ==`, exclusive
        "hold_code" => vec![(vec!["Article", "c"], true), (vec!["Article"], false)],
        _ => vec![],
    }
}

/// The row lock holder `h` must hold on a probed row: row 1, the held record locked `FOR UPDATE`.
fn row_lock(h: &str, row: &str) -> &'static str {
    match (h, row.ends_with(&id(1))) {
        ("hold_key", true) => "UPDATE",
        _ => "none",
    }
}

/// Rows 24 and I7: `add_note` holds holder `h1`'s key exclusively while `h1` is absent, and takes
/// no lock of `Note` (the region keeps it). A second `add_note` of `h1` waits on that key; one of
/// `h2` does not wait.
#[test]
fn a_region_owner_key_is_held_while_absent_on_postgres() {
    use notes::*;
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lock-contract-region-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55492, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let cx: Arc<Cx> = Arc::new(mithaq_pg::context(&Shelf::catalog(), Shelf::deployment()));
    // holders 901 (`h1`) and 902 (`h2`); neither is stored
    let add = |h: u128, n: u128, title: &str| AddNote { holder: HolderId(id(h)), note: NoteId(id(n)), title: title.into() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (other, blocked) in [(901, true), (902, false)] {
            pg.fresh_db("region", notes::SCHEMA);
            let url = pg.url("region");
            let (c1, c2) = (cx.clone(), cx.clone());
            let (first, second) = (add(901, 1, "x"), add(other, 2, "x"));
            let held = tokio::task::LocalSet::new().block_on(
                &rt,
                contract(&url, &[], blocked, move |mut k| async move { run!(add_note, c1, k, first) }, move |mut k| async move { run!(add_note, c2, k, second) }),
            );
            rt.block_on(async {
                let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
                tokio::spawn(conn);
                let h1 = id(901);
                let owner = lock_id(&db, &["Holder", &h1]).await;
                assert!(held.advisory.contains(&(owner, true)), "add_note holds Holder|h1 exclusively: {:?}", held.advisory);
                for name in [vec!["Note"], vec!["Note", &h1, "x"], vec!["Note", "x"], vec!["Note#row", &id(1)]] {
                    let k = lock_id(&db, &name).await;
                    assert!(!held.advisory.iter().any(|(x, _)| *x == k), "the region keeps Note: no {} lock", name.join("|"));
                }
                if blocked {
                    assert_eq!(held.waits, vec![("advisory".to_string(), "ExclusiveLock".to_string(), Some(owner))], "the second add_note waits on Holder|h1");
                }
            });
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

mod lot {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Lot;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct PairId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct TallyId(pub String);

    /// A record named by two fields, each of which may be absent.
    #[kind(in = Lot, stored_as = "pairs", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Pair {
        #[key]
        pub id: PairId,
        pub a: Option<String>,
        pub b: Option<String>,
    }

    #[kind(in = Lot, stored_as = "stocks")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Stock {
        #[key]
        pub id: i64,
        pub count: i64,
    }

    #[kind(in = Lot, stored_as = "tallies", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Tally {
        #[key]
        pub id: TallyId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct HoldPair {
        pub tally: TallyId,
        pub a: String,
        pub b: String,
    }

    /// Counts the pairs of `(a, b)`: the selection's key `Pair|a|b`, exclusive.
    #[deed]
    pub fn hold_pair(world: &World<Lot>, req: HoldPair) -> Result<(), Refuse> {
        let found = world.get(Pair::filter(|p| p.a == Some(req.a) && p.b == Some(req.b)));
        world.insert(Tally::new().id(req.tally).value(found.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct HoldA {
        pub tally: TallyId,
        pub a: String,
    }

    /// Counts the pairs of `a`, whatever their `b`: the key `Pair|a`, exclusive.
    #[deed]
    pub fn hold_a(world: &World<Lot>, req: HoldA) -> Result<(), Refuse> {
        let found = world.get(Pair::filter(|p| p.a == Some(req.a)));
        world.insert(Tally::new().id(req.tally).value(found.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct PutPair {
        pub pair: PairId,
        pub a: Option<String>,
        pub b: Option<String>,
    }

    #[deed]
    pub fn put_pair(world: &World<Lot>, req: PutPair) -> Result<(), Refuse> {
        world.insert(Pair::new().id(req.pair).a(req.a).b(req.b));
        Ok(())
    }

    #[derive(Request)]
    pub struct HoldStock {
        pub tally: TallyId,
        pub stock: i64,
    }

    /// An explicit shared lock of a record (`world.lock_shared`): its row `FOR SHARE`.
    #[deed]
    pub fn hold_stock(world: &World<Lot>, req: HoldStock) -> Result<(), Refuse> {
        let _ = world.lock_shared(Stock::key(req.stock));
        let s = world.expect(Stock::by_key(req.stock), "a stock locked is present");
        world.insert(Tally::new().id(req.tally).value(s.count));
        Ok(())
    }

    #[derive(Request)]
    pub struct PeekStock {
        pub tally: TallyId,
        pub stock: i64,
    }

    /// A record read by its key and held (`world.hold`): `Stock#row|id`, shared.
    #[deed]
    pub fn peek_stock(world: &World<Lot>, req: PeekStock) -> Result<(), Refuse> {
        let _ = world.hold(Stock::key(req.stock));
        let s = world.require(Stock::key(req.stock), Refuse::Gone)?;
        world.insert(Tally::new().id(req.tally).value(s.count));
        Ok(())
    }

    #[derive(Request)]
    pub struct SetStock {
        pub stock: i64,
        pub count: i64,
    }

    #[deed]
    pub fn set_stock(world: &World<Lot>, req: SetStock) -> Result<(), Refuse> {
        world.update(Stock::key(req.stock), |s| s.count.set(req.count));
        Ok(())
    }

    #[derive(Item, Clone)]
    pub struct Line {
        pub stock: i64,
        pub count: i64,
    }

    #[derive(Request)]
    pub struct Restock {
        pub lines: Vec<Line>,
    }

    /// One update per line: a group write, each record's `Stock#row` exclusive (per item).
    #[deed]
    pub fn restock(world: &World<Lot>, req: Restock) -> Result<(), Refuse> {
        for l in req.lines.iter() {
            world.update(Stock::key(l.stock), |s| s.count += l.count);
        }
        Ok(())
    }

    app! {
        pub Lot {
            kinds: [Pair, Stock, Tally],
            deeds: [hold_pair, hold_a, put_pair, hold_stock, peek_stock, set_stock, restock],
        }
    }

    pub const SCHEMA: &str = "
CREATE TABLE pairs (id uuid PRIMARY KEY, a text, b text);
CREATE TABLE stocks (id int8 PRIMARY KEY, count int8 NOT NULL);
CREATE TABLE tallies (id uuid PRIMARY KEY, value int8 NOT NULL);
INSERT INTO stocks VALUES (1, 5), (2, 5);";
}

/// The id of an advisory key over parts that may be absent, as the store names it (D3:
/// `coalesce(part, '\N')`, so an absent part is a part of its own).
async fn marked_id(db: &tokio_postgres::Client, label: &str, parts: &[Option<&str>]) -> i64 {
    let ps: Vec<String> = parts.iter().map(|p| format!("coalesce({}, '\\N')", p.map(|x| format!("'{x}'")).unwrap_or_else(|| "NULL::text".into()))).collect();
    let text = if ps.is_empty() { format!("'{label}'") } else { format!("concat_ws('|', '{label}', {})", ps.join(", ")) };
    db.query_one(&format!("SELECT hashtext({text})::int8"), &[]).await.expect("hashtext").get(0)
}

/// Lock rows of the mapping table not covered above, each on a live Postgres:
/// - D3, keys over optional fields (rows 6, 7). A reader's key is pinned to values (`p.a ==
///   Some(x)`): `hold_a("a")` holds `Pair|a`, `hold_pair("a", "b")` holds `Pair|a|b`, exclusive. A
///   writer's key names what it inserts, `NULL` included: `put_pair(NULL, "a")` holds `Pair|<none>|a`
///   and `Pair|<none>`, shared, and not `Pair|a` (before D3, `concat_ws` dropped the `NULL`, so it
///   held `Pair|a` and waited on `hold_a("a")`, whose answer it cannot change). `put_pair("a",
///   NULL)` does wait on `hold_a("a")` (its `a` is `"a"`), and not on `hold_pair("a", "b")`.
/// - row 2, an explicit shared lock (`world.lock_shared`): the row `FOR SHARE`; a set of that
///   record waits, a set of another does not.
/// - row 17, per item: `restock` updates each line's stock (a group write) and takes each
///   record's `Stock#row` exclusively in the sorted pass; it waits on the stock `peek_stock` holds
///   (row 3), and not where its lines name other stocks.
#[test]
fn nullable_keys_shared_rows_and_per_item_locks_on_postgres() {
    use lot::*;
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lock-contract-lot-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55493, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let cx: Arc<Cx> = Arc::new(mithaq_pg::context(&Lot::catalog(), Lot::deployment()));
    let s = |x: &str| Some(x.to_string());
    let t = |n: u128| TallyId(id(200 + n));
    type Run = Box<dyn FnOnce(Arc<Cx>, Conn) -> std::pin::Pin<Box<dyn Future<Output = ()>>>>;
    macro_rules! req {
        ($d:ident, $r:expr) => {{
            let r = $r;
            Box::new(move |c: Arc<Cx>, mut k: Conn| Box::pin(async move { run!($d, c, k, r) }) as std::pin::Pin<Box<dyn Future<Output = ()>>>) as Run
        }};
    }
    // (case, holder, writer, the writer waits, the advisory key the holder holds (label, parts,
    // exclusive), the row it holds)
    type Key = Option<(&'static str, Vec<Option<&'static str>>, bool)>;
    let cases: Vec<(&str, Run, Run, bool, Vec<Key>, Option<(&str, &str)>)> = vec![
        ("(a) x insert (NULL, a)", req!(hold_a, HoldA { tally: t(1), a: "a".into() }), req!(put_pair, PutPair { pair: PairId(id(301)), a: None, b: s("a") }), false, vec![Some(("Pair", vec![Some("a")], true))], None),
        ("(a) x insert (a, NULL)", req!(hold_a, HoldA { tally: t(1), a: "a".into() }), req!(put_pair, PutPair { pair: PairId(id(302)), a: s("a"), b: None }), true, vec![Some(("Pair", vec![Some("a")], true))], None),
        ("(a, b) x insert (a, b)", req!(hold_pair, HoldPair { tally: t(1), a: "a".into(), b: "b".into() }), req!(put_pair, PutPair { pair: PairId(id(303)), a: s("a"), b: s("b") }), true, vec![Some(("Pair", vec![Some("a"), Some("b")], true))], None),
        ("(a, b) x insert (a, NULL)", req!(hold_pair, HoldPair { tally: t(1), a: "a".into(), b: "b".into() }), req!(put_pair, PutPair { pair: PairId(id(304)), a: s("a"), b: None }), false, vec![Some(("Pair", vec![Some("a"), Some("b")], true))], None),
        // the writer's own keys, read while it is paused: its NULL is a part of its own
        ("insert (NULL, a) x (a)", req!(put_pair, PutPair { pair: PairId(id(305)), a: None, b: s("a") }), req!(hold_a, HoldA { tally: t(2), a: "a".into() }), false, vec![Some(("Pair", vec![None, Some("a")], false)), Some(("Pair", vec![None], false))], None),
        ("lock_shared(1) x set 1", req!(hold_stock, HoldStock { tally: t(1), stock: 1 }), req!(set_stock, SetStock { stock: 1, count: 9 }), true, vec![], Some(("stocks", "1"))),
        ("lock_shared(1) x set 2", req!(hold_stock, HoldStock { tally: t(1), stock: 1 }), req!(set_stock, SetStock { stock: 2, count: 9 }), false, vec![], Some(("stocks", "1"))),
        ("hold(1) x restock [2, 1]", req!(peek_stock, PeekStock { tally: t(1), stock: 1 }), req!(restock, Restock { lines: vec![Line { stock: 2, count: 1 }, Line { stock: 1, count: 1 }] }), true, vec![Some(("Stock#row", vec![Some("1")], false))], None),
        ("hold(1) x restock [2]", req!(peek_stock, PeekStock { tally: t(1), stock: 1 }), req!(restock, Restock { lines: vec![Line { stock: 2, count: 1 }] }), false, vec![Some(("Stock#row", vec![Some("1")], false))], None),
    ];
    let mut report = Vec::new();
    for (name, holder, writer, blocked, key, row) in cases {
        pg.fresh_db("lot", lot::SCHEMA);
        let url = pg.url("lot");
        let (c1, c2) = (cx.clone(), cx.clone());
        let rows: Vec<(&str, String)> = row.iter().map(|(t, k)| (*t, k.to_string())).collect();
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tokio::task::LocalSet::new().block_on(&rt, contract(&url, &rows, blocked, move |k| holder(c1, k), move |k| writer(c2, k)))));
        let held = match got {
            Ok(h) => h,
            Err(e) => {
                let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                report.push(format!("FAIL {name}: {msg}"));
                continue;
            }
        };
        rt.block_on(async {
            let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(conn);
            for (i, (label, parts, ex)) in key.iter().flatten().enumerate() {
                let k = marked_id(&db, label, parts).await;
                if !held.advisory.contains(&(k, *ex)) {
                    report.push(format!("FAIL {name}: the holder does not hold {label}|{parts:?} ({})", if *ex { "exclusive" } else { "shared" }));
                }
                if blocked && i == 0 && !held.waits.iter().any(|(ty, _, x)| ty == "advisory" && *x == Some(k)) {
                    report.push(format!("FAIL {name}: the writer waits on {:?}, not on {label}|{parts:?}", held.waits));
                }
                // D3: the `NULL` is a part of its own, not dropped
                if parts.contains(&None) {
                    let dropped: Vec<Option<&str>> = parts.iter().filter(|p| p.is_some()).copied().collect();
                    let collided = marked_id(&db, label, &dropped).await;
                    if held.advisory.iter().any(|(x, _)| *x == collided) {
                        report.push(format!("FAIL {name}: the holder holds {label}|{dropped:?}, the key with its NULL dropped"));
                    }
                }
            }
            for (r, mode) in &held.rows {
                if *mode != "SHARE" {
                    report.push(format!("FAIL {name}: {r} held {mode}, expected SHARE"));
                }
            }
            if blocked && row.is_some() && held.waits.is_empty() {
                report.push(format!("FAIL {name}: the writer waits on nothing"));
            }
        });
    }
    for r in &report {
        eprintln!("{r}");
    }
    pg.stop();
    assert!(report.is_empty(), "{} contract rows failed", report.len());
}


/// D3 at the key itself: the store's rendering of an advisory key (`sql::key_lock_sql`) over
/// `("a", NULL)` and over `(NULL, "a")` are two keys, and two `("a", NULL)` are one. One session
/// holds `("a", NULL)` exclusively; another can take `(NULL, "a")` and `("a")` exclusively, and
/// cannot take `("a", NULL)` (before D3 all three were the key `Pair|a`).
#[test]
fn a_null_part_is_a_part_of_its_own_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lock-contract-null-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55495, false);
    pg.fresh_db("nulls", "SELECT 1;");
    let url = pg.url("nulls");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let key = |a: Option<&str>, b: Option<&str>| {
        let part = |v: Option<&str>| v.map(|x| format!("('{x}')::text")).unwrap_or_else(|| "(NULL)::text".into());
        mithaq_pg::sql::key_lock_sql("Pair", &[part(a), part(b)])
    };
    let one = mithaq_pg::sql::key_lock_sql("Pair", &["('a')::text".into()]);
    let result = rt.block_on(async {
        let (first, c1) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(c1);
        let (second, c2) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(c2);
        first.batch_execute(&format!("BEGIN; SELECT pg_advisory_xact_lock({});", key(Some("a"), None))).await.unwrap();
        let mut got = Vec::new();
        for (name, k) in [("(a, NULL)", key(Some("a"), None)), ("(NULL, a)", key(None, Some("a"))), ("(a)", one.clone())] {
            second.batch_execute("BEGIN").await.unwrap();
            let taken: bool = second.query_one(&format!("SELECT pg_try_advisory_xact_lock({k})"), &[]).await.unwrap().get(0);
            second.batch_execute("ROLLBACK").await.unwrap();
            got.push((name, taken));
        }
        first.batch_execute("ROLLBACK").await.unwrap();
        got
    });
    pg.stop();
    assert_eq!(result, vec![("(a, NULL)", false), ("(NULL, a)", true), ("(a)", true)], "while (a, NULL) is held: which keys another session can take");
}

/// A whole kind held shared (`world.lock_shared(Listing::all())`): the holder holds `Listing`
/// shared, so an insert of a listing (any media) waits, taking `Listing` exclusively; a second
/// shared holder does not wait.
#[test]
fn a_whole_kind_held_shared_makes_its_writers_wait_on_postgres() {
    use listings::*;
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lock-contract-whole-shared-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55496, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let cx: Arc<Cx> = Arc::new(mithaq_pg::context(&Catalog::catalog(), Catalog::deployment()));
    let count = |n: u128| CountListings { tally: TallyId(id(n)), media: 1 };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for writer in [true, false] {
            pg.fresh_db("whole_shared", listings::SCHEMA);
            let url = pg.url("whole_shared");
            let (c1, c2) = (cx.clone(), cx.clone());
            let first = count(1);
            let held = if writer {
                let put = PutListing { listing: ListingId(id(2)), media: 9 };
                tokio::task::LocalSet::new().block_on(&rt, contract(&url, &[], true, move |mut k| async move { run!(count_listings, c1, k, first) }, move |mut k| async move { run!(put_listing, c2, k, put) }))
            } else {
                let second = count(3);
                tokio::task::LocalSet::new().block_on(&rt, contract(&url, &[], false, move |mut k| async move { run!(count_listings, c1, k, first) }, move |mut k| async move { run!(count_listings, c2, k, second) }))
            };
            rt.block_on(async {
                let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
                tokio::spawn(conn);
                let whole = lock_id(&db, &["Listing"]).await;
                assert!(held.advisory.contains(&(whole, false)), "count_listings holds Listing shared: {:?}", held.advisory);
                if writer {
                    assert_eq!(held.waits, vec![("advisory".to_string(), "ExclusiveLock".to_string(), Some(whole))], "put_listing waits on Listing, exclusively");
                }
            });
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
