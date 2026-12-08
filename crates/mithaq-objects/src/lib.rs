//! The adapter of an outside store that is an object store: any store the `object_store` crate
//! reaches (an S3-compatible store, GCS, Azure, a local filesystem, memory) kept as
//! [`OutsideStore`] for a store declared in the deed crate.
//!
//! ```ignore
//! #[store(keeper = objects, once_per_key, written_once, readable)]
//! pub struct Media;
//!
//! #[kind(in = Media, ids = natural)]
//! pub struct File { #[key] pub key: FileKey, pub staged: BlobId, pub size: i64 }
//!
//! let media = Objects::<Media>::new(Arc::new(backend));      // any `Arc<dyn ObjectStore>`
//! let app = Shop::connect(pool).with(media.clone()).await?;
//! ```
//!
//! # Where an object lives
//!
//! A record of kind `File` at key `k` is the object `File/<k>` ([`Objects::path`]). A staged blob
//! is the object `staging/<blob id>`.
//!
//! # What each write does
//!
//! - **Insert** (an effect's step `File::insert(..)`): the insert names its staged blob in the
//!   field `staged`. The adapter copies `staging/<blob>` to `File/<k>` only if no object is
//!   there (`copy_if_not_exists`; where the backend lacks it, a read of the blob and a
//!   `PutMode::Create`), then removes the staged copy.
//!   - An object already at `File/<k>` with the same bytes is [`Answer::Landed`]: a resend after
//!     silence lands once.
//!   - An object already there with other bytes is [`Answer::Rejected`] (`ObjectExists`).
//!   - A staged blob already gone with an object at `File/<k>` is `Landed`. The staged copy is
//!     removed only after its copy landed, so this is a resend whose first send landed and lost
//!     its answer.
//! - **Replace** (a step `File::put(..)`, or a deed deciding in the store that updates a record
//!   it read): the field `staged` names the new bytes' blob. With no version, the object at
//!   `File/<k>` is overwritten whatever is there (`PutMode::Overwrite`). Naming a version (the
//!   landing's `version`: the version the deed read, or a step's field `version`), with
//!   [`Objects::version_match`], it is replaced only while its version is that one
//!   (`PutMode::Update`); otherwise `Rejected` (`VersionMismatch`), an object gone included.
//!   - A resend after silence lands once: a successful replace records a receipt (`landed/<blob>`)
//!     before removing the staged copy, so a resend whose staged blob is gone still returns
//!     `Landed`, while a never-staged or pre-swept blob is refused `StagedMissing` even when an
//!     older object already exists at `File/<k>`. A version conflict where the object already holds
//!     the staged bytes is also `Landed` (the first send landed, its staged copy not yet removed).
//!   - Naming a version on a backend without [`Objects::version_match`] is `Rejected`
//!     (`NotSupported`).
//! - **Delete**: removes `File/<k>`. An object already gone is `Landed`: a delete is idempotent.
//! - **Read by key** ([`OutsideStore::read`]): one `HEAD` of `File/<k>`. The record's fields are
//!   its key, `size` (bytes), `version` (the backend's ETag) and `written_at` (µs since the Unix
//!   epoch).
//! - **Listing** ([`OutsideStore::records`]): only for a deed's selection over the store. It
//!   lists every object (async, bounded by [`Objects::answering_within`]); its cost grows with
//!   the store. Read by key where you can.
//!
//! # Answers
//!
//! | The backend's result | Answer |
//! |---|---|
//! | done | `Landed` |
//! | `AlreadyExists` on an insert | `Landed` when the stored object has the staged bytes, else `Rejected("ObjectExists: ..")` |
//! | `Precondition` or `NotFound` on a replace naming a version (the object moved, or is gone) | `Rejected("VersionMismatch: ..")`, unless the object holds the staged bytes (`Landed`) |
//! | `NotFound` on a delete | `Landed` |
//! | `NotFound` of the staged blob, with no object at the key | `Rejected("StagedMissing: ..")` |
//! | `PermissionDenied`, `Unauthenticated`, `InvalidPath`, `NotSupported`, `NotImplemented`, `UnknownConfigurationKey`, `NotModified` | `Rejected` (the store definitely did not act) |
//! | no answer within [`Objects::answering_within`] (default 10 s), `Generic` (a network or server error), any other error | `Silence` (the store may or may not have acted) |
//!
//! A `Generic` error also covers an HTTP refusal the backend does not classify. It is taken
//! as silence, the safe side: under `keep_asking` the step is sent again, and the conditional
//! create makes that second send land at most once.
//!
//! # Where the bytes wait: the staging area
//!
//! A deed's commit never carries an object's bytes; it carries the blob id that names them.
//!
//! 1. Before running the deed, the application's handler puts the bytes under a fresh key,
//!    `staging/<blob id>`, with [`Objects::stage`]. It returns the id.
//! 2. The deed sends its step with that id (`File::new().key(k).staged(blob)`). The step and its
//!    mark commit with the decision.
//! 3. The relay sends the step: the adapter copies the blob to `File/<k>`, then removes the staged
//!    copy.
//!
//! A crash at any point leaves at most an orphaned staged blob.
//! - Before step 2 commits (a crash, or a refusal of the deed): the staged blob is orphaned.
//! - Between the copy and the removal: the object is stored and the staged blob orphaned. The
//!   resend after silence finds the object, and either compares it with the blob (blob still
//!   there) or takes it as landed (blob gone).
//! - A refused step (`ObjectExists`): the staged blob stays, orphaned.
//!
//! [`Objects::sweep_staged`] removes staged blobs older than a bound. Keep that bound longer than
//! the longest a step may wait to be sent (its effect's `stuck_after`). A blob swept before its
//! step lands makes the step `StagedMissing`, refused, unless an object is already at its key.
//!
//! # Direct upload: the client puts the object
//!
//! `Objects::upload_url` (feature `cloud`, where the backend signs URLs) gives the client a URL
//! to `PUT` the object at `File/<k>` until it expires. A deed `confirm_upload` then reads
//! `File::key(k)` (one `HEAD`) and records it, or refuses `NotUploaded`:
//!
//! ```ignore
//! #[deed]
//! pub fn confirm_upload(world: &World<Shop>, req: ConfirmUpload) -> Result<(), Refuse> {
//!     let f = world.snapshot(File::key(req.key), "an object is written once, and only this application removes it")
//!         .ok_or(Refuse::NotUploaded)?;
//!     world.insert(Upload::new().key(req.key).size(f.size));
//!     Ok(())
//! }
//! ```
//!
//! The read is a `snapshot`: the deed commits in the database, where no lock or validation
//! protects a read of the object store (the checker refuses a plain read, `readElsewhere`). The
//! staleness is safe here because an object is written once and only this application's own
//! effect removes it. The key written comes from the request, not from the snapshot (a key
//! copied from a snapshot is refused, `readsFact`). Uploads never confirmed
//! are found by [`Objects::older_than`]: each key it returns whose record the application does
//! not hold is removed by a deed that sends the delete (the store's effect, as for any file).
//! Keep that bound longer than the URL's expiry plus the time a confirmation may take.
//!
//! # Which backend gives what
//!
//! | Backend | conditional create (`written_once`, `once_per_key`) | `version_match` | signed upload URL |
//! |---|---|---|---|
//! | `InMemory` | yes | yes | no |
//! | `LocalFileSystem` | yes (a hard link that refuses an existing file) | no: `PutMode::Update` is not implemented | no |
//! | S3-compatible (`AmazonS3`) | with `with_conditional_put(S3ConditionalPut::ETagMatch)` (or `copy_if_not_exists` configured) | with `ETagMatch` | yes (`Signer`) |
//! | GCS, Azure (per `object_store`'s docs; not tested here) | yes | yes | yes (`Signer`) |
//!
//! `object_store` 0.12 has no conditional delete (`ObjectStore::delete` takes no version), so a
//! delete never names a version. The offer ([`Objects::offer`]) declares `version_match` only
//! where [`Objects::version_match`] was called: call it only on a backend of the table that
//! gives it.
//!
//! # What `version_match` buys a design
//!
//! Two shapes, and nothing wider:
//!
//! - A deed deciding in the object store itself (`World<Media>`) that reads one record by key and,
//!   on every path that writes, only replaces that record: the runtime sends the version it read
//!   with the replace, so the replace lands only where the record still stands as read. The
//!   planner credits that as the deed's read-set validation.
//! - A deed deciding elsewhere (in the database) that reads a record with `world.snapshot` and
//!   sends a step replacing it at the version read (`File::put(..version(f.version))`), under an
//!   effect with a rejection ending: the step lands only at that version, and the checker keeps
//!   the version where it lands (`keptAtLanding`). A conflict is answered by the rejection ending
//!   after the deed committed, never by refusing the deed. Any other read of the object store
//!   from such a deed gets no protection from `version_match`.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use futures_util::TryStreamExt;
use mithaq::inspect::{kind_info, Value};
use mithaq::{Arena, Promises};
use mithaq_planner::Offer;
use mithaq_runtime::outside::{Answer, Fields, Landing, OutsideStore};
use mithaq_runtime::{rec, Memory};
use object_store::path::Path;
use object_store::{Error, ObjectMeta, ObjectStore, PutMode, PutOptions, PutPayload, UpdateVersion};

