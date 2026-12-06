//! A replace sent from a deed deciding in the database, at the version of a snapshot read, end to
//! end on Postgres and `InMemory` (the backend with `version_match`).
//!
//! `trim` reads `File` as a snapshot, decides in Postgres (`size > 0`), inserts its mark `Swap`
//! and sends `File::put(..)` naming the version it read (`.version(f.version)`). The checker keeps
//! that version where the step lands (`ifVersion`, the named assumption
//! `stepLandsOnlyAtItsVersion`).
//!
//! 1. The step lands once: the relay sends the replace at the version read, the store lands it,
//!    and `swapped` runs.
//! 2. The race it answers: T1 `trim` reads the object at v1 and commits; T2 another writer replaces
//!    it (v2); T3 the relay sends the replace naming v1, and the store refuses it
//!    (`VersionMismatch`): `swap_refused` runs, their object stays.
//!
//! Skipped with a note where `initdb` is not on `PATH`; the checker part where `mithaq-check` is
//! not built.

use std::time::Duration;

use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
use mithaq_objects::object_store::PutPayload;
use mithaq_objects::Objects;
use mithaq_pg::pg::{Pg, Pool};
use mithaq_pg::PostgresStore;
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Shop;

/// The object store, with its version match.
#[store(keeper = objects, once_per_key, written_once, readable, version_match)]
pub struct Media;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BlobId(pub String);

/// An object at `key`, its bytes staged under `staged`; `version` the backend's.
#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
    pub staged: BlobId,
    pub size: i64,
    pub version: String,
}

/// The mark of a replace: in flight while neither `done_at` nor `refused_at` is set.
#[kind(in = Shop, stored_as = "swaps", ids = natural)]
pub struct Swap {
    #[key]
    pub key: FileKey,
    pub done_at: Option<Instant>,
    pub refused_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NotUploaded,
    Empty,
    NoSwap,
    NotOpen,
}

/// The replace, asked again after silence; undone on a rejection.
pub struct ReplaceFile;
impl Effect for ReplaceFile {
    type Step = File;
    type Mark = Swap;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30)).open_while_absent(Swap::done_at).open_while_absent(Swap::refused_at).done_by(swapped).undone_on_rejection_by(swap_refused)
    }
}

#[derive(Request)]
pub struct Trim {
    pub key: FileKey,
    pub blob: BlobId,
    pub size: i64,
}

/// Decides in the database on a snapshot of the object, and replaces it at the version read.
#[deed]
pub fn trim(world: &World<Shop>, req: Trim) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
    world.ensure(f.size > 0, Refuse::Empty)?;
    world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(req.size).version(f.version)), Swap::insert(Swap::new().key(req.key)));
    Ok(())
}

#[derive(Request)]
pub struct Ending {
    pub key: FileKey,
    pub at: Instant,
}

impl FromEnded for Ending {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(Ending { key: e.key::<FileKey>()?, at: e.at() })
    }
}

