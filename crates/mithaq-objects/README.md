# `mithaq-objects`: an object store as an outside store

Keeps an outside store on any backend of the `object_store` crate (pinned `=0.12.5`): memory, a
local directory, an S3-compatible store, and GCS or Azure per that crate. Deeds put and delete
files there as effects, sent by the relay after their commit, and read them back by key.

```rust,ignore
// ignore: a sketch of tests/relay_pg.rs; `pool`, `dir`, `bytes` and the kinds are the application's
#[store(keeper = objects, once_per_key, written_once, readable)]
pub struct Media;

let objects = Objects::<Media>::local(&dir)?;          // or Objects::new(Arc::new(backend))
let app = Shop::connect(pool).with(objects.clone()).await?;
let blob = objects.stage(bytes).await?;                 // then a deed sends File::insert(..staged(blob))
```

## What each write does

A record of kind `File` at key `k` is the object `File/<k>`; a key is one path segment.

| Write | What the adapter does | Asked again after silence |
|---|---|---|
| insert, naming a staged blob | copies `staging/<blob>` to `File/<k>` only if nothing is there, then removes the staged copy | finds the object with the same bytes: `Landed`, one object |
| insert over another object | nothing | `Rejected("ObjectExists")` |
| replace (`File::put(..)` sent as a step), naming no version | overwrites `File/<k>` with the staged blob, whatever is there | the blob gone and an object there: `Landed` |
| replace naming a version (a deed deciding in the store that updates what it read) | replaces `File/<k>` only while it is at that version (`If-Match`); `Rejected("VersionMismatch")` otherwise, an object gone included | `Landed` when the object already holds the staged bytes |
| delete | removes `File/<k>` | already gone: `Landed` |
| read by key | one `HEAD` of `File/<k>`: its key, `size`, `version`, `written_at` | |

A selection over the store lists every object; read by key where you can.

## Which backend gives what

| Backend | conditional create | `version_match` | signed upload URL |
|---|---|---|---|
| memory | yes | yes | no |
| local directory | yes | no | no |
| S3-compatible | with conditional put by ETag configured | with ETag match | yes |
| GCS, Azure (per `object_store`'s docs; not tested here) | yes | yes | yes |

`version_match` protects one shape in the design: a deed deciding in the object store that reads
one record by key and replaces it (the runtime sends the version read). A replace sent from a deed
deciding in the database gets no protection from it, and one carrying a version read there is
refused by the checker.

```rust,ignore
// ignore: quoted from tests/replace_pg.rs
#[deed]
pub fn retouch(world: &World<Media>, req: Retouch) -> Result<(), Refuse> {
    let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
    world.ensure(f.size > 0, Refuse::Empty)?;
    world.update(f, |f| f.staged.set(req.blob)); // lands only while File/<k> stands as read
    Ok(())
}
```

## Features

| feature | adds |
|---|---|
| `cloud` | signed upload URLs: `Objects::signing_with`, `Objects::upload_url` |
| `s3` | the S3-compatible backend, for the environment-gated test |

## Layout

| path | what it holds |
|---|---|
| `src/lib.rs` | `Objects`: the adapter, staging and its sweep, upload URLs, the error-to-answer table, and the backend table in its docs |
| `tests/adapter.rs` | the adapter alone on memory and a local directory, every object counted; the S3-compatible run where its environment variables are set |
| `tests/relay_pg.rs` | files through the relay on Postgres: a staged put, its resend, a written-once refusal, a confirmed direct upload, a delete asked again; the design passes the checker |
| `tests/replace_pg.rs` | replaces on Postgres (memory backend): a blind replace through the relay asked again after silence, a versioned replace by a deed deciding in the store, and the race it refuses; the design passes the checker |

## Notes

- **Errors become answers on the safe side.** `Generic` (a network or server error) and a timeout
  are `Silence`, never `Rejected`: the step is sent again, and the conditional create lands it at
  most once.
- **Sweep the staging area** with `sweep_staged(age, now)`, `age` longer than the effect's
  `stuck_after`; sweep uploads never confirmed with `older_than`, `age` longer than the URL's
  expiry plus the confirmation window.
- **The full guide** is [ONBOARDING.md §11](../../docs/ONBOARDING.md#the-object-store-adapter-mithaq-objects).
