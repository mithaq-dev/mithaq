//! End to end on Postgres with the relay: files kept in an object store through `mithaq-objects`,
//! sent with the effect API, on both `InMemory` and `LocalFileSystem`. Every scenario counts the
//! objects under `File/` and `staging/`.
//!
//! 1. Server upload: the handler stages the bytes, `attach_file` sends `StoreFile`, the relay
//!    copies the blob and runs `file_stored`.
//! 2. A resend of a put after silence: the first answer is lost after the copy; the relay asks
//!    again a lease later, which lands, leaving exactly one object.
//! 3. Written once: the key already holds another object; the put is refused, the relay runs
//!    `discard_attachment`, the other object stays, and the orphaned blob is swept.
//! 4. Direct upload: the client puts the object, `confirm_upload` reads it by key and records it;
//!    a key never uploaded is refused `NotUploaded`.
//! 5. A delete after the record is deleted (`detach` sends `RemoveFile`), its answer lost: asked
//!    again a lease later, it lands (the object is gone already) and `file_removed` runs.
//!
//! Skipped with a note where `initdb` is not on `PATH`. The design itself is judged by the checker
//! where `mithaq-check` is built (`the_design_passes_the_checker`).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
use mithaq::inspect::Value;
use mithaq::prelude::*;
use mithaq_objects::object_store::PutPayload;
use mithaq_objects::Objects;
use mithaq_pg::pg::{Pg, Pool};
use mithaq_pg::PostgresStore;
use mithaq_runtime::outside::{Answer, Fields, Landing, OutsideStore};

#[store(keeper = postgres)]
pub struct Shop;

/// The object store: written once by key, a second put of the same object lands once, readable
/// by key.
#[store(keeper = objects, once_per_key, written_once, readable)]
pub struct Media;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BlobId(pub String);

/// The step: an object at `key`, its bytes staged under `staged`.
#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
    pub staged: BlobId,
    pub size: i64,
}

/// The mark of a server upload: in flight while neither `stored_at` nor `refused_at` is set.
#[kind(in = Shop, stored_as = "attachments", ids = natural)]
pub struct Attachment {
    #[key]
    pub key: FileKey,
    pub size: i64,
    pub stored_at: Option<Instant>,
    pub refused_at: Option<Instant>,
}

/// An upload the client made, confirmed.
#[kind(in = Shop, stored_as = "uploads", ids = natural)]
pub struct Upload {
    #[key]
    pub key: FileKey,
    pub size: i64,
}

/// The mark of a removal: in flight while `removed_at` is not set.
#[kind(in = Shop, stored_as = "removals", ids = natural)]
pub struct Removal {
    #[key]
    pub key: FileKey,
    pub removed_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoAttachment,
    NoRemoval,
    NotOpen,
    NotUploaded,
}

/// A file the server uploads: put from staging, asked again after silence.
pub struct StoreFile;
impl Effect for StoreFile {
    type Step = File;
    type Mark = Attachment;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30))
            .open_while_absent(Attachment::stored_at)
            .open_while_absent(Attachment::refused_at)
            .done_by(file_stored)
            .undone_on_rejection_by(discard_attachment)
    }
}

/// A file removed once its record is gone, asked again after silence.
pub struct RemoveFile;
impl Effect for RemoveFile {
    type Step = File;
    type Mark = Removal;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30)).open_while_absent(Removal::removed_at).done_by(file_removed)
    }
}

#[derive(Request)]
pub struct AttachFile {
    pub key: FileKey,
    pub blob: BlobId,
    pub size: i64,
}

