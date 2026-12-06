//! Replacing an object, end to end on Postgres, on `InMemory` (the backend with `version_match`).
//!
//! 1. Blind replace through the relay: `change_avatar` sends `File::put(..)` (`SetAvatar`); the
//!    relay overwrites the object whatever is there, its first answer lost: asked again a lease
//!    later, it lands once, and `avatar_set` runs.
//! 2. Versioned replace by a deed deciding in the object store: `retouch` reads `File` by key and
//!    updates it; the runtime sends the replace at the version it read. It lands while the object
//!    stands as read.
//! 3. The race it prevents: T1 `retouch` reads the object at v1; T2 another writer replaces it
//!    (v2); T3 `retouch`'s replace names v1 and the store refuses it (`VersionMismatch`): the
//!    request fails, the other writer's object stays, ours stays staged.
//! 4. An application with no adapter for `Media` refuses to run `retouch`, naming the store.
//!
//! `retouch` runs with `app.run(..)`, as any deed of the application does.
//!
//! Skipped with a note where `initdb` is not on `PATH`. The design is judged by the checker where
//! `mithaq-check` is built (`the_design_passes_the_checker`): every deed passes, `retouch` on the
//! store's version match alone.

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

/// The object store, with its version match.
#[store(keeper = objects, once_per_key, written_once, readable, version_match)]
pub struct Media;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BlobId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct ChangeId(pub String);

/// An object at `key`, its bytes staged under `staged`.
#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
    pub staged: BlobId,
    pub size: i64,
}

/// The mark of a change of an avatar: in flight while neither `set_at` nor `refused_at` is set.
#[kind(in = Shop, stored_as = "changes", ids = natural)]
pub struct Change {
    #[key]
    pub id: ChangeId,
    pub file: FileKey,
    pub set_at: Option<Instant>,
    pub refused_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoChange,
    NotOpen,
    NotUploaded,
    Empty,
}

/// A new avatar, overwriting whatever is there, asked again after silence.
pub struct SetAvatar;
impl Effect for SetAvatar {
    type Step = File;
    type Mark = Change;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30)).open_while_absent(Change::set_at).open_while_absent(Change::refused_at).done_by(avatar_set).undone_on_rejection_by(avatar_refused)
    }
}

#[derive(Request)]
pub struct ChangeAvatar {
    pub id: ChangeId,
    pub key: FileKey,
    pub blob: BlobId,
    pub size: i64,
}

/// A blind replace: the step overwrites the object at `key`, whatever is there.
#[deed]
pub fn change_avatar(world: &World<Shop>, req: ChangeAvatar) -> Result<(), Refuse> {
    world.send(SetAvatar, File::put(File::new().key(req.key).staged(req.blob).size(req.size)), Change::insert(Change::new().id(req.id).file(req.key)));
    Ok(())
}

#[derive(Request)]
pub struct Ending {
    pub id: ChangeId,
    pub at: Instant,
}

impl FromEnded for Ending {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(Ending { id: e.key::<ChangeId>()?, at: e.at() })
    }
}

