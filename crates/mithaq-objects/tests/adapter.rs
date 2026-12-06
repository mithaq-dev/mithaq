//! The adapter alone, on both backends that need no server: `InMemory` and `LocalFileSystem`
//! (under the repository's ignored `target/`). Each check counts the objects it leaves.
//!
//! 1. The offer: both give `once_per_key, written_once, readable`; only memory gives
//!    `version_match`.
//! 2. A staged put lands, and the staged copy goes: 1 object, 0 staged.
//! 3. The same put again (a resend after silence) lands, and leaves exactly 1 object.
//! 4. A put over another object is refused `ObjectExists`; the other object stays, the staged blob
//!    stays until the sweep.
//! 5. A put whose blob is still staged and already copied lands (a crash between copy and removal).
//! 6. A put whose blob was never staged is refused `StagedMissing`.
//! 7. A delete lands, and lands again (idempotent); the read then finds nothing.
//! 8. A replace: (a) a blind one overwrites whatever is there, on both backends, and a resend
//!    lands once; (b) one naming the version it read lands on memory while the version holds, is
//!    refused `VersionMismatch` once it moved or the object is gone, lands once when resent after
//!    silence, and is refused `NotSupported` on the filesystem.
//! 9. A listing gives the records of each kind; `older_than` finds an upload never confirmed.
//! 10. A write with no answer in time is silence; the error mapping.
//! 11. An S3-compatible store (feature `s3`), only where `MITHAQ_S3_ENDPOINT`, `MITHAQ_S3_BUCKET`,
//!     `MITHAQ_S3_ACCESS_KEY_ID` and `MITHAQ_S3_SECRET_ACCESS_KEY` are set (`MITHAQ_S3_REGION`
//!     optional), skipped otherwise: checks 2-7 and 9 against it, and a direct upload through a
//!     signed URL (`curl -T`). The bucket is for tests: its `File/` and `staging/` are emptied first.

use std::sync::Arc;
use std::time::Duration;

use mithaq::inspect::Value;
use mithaq::prelude::*;
use mithaq_objects::object_store::{self, path::Path, ObjectStore, PutPayload};
use mithaq_objects::Objects;
use mithaq_runtime::outside::{Answer, Landing, OutsideStore};

#[store(keeper = postgres)]
pub struct Shop;

#[store(keeper = objects, once_per_key, written_once, readable)]
pub struct Media;

#[store(keeper = objects, once_per_key, written_once, readable, version_match)]
pub struct Versioned;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BlobId(pub String);

#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
    pub staged: BlobId,
    pub size: i64,
}

#[kind(in = Shop, stored_as = "notes", ids = natural)]
pub struct Note {
    #[key]
    pub key: FileKey,
}