#[deed]
pub fn attach_file(world: &World<Shop>, req: AttachFile) -> Result<(), Refuse> {
    world.send(StoreFile, File::insert(File::new().key(req.key).staged(req.blob).size(req.size)), Attachment::insert(Attachment::new().key(req.key).size(req.size)));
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
pub fn file_stored(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let a = world.require(Attachment::key(req.key), Refuse::NoAttachment)?;
    world.ensure(a.stored_at.is_none() && a.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(a, |a| a.stored_at.set(req.at));
    Ok(())
}

#[deed]
pub fn discard_attachment(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let a = world.require(Attachment::key(req.key), Refuse::NoAttachment)?;
    world.ensure(a.stored_at.is_none() && a.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(a, |a| a.refused_at.set(req.at));
    Ok(())
}

#[derive(Request)]
pub struct ConfirmUpload {
    pub key: FileKey,
}

/// The client's upload of `key` is in the object store (a read by key): recorded with its size.
/// The read is of another store, so the checker cannot protect it as the deed commits here
/// (`readElsewhere`): it is a snapshot, whose staleness the deed accepts because an object is
/// written once and only this application removes it (`RemoveFile`).
#[deed]
pub fn confirm_upload(world: &World<Shop>, req: ConfirmUpload) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "an object is written once, and only this application removes it").ok_or(Refuse::NotUploaded)?;
    world.insert(Upload::new().key(req.key).size(f.size));
    Ok(())
}

#[derive(Request)]
pub struct Detach {
    pub key: FileKey,
}

/// The attachment goes, and its object is removed after.
#[deed]
pub fn detach(world: &World<Shop>, req: Detach) -> Result<(), Refuse> {
    let a = world.require(Attachment::key(req.key), Refuse::NoAttachment)?;
    world.delete(a);
    world.send(RemoveFile, File::delete_if_present(req.key), Removal::insert(Removal::new().key(req.key)));
    Ok(())
}

#[deed]
pub fn file_removed(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let r = world.require(Removal::key(req.key), Refuse::NoRemoval)?;
    world.ensure(r.removed_at.is_none(), Refuse::NotOpen)?;
    world.update(r, |r| r.removed_at.set(req.at));
    Ok(())
}

app! {
    pub Shop {
        kinds: [Attachment, Upload, Removal, File],
        deeds: [attach_file, file_stored, discard_attachment, confirm_upload, detach, file_removed],
    }
}

const SCHEMA: &str = "CREATE TABLE attachments (key uuid PRIMARY KEY, size int8 NOT NULL, stored_at timestamptz, refused_at timestamptz);
CREATE TABLE uploads (key uuid PRIMARY KEY, size int8 NOT NULL);
CREATE TABLE removals (key uuid PRIMARY KEY, removed_at timestamptz);";

const SEC: i64 = 1_000_000;

/// The adapter, with the next `lose` answers lost after the write was made, and the sends counted.
#[derive(Clone)]
struct Lossy {
    objects: Objects<Media>,
    lose: Arc<AtomicU32>,
    sends: Arc<AtomicU32>,
}

impl OutsideStore for Lossy {
    type Arena = Media;
    fn offer(&self) -> mithaq_planner::Offer {
        self.objects.offer()
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        self.sends.fetch_add(1, Ordering::SeqCst);
        let a = self.objects.land(write, now).await;
        if self.lose.load(Ordering::SeqCst) > 0 {
            self.lose.fetch_sub(1, Ordering::SeqCst);
            return Answer::Silence;
        }
        a
    }
    async fn read(&self, kind: &str, key: &[(String, Value)], now: i64) -> Result<Option<Fields>, String> {
        self.objects.read(kind, key, now).await
    }
    async fn records(&self, now: i64) -> Result<mithaq_runtime::Memory, String> {
        self.objects.records(now).await
    }
}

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

/// (objects under `File/`, under `staging/`).
async fn counts(o: &Objects<Media>) -> (usize, usize) {
    (o.count("File").await.unwrap(), o.count("staging").await.unwrap())
}

async fn bytes(o: &Objects<Media>, k: &FileKey) -> Vec<u8> {
    o.store().get(&Objects::<Media>::path("File", &k.0)).await.unwrap().bytes().await.unwrap().to_vec()
}

/// The five scenarios on one backend, on a fresh database `db`.
async fn scenarios(pg: &Pg, db_name: &str, objects: Objects<Media>) {
    pg.fresh_db(db_name, SCHEMA);
    let url = pg.url(db_name);
    let media = Lossy { objects: objects.clone(), lose: Default::default(), sends: Default::default() };
    let app = Shop::connect(Pool::new(&url, Duration::ZERO)).with(media.clone()).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
    tokio::task::spawn_local(driver);
    let relay = app.relay();
    assert_eq!(relay.left_to_app(), Vec::<&str>::new(), "the relay runs every ending");
    let last = "SELECT state, attempts::text, last FROM mithaq_outbox ORDER BY id DESC LIMIT 1";
    let attachment = |k: &FileKey| format!("SELECT (stored_at IS NOT NULL)::text, (refused_at IS NOT NULL)::text FROM attachments WHERE key = '{}'", k.0);

    // 1. server upload through staging
    let blob = objects.stage(b"hello".to_vec()).await.unwrap();
    assert_eq!(counts(&objects).await, (0, 1));
    app.run(attach_file, AttachFile { key: key(1), blob: BlobId(blob), size: 5 }).await.unwrap().unwrap();
    assert_eq!(counts(&objects).await, (0, 1), "nothing is sent before the relay");
    let st = relay.step(now()).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended, st.faults.len()), (1, 1, 1, 0), "{st:?}");
    assert_eq!(one(&db, last).await, [s("ended"), s("1"), s("file_stored ran")]);
    assert_eq!(one(&db, &attachment(&key(1))).await, [s("true"), s("false")]);
    assert_eq!((counts(&objects).await, bytes(&objects, &key(1)).await), ((1, 0), b"hello".to_vec()));
    println!("{db_name} 1. server upload: (File, staging) = {:?}", counts(&objects).await);

    // 2. the put's answer lost after the copy: asked again a lease later, one object
    media.lose.store(1, Ordering::SeqCst);
    let sends = media.sends.load(Ordering::SeqCst);
    let blob = objects.stage(b"again".to_vec()).await.unwrap();
    app.run(attach_file, AttachFile { key: key(2), blob: BlobId(blob), size: 5 }).await.unwrap().unwrap();
    let t0 = now();
    let st = relay.step(t0).await.unwrap();
    assert_eq!((st.sent, st.ran), (1, 0), "{st:?}");
    assert_eq!(one(&db, last).await, [s("owed"), s("1"), s("silence")]);
    assert_eq!(counts(&objects).await, (2, 0), "the first send made the object");
    let st = relay.step(t0 + 30 * SEC).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
    assert_eq!(one(&db, last).await, [s("ended"), s("2"), s("file_stored ran")]);
    assert_eq!(one(&db, &attachment(&key(2))).await, [s("true"), s("false")]);
    assert_eq!((media.sends.load(Ordering::SeqCst) - sends, counts(&objects).await), (2, (2, 0)), "two sends, exactly one object for key 2");
    println!("{db_name} 2. resend after silence: 2 sends, (File, staging) = {:?}", counts(&objects).await);

    // 3. written once: key 3 holds another object
    objects.store().put(&Objects::<Media>::path("File", &key(3).0), PutPayload::from_static(b"theirs")).await.unwrap();
    let blob = objects.stage(b"ours".to_vec()).await.unwrap();
    app.run(attach_file, AttachFile { key: key(3), blob: BlobId(blob), size: 4 }).await.unwrap().unwrap();
    let st = relay.step(now() + 60 * SEC).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
    let row = one(&db, last).await;
    assert_eq!(row[..2], [s("ended"), s("1")]);
    assert_eq!(row[2], s("discard_attachment ran"));
    assert_eq!(one(&db, &attachment(&key(3))).await, [s("false"), s("true")], "refused, the attachment discarded");
    assert_eq!((bytes(&objects, &key(3)).await, counts(&objects).await), (b"theirs".to_vec(), (3, 1)), "the other object stays; our blob is orphaned");
    assert_eq!(objects.sweep_staged(Duration::ZERO, now() + SEC).await.unwrap(), 1);
    assert_eq!(counts(&objects).await, (3, 0));
    println!("{db_name} 3. written once: refused, 1 orphan swept, (File, staging) = {:?}", counts(&objects).await);

    // 4. direct upload: the client puts the object itself, then confirms
    objects.store().put(&Objects::<Media>::path("File", &key(4).0), PutPayload::from_static(b"client")).await.unwrap();
    assert_eq!(app.run(confirm_upload, ConfirmUpload { key: key(4) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(confirm_upload, ConfirmUpload { key: key(5) }).await.unwrap(), Err(Refuse::NotUploaded), "never uploaded");
    assert_eq!(one(&db, "SELECT string_agg(key::text || ':' || size, ',') FROM uploads").await, [Some(format!("{}:6", key(4).0))]);
    assert_eq!(counts(&objects).await, (4, 0));
    println!("{db_name} 4. direct upload: confirmed 1, refused 1, (File, staging) = {:?}", counts(&objects).await);

    // 5. a delete after the record is deleted, its answer lost
    media.lose.store(1, Ordering::SeqCst);
    let sends = media.sends.load(Ordering::SeqCst);
    app.run(detach, Detach { key: key(1) }).await.unwrap().unwrap();
    assert_eq!(one(&db, "SELECT count(*)::text FROM attachments").await, [s("2")], "the record is gone");
    let t0 = now() + 120 * SEC;
    let st = relay.step(t0).await.unwrap();
    assert_eq!((st.sent, st.ran), (1, 0), "{st:?}");
    assert_eq!(one(&db, last).await, [s("owed"), s("1"), s("silence")]);
    assert_eq!(counts(&objects).await, (3, 0), "the first delete removed it");
    let st = relay.step(t0 + 30 * SEC).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
    assert_eq!(one(&db, last).await, [s("ended"), s("2"), s("file_removed ran")]);
    assert_eq!(one(&db, "SELECT (removed_at IS NOT NULL)::text FROM removals").await, [s("true")]);
    assert_eq!((media.sends.load(Ordering::SeqCst) - sends, counts(&objects).await), (2, (3, 0)), "two deletes, the object gone once");
    println!("{db_name} 5. delete after silence: 2 sends, (File, staging) = {:?}", counts(&objects).await);
    assert_eq!(relay.step(t0 + 3600 * SEC).await.unwrap().claimed, 0, "every row ended");
}

#[test]
fn files_go_through_the_relay_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("objects-relay-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55453, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            scenarios(&pg, "objects_memory", Objects::in_memory()).await;
            let dir = root.join("files");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            scenarios(&pg, "objects_files", Objects::local(&dir).unwrap()).await;
        });
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// Every deed of the design passes the checker in its whole design (skipped where `mithaq-check`
/// is not built).
#[test]
fn the_design_passes_the_checker() {
    let x = mithaq_cli::export(&Shop::catalog(), &Shop::deployment()).unwrap_or_else(|e| panic!("exports: {e:?}"));
    assert_eq!(x.deeds.len(), 6, "every deed exports");
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    let refused: Vec<_> = x.deeds.iter().zip(&by_deed).filter(|(_, r)| !r.is_empty()).collect();
    assert!(refused.is_empty() && rest.is_empty(), "refused: {refused:?} {rest:?}");
    println!("checker: {} deeds pass ({})", x.deeds.len(), x.deeds.join(", "));
}