pub use object_store;

/// The prefix staged blobs are put under (`staging/<blob>`).
///
/// For S3-compatible backends, grant IAM `s3:PutObject`, `s3:GetObject`, `s3:DeleteObject`, and
/// `s3:ListBucket` on both `<STAGING>/*` and `<LANDED>/*` alongside your record kind prefixes.
pub const STAGING: &str = "staging";

/// The prefix landed-replace receipts are put under (`landed/<blob>`), swept alongside
/// [`STAGING`] by [`Objects::sweep_staged`].
///
/// For S3-compatible backends, grant IAM `s3:PutObject`, `s3:GetObject`, `s3:DeleteObject`, and
/// `s3:ListBucket` on `<LANDED>/*` alongside `<STAGING>/*`.
pub const LANDED: &str = "landed";

/// The object-store adapter of the store `A`. Clones share the backend.
pub struct Objects<A> {
    store: Arc<dyn ObjectStore>,
    version_match: bool,
    within: Duration,
    #[cfg(feature = "cloud")]
    signer: Option<Arc<dyn object_store::signer::Signer>>,
    at: PhantomData<fn() -> A>,
}

impl<A> Clone for Objects<A> {
    fn clone(&self) -> Self {
        Objects {
            store: self.store.clone(),
            version_match: self.version_match,
            within: self.within,
            #[cfg(feature = "cloud")]
            signer: self.signer.clone(),
            at: PhantomData,
        }
    }
}

impl<A: Arena> Objects<A> {
    /// The adapter over `store`. It offers the conditional create, the idempotent delete and the
    /// read by key; not `version_match` ([`Objects::version_match`]).
    pub fn new(store: Arc<dyn ObjectStore>) -> Self {
        Objects {
            store,
            version_match: false,
            within: Duration::from_secs(10),
            #[cfg(feature = "cloud")]
            signer: None,
            at: PhantomData,
        }
    }

