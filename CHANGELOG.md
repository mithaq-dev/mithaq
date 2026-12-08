# Changelog

All notable changes to Mithaq are recorded here. The project follows semantic versioning; before
1.0 a minor version may break the API.

Entries name files of the checker's Lean source (`lean/…`) for the record. That source is private
during the alpha, so those paths are not in the public repository.

## 0.2.0-alpha.5

### Production PostgreSQL & Runtime

- **Span-independent `land_<hash>` / `land_<hash>_t` names (`crates/mithaq-pg/src/sql/landing.rs`):**
  - Replaced file/line-embedded SQL `RAISE EXCEPTION` labels (`q@file:line`, `set:Kind at file:line`) with deterministic span-free indices (`q#0`, `set:Kind#0`) while preserving diagnostic labels in `Landing.rechecks` and race-test filters. Formatting or moving deed code no longer drifts pre-deployed `land_<hash>` names under `Connect::no_ddl()`.
- **Auto-detected PostgreSQL array column casts (`schema.rs`, `sql/mod.rs`, `sql/writes.rs`):**
  - `record_column_casts` and `emit_ddl_pool` now detect PostgreSQL array columns (`integer[]`, `bigint[]`, `smallint[]`, `text[]`, `uuid[]`, etc.) mapped to `String` / `Raw` fields and cast them cleanly on `SELECT`, `INSERT`, `UPDATE`, re-checks (`set_as_read`), and grouped multi-row `unnest` writes (`u."col"::integer[]`) with zero manual `CAST_COLUMNS`.
- **Nested predicate row propagation (`crates/mithaq/src/world/reads.rs`):**
  - Fixed `trace_pred` to propagate `ReadRef::Records` emitted inside predicate closures (e.g., `group.filter(|e| other.any(...)).len()`), preventing the read planner from fetching figures-only and panicking at runtime.
- **Post-commit `#[message]` bells in Mithaq 0.2 (`crates/mithaq-macros/src/records.rs`, `handles.rs`, `conn.rs`):**
  - Extended `#[message(in = Store, channel = "...")]` with Mithaq 0.2 typestate builders, `KindSpec`, `MessageKind`, and `world.notify(Msg::new()..)` (re-exported in `mithaq::prelude`). Landing functions collect `(channel, payload)` into `_bells` and return them without taking `NotifyQueueLock` inside the business commit; `Conn::ring` fires `SELECT pg_notify(...)` after `COMMIT` in its own `synchronous_commit = off` transaction.
  - Skipped `message: true` kinds in `record_column_casts` and `emit_ddl_pool` so a notification channel sharing a table name never shadows that table's column casts.

### Mithaq 0.2 Authoring, Schema Verification & Planner

- **v0.2 `.fold(..)`, `.as_written()`, and computed `Folded::into_list(..)` → `group.replace_with(..)`:**
  - Exposed `.as_written()` and `.fold(..)` on `Sel`, `OwnedSel`, `Group`, and `Whole`, `FoldRecord::field` / `field_opt` for `#[kind]` field tokens, `Folded::and_fold`, `Folded::into_val`, and `Folded::into_list<I: Item>` returning `mithaq::List<I>` directly usable with `Group::replace_with` and `World::insert_each` under `.no_ddl()`.
  - Fixed `mithaq_planner::regions::covers` to recognize `ReadRef::Sel` owner-pinned scans (not only boolean `p.asked` questions) so `#[owner]` region folds verify cleanly in `mithaq-check`.
- **Native `mithaq::Date` (`Stored` + `Ordered`, `Ty::Date`):**
  - Added `mithaq::Date` (UTC midnight microseconds, `from_ymd`, `from_unix_days`, `add_days`, `to_ymd`, `Display`, `#[derive(Stored)]` newtype support, `EqOp`/`OrdOp`, `Request`/`Answer`) backed directly by PostgreSQL `DATE`.
- **Partial / singleton / expression `#[unique]` & composite `#[reference]` startup verification:**
  - Allowed singleton partial `#[unique(when = cond)]` (matching Postgres `CREATE UNIQUE INDEX ... ((true)) WHERE ...`), lowered Rust `when` predicates (`&&`, `||`, `==`, `!=`, `.is_none()`, `.is_some()`, `Enum::Variant`) to SQL, and strengthened `schema::normalize_expr` to strip Postgres `::type` casts and redundant parentheses.
  - Added struct-level composite `#[reference(cols = (a, b), to = Target, enforced)]` (with optional `to = Target(x, y)` and `deferred`) verified against `pg_constraint` at startup.

## 0.2.0-alpha.4

### Highlights & Production PostgreSQL

- **Hardened `Connect::no_ddl()` & cast-aware `emit_sql_for_pool()`:**
  - `emit_sql()` and live cast-aware `emit_sql_for_pool(&pool)` now emit both untimed `land_<hash>` and timed lock-wait observer twins (`land_<hash>_t`) across all Postgres arenas, and lower dynamic writes (`Write::Each`, `Write::InsertAll`, `Write::ReplaceAll`, and per-item request-list loops) into constant-shape `unnest(...)` landing functions so 0/1/N-row dynamic writes run under least-privilege roles with zero runtime DDL.
  - Startup catalog checks (`CONSTRAINTS_SQL`, `RUNTIME_TABLES_SQL`, `LANDING_FUNCTIONS_SQL`) resolve tables and landing functions on the active `search_path` via `pg_table_is_visible` / `pg_function_is_visible`.
  - `PgApp::relay()` propagates `no_ddl` into ending deeds.
- **Programmatic `Pool::builder` / `PoolConfig` & Neon PgBouncer `SET LOCAL` timeouts:**
  - Added `Pool::builder(url)` (`PoolConfig`) with `.max_size`, `.wait_timeout`, `.lock_timeout(Option<Duration>)` (pass `None` to omit startup `options` for Neon/managed PgBouncer), `.statement_timeout`, `.idle_in_transaction_session_timeout`, `.per_tx_timeouts(statement, lock, idle_in_tx)` (1-RTT `SET LOCAL` bounds on every deed and `ReadPool` tx), `.build()`, and `.build_with_tls(tls)`.
- **Production HTTP Idempotency (`PgApp::run_keyed` / `run_keyed_with_stats`):**
  - Added `KeyedRequest`, `StoredResponse` (nullable `response_body jsonb` + `response_bytes bytea` in `RUNTIME_TABLES`), and `KeyedOutcome::{Decided, Replayed, KeyReused}` with `expires_at > now` filtering, atomic expired-key upsert replacement, optional `None` skip for non-cacheable responses (`401`/`402`/`403`/`429`/`5xx`), and concurrent business-`23505` race replay.
- **Cancellation safety & structured `Fault` / `PgError`:**
  - Added `EvictGuard` on `Conn` and `CancelGuard` on `ReadPool` so mid-flight future cancellation evicts dirty sockets via `Object::take` instead of recycling `IDLE IN TRANSACTION` / `25P02` connections.
  - Added `FaultKind::{Capacity, Dependency, Constraint, Defect}`, `FaultDetail`, `Fault::Store(FaultDetail)`, and `Fault::{kind, detail, sqlstate, constraint, is_during_commit, retry_after_secs}`; preserved `DbError::constraint()`, and sanitized `PgError::Display` so Postgres `DETAIL` payloads are never leaked.
  - Fixed `Conn::land_in` to evict `FuncCache` / `statement_cache` only on dropped-function (`42883` / `XX000`) or uncommitted-tx errors, and fixed `Strategy::Serializable` to retry `COMMIT` `40001`/`40P01` on all paths.
- **`Send` outbox relay & keeper hardening:**
  - `Relay::run` and `Relay::step` are now `Send` (usable directly with `tokio::spawn(relay.run())`), use CSPRNG UUID v4 relay IDs (avoiding container PID-1 collisions), filter `CLAIM` by known sagas, and release DB connections before external HTTP calls.
  - `mithaq-objects`: uses `landed/<blob>` (`pub const LANDED`) receipts in `replace()` instead of `gone()`, propagates real `LANDED` list/delete errors in `sweep_staged`, and streams `same_bytes` in O(1) memory.
  - `mithaq-sqlite`: topological in-place `UPDATE` for non-cyclic unique updates (preserving `ON DELETE CASCADE`, triggers, `rowid`, and unmapped columns) with delete-reinsert fallback only for real swap cycles.

### Observability, Read Queries & Native `LISTEN`/`NOTIFY`

- **SQL-injection-proof `ReadPool` (`ReadPool::new(ro_pool)` / `app.reader()`):**
  - Compile-time `&'static str` query name + SQL with strictly parameterized extended-protocol binds, `query*` / `query_*_as`, uncached custom-plan `query_unprepared*` (`.persistent(false)` equivalent), 1-RTT `REPEATABLE READ READ ONLY` `pipeline` / `pipeline2` / `pipeline3`, built-in `FromRow` for 1..=8-tuples, and `app_ro` bulkhead isolation.