#[deed]
pub fn avatar_set(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let c = world.require(Change::key(req.id), Refuse::NoChange)?;
    world.ensure(c.set_at.is_none() && c.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(c, |c| c.set_at.set(req.at));
    Ok(())
}

#[deed]
pub fn avatar_refused(world: &World<Shop>, req: Ending) -> Result<(), Refuse> {
    let c = world.require(Change::key(req.id), Refuse::NoChange)?;
    world.ensure(c.set_at.is_none() && c.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(c, |c| c.refused_at.set(req.at));
    Ok(())
}

#[derive(Request)]
pub struct Retouch {
    pub key: FileKey,
    pub blob: BlobId,
}

/// A versioned replace, deciding in the object store: the object is replaced by the staged blob
/// only while it stands as read.
#[deed]
pub fn retouch(world: &World<Media>, req: Retouch) -> Result<(), Refuse> {
    let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
    world.ensure(f.size > 0, Refuse::Empty)?;
    world.update(f, |f| f.staged.set(req.blob));
    Ok(())
}

app! {
    pub Shop {
        kinds: [Change, File],
        deeds: [change_avatar, avatar_set, avatar_refused, retouch],
    }
}

const SCHEMA: &str = "CREATE TABLE changes (id uuid PRIMARY KEY, file uuid NOT NULL, set_at timestamptz, refused_at timestamptz);";

const SEC: i64 = 1_000_000;

/// The adapter, with the next `lose` answers lost after the write was made, the sends counted,
/// and `race`: bytes another writer puts at the key just before the next replace lands.
#[derive(Clone)]
struct Wrapped {
    objects: Objects<Media>,
    lose: Arc<AtomicU32>,
    sends: Arc<AtomicU32>,
    race: Arc<std::sync::Mutex<Option<&'static [u8]>>>,
}

impl OutsideStore for Wrapped {
    type Arena = Media;
    fn offer(&self) -> mithaq_planner::Offer {
        self.objects.offer()
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        self.sends.fetch_add(1, Ordering::SeqCst);
        let theirs = self.race.lock().unwrap().take();
        if let (Some(bytes), Some(k)) = (theirs, write.key_text()) {
            self.objects.store().put(&Objects::<Media>::path("File", &k), PutPayload::from_static(bytes)).await.unwrap();
        }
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

fn change(n: u32) -> ChangeId {
    ChangeId(format!("00000000-0000-0000-0001-{n:012}"))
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

async fn scenarios(pg: &Pg, db_name: &str) {
    pg.fresh_db(db_name, SCHEMA);
    let url = pg.url(db_name);
    let objects = Objects::<Media>::in_memory();
    let media = Wrapped { objects: objects.clone(), lose: Default::default(), sends: Default::default(), race: Default::default() };
    let app = Shop::connect(Pool::new(&url, Duration::ZERO)).with(media.clone()).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
    tokio::task::spawn_local(driver);
    let relay = app.relay();
    assert_eq!(relay.left_to_app(), Vec::<&str>::new(), "the relay runs every ending");
    let last = "SELECT state, attempts::text, last FROM mithaq_outbox ORDER BY id DESC LIMIT 1";

    // 1. a blind replace through the relay, its first answer lost
    objects.store().put(&Objects::<Media>::path("File", &key(1).0), PutPayload::from_static(b"old")).await.unwrap();
    let blob = objects.stage(b"new avatar".to_vec()).await.unwrap();
    media.lose.store(1, Ordering::SeqCst);
    app.run(change_avatar, ChangeAvatar { id: change(1), key: key(1), blob: BlobId(blob), size: 10 }).await.unwrap().unwrap();
    assert_eq!(bytes(&objects, &key(1)).await, b"old", "nothing is sent before the relay");
    let t0 = now();
    let st = relay.step(t0).await.unwrap();
    assert_eq!((st.sent, st.ran), (1, 0), "{st:?}");
    assert_eq!(one(&db, last).await, [s("owed"), s("1"), s("silence")]);
    assert_eq!(bytes(&objects, &key(1)).await, b"new avatar", "the first send overwrote it");
    let st = relay.step(t0 + 30 * SEC).await.unwrap();
    assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
    assert_eq!(one(&db, last).await, [s("ended"), s("2"), s("avatar_set ran")]);
    assert_eq!((bytes(&objects, &key(1)).await, counts(&objects).await), (b"new avatar".to_vec(), (1, 0)), "replaced once, nothing left staged");
    println!("1. blind replace through the relay: 2 sends, (File, staging) = {:?}", counts(&objects).await);

    // 2. a versioned replace by a deed deciding in the object store
    let blob = objects.stage(b"retouched".to_vec()).await.unwrap();
    let sends = media.sends.load(Ordering::SeqCst);
    assert_eq!(app.run(retouch, Retouch { key: key(1), blob: BlobId(blob) }).await, Ok(Ok(())));
    assert_eq!((media.sends.load(Ordering::SeqCst) - sends, bytes(&objects, &key(1)).await, counts(&objects).await), (1, b"retouched".to_vec(), (1, 0)));
    assert_eq!(app.run(retouch, Retouch { key: key(2), blob: BlobId("none".into()) }).await, Ok(Err(Refuse::NotUploaded)), "nothing to retouch");
    println!("2. versioned replace deciding in the store: landed, (File, staging) = {:?}", counts(&objects).await);

    // 3. T1 retouch reads key 1; T2 another writer replaces it; T3 retouch's replace names the
    //    version T1 read: refused by the store, nothing of ours lands
    let blob = objects.stage(b"ours".to_vec()).await.unwrap();
    *media.race.lock().unwrap() = Some(b"theirs");
    let why = app.run(retouch, Retouch { key: key(1), blob: BlobId(blob) }).await.expect_err("the request fails: its replace was refused").to_string();
    assert!(why.contains("VersionMismatch"), "{why}");
    assert_eq!((bytes(&objects, &key(1)).await, counts(&objects).await), (b"theirs".to_vec(), (1, 1)), "their object stays, ours still staged");
    println!("3. a replace racing another writer: refused ({why})");

    // 4. an application with no adapter for `Media` does not run a deed deciding there
    let bare = mithaq_pg::PgApp::<Shop>::for_test(Pool::new(&url, Duration::ZERO), mithaq_pg::Strategy::Planned);
    let e = bare.run(retouch, Retouch { key: key(1), blob: BlobId("none".into()) }).await.expect_err("no adapter keeps Media");
    assert!(matches!(&e, mithaq_pg::Fault::Outside(m) if m.contains("the deed `retouch` decides in the outside store `Media`, and this application has no adapter keeping it")), "{e}");
    println!("4. no adapter: {e}");
}

#[test]
fn objects_are_replaced_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("objects-replace-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55454, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, scenarios(&pg, "objects_replace"));
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// Every deed of the design passes the checker (skipped where `mithaq-check` is not built).
#[test]
fn the_design_passes_the_checker() {
    let x = mithaq_cli::export(&Shop::catalog(), &Shop::deployment()).unwrap_or_else(|e| panic!("exports: {e:?}"));
    assert_eq!(x.deeds.len(), 4, "every deed exports");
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