    /// An in-memory store (tests), with its version match.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(object_store::memory::InMemory::new())).version_match()
    }

    /// A store in the directory `dir` (which must exist). It has no version match.
    pub fn local(dir: impl AsRef<std::path::Path>) -> Result<Self, Error> {
        Ok(Self::new(Arc::new(object_store::local::LocalFileSystem::new_with_prefix(dir)?)))
    }

    /// The backend replaces an object only while its version is the one named
    /// (`PutMode::Update`): the offer then gives `version_match`. Only for a backend that does
    /// (see the crate's table).
    pub fn version_match(mut self) -> Self {
        self.version_match = true;
        self
    }

    /// How long a write may take before it is taken as silence (default 10 s). It is the
    /// adapter's declared bound (`OutsideStore::answers_within`): the relay refuses to start
    /// where it is not shorter than its send timeout (`Relay::send_timeout` in `mithaq-pg`, the
    /// row hold minus 5 s: 25 s by default).
    pub fn answering_within(mut self, d: Duration) -> Self {
        self.within = d;
        self
    }

    /// Signs upload URLs with `signer` (the backend itself, for one that implements `Signer`).
    #[cfg(feature = "cloud")]
    pub fn signing_with(mut self, signer: Arc<dyn object_store::signer::Signer>) -> Self {
        self.signer = Some(signer);
        self
    }

    /// The backend.
    pub fn store(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }

    /// Where the record of `kind` at `key` lives: `<kind>/<key>`, the key one path part (a `/` in
    /// it is escaped).
    pub fn path(kind: &str, key: &str) -> Path {
        Path::from_iter([kind, key])
    }

    /// Where the staged blob `blob` lives: `staging/<blob>`.
    pub fn staged(blob: &str) -> Path {
        Path::from_iter([STAGING, blob])
    }

    /// Where the landed-replace receipt for `blob` lives: `landed/<blob>`.
    fn landed(blob: &str) -> Path {
        Path::from_iter([LANDED, blob])
    }

    /// Puts `bytes` under a fresh staging key and returns its blob id (a random UUID, as text), for
    /// the step that names it (`File::new().key(k).staged(BlobId(id))`). Called by the handler
    /// before it runs the deed.
    pub async fn stage(&self, bytes: impl Into<PutPayload>) -> Result<String, Error> {
        let blob = fresh_id();
        self.store.put(&Self::staged(&blob), bytes.into()).await?;
        Ok(blob)
    }

    /// Removes the staged blobs (and expired landed-replace receipts) written more than `age`
    /// before `now` (µs since the Unix epoch), and returns how many staged blobs were removed. Run
    /// it on a schedule, `age` longer than any step may wait to be sent.
    pub async fn sweep_staged(&self, age: Duration, now: i64) -> Result<usize, Error> {
        let old = self.older(&Path::from(STAGING), age, now).await?;
        for m in &old {
            ignore_gone(self.store.delete(&m.location).await)?;
        }
        let old_receipts = match self.older(&Path::from(LANDED), age, now).await {
            Ok(rs) => rs,
            Err(Error::NotFound { .. }) => Vec::new(),
            Err(e) => return Err(e),
        };
        for m in &old_receipts {
            ignore_gone(self.store.delete(&m.location).await)?;
        }
        Ok(old.len())
    }

    /// The keys, sorted, of the objects of `kind` written more than `age` before `now`: the candidates of
    /// a sweep of uploads never confirmed (the application removes those it holds no record of).
    pub async fn older_than(&self, kind: &str, age: Duration, now: i64) -> Result<Vec<String>, Error> {
        let old = self.older(&Path::from_iter([kind]), age, now).await?;
        let mut keys: Vec<String> = old.iter().filter_map(|m| m.location.parts().nth(1).map(|p| p.as_ref().to_string())).collect();
        keys.sort();
        Ok(keys)
    }

    /// The number of objects under `prefix` (`"File"`, `"staging"`, or `""` for all).
    pub async fn count(&self, prefix: &str) -> Result<usize, Error> {
        let p = (!prefix.is_empty()).then(|| Path::from(prefix));
        Ok(self.store.list(p.as_ref()).try_collect::<Vec<_>>().await?.len())
    }

    /// A URL the client `PUT`s the object of `kind` at `key` to, valid for `expires_in`. Only on a
    /// backend that signs (`Objects::signing_with`).
    #[cfg(feature = "cloud")]
    pub async fn upload_url(&self, kind: &str, key: &str, expires_in: Duration) -> Result<String, Error> {
        let signer = self.signer.as_ref().ok_or(Error::NotImplemented)?;
        Ok(signer.signed_url(http::Method::PUT, &Self::path(kind, key), expires_in).await?.to_string())
    }

    async fn older(&self, prefix: &Path, age: Duration, now: i64) -> Result<Vec<ObjectMeta>, Error> {
        let cut = now - age.as_micros() as i64;
        let all: Vec<ObjectMeta> = self.store.list(Some(prefix)).try_collect().await?;
        Ok(all.into_iter().filter(|m| m.last_modified.timestamp_micros() < cut).collect())
    }

    /// The insert of the staged `blob` at `to`.
    async fn insert(&self, to: &Path, blob: &str) -> Result<Answer, Error> {
        let from = Self::staged(blob);
        let copied = match self.store.copy_if_not_exists(&from, to).await {
            Err(Error::NotImplemented | Error::NotSupported { .. }) => self.create(&from, to).await,
            r => r,
        };
        match copied {
            Ok(()) => {}
            Err(Error::AlreadyExists { .. }) => {
                if !self.same(&from, to).await? {
                    return Ok(Answer::Rejected(format!("ObjectExists: `{to}` holds another object")));
                }
            }
            Err(Error::NotFound { .. }) => return self.gone(to, blob).await,
            Err(e) => return Err(e),
        }
        // the staged copy goes once the object is stored; a failure here leaves it to the sweep
        let _ = self.store.delete(&from).await;
        Ok(Answer::Landed)
    }

    /// The replace of the object at `to` by the staged `blob`: whatever is there
    /// (`PutMode::Overwrite`), or, naming a `version`, only while the object is at that version
    /// (`PutMode::Update`).
    async fn replace(&self, to: &Path, blob: &str, version: Option<String>) -> Result<Answer, Error> {
        if version.is_some() && !self.version_match {
            return Ok(Answer::Rejected("NotSupported: this backend does not replace by version".into()));
        }
        let from = Self::staged(blob);
        let bytes = match self.store.get(&from).await {
            Ok(g) => g.bytes().await?,
            Err(Error::NotFound { .. }) => return self.replace_receipt(to, blob).await,
            Err(e) => return Err(e),
        };
        let mode = match version {
            Some(v) => PutMode::Update(UpdateVersion { e_tag: Some(v), version: None }),
            None => PutMode::Overwrite,
        };
        match self.store.put_opts(to, bytes.clone().into(), PutOptions { mode, ..Default::default() }).await {
            Ok(_) => {}
            // the object moved since the version was read, or is gone; unless it already holds
            // our bytes (a resend after silence whose first send landed, its staged copy not yet
            // removed). Compare directly against the in-memory `bytes` we already read from `from`
            // (never re-fetching `from`), so concurrent deletion of `staging/<blob>` cannot trick
            // this check into returning `Ok(true)` on a deleted or overwritten `to`. Any transient
            // storage/I/O error from `same_bytes` propagates as `Err` (mapped to `Answer::Silence`).
            Err(e @ (Error::Precondition { .. } | Error::NotFound { .. })) => {
                if !self.same_bytes(&bytes, to).await? {
                    return Ok(Answer::Rejected(format!("VersionMismatch: {e}")));
                }
            }
            Err(e) => return Err(e),
        }
        // Record a receipt under `landed/<blob>` BEFORE deleting `staging/<blob>` so a resend
        // after silence proves this exact blob landed at `to`, while a never-staged or pre-swept
        // blob is refused `StagedMissing` even if an older object already lives at `to`.
        let receipt = PutPayload::from(to.as_ref().as_bytes().to_vec());
        if self.store.put(&Self::landed(blob), receipt).await.is_ok() {
            let _ = self.store.delete(&from).await;
        }
        Ok(Answer::Landed)
    }

    /// The answer where the staged blob is gone during a `replace()`: landed ONLY if our receipt
    /// `landed/<blob>` proves this exact blob previously landed at `to`; otherwise `StagedMissing`
    /// (never trusting `HEAD to`, since `to` already holds an older version before a replace).
    async fn replace_receipt(&self, to: &Path, blob: &str) -> Result<Answer, Error> {
        match self.store.get(&Self::landed(blob)).await {
            Ok(g) => {
                let recorded = g.bytes().await?;
                if recorded.as_ref() == to.as_ref().as_bytes() {
                    Ok(Answer::Landed)
                } else {
                    Ok(Answer::Rejected(format!(
                        "StagedMissing: the blob `{blob}` is not staged for `{to}`"
                    )))
                }
            }
            Err(Error::NotFound { .. }) => Ok(Answer::Rejected(format!(
                "StagedMissing: the blob `{blob}` is not staged (never staged, or swept before its step was sent)"
            ))),
            Err(e) => Err(e),
        }
    }

    /// Streams `to` chunk by chunk and compares it against the already-read `expected` bytes.
    /// Returns `Ok(false)` when `to` is missing or differs, and propagates any storage/I/O error.
    async fn same_bytes(&self, expected: &[u8], to: &Path) -> Result<bool, Error> {
        let stored = match self.store.get(to).await {
            Ok(g) => g,
            Err(Error::NotFound { .. }) => return Ok(false),
            Err(e) => return Err(e),
        };
        if stored.meta.size != expected.len() as u64 {
            return Ok(false);
        }
        let mut s = stored.into_stream();
        let mut off = 0usize;
        while let Some(chunk) = s.try_next().await? {
            if chunk.is_empty() {
                continue;
            }
            let end = match off.checked_add(chunk.len()) {
                Some(e) if e <= expected.len() => e,
                _ => return Ok(false),
            };
            if &expected[off..end] != chunk.as_ref() {
                return Ok(false);
            }
            off = end;
        }
        Ok(off == expected.len())
    }

    /// The answer where the staged blob is gone: landed where an object is at `to` (the blob goes
    /// only after its copy landed: this is a resend), else refused.
    async fn gone(&self, to: &Path, blob: &str) -> Result<Answer, Error> {
        match self.store.head(to).await {
            Ok(_) => Ok(Answer::Landed),
            Err(Error::NotFound { .. }) => Ok(Answer::Rejected(format!("StagedMissing: the blob `{blob}` is not staged (never staged, or swept before its step was sent)"))),
            Err(e) => Err(e),
        }
    }

    /// The conditional create by a read of the blob, where the backend has no `copy_if_not_exists`.
    async fn create(&self, from: &Path, to: &Path) -> Result<(), Error> {
        let bytes = self.store.get(from).await?.bytes().await?;
        self.store.put_opts(to, bytes.into(), PutOptions { mode: PutMode::Create, ..Default::default() }).await.map(|_| ())
    }

    /// Does `to` hold the bytes staged at `from`? A blob gone is taken as yes (see the crate's
    /// docs: the staged copy goes only after the copy). A missing target (`to`) is `Ok(false)`,
    /// while any storage/I/O error propagates as `Err`.
    ///
    /// Compares sizes first, then streams both objects chunk by chunk in O(1) memory instead of
    /// buffering full object bodies into RAM.
    async fn same(&self, from: &Path, to: &Path) -> Result<bool, Error> {
        let staged = match self.store.get(from).await {
            Ok(g) => g,
            Err(Error::NotFound { .. }) => return Ok(true),
            Err(e) => return Err(e),
        };
        let stored = match self.store.get(to).await {
            Ok(g) => g,
            Err(Error::NotFound { .. }) => return Ok(false),
            Err(e) => return Err(e),
        };
        if staged.meta.size != stored.meta.size {
            return Ok(false);
        }
        let mut s1 = staged.into_stream();
        let mut s2 = stored.into_stream();
        let mut c1 = s1.try_next().await?;
        let mut c2 = s2.try_next().await?;
        let (mut off1, mut off2) = (0usize, 0usize);
        loop {
            while let Some(b) = &c1 {
                if off1 < b.len() {
                    break;
                }
                c1 = s1.try_next().await?;
                off1 = 0;
            }
            while let Some(b) = &c2 {
                if off2 < b.len() {
                    break;
                }
                c2 = s2.try_next().await?;
                off2 = 0;
            }
            match (&c1, &c2) {
                (None, None) => return Ok(true),
                (Some(b1), Some(b2)) => {
                    let n = (b1.len() - off1).min(b2.len() - off2);
                    if b1[off1..off1 + n] != b2[off2..off2 + n] {
                        return Ok(false);
                    }
                    off1 += n;
                    off2 += n;
                }
                _ => return Ok(false),
            }
        }
    }

    async fn land_now(&self, write: &Landing) -> Result<Answer, Error> {
        let Some(key) = write.key_text() else { return Ok(Answer::Rejected("InvalidPath: a write with no key".into())) };
        match write {
            Landing::Insert { kind, .. } => {
                let Some(Value::Text(blob)) = write.get("staged") else {
                    return Ok(Answer::Rejected(format!("an insert of `{kind}` names its staged blob in the field `staged`")));
                };
                self.insert(&Self::path(kind, &key), blob).await
            }
            Landing::Replace { kind, version, .. } => {
                let Some(Value::Text(blob)) = write.get("staged") else {
                    return Ok(Answer::Rejected(format!("a replace of `{kind}` names its staged blob in the field `staged`")));
                };
                self.replace(&Self::path(kind, &key), blob, version.clone()).await
            }
            Landing::Delete { kind, .. } => {
                ignore_gone(self.store.delete(&Self::path(kind, &key)).await)?;
                Ok(Answer::Landed)
            }
            // never sent here: the adapter offers no `cancel_wins`; silence is never an answer
            Landing::Cancel { .. } => Ok(Answer::Silence),
        }
    }
}