- **Native `LISTEN` / `NOTIFY` (`mithaq_pg::listen`):**
  - Strict identifier validation (`validate_channel`), parameterized `notify(&pool, ch, payload)`, and direct-URL TLS `Listener` with exponential-backoff reconnect and `ListenEvent::{Notification, Reconnected}` for SSE/cache catch-up.
- **Feature-flagged PII-free observability (`tracing`, `otel`, `metrics`; all OFF by default):**
  - Added `TelemetryObserver` (implementing both `Observer` and `RelayObserver`), automatic `ReadPool` telemetry (`mithaq::query` + `mithaq_pool_acquire_seconds` / `mithaq_query_duration_seconds` / `mithaq_query_errors_total`), OTel semantic conventions, and `validate_traceparent` for SQL-injection-safe W3C `traceparent` SQL comments.
- **Application observer & `#[logged]`:**
  - `Shop::connect(pool).observed_by(o)` and `Shop::for_test(pool, strategy).observed_by(o)` attach any `Observer`; `#[logged]` on `#[derive(Request)]` fields populates `Outcome::logged` while redacting unmarked fields.

### DSL, Planner & CLI

- **`#[derive(Stored)]`, `uuid::Uuid`, and `#[derive(Finite)]` enum auto-casts:**
  - Added optional `mithaq` feature `uuid` implementing `Stored` / `HasSym` / `Request` / `Item` / `Answer` / `EqOp` for `uuid::Uuid` and `uuid::Uuid` newtypes; `#[stored(key)]` / `#[stored(uuid)]` mark `String` newtypes as `Ty::Key`.
  - `record_column_casts` and `emit_sql_for_pool` now automatically cast `#[derive(Finite)]` (`Ty::Enum`) columns against custom Postgres `ENUM` types.
- **Planner, IR & CLI fixes:**
  - Added `miq contention [DIR | PACKAGE]` (and `contention.txt` on every export) plus store-agnostic `miq emit --keeper postgres`.
  - Fixed post-cutover planner pass ordering (`apply_lock_repins`, `dependent::store_keys_on_claims`, `value_reads::apply_design`), `reconcile` `Label::Call` matching, `proposal` / `scope` validation, `Keepers::from_miq` hoisted `%hash` parsing, `miq repro` isolation, and `miq scrub` coverage; migrated all parallel Postgres tests to RAII `TempPg`.
  - Removed dead 0.1 shadow layer and never-built `#[tolerate]` paths (`world.snapshot` is the sole staleness mechanism).

### Lean 4 Checker (`334` modules, `6,258` public theorems, `187` `mithaq-test` checks)

- **Proved advisory-agreement & reliance-pruning consistency (`Mithaq/Check/Consistency.lean`):**
  - Shared `advisoryWritersLocked` / `advisoryWritersLockedIdx` directly between the proof and `MithaqCli/Main.lean`, proving `checkFrom_ok_gives_advisory_writers_locked`, `checkFrom_ok_gives_lockersOnly_advisory_ok_and_locked`, and `checkFrom_ok_gives_reliance_writer_consistency` (catching and closing 4 `Reliance.lean` writer-credit gaps in the process).
- **Unified v1/v2 lock-skip core & hardened incremental cache:**
  - Aligned `advisoryOf`, `Reliance`, and `Assumptions` to cooperative v2 `checkFrom` semantics, unified duplicate v1/v2 lock-skip/compose logic (`-1,500+` LOC) with a mechanical legacy-v1 caller ban in `lean/check.sh`, hardened `Incremental.lean` cache loading/writing, and expanded `mithaq-test` to 187 checks (36 CLI checks).

### Breaking / Migration Notes

- **`#[derive(Stored)]` on `String` newtypes now defaults to `Ty::Text` (was `Ty::Key`):** any `String` newtype backed by a PostgreSQL `uuid` column must add `#[stored(key)]` or `#[stored(uuid)]` (or `#[stored(fresh)]`), or switch to `uuid::Uuid` with `mithaq = { features = ["uuid"] }`.
- **Test-only pause hooks moved behind `feature = "test-hooks"`:** `Conn::pause` and `mithaq_runtime::fast::pause_before_landing` are compiled out of default production builds; enable `features = ["test-hooks"]` in `[dev-dependencies]` for forced-order race tests.
- **Compile-time `SharedLock` read-only enforcement:** `Whole`, `Group`, `OwnedSel`, `Held`, and `Rec` are now parameterized by lock mode (`ExclusiveLock` / `SharedLock`) and deed arena; mutating through a handle acquired with `lock_shared(all/group)` or writing to a foreign arena is now a compile error.
- **Structured `Fault::Store(FaultDetail)`:** backing-store faults returned by `PgApp` now surface as `Fault::Store(FaultDetail)` (instead of unstructured `Fault::Runtime(String)`). Match `fault.kind()` / `fault.sqlstate()` / `fault.constraint()`, or match `Fault::Store(_)` alongside `Fault::Runtime(_)`.
- **`#[tolerate]` fossils removed:** removed unused `Deed::ANOMALIES`, `Preconditions::anomalies()`, `RefAnomaly`, `reference_to` / `RefTo`, and `Constraint::rule` (use `world.snapshot`).

## 0.2.0-alpha.3