app! {
    pub Shop {
        kinds: [File, Note],
        deeds: [],
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i64
}

fn put(key: &str, blob: &str) -> Landing {
    Landing::Insert { kind: "File".into(), key: vec![("key".into(), Value::Text(key.into()))], values: vec![("key".into(), Value::Text(key.into())), ("staged".into(), Value::Text(blob.into())), ("size".into(), Value::Int(0))], deadline: None }
}

fn delete(key: &str) -> Landing {
    Landing::Delete { kind: "File".into(), key: vec![("key".into(), Value::Text(key.into()))], deadline: None }
}

async fn bytes(o: &Objects<Media>, key: &str) -> Vec<u8> {
    o.store().get(&Objects::<Media>::path("File", key)).await.unwrap().bytes().await.unwrap().to_vec()
}

async fn counts(o: &Objects<Media>) -> (usize, usize) {
    (o.count("File").await.unwrap(), o.count("staging").await.unwrap())
}

/// Checks 2-7 and 9 on one backend.
async fn suite(o: Objects<Media>, label: &str) {
    let t = now();
    // 2. a staged put lands; the staged copy goes
    let blob = o.stage(b"hello".to_vec()).await.unwrap();
    assert_eq!(counts(&o).await, (0, 1));
    assert_eq!(o.land(put("k1", &blob), t).await, Answer::Landed);
    assert_eq!(counts(&o).await, (1, 0), "{label}: one object, nothing staged");
    assert_eq!(bytes(&o, "k1").await, b"hello");
    // 3. the same put again: landed, still one object
    assert_eq!(o.land(put("k1", &blob), t).await, Answer::Landed);
    assert_eq!(counts(&o).await, (1, 0), "{label}: a resend leaves exactly one object");
    // 4. a put over another object: refused, both kept
    let theirs = o.stage(b"other".to_vec()).await.unwrap();
    let Answer::Rejected(why) = o.land(put("k1", &theirs), t).await else { panic!("{label}: written once") };
    assert!(why.starts_with("ObjectExists"), "{why}");
    assert_eq!((bytes(&o, "k1").await, counts(&o).await), (b"hello".to_vec(), (1, 1)));
    assert_eq!(o.sweep_staged(Duration::ZERO, now() + 1_000_000).await.unwrap(), 1);
    assert_eq!(counts(&o).await, (1, 0), "{label}: the orphaned blob swept");
    // 5. the blob still staged and already copied: landed, the staged copy goes
    let again = o.stage(b"twice".to_vec()).await.unwrap();
    o.store().put(&Objects::<Media>::path("File", "k2"), PutPayload::from(b"twice".to_vec())).await.unwrap();
    assert_eq!(o.land(put("k2", &again), t).await, Answer::Landed);
    assert_eq!(counts(&o).await, (2, 0));
    // 6. never staged
    let Answer::Rejected(why) = o.land(put("k3", "no-such-blob"), t).await else { panic!("{label}: nothing staged") };
    assert!(why.starts_with("StagedMissing"), "{why}");
    // 9. the read by key, the listing, and an upload never confirmed
    let key = vec![("key".to_string(), Value::Text("k2".into()))];
    let read = o.read("File", &key, t).await.unwrap().expect("k2 is stored");
    assert!(read.contains(&("size".into(), Value::Int(5))), "{read:?}");
    assert_eq!(o.read("File", &[("key".into(), Value::Text("k9".into()))], t).await, Ok(None));
    // the listing names kinds through the catalog's registry, installed on the thread polling it
    let listed = std::thread::scope(|s| s.spawn(|| Shop::catalog().with_registry(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(o.records(t)).map(|m| m.recs["File"].len()))).join().unwrap()).unwrap();
    assert_eq!(listed, 2, "{label}: the listing, staging left out");
    assert_eq!(o.older_than("File", Duration::ZERO, now() + 1_000_000).await.unwrap(), ["k1", "k2"]);
    assert!(o.older_than("File", Duration::from_secs(3600), now()).await.unwrap().is_empty());
    // 7. a delete is idempotent
    assert_eq!(o.land(delete("k2"), t).await, Answer::Landed);
    assert_eq!(o.land(delete("k2"), t).await, Answer::Landed, "{label}: gone already is landed");
    assert_eq!(o.read("File", &key, t).await, Ok(None));
    assert_eq!(counts(&o).await, (1, 0));
    println!("{label}: objects left {:?} (File, staging)", counts(&o).await);
}

fn local(name: &str) -> Objects<Media> {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("objects").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Objects::local(&dir).unwrap()
}

#[tokio::test]
async fn the_offer_is_what_the_backend_gives() {
    let promised = |a: &str| Shop::catalog().with_registry(|| mithaq::inspect::kind_info(a).and_then(|k| k.outside).map(|o| o.promises));
    let media = promised("File").unwrap();
    let versioned = mithaq::Promises { version_match: true, ..media };
    let (mem, fs) = (Objects::<Media>::in_memory().offer(), local("offer").offer());
    assert!(mithaq_planner::lacks(media, &mem).is_empty() && mithaq_planner::lacks(media, &fs).is_empty());
    assert!(mithaq_planner::lacks(versioned, &mem).is_empty());
    assert_eq!(mithaq_planner::lacks(versioned, &fs), ["version_match"], "the filesystem has no conditional update");
}

#[tokio::test]
async fn in_memory() {
    suite(Objects::in_memory(), "memory").await;
}

#[tokio::test]
async fn on_the_filesystem() {
    suite(local("suite"), "filesystem").await;
}

/// 8a. A blind replace overwrites whatever is there, on both backends; a resend lands once.
#[tokio::test]
async fn a_blind_replace_overwrites() {
    for (o, label) in [(Objects::<Media>::in_memory(), "memory"), (local("replace"), "filesystem")] {
        let first = o.stage(b"v1".to_vec()).await.unwrap();
        assert_eq!(o.land(put("k1", &first), 0).await, Answer::Landed);
        let second = o.stage(b"v2".to_vec()).await.unwrap();
        assert_eq!(o.land(replace("k1", &second, None), 0).await, Answer::Landed, "{label}");
        assert_eq!((bytes(&o, "k1").await, counts(&o).await), (b"v2".to_vec(), (1, 0)), "{label}: overwritten, the staged copy gone");
        assert_eq!(o.land(replace("k1", &second, None), 0).await, Answer::Landed, "{label}: a resend after silence, the blob gone");
        // over no object at all: written
        let third = o.stage(b"v3".to_vec()).await.unwrap();
        assert_eq!(o.land(replace("k2", &third, None), 0).await, Answer::Landed, "{label}");
        assert_eq!((bytes(&o, "k2").await, counts(&o).await), (b"v3".to_vec(), (2, 0)), "{label}");
    }
}

/// 8b. A replace naming the version it read: replaced while the version holds, refused
/// `VersionMismatch` once it moved (or the object is gone); a resend after silence lands once;
/// refused `NotSupported` on the filesystem.
#[tokio::test]
async fn a_replace_naming_its_version_lands_only_while_it_holds() {
    let o = Objects::<Media>::in_memory();
    let first = o.stage(b"v1".to_vec()).await.unwrap();
    assert_eq!(o.land(put("k1", &first), 0).await, Answer::Landed);
    let v1 = version(&o, "k1").await;
    // T1 A reads k1 at v1; T2 B overwrites k1; T3 A's replace naming v1 is refused, B's kept
    let theirs = o.stage(b"theirs".to_vec()).await.unwrap();
    let ours = o.stage(b"ours".to_vec()).await.unwrap();
    assert_eq!(o.land(replace("k1", &theirs, None), 0).await, Answer::Landed);
    let Answer::Rejected(why) = o.land(replace("k1", &ours, Some(&v1)), 0).await else { panic!("the version moved") };
    assert!(why.starts_with("VersionMismatch"), "{why}");
    assert_eq!((bytes(&o, "k1").await, counts(&o).await), (b"theirs".to_vec(), (1, 1)), "B's object kept, ours still staged");
    // at the version now stored: replaced
    let v2 = version(&o, "k1").await;
    assert_eq!(o.land(replace("k1", &ours, Some(&v2)), 0).await, Answer::Landed);
    assert_eq!((bytes(&o, "k1").await, counts(&o).await), (b"ours".to_vec(), (1, 0)));
    // a resend after silence: the blob gone, landed once
    assert_eq!(o.land(replace("k1", &ours, Some(&v2)), 0).await, Answer::Landed);
    // a resend whose first send landed before its staged copy was removed: the object holds
    // the staged bytes, so the version conflict is the first send's own write
    let again = o.stage(b"again".to_vec()).await.unwrap();
    let v3 = version(&o, "k1").await;
    o.store().put(&Objects::<Media>::path("File", "k1"), PutPayload::from_static(b"again")).await.unwrap();
    assert_eq!(o.land(replace("k1", &again, Some(&v3)), 0).await, Answer::Landed);
    assert_eq!(counts(&o).await, (1, 0));
    // the object gone: refused
    let late = o.stage(b"late".to_vec()).await.unwrap();
    let v4 = version(&o, "k1").await;
    assert_eq!(o.land(delete("k1"), 0).await, Answer::Landed);
    let Answer::Rejected(why) = o.land(replace("k1", &late, Some(&v4)), 0).await else { panic!("the object is gone") };
    assert!(why.starts_with("VersionMismatch"), "{why}");
    assert_eq!(counts(&o).await, (0, 1));
    // the filesystem cannot replace by version: refused, nothing written
    let fs = local("versions");
    let Answer::Rejected(why) = fs.land(replace("k1", "b", Some(&v1)), 0).await else { panic!("no version match on the filesystem") };
    assert!(why.starts_with("NotSupported"), "{why}");
    assert_eq!(fs.count("").await.unwrap(), 0);
}

fn replace(key: &str, blob: &str, version: Option<&str>) -> Landing {
    let k = ("key".to_string(), Value::Text(key.into()));
    Landing::Replace { kind: "File".into(), key: vec![k.clone()], values: vec![k, ("staged".into(), Value::Text(blob.into())), ("size".into(), Value::Int(0))], version: version.map(String::from), deadline: None }
}

async fn version(o: &Objects<Media>, key: &str) -> String {
    let f = o.read("File", &[("key".into(), Value::Text(key.into()))], 0).await.unwrap().unwrap();
    match f.into_iter().find(|(n, _)| n == "version").map(|(_, v)| v) {
        Some(Value::Text(v)) => v,
        v => panic!("no version: {v:?}"),
    }
}

#[tokio::test]
async fn no_answer_in_time_is_silence() {
    let slow = object_store::throttle::ThrottledStore::new(object_store::memory::InMemory::new(), object_store::throttle::ThrottleConfig { wait_put_per_call: Duration::from_millis(300), ..Default::default() });
    let o = Objects::<Media>::new(Arc::new(slow)).answering_within(Duration::from_millis(50));
    o.store().put(&Path::from("staging/b"), PutPayload::from_static(b"x")).await.unwrap();
    // the copy itself is not throttled; a put through the slow path is
    assert_eq!(o.land(replace("k1", "b", None), 0).await, Answer::Silence);
}

/// The adapter declares its bound, and the relay's startup check refuses one that is not shorter
/// than the send timeout (25 s under the default 30 s hold).
#[test]
fn a_bound_not_under_the_send_timeout_is_refused_at_startup() {
    use mithaq_runtime::outside::Outsides;
    let send = Duration::from_secs(25);
    let o = Objects::<Media>::in_memory();
    assert_eq!(o.answers_within(), Some(Duration::from_secs(10)));
    assert_eq!(Outsides::default().with(o).check_send_timeout(send), Ok(()));
    let e = Outsides::default().with(Objects::<Media>::in_memory().answering_within(send)).check_send_timeout(send).unwrap_err();
    assert!(e.contains("may answer after 25s, which is not shorter than the relay's send timeout of 25s"), "{e}");
}

#[test]
fn each_error_maps_to_its_answer() {
    use mithaq_objects::answer;
    use object_store::Error;
    let src = || -> Box<dyn std::error::Error + Send + Sync> { "x".into() };
    assert_eq!(answer(&Error::Generic { store: "S", source: src() }), Answer::Silence);
    assert!(matches!(answer(&Error::Precondition { path: "p".into(), source: src() }), Answer::Rejected(w) if w.starts_with("VersionMismatch")));
    assert!(matches!(answer(&Error::AlreadyExists { path: "p".into(), source: src() }), Answer::Rejected(w) if w.starts_with("ObjectExists")));
    assert!(matches!(answer(&Error::PermissionDenied { path: "p".into(), source: src() }), Answer::Rejected(_)));
    assert!(matches!(answer(&Error::Unauthenticated { path: "p".into(), source: src() }), Answer::Rejected(_)));
    assert!(matches!(answer(&Error::NotImplemented), Answer::Rejected(_)));
}

/// 11. The same checks on an S3-compatible store, with conditional puts by ETag, and a direct
/// upload through a signed URL.
#[cfg(feature = "s3")]
#[tokio::test]
async fn on_an_s3_compatible_store() {
    use futures_util::TryStreamExt;
    use object_store::aws::{AmazonS3Builder, S3ConditionalPut};
    let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    let (Some(endpoint), Some(bucket), Some(id), Some(secret)) = (var("MITHAQ_S3_ENDPOINT"), var("MITHAQ_S3_BUCKET"), var("MITHAQ_S3_ACCESS_KEY_ID"), var("MITHAQ_S3_SECRET_ACCESS_KEY")) else {
        eprintln!("skipped: MITHAQ_S3_ENDPOINT, MITHAQ_S3_BUCKET, MITHAQ_S3_ACCESS_KEY_ID and MITHAQ_S3_SECRET_ACCESS_KEY are not all set");
        return;
    };
    let s3 = Arc::new(
        AmazonS3Builder::new()
            .with_endpoint(&endpoint)
            .with_bucket_name(bucket)
            .with_access_key_id(id)
            .with_secret_access_key(secret)
            .with_region(var("MITHAQ_S3_REGION").unwrap_or_else(|| "us-east-1".into()))
            .with_allow_http(endpoint.starts_with("http://"))
            .with_conditional_put(S3ConditionalPut::ETagMatch)
            .build()
            .expect("an S3-compatible store"),
    );
    for prefix in ["File", "staging"] {
        let old: Vec<_> = s3.list(Some(&Path::from(prefix))).try_collect().await.unwrap();
        for m in old {
            s3.delete(&m.location).await.unwrap();
        }
    }
    let o = Objects::<Media>::new(s3.clone()).version_match().signing_with(s3);
    suite(o.clone(), "s3").await;
    // a direct upload: the client PUTs to the signed URL, then the read by key finds it
    let url = o.upload_url("File", "up1", Duration::from_secs(60)).await.unwrap();
    let put = std::process::Command::new("curl").args(["-sf", "-X", "PUT", "--data-binary", "client", &url]).status().expect("curl runs");
    assert!(put.success(), "the signed URL takes the PUT");
    let read = o.read("File", &[("key".into(), Value::Text("up1".into()))], now()).await.unwrap().expect("uploaded");
    assert!(read.contains(&("size".into(), Value::Int(6))), "{read:?}");
    println!("s3: direct upload read back, (File, staging) = {:?}", counts(&o).await);
}

/// An upload URL is signed locally, with no server: the object's path, its expiry, a signature.
#[cfg(feature = "s3")]
#[tokio::test]
async fn an_upload_url_names_the_object_and_its_expiry() {
    let s3 = Arc::new(object_store::aws::AmazonS3Builder::new().with_endpoint("http://127.0.0.1:1").with_bucket_name("b").with_access_key_id("id").with_secret_access_key("secret").with_region("us-east-1").with_allow_http(true).build().unwrap());
    let unsigned = Objects::<Media>::new(s3.clone());
    assert!(matches!(unsigned.upload_url("File", "up1", Duration::from_secs(60)).await, Err(object_store::Error::NotImplemented)), "no signer, no URL");
    let url = unsigned.signing_with(s3).upload_url("File", "up1", Duration::from_secs(60)).await.unwrap();
    for part in ["http://127.0.0.1:1/b/File/up1?", "X-Amz-Expires=60", "X-Amz-Signature="] {
        assert!(url.contains(part), "{part} in {url}");
    }
}