/// The backend's error as an answer (the crate's table).
pub fn answer(e: &Error) -> Answer {
    match e {
        Error::Precondition { .. } => Answer::Rejected(format!("VersionMismatch: {e}")),
        Error::AlreadyExists { .. } => Answer::Rejected(format!("ObjectExists: {e}")),
        Error::NotFound { .. }
        | Error::PermissionDenied { .. }
        | Error::Unauthenticated { .. }
        | Error::InvalidPath { .. }
        | Error::NotSupported { .. }
        | Error::NotImplemented
        | Error::UnknownConfigurationKey { .. }
        | Error::NotModified { .. } => Answer::Rejected(e.to_string()),
        _ => Answer::Silence,
    }
}

/// A delete of something already gone is done.
fn ignore_gone(r: Result<(), Error>) -> Result<(), Error> {
    match r {
        Err(Error::NotFound { .. }) => Ok(()),
        r => r,
    }
}

/// A cryptographically random UUID (v4) as text, from the OS CSPRNG (`getrandom`).
fn fresh_id() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("OS CSPRNG unavailable");
    // RFC 9562 version 4 (0100) and variant (10xx)
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let n = u128::from_be_bytes(b);
    let x = format!("{n:032x}");
    format!("{}-{}-{}-{}-{}", &x[..8], &x[8..12], &x[12..16], &x[16..20], &x[20..])
}