- **Effects in another store, end to end.** A deed can charge a payment gateway or put and delete
  files in an object store; the write is recorded in the deciding commit and sent after it.
  `docs/MULTI-STORE-AND-OUTBOX.md` is the guide.
  - **Outside stores are declared by type:** `#[store(keeper = gateway, once_per_key, readable)]
    pub struct Payments;`, with the properties `once_per_key`, `readable`, `written_once`,
    `honours_deadline`, `cancel_wins` and `version_match`. Each has an adapter
    (`mithaq_runtime::outside::OutsideStore`) given at startup:
    `Shop::connect(pool).with(adapter).await?`. Startup refuses a store with no adapter, and an
    adapter whose offer gives less than its store declares. The hard-coded `Media` and `Payments`
    stand-ins are gone; the fakes of `mithaq_runtime::fakes` are test adapters.
  - **`give_up_after(d)` sends its deadline.** Each `Landing` names a `deadline` (`None`
    except for an effect planned `give_up_after(d)`, where the relay sets the row's
    `opened_at + d`). Before, no request named a deadline, so a store declared
    `honours_deadline` could not honour it: a charge sent at 55 s whose answer was lost could be
    committed at 61 s, after the ending released the booking at 60 s. An adapter offering
    `honours_deadline` passes the deadline to its service (`docs/MULTI-STORE-AND-OUTBOX.md`, "Writing an adapter for your own payment gateway"). The gateway fake
    offers it and refuses a first commit from the deadline (`PastDeadline`); `mithaq-objects` does
    not offer it. Breaking: `Landing`'s variants gain the field `deadline`.
  - **Silence is never an answer: the relay asks before it ends.** Under `keep_asking`,
    `give_up_after` and `cancel_first`, an ending at a bound no longer runs on a row whose step is
    unanswered; the relay asks the store and the ending runs on its answer (late where the store
    stays silent; `stuck_after` still runs at its bound). An ending at a bound on an answered row
    is given the answer (`EndedAs::Landed` / `Rejected`), not `AtBound`, which now means "no
    answer, after `nothing_to_undo()`" only. Before: a charge sent at 55 s, made at 56 s, its
    answer lost, was ended at 120 s on silence by `close_reservation`, which released the seat of
    a paid booking.
    - **`give_up_after(d)`:** from the deadline the relay sends the same landing once more (the
      store answers `Landed` where it made it, `PastDeadline` where it never will), or, at a store
      not `once_per_key`, reads the record by key (`OutsideStore::read`). Breaking:
      `give_up_after` needs the store declared `once_per_key` or `readable` besides
      `honours_deadline` (a compile error otherwise, `TellsAfterDeadline`; `Relay::check` refuses an
      adapter offering neither), and the relay refuses a `done_within` bound under the deadline
      plus its row hold.
    - **`cancel_first()`:** on the step's silence the relay sends a cancel by the key, the new
      `Landing::Cancel { kind, key }` (breaking for an adapter matching `Landing` exhaustively),
      again after the cancel's own silence; the cancel standing ends the effect as a rejection
      (`Rejected("Cancelled: ..")`), the cancel refused as landed. The relay refuses a
      `done_within` bound under twice its row hold. The gateway fake offers `cancel_wins` and
      refuses a create after a cancel by its key.
    - **`.undone_within(..)` is removed** (breaking): the checker never accepted its deed
      (`M0700`, `Sagas / endingKind`; it accepts an undo only on a rejection, and a plan holds
      one undo), so no plan using it passed. With it went its tracing check (an undo bound before
      the `give_up_after` deadline, `M0008`) and the `UndoesOnSilence` bound. Undo on a rejection
      (`undone_on_rejection_by`) and tell the outcomes apart in one `done_within` completion.
  - **`OutsideStore::records` (the listing) is async**, like `land` and `read`; a failed listing
    is an error, no longer an empty store. Its future and `read`'s are no longer `Send` (a deed's
    run is not either).
  - **A `#[check]` on a kind in an outside store is kept by that store's keeper.** The runtime
    tests it on the record about to land, before it calls the adapter: through the relay, a
    failure is the step's `Rejected(<code>)` and the effect's rejection ending runs; for a deed
    deciding in the outside store, the deed is refused with the code. It is never tested in the
    deciding database's commit. A check that reads other records than the one written is not kept:
    `miq check` leaves the deeds writing the kind out with `M0010`.
    `tests/features/tests/outside_check.rs`.
  - **Timeouts and deadlines nest, and the relay enforces it.** It cuts every send at its send
    timeout (`Relay::send_timeout`: the hold minus 5 s, 25 s by default) as silence, and starts a
    send only while its pass's claim leaves the adapter's own bound (`OutsideStore::answers_within`,
    new). `mithaq-objects` declares its bound, `Objects::answering_within` (10 s by default), and
    takes a write it bounds as silence, so an answer never arrives after another relay has taken the
    row. `Relay::check` (run by `run` and `step`) refuses to start where an adapter
    declares a bound not under the send timeout, where the hold is 5 s or less, or where an effect's
    bound leaves no room for the hold (`B >= hold + lease` under `keep_asking`, else `B > hold`).
    A plan whose bound is not longer than its `keep_asking` lease is refused while tracing.
    `Relay::run` and `Relay::spawn` now return the refusal (`Result<(), String>`).
  - **`impl Effect` and `world.send`:** an effect is declared once, `type Step` (sent), `type Mark`
    (the in-flight record, or `NoMark`) and a `plan` whose first word is its answer to silence:
    `keep_asking(lease)` (needs `once_per_key`), `give_up_after(d)` (`honours_deadline`),
    `cancel_first()` (`cancel_wins`) or `nothing_to_undo()`; then `.done_by`, `.done_within`,
    `.undone_on_rejection_by`, `.stuck_after`. Five invalid plans are compile
    errors with a plain message (`crates/mithaq/tests/ui/effect_*`). A bound is whole seconds.
    `hooks::OutboxEntry` and `world.outbox` are deprecated; `pay_for_booking` exports byte for byte
    the same design either way (`tests/features/golden/pay_for_booking.miq`).
  - **The relay** (`mithaq_pg::relay`, decisions in `mithaq_runtime::relay`): claims owed rows of
    `mithaq_outbox` with `FOR UPDATE SKIP LOCKED` and a lease, sends them, asks again under the same
    key after silence, and runs the ending deeds whose request implements `FromEnded`; the others
    are listed by `left_to_app()`. `relay.spawn()` runs it on its own thread.
    `tests/features/tests/pay_for_booking_relay.rs`: silence three times then landed is 4 sends and
    1 charge; two relays over 40 rows make 40 charges; a dead relay's row is taken over.
  - **`mithaq-objects`**, an adapter over the `object_store` crate (`=0.12.5`): a put copies a
    staged blob to `File/<key>` only if absent, a delete is idempotent, a read by key is one `HEAD`,
    and backend errors map to answers with `Generic` as silence. Feature `cloud` signs direct-upload
    URLs; feature `s3` enables S3-compatible stores and an environment-gated test (not run against
    a real server here). A deed confirming a direct upload reads it with `world.snapshot`.
  - **`PgApp::run` takes a deed deciding in an outside store.** It ran only deeds
    deciding in the application's own store (`D: Deed<In = S>`), so `retouch(world:
    &World<Media>, ..)`, which replaces an object at the version it read, needed
    `mithaq_pg::pg::execute`. Now `app.run(retouch, req)` runs it: `run` and `run_with_stats` take
    any deed the application's `app!` lists (`D: DeedOf<S>`, a marker `app!` implements for each
    of its deeds), deciding in its own store or in one it was started `.with(..)` an adapter for;
    without that adapter the call is `Fault::Outside`, naming the store. A deed of another
    application still does not compile. Breaking: a deed deciding in the application's store but
    not listed in its `app!` no longer runs with `PgApp::run`; `Fault::Outside` displays as
    `outside store: ..` (was `refused to start: ..`).
  - **A read by key of an outside kind** asks its adapter for that record alone
    (`OutsideStore::read`); only a selection lists the store.
  - **The exporter** sends a step to another store as a message to that store, and refuses a saga
    it can't attach.
  - **`mithaq_pg::engine::RUNTIME_TABLES` no longer creates `mithaq_removals`,** a table no code
    read or wrote; an existing one can be dropped.
  - **The porting guide teaches effects by recipe** (`docs/PORTING-AND-GAP-REPORT.md`, "Effects in
    another store: recipes"): eleven cases, each with its compiled source, and the gaps. The
    recipes no other test held are compiled and checked in `tests/features/tests/effect_recipes.rs`.

- **Replacing a record in an outside store, and what `version_match` protects.** Before, a
  `version_match` store's arena ran and offered `readValidation`, a re-check at commit that no
  runtime path performed on an outside store (no verdict depended on it). Now it protects exactly
  the two shapes below, each of which the runtime performs.
  `mithaq_runtime::outside::Landing::Replace { kind, key, values, version, deadline }` joins
  `Insert` and `Delete`; `mithaq-objects` lands it with
  `PutMode::Overwrite`, or `PutMode::Update` at the version named, a conflict (or the object gone)
  `Rejected("VersionMismatch: ..")`. The fakes replace too.
  - **Blind replace:** `world.send(SetAvatar, File::put(..), mark)` (`StepWrite` for the
    `K::put` / `K::at` builder); the relay sends a `set`/`upsert` step as a replace, and the
    exporter sends it as a message to the store, as it does an insert.
  - **Versioned replace by a deed deciding in the store** (`World<Media>` that reads one `File` by
    key and updates it): the runtime sends the replace at the version it read, and the planner
    credits that, and only that, as the deed's `readSetValidation` (new pass
    `mithaq_planner::export::outside_versions`). The arena of a `version_match` store now runs and
    offers `readValidation` and `readSetValidation`; every deed's locks there are dropped (the
    store takes none), and any other deed deciding there loses its validation.
    `outside_version_match.rs`: `shrink` passes with `version_match`, is refused without it;
    `drop_big` (deletes what it read) is refused either way.
  - **Versioned replace sent from a deed deciding in the database, at a snapshot's version.** A
    deed that reads a `File` with `world.snapshot` and sends `File::put(..version(f.version))`
    under an effect with a rejection ending passes: the store lands the replace only while that
    version is current, else the rejection ending runs. New IR form `ifVersion: r0.3 key .0` on a
    saga (`mithaq-ir` stays 1.0: additive, absent where unused), written by the new planner pass
    `outside_versions::condition_steps`; an object store with `VersionMismatch` offers
    `versionMatch`. Checker rule `outboxVersionKeptAt` (`lean/Mithaq/Check/Isolation/Rules.lean`),
    proved with the kernel's line unchanged (a message lands no record), trials
    `lean/Mithaq/Check/Trials/Part11.lean`; named assumption `stepLandsOnlyAtItsVersion`;
    `mithaq-check` reports `keptAtLanding`, `miq check` prints "kept at landing" under the deed,
    `miq show` lists the step. A plain read (`world.require`) stays refused as before. The relay
    refuses a replace naming its field `version` without a version (a fault, never blind).
    `crates/mithaq-cli/tests/outside_versioned_step.rs`, `crates/mithaq-objects/tests/versioned_step_pg.rs`.
  - **Breaking:** the object-store adapter's "insert naming a version" (an insert with a field
    `version`) is gone; a replace names its version in `Landing::Replace::version`.

- **First-hour fixes from a fresh-user audit.** The README's first `miq check` command now shows its
  export step; ONBOARDING §1 holds the whole crate setup (`cargo new`, `Cargo.toml`, the export
  binary), run beside a checkout; the README's comparisons moved to `docs/COMPARED.md`. `miq`: an
  `M0402` whose write only copies a key read back prints a tip naming the request value to write;
  `miq check` with no target accepts a comment after the export binary's name; `miq inspect` points
  at `miq show`; an unknown command lists the commands; `miq explain` says `records`.

- **Keepers are general: a keeper's offer alone decides what its arena is planned with.** No store
  is named in the planner, the exporter or the checker any more. `Offer` gains `mechanisms`
  (`Mechanisms { pessimistic, optimistic, structural, schema_evolutions }`), where a keeper lists
  what it runs beyond its `realizes` and its schema; `mithaq_pg::postgres()` declares Postgres's
  (`parentVersionCas`, `readSetValidation`, `versionCas`, `uniqueFiltered`, `raises`, `rises`, its
  schema evolutions), and the export builds each `ArenaOffer` from the offer and from nothing
  else. `#[store(keeper = ..)]` takes any keeper's name (`KeeperKind::Custom`,
  `KeeperKind::name()`); `postgres` stays the default. Two tests keep it so:
  `the_planner_names_no_store` scans the planner's source for a store's name, and
  `a_weak_keeper_gets_only_what_it_declares` exports a keeper that declares almost nothing.
