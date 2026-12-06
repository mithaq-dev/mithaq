//! Outside stores declared on their type, with no stand-ins: a shop on Postgres with a payment
//! gateway (`Payments`) and an object store (`Media`), each kept at run time by an adapter given at
//! startup (here the in-memory fakes of `mithaq_runtime::fakes`).
//!
//! 1. The deployment derives both arenas from the declarations, with the offers the fakes give.
//! 2. The application refuses to start where a store has no adapter, or where an adapter's offer
//!    lacks a property its store promises.
//! 3. A deed reads a record of the object store at request time, through its adapter.
//!
//! The Postgres part of 3 is skipped with a note where `initdb` is not on `PATH`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mithaq::prelude::*;
use mithaq_pg::pg::Pg;
use mithaq_pg::{Fault, Pool, PostgresStore};
use mithaq_runtime::fakes::{Fake, Gateway, ObjectStore};

#[store(keeper = postgres)]
pub struct Shop;

/// A payment gateway: a second charge with the same key does nothing new.
#[store(keeper = gateway, once_per_key, readable)]
pub struct Payments;

/// An object store: an object is written once, by its key.
#[store(keeper = objects, written_once, readable)]
pub struct Media;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct PaymentId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[kind(in = Payments, ids = natural)]
pub struct Charge {
    #[key]
    pub payment: PaymentId,
    pub amount: i64,
}

#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
    pub size: i64,
}

/// A file the client uploaded to the object store, confirmed here.
#[kind(in = Shop, stored_as = "attachments", ids = natural)]
pub struct Attachment {
    #[key]
    pub key: FileKey,
    pub size: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NotUploaded,
}

#[derive(Request)]
pub struct ConfirmUpload {
    pub key: FileKey,
}

/// The upload of `key` is confirmed: the object store holds it (a read of `Media`), and its size
/// is kept here.
#[deed]
pub fn confirm_upload(world: &World<Shop>, req: ConfirmUpload) -> Result<(), Refuse> {
    let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
    world.insert(Attachment::new().key(f.key).size(f.size));
    Ok(())
}

app! {
    pub Shop {
        kinds: [Attachment, Charge, File],
        deeds: [confirm_upload],
    }
}

const SCHEMA: &str = "CREATE TABLE attachments (key uuid PRIMARY KEY, size bigint NOT NULL);";

const F1: &str = "00000000-0000-0000-0000-0000000000f1";
const F2: &str = "00000000-0000-0000-0000-0000000000f2";

fn gateway() -> Fake<Payments, Gateway> {
    Fake::new(Gateway::new(1, Default::default()))
}

fn objects() -> Fake<Media, ObjectStore> {
    Fake::new(ObjectStore::new(1, Default::default()))
}

/// A pool nothing listens behind: the refusals come before any connection.
fn nowhere() -> Pool {
    Pool::new("postgres://nobody@127.0.0.1:1/nothing", Duration::ZERO)
}

#[test]
fn two_outside_stores_are_declared_without_stand_ins() {
    assert_eq!((<Shop as Arena>::NAME, <Payments as Arena>::NAME, <Media as Arena>::NAME), ("Records", "Payments", "Media"));
    let dep = Shop::deployment();
    assert_eq!(dep.keepers.keys().copied().collect::<Vec<_>>(), ["Media", "Payments", "Records"]);
    assert_eq!((dep.keepers["Payments"].name, dep.keepers["Media"].name), ("gateway", "objects"));
    // the database's keeper keeps only its own kinds' tables
    assert_eq!(dep.keepers["Records"].tables.keys().copied().collect::<Vec<_>>(), ["Attachment"]);
    // a store declared as the fake's offer promises exports the fake's offer
    let gw = mithaq_runtime::fakes::gateway().offer;
    let pay = &dep.keepers["Payments"].offer;
    assert_eq!((pay.width, pay.readable, &pay.realizes), (gw.width, gw.readable, &gw.realizes));
    assert_eq!(pay.clauses.iter().map(|c| (&c.test, &c.code)).collect::<Vec<_>>(), gw.clauses.iter().map(|c| (&c.test, &c.code)).collect::<Vec<_>>());
    let promised = |a: &str| mithaq::inspect::kind_info(if a == "Media" { "File" } else { "Charge" });
    Shop::catalog().with_registry(|| {
        let (p, m) = (promised("Payments").unwrap().outside.unwrap(), promised("Media").unwrap().outside.unwrap());
        assert_eq!(p.promises.names(), ["once_per_key", "readable"]);
        assert_eq!(m.promises.names(), ["readable", "written_once"]);
        assert!(mithaq_planner::lacks(p.promises, &gw).is_empty());
        assert!(mithaq_planner::lacks(m.promises, &mithaq_runtime::fakes::objects().offer).is_empty());
    });
}

#[tokio::test]
async fn a_store_with_no_adapter_refuses_to_start() {
    let Err(Fault::Outside(msg)) = Shop::connect(nowhere()).with(gateway()).await else { panic!("Media has no adapter: refused") };
    assert_eq!(msg, "the kind `File` is kept in the outside store `Media`, and no adapter keeps it: start the application `.with(..)` an adapter whose `Arena` is `Media`");
}

#[tokio::test]
async fn an_adapter_short_of_a_promise_refuses_to_start() {
    // a gateway fake deployed for the object store: it deduplicates by key, but overwrites
    let wrong: Fake<Media, Gateway> = Fake::new(Gateway::new(1, Default::default()));
    let Err(Fault::Outside(msg)) = Shop::connect(nowhere()).with(gateway()).with(wrong).await else { panic!("Media is declared written_once: refused") };
    assert_eq!(
        msg,
        "the adapter `mithaq_runtime::fakes::Fake<outside_stores::Media, mithaq_runtime::fakes::Gateway>` keeps `Media`, which is declared `readable, written_once`, but its offer does not give `written_once`"
    );
}

/// `p` relative to the current directory (`Pg::start` resolves it back).
fn relative(p: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let mut up = PathBuf::new();
    for a in cwd.ancestors() {
        if let Ok(rest) = p.strip_prefix(a) {
            return up.join(rest);
        }
        up.push("..");
    }
    p.to_path_buf()
}

#[test]
fn a_deed_reads_an_outside_record_through_its_adapter() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = relative(&Path::new(env!("CARGO_TARGET_TMPDIR")).join("outside-stores-pg"));
    let pg = Pg::start(&root, 55494, false);
    let result = std::panic::catch_unwind(|| {
        pg.fresh_db("outside_stores", SCHEMA);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let url = pg.url("outside_stores");
            let media = objects();
            media.store.lock().unwrap().put(F1, 7, "image/png", 0).unwrap();
            let app = Shop::connect(Pool::new(&url, Duration::ZERO)).with(gateway()).with(media.clone()).await.expect("both stores have their adapter");
            assert_eq!(app.run(confirm_upload, ConfirmUpload { key: FileKey(F1.into()) }).await.unwrap(), Ok(()));
            assert_eq!(app.run(confirm_upload, ConfirmUpload { key: FileKey(F2.into()) }).await.unwrap(), Err(Refuse::NotUploaded), "not in the object store");
            assert!(media.store.lock().unwrap().n.reads >= 2, "read through the adapter");
            let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(conn);
            let rows: Vec<(String, i64)> = db.query("SELECT key::text, size FROM attachments", &[]).await.unwrap().iter().map(|r| (r.get(0), r.get(1))).collect();
            assert_eq!(rows, [(F1.to_string(), 7)], "the size read from the object store");
        })
    });
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