/// One object's record: its key, `size`, `version`, `written_at`.
fn fields(key: Vec<(String, Value)>, m: &ObjectMeta) -> Fields {
    let mut f = key;
    f.push(("size".into(), Value::Int(m.size as i64)));
    f.push(("version".into(), m.e_tag.clone().map_or(Value::Null, Value::Text)));
    f.push(("written_at".into(), Value::Int(m.last_modified.timestamp_micros())));
    f
}

impl<A: Arena> OutsideStore for Objects<A> {
    type Arena = A;

    /// A store declared `once_per_key, written_once, readable`, and `version_match` where the
    /// backend gives it ([`Objects::version_match`]).
    fn offer(&self) -> Offer {
        mithaq_planner::promised(Promises { once_per_key: true, written_once: true, readable: true, version_match: self.version_match, ..Default::default() })
    }

    /// [`Objects::answering_within`].
    fn answers_within(&self) -> Option<Duration> {
        Some(self.within)
    }

    async fn land(&self, write: Landing, _now: i64) -> Answer {
        match tokio::time::timeout(self.within, self.land_now(&write)).await {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => answer(&e),
            Err(_) => Answer::Silence,
        }
    }

    async fn read(&self, kind: &str, key: &[(String, Value)], _now: i64) -> Result<Option<Fields>, String> {
        let Some(text) = (Landing::Delete { kind: kind.into(), key: key.to_vec(), deadline: None }).key_text() else { return Ok(None) };
        let head = tokio::time::timeout(self.within, self.store.head(&Self::path(kind, &text))).await.map_err(|_| format!("no answer from the object store within {:?}", self.within))?;
        match head {
            Ok(m) => Ok(Some(fields(key.to_vec(), &m))),
            Err(Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    async fn records(&self, _now: i64) -> Result<Memory, String> {
        let listed: Vec<ObjectMeta> = tokio::time::timeout(self.within, self.store.list(None).try_collect())
            .await
            .map_err(|_| format!("no listing from the object store within {:?}", self.within))?
            .map_err(|e| e.to_string())?;
        let mut mem = Memory::default();
        for m in &listed {
            let parts: Vec<String> = m.location.parts().map(|p| p.as_ref().to_string()).collect();
            let [kind, key] = &parts[..] else { continue };
            let Some(info) = kind_info(kind).filter(|_| kind != STAGING && kind != LANDED) else { continue };
            let Some(field) = info.key.first() else { continue };
            let f = fields(vec![(field.to_string(), Value::Text(key.clone()))], m);
            mem.put(kind, rec(&f.iter().map(|(k, v)| (k.as_str(), v.clone())).collect::<Vec<_>>()));
        }
        Ok(mem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::fmt;
    use std::sync::atomic::{AtomicBool, Ordering};

    use bytes::Bytes;
    use futures_util::stream::{self, BoxStream};
    use object_store::{
        GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload, PutMultipartOptions,
        PutResult,
    };

    struct TestArena;
    impl Arena for TestArena {
        const NAME: &'static str = "TestMedia";
    }

    /// Mock wrapper over `InMemory` that can:
    /// - inject a transient `Error::Generic` I/O error on `get_opts` of target objects (`File/...`)
    /// - return multi-chunk streams with custom (mismatched) chunk sizes and empty chunks
    /// - inject a mid-stream I/O error on the final chunk of `File/...`
    #[derive(Debug)]
    struct TestStore {
        inner: object_store::memory::InMemory,
        fail_target_get: AtomicBool,
        fail_target_stream: AtomicBool,
        staging_chunk_size: usize,
        target_chunk_size: usize,
    }

    impl TestStore {
        fn new(staging_chunk_size: usize, target_chunk_size: usize) -> Self {
            Self {
                inner: object_store::memory::InMemory::new(),
                fail_target_get: AtomicBool::new(false),
                fail_target_stream: AtomicBool::new(false),
                staging_chunk_size,
                target_chunk_size,
            }
        }
    }

    impl fmt::Display for TestStore {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "TestStore")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for TestStore {
        async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult, Error> {
            self.inner.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &Path,
            opts: PutMultipartOptions,
        ) -> Result<Box<dyn MultipartUpload>, Error> {
            self.inner.put_multipart_opts(location, opts).await
        }

        async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult, Error> {
            let is_target = !location.as_ref().starts_with(STAGING) && !location.as_ref().starts_with(LANDED);
            if is_target && self.fail_target_get.load(Ordering::SeqCst) {
                return Err(Error::Generic {
                    store: "TestStore",
                    source: "injected transient storage I/O error".into(),
                });
            }
            let got = self.inner.get_opts(location, options).await?;
            let meta = got.meta.clone();
            let range = got.range.clone();
            let attributes = got.attributes.clone();
            let all = got.bytes().await?;
            let chunk_size = if is_target { self.target_chunk_size } else { self.staging_chunk_size };
            let mut parts: Vec<Result<Bytes, Error>> = Vec::new();
            let mut i = 0;
            while i < all.len() {
                let end = (i + chunk_size).min(all.len());
                parts.push(Ok(all.slice(i..end)));
                // interleave an empty chunk to exercise empty-chunk skipping in `same()`
                parts.push(Ok(Bytes::new()));
                i = end;
            }
            if is_target && self.fail_target_stream.load(Ordering::SeqCst) {
                parts.push(Err(Error::Generic {
                    store: "TestStore",
                    source: "injected mid-stream read error".into(),
                }));
            }
            let payload = GetResultPayload::Stream(Box::pin(stream::iter(parts)));
            Ok(GetResult { payload, meta, range, attributes })
        }

        async fn delete(&self, location: &Path) -> Result<(), Error> {
            self.inner.delete(location).await
        }

        fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta, Error>> {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult, Error> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy(&self, from: &Path, to: &Path) -> Result<(), Error> {
            self.inner.copy(from, to).await
        }

        async fn copy_if_not_exists(&self, from: &Path, to: &Path) -> Result<(), Error> {
            self.inner.copy_if_not_exists(from, to).await
        }
    }

    #[tokio::test]
    async fn replace_io_error_propagates_as_silence_not_version_mismatch() {
        let backend = Arc::new(TestStore::new(1024, 1024));
        let o = Objects::<TestArena>::new(backend.clone()).version_match();

        // Write v1 at File/k1 and capture its ETag/version.
        let b1 = o.stage(b"v1-body".to_vec()).await.unwrap();
        let to = Objects::<TestArena>::path("File", "k1");
        assert_eq!(o.insert(&to, &b1).await.unwrap(), Answer::Landed);
        let v1 = backend.inner.head(&to).await.unwrap().e_tag.expect("etag");

        // Overwrite File/k1 with v2 so v1 is stale (causing PutMode::Update(v1) -> Error::Precondition).
        let b2 = o.stage(b"v2-body".to_vec()).await.unwrap();
        assert_eq!(o.replace(&to, &b2, None).await.unwrap(), Answer::Landed);

        // Stage v3 and inject a transient I/O error on reading File/k1 inside `same()`.
        let b3 = o.stage(b"v3-body".to_vec()).await.unwrap();
        backend.fail_target_get.store(true, Ordering::SeqCst);

        // Direct `replace()` must propagate Err (never Ok(Answer::Rejected("VersionMismatch: ..."))).
        let direct = o.replace(&to, &b3, Some(v1.clone())).await;
        assert!(
            matches!(direct, Err(Error::Generic { .. })),
            "expected transient Error::Generic to propagate, got: {direct:?}"
        );

        // Through `OutsideStore::land`, it must map to `Answer::Silence` (never false VersionMismatch).
        let landing = Landing::Replace {
            kind: "File".into(),
            key: vec![("key".into(), Value::Text("k1".into()))],
            values: vec![
                ("key".into(), Value::Text("k1".into())),
                ("staged".into(), Value::Text(b3.clone())),
            ],
            version: Some(v1),
            deadline: None,
        };
        assert_eq!(
            o.land(landing, 0).await,
            Answer::Silence,
            "I/O error during replace() must produce Answer::Silence, never false VersionMismatch"
        );
    }

    #[tokio::test]
    async fn same_streams_multi_chunk_payloads_accurately() {
        // Use deliberately coprime chunk sizes (4_093 vs 16_381 bytes) so chunk boundaries never align.
        let backend = Arc::new(TestStore::new(4_093, 16_381));
        let o = Objects::<TestArena>::new(backend.clone()).version_match();

        let payload: Vec<u8> = (0..(256 * 1024)).map(|i| ((i * 31 + 17) & 0xff) as u8).collect();
        let to = Objects::<TestArena>::path("File", "big");
        backend.inner.put(&to, PutPayload::from(payload.clone())).await.unwrap();

        // Identical multi-chunk payload -> true
        let b_same = o.stage(payload.clone()).await.unwrap();
        assert!(o.same(&Objects::<TestArena>::staged(&b_same), &to).await.unwrap());

        // Differing only in the very last byte (same size!) -> false
        let mut diff_last = payload.clone();
        *diff_last.last_mut().unwrap() ^= 0xff;
        let b_diff = o.stage(diff_last).await.unwrap();
        assert!(!o.same(&Objects::<TestArena>::staged(&b_diff), &to).await.unwrap());

        // Different size -> false via fast metadata size check
        let b_short = o.stage(payload[..1000].to_vec()).await.unwrap();
        assert!(!o.same(&Objects::<TestArena>::staged(&b_short), &to).await.unwrap());

        // Missing target -> Ok(false)
        let missing_to = Objects::<TestArena>::path("File", "missing");
        assert!(!o.same(&Objects::<TestArena>::staged(&b_same), &missing_to).await.unwrap());

        // Missing staged blob -> Ok(true) (already removed after landing)
        assert!(o.same(&Objects::<TestArena>::staged("gone-blob"), &to).await.unwrap());

        // Mid-stream I/O error -> propagates as Err
        backend.fail_target_stream.store(true, Ordering::SeqCst);
        let err = o.same(&Objects::<TestArena>::staged(&b_same), &to).await;
        assert!(matches!(err, Err(Error::Generic { .. })), "expected stream error to propagate: {err:?}");
    }

    #[test]
    fn fresh_id_generates_unique_rfc9562_v4_uuids() {
        let mut seen = HashSet::with_capacity(1_000);
        for _ in 0..1_000 {
            let id = fresh_id();
            assert_eq!(id.len(), 36, "invalid UUID length: {id}");
            let bytes = id.as_bytes();
            for &hyphen in &[8usize, 13, 18, 23] {
                assert_eq!(bytes[hyphen], b'-', "missing hyphen at {hyphen}: {id}");
            }
            for (i, &c) in bytes.iter().enumerate() {
                if !matches!(i, 8 | 13 | 18 | 23) {
                    assert!(
                        matches!(c, b'0'..=b'9' | b'a'..=b'f'),
                        "non-hex char at {i} in {id}"
                    );
                }
            }
            assert_eq!(bytes[14], b'4', "UUID version nibble must be '4': {id}");
            assert!(
                matches!(bytes[19], b'8' | b'9' | b'a' | b'b'),
                "UUID variant nibble must be 8/9/a/b: {id}"
            );
            assert!(seen.insert(id), "duplicate UUID generated!");
        }
    }

    #[tokio::test]
    async fn replace_missing_or_swept_staged_blob_refuses_even_when_target_exists() {
        let o = Objects::<TestArena>::in_memory();
        let to = Objects::<TestArena>::path("File", "k1");

        // Write v1 at File/k1 and capture its ETag.
        let b1 = o.stage(b"v1-original".to_vec()).await.unwrap();
        assert_eq!(o.insert(&to, &b1).await.unwrap(), Answer::Landed);
        let v1 = o.store().head(&to).await.unwrap().e_tag.expect("etag");

        // 1. Never-staged blob on blind replace: must refuse StagedMissing (NEVER false Landed!).
        let ans = o.replace(&to, "never-staged-blob", None).await.unwrap();
        assert!(
            matches!(&ans, Answer::Rejected(msg) if msg.starts_with("StagedMissing")),
            "expected StagedMissing on blind replace with missing blob, got: {ans:?}"
        );

        // 2. Never-staged blob on versioned replace: must refuse StagedMissing.
        let ans = o.replace(&to, "never-staged-blob", Some(v1.clone())).await.unwrap();
        assert!(
            matches!(&ans, Answer::Rejected(msg) if msg.starts_with("StagedMissing")),
            "expected StagedMissing on versioned replace with missing blob, got: {ans:?}"
        );

        // 3. Staged blob swept before replace runs: must refuse StagedMissing, keeping v1 intact.
        let b2 = o.stage(b"v2-swept".to_vec()).await.unwrap();
        let future_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as i64
            + 60_000_000;
        assert_eq!(o.sweep_staged(Duration::ZERO, future_us).await.unwrap(), 1);
        let ans = o.replace(&to, &b2, None).await.unwrap();
        assert!(
            matches!(&ans, Answer::Rejected(msg) if msg.starts_with("StagedMissing")),
            "expected StagedMissing after blob was swept before replace, got: {ans:?}"
        );

        // Target still holds original v1 bytes.
        let stored = o.store().get(&to).await.unwrap().bytes().await.unwrap();
        assert_eq!(stored.as_ref(), b"v1-original");

        // 4. Legitimate replace writes v2, records receipt, and removes staged blob: resend lands once.
        let b3 = o.stage(b"v3-valid".to_vec()).await.unwrap();
        assert_eq!(o.replace(&to, &b3, Some(v1)).await.unwrap(), Answer::Landed);
        assert_eq!(o.count(STAGING).await.unwrap(), 0);
        // Resend of same (blob, target) lands idempotently.
        assert_eq!(o.replace(&to, &b3, None).await.unwrap(), Answer::Landed);
        // Same blob id against a DIFFERENT target must NOT falsely match the receipt!
        let other = Objects::<TestArena>::path("File", "k2");
        o.store().put(&other, PutPayload::from_static(b"other-v1")).await.unwrap();
        let wrong_target = o.replace(&other, &b3, None).await.unwrap();
        assert!(
            matches!(&wrong_target, Answer::Rejected(msg) if msg.starts_with("StagedMissing")),
            "receipt for k1 must not satisfy replace on k2: {wrong_target:?}"
        );
    }

    #[tokio::test]
    async fn replace_precondition_with_concurrent_staging_and_target_delete_refuses_version_mismatch() {
        /// Store that deletes BOTH the staged blob and the target right as `put_opts` is called,
        /// simulating a concurrent delete of both `staging/<blob>` and `File/k1` after `get(&from)`.
        #[derive(Debug)]
        struct RaceDeleteStore {
            inner: object_store::memory::InMemory,
            staged_to_delete: Path,
            arm: AtomicBool,
        }
        impl fmt::Display for RaceDeleteStore {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "RaceDeleteStore")
            }
        }
        #[async_trait::async_trait]
        impl ObjectStore for RaceDeleteStore {
            async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult, Error> {
                if self.arm.swap(false, Ordering::SeqCst) {
                    let _ = self.inner.delete(&self.staged_to_delete).await;
                    let _ = self.inner.delete(location).await;
                }
                self.inner.put_opts(location, payload, opts).await
            }
            async fn put_multipart_opts(&self, location: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>, Error> {
                self.inner.put_multipart_opts(location, opts).await
            }
            async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult, Error> {
                self.inner.get_opts(location, options).await
            }
            async fn delete(&self, location: &Path) -> Result<(), Error> {
                self.inner.delete(location).await
            }
            fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta, Error>> {
                self.inner.list(prefix)
            }
            async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult, Error> {
                self.inner.list_with_delimiter(prefix).await
            }
            async fn copy(&self, from: &Path, to: &Path) -> Result<(), Error> {
                self.inner.copy(from, to).await
            }
            async fn copy_if_not_exists(&self, from: &Path, to: &Path) -> Result<(), Error> {
                self.inner.copy_if_not_exists(from, to).await
            }
        }

        let inner = object_store::memory::InMemory::new();
        let to = Objects::<TestArena>::path("File", "k1");
        inner.put(&to, PutPayload::from_static(b"v1")).await.unwrap();
        let v1 = inner.head(&to).await.unwrap().e_tag.expect("etag");
        let blob = "race-blob-1";
        let staged = Objects::<TestArena>::staged(blob);
        inner.put(&staged, PutPayload::from_static(b"v2")).await.unwrap();

        let store = Arc::new(RaceDeleteStore {
            inner,
            staged_to_delete: staged,
            arm: AtomicBool::new(true),
        });
        let o = Objects::<TestArena>::new(store).version_match();

        let ans = o.replace(&to, blob, Some(v1)).await.unwrap();
        assert!(
            matches!(&ans, Answer::Rejected(msg) if msg.starts_with("VersionMismatch")),
            "concurrent staging+target delete must return VersionMismatch, never false Landed: {ans:?}"
        );
    }

    #[tokio::test]
    async fn sweep_staged_propagates_landed_errors_and_exposes_landed_const() {
        assert_eq!(LANDED, "landed");

        #[derive(Debug)]
        struct FailingLandedStore {
            inner: object_store::memory::InMemory,
            fail_landed_list: AtomicBool,
            not_found_landed_list: AtomicBool,
            fail_landed_delete: AtomicBool,
        }
        impl fmt::Display for FailingLandedStore {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "FailingLandedStore")
            }
        }
        #[async_trait::async_trait]
        impl ObjectStore for FailingLandedStore {
            async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult, Error> {
                self.inner.put_opts(location, payload, opts).await
            }
            async fn put_multipart_opts(&self, location: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>, Error> {
                self.inner.put_multipart_opts(location, opts).await
            }
            async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult, Error> {
                self.inner.get_opts(location, options).await
            }
            async fn delete(&self, location: &Path) -> Result<(), Error> {
                if location.as_ref().starts_with(LANDED) && self.fail_landed_delete.load(Ordering::SeqCst) {
                    return Err(Error::PermissionDenied {
                        path: location.to_string(),
                        source: "injected landed delete permission denied".into(),
                    });
                }
                self.inner.delete(location).await
            }
            fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta, Error>> {
                if prefix.is_some_and(|p| p.as_ref().starts_with(LANDED)) {
                    if self.fail_landed_list.load(Ordering::SeqCst) {
                        return Box::pin(stream::once(async {
                            Err(Error::PermissionDenied {
                                path: LANDED.into(),
                                source: "injected landed list permission denied".into(),
                            })
                        }));
                    }
                    if self.not_found_landed_list.load(Ordering::SeqCst) {
                        return Box::pin(stream::once(async {
                            Err(Error::NotFound {
                                path: LANDED.into(),
                                source: "landed prefix missing".into(),
                            })
                        }));
                    }
                }
                self.inner.list(prefix)
            }
            async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult, Error> {
                self.inner.list_with_delimiter(prefix).await
            }
            async fn copy(&self, from: &Path, to: &Path) -> Result<(), Error> {
                self.inner.copy(from, to).await
            }
            async fn copy_if_not_exists(&self, from: &Path, to: &Path) -> Result<(), Error> {
                self.inner.copy_if_not_exists(from, to).await
            }
        }

        let backend = Arc::new(FailingLandedStore {
            inner: object_store::memory::InMemory::new(),
            fail_landed_list: AtomicBool::new(true),
            not_found_landed_list: AtomicBool::new(false),
            fail_landed_delete: AtomicBool::new(false),
        });
        let o = Objects::<TestArena>::new(backend.clone()).version_match();
        let future_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as i64
            + 60_000_000;

        // 1. PermissionDenied on listing `LANDED` must propagate (not be swallowed).
        let err = o.sweep_staged(Duration::ZERO, future_us).await;
        assert!(
            matches!(err, Err(Error::PermissionDenied { .. })),
            "expected PermissionDenied from LANDED list to propagate, got: {err:?}"
        );

        // 2. NotFound on listing `LANDED` is treated as empty and succeeds.
        backend.fail_landed_list.store(false, Ordering::SeqCst);
        backend.not_found_landed_list.store(true, Ordering::SeqCst);
        let b = o.stage(b"orphan".to_vec()).await.unwrap();
        assert_eq!(o.sweep_staged(Duration::ZERO, future_us).await.unwrap(), 1);
        assert_eq!(o.count(STAGING).await.unwrap(), 0);
        let _ = b;

        // 3. PermissionDenied on deleting a receipt under `LANDED` must propagate.
        backend.not_found_landed_list.store(false, Ordering::SeqCst);
        let to = Objects::<TestArena>::path("File", "k1");
        backend.inner.put(&to, PutPayload::from_static(b"v1")).await.unwrap();
        let b2 = o.stage(b"v2".to_vec()).await.unwrap();
        assert_eq!(o.replace(&to, &b2, None).await.unwrap(), Answer::Landed);
        assert_eq!(o.count(LANDED).await.unwrap(), 1);

        backend.fail_landed_delete.store(true, Ordering::SeqCst);
        let err = o.sweep_staged(Duration::ZERO, future_us).await;
        assert!(
            matches!(err, Err(Error::PermissionDenied { .. })),
            "expected PermissionDenied from LANDED delete to propagate, got: {err:?}"
        );
    }
}