- **A SQLite keeper: `mithaq-sqlite`.** `#[store(keeper = sqlite)]`, `Shop::sqlite("shop.db")` and
  `Shop::sqlite_in_memory()`. Each request commits inside one `BEGIN IMMEDIATE` transaction in WAL
  mode, so the database's single write lock is held from the first read to the commit. Its offer
  is its own: the five lock forms, read, precondition, read-set and granule validation, unique keys
  and foreign keys; no parent versions, no version compare-and-set, no outbox and no schema
  evolution. `crates/mithaq-sqlite/tests/desk.rs`: the deeds pass `mithaq-check` on that offer,
  their broken controls are refused, and 16 threads racing on one file keep every invariant.
- **Benchmark scenario `hot-cap`** (`bench/run.sh --scenario hot-cap`): one promotion of 5,000
  uses and 64 buyers, 1 ms from a durable Postgres. The hand-written reference keeps the cap on
  one row (`bench/ref-sql/src/promo.rs`); the deeds (`bench/mithaq-app/src/promo.rs`) keep it on
  one record, and split over a `hooks::Pool`. Measured: `SELECT … FOR UPDATE` 125 takes/s with a
  slowest take of 38.9 s; the one-record deed 650; the pool over 16 parts 4,868 (12,905 over 64);
  no locks 172, with 28 uses past the cap; the cap exact in both deeds. The audit samples the uses
  every 20 ms, so an oversell that is later refunded is still counted. `bench/README.md` has the
  table; `bench/mithaq-app/tests/promo.rs` has both catalogs judged by `mithaq-check`.
- **Two new guides.** `docs/ONBOARDING.md`: the mental model, the authoring surface, the lock
  ladder, designing for no lock, the three ways to cap a counter, a "write this, not that" list,
  the command line, and keepers. `docs/ROADMAP-0.3.md`: why 0.2 refuses some correct shapes, every
  current limit with its workaround, and the five pillars of 0.3.
- **The documentation was checked against the code and re-measured.** In the porting guide: a
  composite key is `K::key(a, b)`; a bare `Val::none()` beside `v.some()` does not infer (write
  `None`); a loop of deletes is no longer listed as supported; new known gaps (a running total
  stored after a loop, a key read back and copied into a write, a shared whole-kind lock beside
  writers). In `README.md` and `bench/README.md`: every benchmark table re-run, the checker's
  times and the proof's counts re-measured (314 modules, 45,993 constants, 6,193 public theorems),
  and prerequisites stated before the first command.

- **A lookup per item of a kind other deeds only insert takes no lock.** `for item in req.items {
  let sv = world.require(SpecVersion::key(item.spec, item.ver), ..)?; world.insert(Answer..target(sv.target)); }`
  was refused `M0402`/`M0404` where `SpecVersion` is only inserted elsewhere (never updated on a read field,
  never deleted). Lean's found-lookup route now reads a key pairing any of the item's parts
  (`perItemKeyParts`, single or composite), and a lookup inside an arithmetic or a choice (`0 + lookup`,
  `if lookup == item.c then 1 else 0`); the exporter marks such a deed `locked` with no lock
  (`per_item_lookup::insert_only`). Proved: `keyParts_eval`, `lookupAt_eval`, `lookup_val_same`,
  `lookup_val_off`; trials `found_lookup_by_composite_key_passes` / `_twins_rejected`. A writer of the copied
  field or a deleter brings the `perItem` lock back. `per_item_lookup` reads composite keys too
  (`perItem(L, [0, 1])`).
- **An intent `.values` lock beside an exclusive `.values` lock of one grouping is well formed.** A deed
  locking `RunItem::group(req.new_run)` and deleting `RunItem::filter(|r| r.run_id == req.prev_run)` lost
  the delete's intent lock (`lockModesOverlap`) and was refused `M0301`. Both are valued from the call in
  one sorted pass, so a shared key is taken once, exclusive. Lean `intentBesideValues`, `wf_check` and
  `reconcile::resolve_modes` agree; a shared values lock beside an intent one stays refused.
- **A deed traced into more than 128 paths is warned of** at export, with the upsert rewrite that keeps
  one path (porting guide, "Keep the paths few"). The merge of complementary paths compares their writes
  once per path instead of once per rescan.
- **`Whole<K>::get(key)`**, as `Group::get`. **`M0500` names its declaration** (`declaration
  `reference 9``) and says what each kind of declaration asks, instead of pointing at `--raw`.
- **The porting guide**: which handles take `.first()` with no argument (`Query`, `OwnedSel`) and which
  take a field (`Sel`, `Group`: `.first(K::f)` = `.first_by(K::f)`); `insert_each_joined` over a `Sel`
  versus a request `Vec`; `#[deed_fn]` signatures write `Sym<Req>` / `Result<Sym<Ans>, Refuse>`.

- **A field copied from a composite-key lookup per item passes, as a single-field key does.**
  `for item in req.items { let p = world.require(PartVersion::key(item.part, item.ver), ..)?;
  world.put(Line::new()..cents(p.cents)); }` was refused `M0404`: the copied value's scan pinned
  the two key fields (`all [s0.0 == s1.0, s0.1 == s1.1]`), which no per-item key lock covers. The
  exporter now pins the record's store key, packed as a lookup's key is (`s0.key == (s1.0 pair
  s1.1)`), and the checker reads that conjunct per item as the records keyed by some item's packed
  parts (`Meaning.packedKeyPin`, in `correlatedWhen`; proved: `packedKeyPin_holds`,
  `packedKeyPin_within`). `api_equivalence` asserts the two spellings now agree; the loop of
  deletes is the one known limit left.
- **`miq check` says more at a glance, never failing on it.** `unnamed locks (omitted from IR): N
  across M deeds` where the store takes locks the IR leaves out for a reason other than "a
  writer's lock no holder claims"; `whole-kind exclusive locks: deed (Kind), ..` for each explicit
  `world.lock(K::all())`; with 5 or more refused deeds or designs drawn in full, a hint naming
  `--compact`, `--only-refused` and `--deed`; and under an `M0301` on a loop of writes over a group
  the deed locks, a tip to write the selection in one call (`world.delete(sel)`).
- **`miq show` takes several deeds** (`miq show PKG a b` or `a,b`) from one export, and reads a
  directory's `spans.json` with no export (`miq show target/miq/PKG a`).
- **`Store::connect` refuses a column every insert must give that the kind does not declare**
  (`NOT NULL`, no default, not identity or generated): a `SchemaMismatch` at startup instead of a
  `23502` at the first insert.
- **A private cluster stops when its `Pg` is dropped** (a test that panics before `pg.stop()`
  included), `stop` is idempotent, and `Pg::start` stops a server an earlier run left on the same
  directory before booting.
- **The porting guide**: a `[profile.dev.package."*"] opt-level = 2` line in the setup (the export
  about 3x faster), the one close-out command (`miq check PKG --all --controls --deny-anomalies
  ..`), and what a read sees (the state before the deed's writes), `Val<Option<T>>` across
  branches, and the one-call forms of loops.

- **A stale read no write can change is declared all the same.** A `world.snapshot` whose question
  the planner found safe (no deed of the catalog writes the kind, or only inserts beside a record
  found) exported no `staleness` / `written` declaration, and the checker refused the deed
  (`M0402`): a `.len()` written into a field in a catalog half ported, an `.any(..)` per item
  beside inserts only. `Index::gapped` now lets such a question go as the deed declared. In
  `tests/features` three deeds (`hold_price`, `hold_by_name`, `hold_locked`) now declare their
  snapshot's found-or-not decision: 6 new controls, each passing (`expect.json`: 114 lines added,
  none changed).
- **Two spellings, one verdict (`crates/mithaq-cli/tests/api_equivalence.rs`).** Six pairs of
  equivalent 0.2 spellings are exported in twin catalogs and must get the same answers from
  `mithaq-check`, deed by deed and control by control, with no `M0100` and no lock left out of the
  IR undocumented. Two differences are pinned as known limits, each refused by the checker (never
  passed): a loop of deletes over a locked group (`sel.for_each(|r| world.delete(r))`, `M0301`
  where `world.delete(sel)` passes), and a field copied from a composite-key lookup per item
  (`M0404` where a single-field key passes).
- **Lock planning names every case.** The catch-all arms of `lockplan::synthesize` (`Write` by
  `Shape`, row strength, unheld bulk order) and of `lockplan::ir::value` (`Expr`) are one arm per
  variant with its reason, so a new variant does not compile until it is decided. A lock value
  that is one of two values by a question, a fold or a stored value says so in `unnamed_locks`.