#[deed]
pub fn swapped(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let s = world.require(Swap::key(req.key), Refuse::NoSwap)?;
    world.ensure(s.done_at.is_none() && s.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(s, |s| s.done_at.set(req.at));
    Ok(())
}

#[deed]
pub fn swap_refused(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let s = world.require(Swap::key(req.key), Refuse::NoSwap)?;
    world.ensure(s.done_at.is_none() && s.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(s, |s| s.refused_at.set(req.at));
    Ok(())
}

app! {
    pub Shop {
        kinds: [Swap, File],
        deeds: [trim, swapped, swap_refused],
    }
}

const SCHEMA: &str = "CREATE TABLE swaps (key uuid PRIMARY KEY, done_at timestamptz, refused_at timestamptz);";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i64
}

fn key(n: u32) -> FileKey {
    FileKey(format!("00000000-0000-0000-0000-{n:012}"))
}

async fn one(db: &tokio_postgres::Client, sql: &str) -> Vec<Option<String>> {
    let row = db.query_one(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..row.len()).map(|i| row.get::<_, Option<String>>(i)).collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

async fn bytes(o: &Objects<Media>, k: &FileKey) -> Vec<u8> {
    o.store().get(&Objects::<Media>::path("File", &k.0)).await.unwrap().bytes().await.unwrap().to_vec()
}

async fn scenarios(pg: &Pg, db_name: &str) {
    pg.fresh_db(db_name, SCHEMA);
    let url = pg.url(db_name);
    let objects = Objects::<Media>::in_memory();
    let app = Shop::connect(Pool::new(&url, Duration::ZERO)).with(objects.clone()).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
    tokio::task::spawn_local(driver);
    let relay = app.relay();
    let last = "SELECT state, attempts::text, last FROM mithaq_outbox ORDER BY id DESC LIMIT 1";
    let mark = |k: &FileKey| format!("SELECT (done_at IS NOT NULL)::text, (refused_at IS NOT NULL)::text FROM swaps WHERE key = '{}'", k.0);

    // 1. the step lands once, at the version read
    objects.store().put(&Objects::<Media>::path("File", &key(1).0), PutPayload::from_static(b"old")).await.unwrap();
    let blob = objects.stage(b"trimmed".to_vec()).await.unwrap();
    app.run(trim, Trim { key: key(1), blob: BlobId(blob), size: 7 }).await.unwrap().unwrap();
    assert_eq!(bytes(&objects, &key(1)).await, b"old", "nothing is sent before the relay");
    let st = relay.step(now()).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
    assert_eq!(one(&db, last).await, [s("ended"), s("1"), s("swapped ran")]);
    assert_eq!(one(&db, &mark(&key(1))).await, [s("true"), s("false")], "done");
    assert_eq!(bytes(&objects, &key(1)).await, b"trimmed", "replaced once");
    println!("1. the replace at the version read: landed once, swapped ran");

    // 2. T1 trim reads key 2 at v1 and commits; T2 another writer replaces it (v2); T3 the relay
    //    sends the replace naming v1: refused, and swap_refused runs
    objects.store().put(&Objects::<Media>::path("File", &key(2).0), PutPayload::from_static(b"old")).await.unwrap();
    let blob = objects.stage(b"ours".to_vec()).await.unwrap();
    app.run(trim, Trim { key: key(2), blob: BlobId(blob), size: 4 }).await.unwrap().unwrap();
    objects.store().put(&Objects::<Media>::path("File", &key(2).0), PutPayload::from_static(b"theirs")).await.unwrap();
    let st = relay.step(now()).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
    let row = one(&db, last).await;
    assert_eq!(row[..2], [s("ended"), s("1")], "{row:?}");
    assert_eq!(row[2].as_deref(), Some("swap_refused ran"), "{row:?}");
    assert_eq!(one(&db, &mark(&key(2))).await, [s("false"), s("true")], "undone");
    assert_eq!(bytes(&objects, &key(2)).await, b"theirs", "their object stays");
    println!("2. a replace racing another writer: refused by the store, swap_refused ran");
}

#[test]
fn a_versioned_step_lands_once_or_is_undone_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("objects-versioned-step-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55457, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, scenarios(&pg, "objects_versioned_step"));
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// Every deed passes the checker, `trim`'s step kept where it lands (skipped where `mithaq-check`
/// is not built).
#[test]
fn the_design_passes_the_checker() {
    let x = mithaq_cli::export(&Shop::catalog(), &Shop::deployment()).unwrap_or_else(|e| panic!("exports: {e:?}"));
    assert!(x.whole.contains("ifVersion: r0.3 key .0"), "{}", x.whole);
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    let refused: Vec<_> = x.deeds.iter().zip(&by_deed).filter(|(_, r)| !r.is_empty()).collect();
    assert!(refused.is_empty() && rest.is_empty(), "refused: {refused:?} {rest:?}");
    assert_eq!(answer["keptAtLanding"].to_string(), r#"[{"deed":0,"outbox":0,"read":0}]"#);
    assert!(answer["assumptions"].as_array().unwrap().iter().any(|a| a == "stepLandsOnlyAtItsVersion"), "{answer}");
}