- **`miq check PACKAGE` skips the controls unless asked.** It no longer exports `controls.miq`
  (the whole design once per protection of each deed, most of a large catalog's export time)
  unless `--controls` asks for it; `miq export`, `miq test` and `miq check --controls` write it as
  before, byte for byte. An `export` binary leaves it out
  where `MITHAQ_NO_CONTROLS` is set (`mithaq_cli::NO_CONTROLS`), and removes one an earlier export
  left. `miq check DIR --controls` on a directory with no `controls.miq` says how to get one.
- **An export with its controls is faster**: each control's scope validation reads only the deed
  the control changes (`validate_scopes_of_changed_deed`), not the whole design once per control.
  The export also no longer builds a second envelope for `names.txt`.
- **`miq check --only-refused`, `--compact`, `--deed NAME[,NAME..]`.** No `ok` lines; one line per
  refusal (`M0301  src/pay.rs:64  refund  ..`); only the named deeds, every refusal of each, with
  the whole design still checked. The default output is unchanged.
- **`= writer holds:` under `M0301`/`M0302`.** What the writer holds on the kind, beside what the
  lock it skips is on (`no lock on `Grant`; the lock it skips is on group (owner_id)`), and whether
  it holds a lock on the same that the checker does not count for this write. `spans.json` says
  what each lock of a design is on (`on`: `key`, `whole kind`, `group (a, b)`, `.., per item`).
- **`= nested read:` under `M0404`/`M0405`.** Whether the nested read is inside a write (once per
  record written) or a precondition, with the fix for each; the page lists the per-item shapes.
- **A loop's writes on a pinned group take the group's lock by its value.**
  `sel.for_each(|r| world.delete(r))` (and a `for_each` update that sets no field of the group)
  over a selection pinned by `==` to known values now plans the lock `world.delete(sel)` plans
  (`values`), not the stored group of each record (which the IR could not name for a loop:
  `selectedMisplaced`). A loop that may move a record to another group keeps the stored group.

- **0.2 sharded pool (`hooks::Pool::parts`).** `Pool::parts(Part::used, Part::share)
  .among(Part::coupon_id, coupon.id)` takes the `#[kind]` field tokens and gives `.take(part,
  refusal, |p| Taken::new()..)`, `.give_back(Part::key(..))` and `.set_total_cap(cap, n, |i, share|
  ..)` (shares `(cap + i) / n`), written with `world.write(..)`. The 0.1 `Pool::take`,
  `Pool::give_back` and `Pool::set_total_cap` are unchanged.
- **A take's lock in the IR.** A take's lock on its pool's group is named `groupOfTarget` on the
  take's set (it was a `values` lock, which Lean does not credit for a set: `M0301` beside a holder
  of the group); trace-to-IR write alignment knows a take is two IR writes (the part's set, the taken
  record's insert).
- **In-memory take refusal.** A take with no part with room is the deed's refusal in
  `MemoryApp`, as on Postgres (it was a runtime fault).
- **Computed lock values.** A lock value that is an `#[opaque]` call or arithmetic over values the
  deed read (`next_ver(doc.ver)`, `doc.ver + 1`) is named in the IR (it was an unnamed lock: "no
  read of the deed's carries it").
- **`Pg::start` takes a relative root**, resolved against the current directory.
- **Composite-key lookups in a `for` loop pass.** `world.require(K::key(item.a, item.b), ..)` per item
  of a request list, held `perItem(list, [0, 1]) shared`, was refused `M0404` (`inlineKind`). Lean now
  reads such a lookup as the records keyed by some item's parts paired (`Meaning.packedKeyAmong`, read
  exactly by the kernel through `everyPredicate`), and `keyedByItem` / `lockCovers` credit a `perItem`
  lock by key on any non-empty part list. Lean trial `PerItemCompositeKey.a_paired_key_reader_passes_only_locked`.
- Tests: `lock_grid.rs` Cells 12 (`sharded_pool`) and 13 (`versions`), Cell 15's `grade` now asserted to
  pass (its control without locks refused), `crates/mithaq-pg/tests/pool_cap.rs`.

## 0.2.0-alpha.2

- **Unified Lock Plan (`crates/mithaq-planner/src/lockplan/`, `crates/mithaq-pg/src/lockplan_sql.rs`).**
  Replaced the separate Postgres lock renderer, 11 legacy IR lock-export passes, and all hardcoded
  fossil tables (`unleaned.tsv`, `unrelied_shapes.tsv`, `relied_locks.rs`, `composite_key.rs`,
  `item_pins.rs`, `DECLARED_SET_READS`) with one 3-phase `CatalogLockPlan` (`obligations` →
  `synthesize` → `reconcile`) feeding both Postgres landings and IR claims (`+4,336 / -13,163`
  lines across `mithaq-{planner,pg,cli}/src`):
  - **Soundness & parity:** unified `parent_region` with trace regions (eliminating region drift),
    added explicit `coalesce(part, '\N')` null sentinels for multi-column advisory keys, verified
    with live Postgres `pg_locks` contract tests (`crates/mithaq-pg/tests/lock_contract.rs`),
    80-design store/IR parity & omitted-lock allowlists (`lockplan_shadow.rs`), and an 11-cell
    `Holder × Writer × KeyShape` matrix (`crates/mithaq-cli/tests/lock_grid.rs`).
  - **Refined locking rules:** aligned `groupOf` checks with Lean `updatesAt`, folded `byFields(pk)`
    on mixed-grouping kinds with post-`pk` dependent-lock ordering, added exclusive writer locks for
    `world.lock_shared(K::all())` (`whole_shared`), enforced top-down multi-granularity lock order
    (`wholeKind` → coarser `byFields` → finer `byFields` / `byKey`) with `WholeShared` on every
    finer holder and redundant writer-lock elision under exclusive `world.lock(K::all())`
    (`coarseCredit`), upgraded unshadowed shared `byKey` locks on writers of the same kind
    (`hasSharedWriter`), fixed trace-to-IR write alignment for branch-mixed deeds, carried
    `.first()` (`Src::Aggregate`) lookup fields into dependent child group locks (`DesignNames::read`),
    honored write-only `world.lock(K::group(v))` as explicit exclusive advisory group locks without
    requiring a dummy read or emitting idle-lock warnings, and added per-path coarser-holder
    subsumption (`reconcile::subsume_narrower`).
- **Single `whole.miq` check & richer `miq check` diagnostics.** Retired `each.miq` and deleted
  `export/bodies.rs` and `export/paths.rs`. `miq check` now runs a single `whole.miq` check via
  Lean's `checkAll` and prints per-deed `ok` / `REFUSED` lines (`deeds: N ok, M refused`), generates
  `controls.miq` directly from `whole.miq`, fails any `M0100` (`WellFormedness`) hard in `miq test`
  (guarded in-planner by `export/wf_check.rs`), surfaces panic payloads + locations in `M0008`, and
  prints `= note: Postgres takes a lock on <Kind> here that the IR omits (...): <reason>` on `M0301`
  and `M0401` diagnostics from `spans.json`'s `unnamed_locks`.
- **Lean 4 proof library & IR (`314` modules, `45,668` constants, `6,166` public theorems).**
  - Narrowed correlated per-item key scans (`Meaning.itemPairOf` with `-1 ≤ f`) and presence-only
    per-item lookups (`Meaning.followUse` checking `itemKeyTuple` before `.and []`) under `perItem`
    locks.
  - Allowed shared, fieldless `intent` mode on `.perItem` locks (`WellFormedness.intentMisplaced`).
  - Added injective `BinOp.pair` (`pairGranule`) to `spec/mithaq-ir-1.0.ebnf`, Lean, and Rust,
    retiring `2^20` (`SHIFT = 1 << 20`) composite-key arithmetic packing across both languages and
    unifying composite-PK `.perItem` locks under `tupleGranule` (`Check.perItemKeyParts` /
    `perItemKeyLocked`).
  - Fixed a `SIGPIPE` misclassification bug in `lean/check.sh` so `leanchecker` verifies all 284
    non-barrel modules (251 units + 30 empty barrels).
- **Authoring & DX polish.**
  - Generalized `world.snapshot(q, because)` via `ReadStale` to accept both `Query<K, One>` and
    `Query<K, Many>`, tracking both pure-snapshot decisions (`is_empty`, `any`, `len`) and
    mixed-record soft-cap comparisons (`snapshot.len() < other.field`) by tolerating only the
    snapshot's kind (`kinds: &[K]`) while keeping other records protected and pruning
    precondition-implied gap conjuncts from multi-case `deedCase.when`.
  - Added 2–6 tuple `UnifyTuple` / `branch_tuple` / `CoalesceTuple`, 0-arg `OwnedSel::first()` +
    `order_by`/`desc`/`limit`/`first_by`/`last_by`, `Copy` `List<I>`, `Vec<I>` inside
    `#[derive(Request)]` enums & `Option<Vec<I>>`, and `#[derive(Item)]` on data enums/`Option`/`[T; N]`.
  - Widened `#[deed_fn]` `Val<T>` and `Cond` parameters (`impl IntoVal<T>` / `impl IntoVal<bool>`)
    with return coercion on `-> Val<T>`, `-> Cond`, `-> Sym<T>`, `-> Result<..., E>`, added bare
    `None` support for `#[opaque]` `Option<T>` parameters (`impl IntoOptVal<T>`), added
    `Whole<K>::{insert, insert_or_skip, insert_or_same, all_match}` and `Group<K>::get(K::key(..))`,
    and fixed `Sel::for_each(&self)` shadowing.

## 0.2.0-alpha.1

- **Mithaq 0.2 authoring surface promoted to top-level `mithaq` (0.1 surface removed).** Every
  application, benchmark (`bench/mithaq-app`, `bench/driver`), conformance suite (`tests/bench`,
  all 13 `tests/features` + `lock_matrix`), and live Postgres race suite (`tests/races`) now runs
  on the unified 0.2 API with zero `v2::` prefixes and zero `expect.json` verdict diffs:
  - **Unified schema & store (`#[store]`, `#[kind]`, `app!`).** One `#[store(keeper = postgres)]`
    and plain `#[kind(in = Store, stored_as = "..", ids = fresh | natural | store | counter(K::f))]`
    structs replace `Arena`, `TABLES`, `UNIQUES`, `kinds!`, `catalog!`, `#[granule]`, and
    `ConstraintDef`. Fields take `#[key]`, `#[unique]`, `#[unique(by = fn(f))]`,
    `#[reference(to = K, enforced)]`, `#[owner]`, `#[group]`, and kind-level
    `#[check(expr, refuses = E::V)]`. `app!` generates `Store::catalog()` and `Store::deployment()`
    automatically.
  - **Plain domain types (`Stored`, `Instant`, `Request`, `Answer`, `Item`, `Finite`, `Rejection`).**
    `#[derive(Stored)]` supports `#[stored(fresh | ordered | arithmetic)]`; `Val<T>` implements
    `AddAssign`/`SubAssign` for `T: Arithmetic`; `mithaq::Instant` is a plain `Stored` timestamp;
    `#[derive(Request)]` flattens nested structs, fixed arrays, enums with data, and `Vec<T>`
    request lists.
  - **Plain-function deeds (`#[deed]`, `#[deed_fn]`, `#[opaque]`).** Deeds are plain functions
    `#[deed] pub fn f(world: &World<Store>, req: Req) -> Result<Ans, Refuse>` returning plain
    answers (or `rec!(Ans { .. })`). `#[deed]` and `#[deed_fn]` rewrite comparisons, `!`, `&&`/`||`,
    `if`, and `match`/`if let`/`let .. else` while preserving source spans and rejecting
    `.unwrap()`/`.expect(..)`. `#[deed_fn]` helpers support compile-time typestate patterns
    (e.g. `Funded::charge`). `#[deed(isolation = serializable)]` opts a single deed into Postgres
    `SERIALIZABLE` with automatic retry.
  - **4 handles & 5 verbs.** `Query`, `Rec`, `Sel`, `Group`/`Whole`/`Held` with `get`, `require`,
    `ensure`, `lock`/`lock_shared`/`hold`, `insert`/`insert_or_skip`/`insert_or_same`/`put`/
    `insert_each`/`put_each`, `update` (`+=`/`-=` vs `.set`), `delete`, `snapshot` (tolerated stale
    reads), `group.replace_with`, `for line in req.lines`, and ordered top-N writes
    (`.order_by(..).limit(n)`).
  - **Plain caller API & Postgres startup schema check.** `Store::connect(pool).await?` validates
    Postgres tables, unique indices, and enforced foreign keys at startup and returns
    `PgApp<Store>`; `Store::in_memory().with(seed)` returns `MemoryApp<Store>`. Both execute via
    `app.run(deed, req).await?` with plain Rust inputs and outputs.
  - **Exact user-file spans in `spans.json` and `miq check`.** `#[track_caller]` propagation
    through `require`/`ensure`/`get`/`update`/`delete` and `Deed::LINE` population from `#[deed]`
    ensure every rendered refusal points to the exact line in the user's deed file.
  - **0.1 authoring surface deleted:** removed `#[request]`, 0.1 `#[deed]` on `impl Deed`,
    `#[deed_part]`, `#[derive(Preconditions)]`, `#[granule]`, `#[tolerate]`, `#[enforces]`,
    `kinds!`, `catalog!`, and 0.1 parity scaffolding; escape hatches (`Pool`, `OutboxEntry`,
    `state_machine`, `message`, `Payload`) live cleanly under `mithaq::hooks`.

## Unreleased (prior 0.1 work included in 0.2.0-alpha.1)

- **A refusal is drawn on the Rust source.** An export writes `spans.json` beside `each.miq` and
  `whole.miq` (`mithaq_planner::spans`): per design, the source line of each read, lock,
  precondition and write of each deed, and each deed's traced paths. It is not part of a design
  and `mithaq-check` never reads it; the `.miq` files are byte for byte what they were.
  `miq check` now prints, for a refusal, a stable code (`error[M0401]`; `M0x00` for a lack of rule
  family `x` with no page of its own), the lines it is about (`-->`, `:::`), a timeline marked
  *schematic* (a template of the rule, not a recorded run), what to try in order, and the rule.
  Refusals that lack the same thing at the same place are one message. `miq check --raw` is the
  former one line per refusal. New: `miq explain [CODE]`, `miq show [DIR | PACKAGE] DEED` (a
  deed's paths: locks, questions, writes), `miq repro CODE | DIR DEED` (a `Conn::pause` test of
  the timeline, to adapt), `miq check --write-verdicts FILE` and `--since FILE` (a design that
  passed then and is refused now is said so, with the writes other deeds make now and did not
  make then).
- **A deed that cannot be exported no longer hides the others.** A write no path reaches
  (`M0007`, before: a panic in the exporter) and a deed no path of which commits (`M0008`, before:
  `no landing path` with no position) are drawn at their line; the export binary writes the rest
  of the catalog and exits with code 3, and `miq check` checks it and exits with 1. Another panic
  of the exporter is caught and printed as an export error.

- **`miq`, the command line.** The conformance runner `mithaq-conf` (`tests/conf`) is now the crate
  `crates/mithaq-cli` with the binary `miq`. `miq check venue-desk` exports a package and checks it
  in one step; `miq check` also takes a directory or one file, and prints `deed 2 (book_room)` in a
  refusal where the export's `names.txt` is beside the file. `miq inspect DIR --deed book_room`
  prints one deed by name or index. `mithaq-conf run` is `miq test`; `export`, `scrub` keep their
  names; `miq bench` runs `bench/run.sh`. `check` shows the first refusal of a design unless
  `--all` is given. An application's export binary now calls `mithaq_cli::export_main`.
- **The file extension is `.miq`.** An export writes `each.miq`, `whole.miq` and `controls.miq`
  (before: `.mithaq`). The format inside is unchanged: the first line is still `mithaq-ir 1.0`, and
  `mithaq-check` reads standard input whatever the file is called. The reproduction of the closed
  gap report `gap-nullable-dependent-lock` keeps its name `repro.mithaq`, as it was filed.

- **The owner's record locked first orders the owner's records: the planner and the Postgres
  adapter.** `gap-parent-lock-name-group` is closed. A deed may lock an owner's record
  (`world.lock(Holder::by_key(&self.holder).exclusive())`) and read and write the owner's records
  of a kind that names it by a `#[reference]`, with no `#[granule]`, `all_of` or `of`.
  - *The planner* finds a region (`mithaq_planner::regions`) where the reference is required and
    never set, no deed locks the kind itself, every deed that asks about the kind holds the
    owner's record exclusively, and every write of the kind is an insert naming that owner, a set
    or delete of a record the deed checked is the owner's, or a `delete_where` pinned to the
    owner. The export (`export/parent_region.rs`, in `each.miq` and `whole.miq`) then declares
    the `regionDecl`, restates the checked read by key as a selection of the record *of the
    owner* (`require found r0` for `require r0.1 == in0`), restates the set or delete as a write
    of that selection, and leaves out every lock on the kind. *Example:* `replace_note` writes
    `where scan k20 where all [s0.0 == in1, s0.1 == in0] set .2 = in2` and holds only
    `lock a0 k21 g0 [in0]`. Where a condition fails nothing changes: the planner locks the
    records themselves, as before.
  - *The Postgres adapter* takes no key or row lock on the kind for such a landing, writes
    `UPDATE .. WHERE id = .. AND holder = ..` (and the same `DELETE`), and holds the owner's key
    (`pg_advisory_xact_lock`) beside its row lock, so two requests for an owner with no record
    still wait for each other.
  - *Feature case* `parent_lock_children` (`Holder`, `Note`; `add_note`, `replace_note`,
    `delete_note`): all three pass alone and whole, `whole ⇒ each` included in
    `no_deed_that_passes_whole_is_refused_alone`; controls and the forced orders on Postgres in
    `tests/features/tests/parent_lock_children.rs`. `tests/features/expect.json` gains the case's
    12 items: the 4 designs pass; of its 8 controls the 5 that take a lock away are refused, and
    the 3 that take only a validation away pass (the holder's lock alone keeps the reads). No
    other verdict changed, and
    `mithaq-classics` and `venue-desk` are unchanged. No Lean file and no grammar changed.

- **A lock that lets deletes through: "none found" beside inserts and deletes in one design.**
  The eight deeds of the lock matrix now pass in one design, each alone and all together
  (`the_eight_deeds_together`, 0 refusals), and `gap-none-found-beside-delete` is closed. Nothing
  is declared: no grammar, IR, planner or adapter file changed, and no exported design changed.
  - *The rule.* A group lock is read as a **delete-sparing lock** (`docs/GLOSSARY.md`) where
    every read it covers is used only to ask "none found", and some other deed or body only
    deletes records of the kind and holds no lock on that grouping
    (`Meaning.deleteSparingEmits`, derived in `Meaning.lockModeIn`). Such a lock stops inserts
    and sets, and lets deletes through. *Example:* `hold_code` locks the articles of code `c` and
    asks that none has that code. `put_article` (an insert) and `set_article` (a set) hold their
    locks on the code's group as before and wait for it. `drop_article` and `clear_article` only
    delete, hold no lock on the group, and are no longer refused with `writerNotLocked`.
  - *What the check does.* A deed or body that only deletes the kind owes no delete-sparing lock
    (`deleteExemptDeed`, `deleteExemptBody` in `lean/Mithaq/Check/Locking/Rules.lean`). A
    delete-sparing lock gives no credit as an ordinary lock on a read; it keeps only "none found"
    (`noneFoundLockedAt`, strategy `sparingDeletesLocked`, `lean/Mithaq/Check/Isolation/Rules.lean`).
    Both are in the three forms of the check; the summary of the modular form has one new field,
    the deeds that only delete (`pureDeleters`).
  - *The assumption.* Such a design reports `FiniteStore` for the kind, as "none found" with no
    lock does: deletes pass the lock, and only a finite selection stays empty under them
    (`docs/ASSUMPTIONS.md` has the timeline).
  - *Kernel and proof.* A new lock mode `LockMode.pessimisticSparingDeletes`: a write conflicts
    with it where it would conflict with the sparing lock and is not a delete
    (`avoidsSparingDeletes`, `lean/Mithaq/Kernel/World/State/Frame.lean`). Under it a locked read
    can only shrink (`a_sparing_deletes_lock_protects_its_reads`,
    `lean/Mithaq/Kernel/Protect/Pessimistic/SparingDeletes.lean`); the strategy
    `strategySparingDeletesLocked` keeps "none found" from that
    (`lean/Mithaq/Strategies/Pessimistic.lean`), and
    `a_none_found_locked_precondition_is_kept`
    (`lean/Mithaq/Sound/Isolation/NoneFoundLocked.lean`) bridges it to the check. The statement of
    the locking obligation (`LockingGives.writersLock`, `othersLock`) has one more alternative:
    the writer is delete-exempt. The top theorems are unchanged. Proof counts: 311 modules, 45,395
    constants and 6,103 public theorems (before: 308, 45,015 and 6,036).
  - *Refused, each a `decide` trial* (`Trials/Part7.lean`, `DeleteSparingLock`): "found" beside
    the two unlocked deletes; "none found" beside an unlocked insert; beside an unlocked set of
    the tested field; beside a deed that deletes and also inserts without the lock.
  - *One verdict of an existing trial changed, by design* (`Trials/Part3.lean`): a deed that
    holds a lock on a whole kind and asks "none found", beside a body that deletes by a condition
    and holds no lock, now passes and reports `FiniteStore`. Its three other refusals stand.
  - *Limits.* The lock must leave a field free to spare (the conditions of the sparing lock), so
    a lock by key is never read this way. A deed that deletes and also inserts or sets the kind,
    or whose outbox message lands in it, still owes the lock. The planner and the Postgres
    adapter are unchanged: the store takes the same locks as before.

- **The checker keeps a precondition by a lock on the owner's record (`regionLocked`).** Checker
  and proof only; the export does not declare the form yet, so no exported design changes its
  verdict and `gap-parent-lock-name-group` stays a known gap, now of the exporter.
  - *The rule.* `regionLockedByItsReads` (`lean/Mithaq/Check/Isolation/Rules.lean`, in the three
    forms of the check): a precondition that reads no inline kind passes where each read it reads
    is kept whole by a region lock, which until now kept only written values. *Example:* a design
    declares that an owner's record keeps the notes naming it by the fixed field `owner`.
    `add_note` holds owner 1 exclusively and asks that no note of owner 1 is titled "b";
    `replace_note` and `delete_note` hold owner 1 exclusively and update or delete `WHERE id = ..
    AND owner = 1`. All three pass, whole and each beside the others, holding no lock on a note.
  - *The proof.* A new strategy of the pessimistic family (`strategyRegionLocked`,
    `lean/Mithaq/Strategies/Pessimistic.lean`) on the existing commit lemma
    `a_region_read_holds_off_at_commit`, and its bridge to the check
    (`a_region_locked_precondition_is_kept`, `lean/Mithaq/Sound/Isolation/Region.lean`). No file
    under `lean/Mithaq/Kernel/` and no grammar changed. Proof counts: 45,015 constants and 6,036
    public theorems (before: 44,977 and 6,024).
  - *Refused, each a `decide` trial* (`Trials/Part5.lean`, `ParentLockChildren`): a writer that
    takes no lock on the owner; a reference field that may change; a writer holding the owner's
    record shared (two of them do not exclude each other).
  - *Not built.* A label written by its key alone under the owner's lock is not credited: the
    kernel asks every writer for its lock in every state, and a write by key touches whatever
    record is at the key. The planner does not yet declare the region, drop its own locks on the
    child kind, or state the owner-pinned write, and the Postgres adapter does not run it; so
    there is no feature case and no run on Postgres for this form.

- **"None found" beside a deed that only deletes, and the named assumption `FiniteStore`.** A
  precondition that a selection found none (`sel.is_empty()`) now passes with no lock beside
  writers that only take records away: `hold_code` beside `drop_article` and beside
  `clear_article`, the last two cells of the lock matrix. All 16 pairs pass (`OPEN` is empty).
  - *The rule.* `noneFoundAt` (`lean/Mithaq/Check/Isolation/Rules.lean`, in the three forms of the
    check): the read is a plain scan of a kind whose declared changes bring no record, and its
    condition reads the call's input and fields no declared change names. Then no record can
    enter the selection, and records leaving cannot break "none found". "Found" beside a delete,
    and "none found" beside an insert or a set of the tested field, are still refused with no
    lock (three `decide` trials each way, `Trials/Base.lean`).
  - *The assumption.* The model's state is a map over every key, so a selection of infinitely
    many records answers "none found", and one delete of all but one of them would break it.
    `FiniteStore` (`Checklist.finiteStore`, a conjunct of `assumedLeft`) says each state holds
    finitely many records of the kinds a design counts finite (`Meaning.finiteKind`: the kinds
    such preconditions read). It is reported only by a design that has such a precondition;
    `docs/ASSUMPTIONS.md` shows the history it rules out.
  - *Kernel.* `Deeds.finite` (no kind by default), `finitelyMany`, `finiteStore`; the confluence
    strategy (`Strategies.strategyConfluent`) may keep a precondition through a stronger one the
    finite store gives on what the request read. Soundness of the rule:
    `lean/Mithaq/Sound/Isolation/NoneFound.lean` (`a_none_found_precondition_is_preserved`,
    `a_none_found_precondition_is_kept`).
  - *Closed by the delete-sparing lock above.* The eight deeds of the matrix in one design: with
    an insert of the kind present the check takes its group lock, and the deeds that delete were
    refused with `writerNotLocked` (`gap-none-found-beside-delete`, the whole-design half).

- **A declared written field in a deed that takes a lock.** `#[tolerate(written = K, fields =
  [f], ..)]` is now credited whether or not the deed holds a lock, with no windows declared.
  `hold_locked` (case `copied_value`) locks a customer, counts the customer's orders and inserts
  an order at a venue's price read under no lock: the order keeps the price it read, and the
  count is as at the commit. Without the declaration it is refused with
  `Isolation / readNotLocked`; the order's key, its other fields, the reply and the choice of
  case may not rest on the unlocked read.
  - *Kernel.* A locked request without windows is now promised its plan alike at the commit **but
    at its declared written fields** (`Checklist.requestRule`, `toleranceOf`,
    `lostAtADeclaredField`); its preconditions, its choice of case and its reply stay as at the
    commit. Before, such a request tolerated nothing.
  - *Checker.* One rule, `writtenRouteOk` (`lean/Mithaq/Check/Isolation/Rules.lean`), in the three
    forms of the check, with its soundness proof (`written_route_accepts_alike`,
    `values_kept_but_written_hold_at_commit`, `lean/Mithaq/Sound/Isolation/ValuesTolerated.lean`).
    A deed whose permission declares a written field keeps its locks whole (`wholeRoutesIdle`).
    Eight `decide` trials (`Trials/Base.lean`).
  - *Planner.* A locked deed with a declared written field claims no read-set validation where
    its by-key locks keep every keyed read it holds: its landing does not re-check the read it
    copies from, and the exported design no longer says it does.
  - *Tests.* The control and three forced orders on Postgres
    (`tests/features/tests/writer_locks.rs`): the price moves under a held request; two requests
    of one customer, held before the commit and held with the lock taken.

- **A declared written field, four more cases, and two guards against a silent regression.**
  - *The checker credits a declared written field* (`#[tolerate(written = K, fields = [f], ..)]`)
    for a deed that holds no lock: the value written to the field is asked nothing, the source
    read by key or found by a selection. `hold_price` and `hold_by_name` (case `copied_value`) pass
    beside `set_price`; an order keeps the price it read. The credit is one rule of the checker
    (`branchAlikeBut`, `lean/Mithaq/Check/Isolation/Unlocked.lean`) with its soundness proof
    (`kernelWritesList_alike_but`, `runsBy_blankPlan_eq`): the kernel's guarantee already blanked
    declared fields, so no file under `lean/Mithaq/Kernel/` and no grammar changed. Proof counts:
    44,832 constants and 5,986 public theorems (before: 44,756 and 5,972). Still open: the same
    copy in a deed that also takes a lock.
  - `list_compare_delete`: `K::delete_each(&self.lines, |line| ..)` deletes each listed record only
    where it still holds the line's value. The export no longer lists the per-item lock of such a
    delete where nothing of the deed leans on it, so the other writers of the kind owe it nothing.
  - `name_per_owner`: three deeds keep a name free per owner through `K::all_of(&owner)` and
    `K::of(&owner, &key)`. A lock taken through a `#[granule]` handle is now taken by **every**
    writer of the kind, in the design and in the store: before, a deed that only deletes took no
    group name (a delete cannot break "none found") and was refused with `writerNotLocked`.
    A store change: such a delete now waits for a holder of its owner's group.
  - `insert_from_selection`: one new record per record of a selection, with a value of the record
    the request names, read once before the closure.
  - `tests/features/tests/lock_matrix.rs`: four lock levels against four write forms, 16 designs;
    14 pass, 2 are recorded with their exact refusal (a "none found" check beside a deed that only
    deletes: `gap-none-found-beside-delete`). `miq test` and the same test check `whole ⇒ each`:
    no deed that passes in a whole design is refused alone; a break fails the run and cannot be
    blessed.
  - The porting guide has the table of writes, the loop guidance for `readsFact` and
    `keyReadsAFact`, and the owner's-group idiom. Known gaps kept: the owner's **row** as the lock
    of the owner's records (`gap-parent-lock-name-group`), a read inside an `insert_all` closure
    of a different record per row (`gap-insert-from-join`).

- **A deed alone holds the writer locks it holds in the whole design.** Four designs that the
  whole design passed, or that no design passed, now pass alone and whole; each is a feature case
  with its control and its forced-order race on Postgres (`tests/features/tests/writer_locks.rs`).
  `one_marked`: a writer of a kind another deed locks whole takes the kind's name as an intent
  lock in its own design too (before: a shared lock on the field it writes, refused). `unique_name`:
  a deed that sets a field its own exclusive group lock is keyed by holds the two writer locks on
  the group it leaves and the group it joins. `whole_lock`: `world.lock(K::whole().exclusive())`
  now excludes the writers of `K`, in the design and in the store: each takes the kind's advisory
  name shared in its commit. `count_own_writes`: a selection read through
  `world.lock(K::all_of(&owner))` is locked by the owner's group alone, whatever it filters by.
  `miq check` prints a hint under `notNamed`; the porting guide documents foreign keys in the
  deployment and eight idioms. Open: `gap-hold-over-tolerated-read` (a tolerated written value
  needs a checker rule; the guide's known gaps).

- **A lock through a nullable reference field.** A deed may read, lock and write the record a
  nullable field names, under `if let Some(id) = rec.field().get()`. The exporter guards its
  re-check of the key (`require any [not(?r0.1), r0.1 == in1]`) and keys the guarded write by the
  carried input; the checker accepts the guarded re-check and proves it for the states where the
  field is present. Closes the gap report `gap-nullable-dependent-lock`. New suite
  `mithaq-features` with the case `nullable_lock`.

- **A write through a nullable reference in a deed with preconditions.** Such a deed's export puts
  the path where the field is present in the deed's fallback writes (taken when no case's condition
  holds) and gives the other path a case, `when: not(?r0.5)`. The exporter now keys the fallback's
  write by the carried input too (`set k4[in3].2 -= 1`): that the field is present follows from
  each case's condition not holding. Before, the write stayed keyed by the field and the whole
  design was refused (`LockingDiscipline / writerNotLocked`) as soon as another deed read the
  record under a lock. The checker is unchanged. The case `nullable_lock` gains `cancel_part`
  (reads the parent inside the guard) and `release_part` (`world.lock`, then `world.expect`).
- **Two optional reads in one deed.** `if let Some(wallet) = world.read(..) { .. }` followed by
  the guarded block of a nullable reference (`if let Some(id) = booking.coupon_id().get() { if let
  Some(coupon) = world.read(..) { .. } }`) was refused, alone and in the whole design
  (`WellFormedness / unguardedRead`, at the second write), although either block alone passed.
  With two optional reads the path "first absent, second present" is the deed's fallback, and that
  the nullable field is present there follows only from the cases' conditions taken together. The
  exporter now reads it off them (every assignment of the conditions' parts that makes all of them
  false holds the field), and factors a `holds` common to every disjunct of a condition out of
  its `any`. The checker is unchanged. New case `booking_refund` in `mithaq-features`.
- **A deed alone holds exclusively the record it locks and writes.** `world.lock(K::by_key(..))`
  on a record the same deed sets or deletes was exported shared in `each.miq` and exclusive in
  `whole.miq`, so a deed could pass in the whole design and be refused alone
  (`LockingDiscipline / writerNotLocked ... at other actor`, where another deed inserts the kind).
  `each.miq` now states the lock as the store takes it: in the write's mode. In `mithaq-features`
  the two controls `release_part: without its shared lock` are gone with the shared lock; no other
  verdict of the three suites changed.
- **`miq check`.** A directory that holds a `Cargo.toml` and no export is checked as its package
  (`miq check my-app` where `./my-app/` is the package's directory). `--controls` counts the
  controls apart (`designs: 8 ok, 0 refused`, `controls: 8 broken variants refused, 7 ok`) and a
  refused control no longer makes the exit code 1. A refusal reads `kind 4 (Coupon)`, `lock 0 of
  deed 4 (set_coupon_cap)` (before: `dependentLock 4.0`) and `other actor (body 2)` (before:
  `body 2`). `names.txt` names the numbers of each deed alone as well as of the whole design. The
  neutral vocabulary is built in from a copy inside the crate, so `mithaq-cli` builds when vendored.
- **`mithaq`.** `Lockable`, the trait of what `world.lock` takes, is exported and documented.
- **The benchmark has two scenarios**, `bench/run.sh` (`cloud`: 64 workers 5 ms from the database)
  and `bench/run.sh --scenario flash-sale` (64 buyers 1 ms away, 4 rooms, 2 promo codes). The table
  of 16 workers on the database's own host is gone: its coupons were spent during the warm-up and
  nothing in it was contended.

## 0.1.0-alpha.1

The first public alpha. Expect rough edges; gap reports and ports of real applications are the
most useful feedback (see `docs/PORTING-AND-GAP-REPORT.md`).

- **Checker** (`lean/`): `mithaq-check`, a native executable compiled from Lean 4, with a machine
  checked proof that a design it accepts keeps its guarantee on every history its store allows.
  The proof library uses only `Init` and `Std` and rests on Lean's three standard axioms.
- **Text IR** (`spec/`): `mithaq-ir 1.0`, with the Lean and Rust codecs generated from one grammar.
- **Rust kit** (`crates/`): `mithaq` (authoring), `mithaq-macros`, `mithaq-ir`, `mithaq-planner`
  (trace, plan and export), `mithaq-runtime`, and `mithaq-pg` (the Postgres adapter).
- **Tests and benchmarks** (`tests/`, `bench/`): the conformance runner (`mithaq-conf`; `miq test` since), three
  classical benchmarks (SmallBank, a courseware application, TPC-C), and a venue desk application
  with a plain-SQL reference in three isolation modes.

The wire format is versioned separately: this release reads and writes `mithaq-ir 1.0`.
