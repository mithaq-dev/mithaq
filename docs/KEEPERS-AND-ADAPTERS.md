# Keepers, Store Offers, and Writing a New Adapter

**No store's name appears in the planner, the exporter, or the checker.** Everything Mithaq knows about a database or storage backend enters through the `Offer` its **keeper** (store adapter) declares. A dedicated test in `mithaq-planner` (`the_planner_names_no_store`) scans the planner's source tree and fails the build if a store's name leaks in.

This guide is for engineers running Mithaq on SQLite or another backend, and for adapter authors implementing a new keeper (MySQL, FoundationDB, TiKV, etc.). For day-one deed authoring, start with [ONBOARDING.md](ONBOARDING.md). For writes to external services such as payment gateways and object stores, see [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md).

## The pieces

| Piece | Where | What it is |
|---|---|---|
| `Arena` | `mithaq` | the part of the world one keeper keeps. Every kind names its arena |
| `Keeper` | `mithaq-planner` | a store's name, its `Offer`, its name for each kind, and an optional `StoreView` |
| `Offer` | `mithaq-planner` | what the store can do, in three parts. `realizes` maps each generic `Need` (`ConditionalLanding`, `Uniqueness`, `ExclusionByKey`, `HoldInputs`) to the mechanism that meets it. `uniques`, `nullable`, `foreign_keys` and `bounds` list the constraints it enforces. `mechanisms` (`Mechanisms { pessimistic, optimistic, structural, schema_evolutions }`) names whatever it runs beyond those |
| `Deployment` | `mithaq-planner` | which keeper keeps each arena. Deployment configuration, never in a deed |
| `ArenaOffer` | `mithaq-ir` | the offer as exported beside the design: the lock forms, validations and constraints of each arena, per protection family, with relative costs. Built from the `Offer` alone |
| `StoreView` | `mithaq-planner` | the store's own view of a commit, which the lock plan is built with: its group writes, the questions its own guards keep, the records a conditional write already holds |
| `KeeperKind` | `mithaq` | what `#[store(keeper = ..)]` records: `Postgres`, `Memory`, or `Custom("name")` for any other keeper |

**The planner picks protection only from what the keeper offers.** A store with no locks gets no pessimistic plan; a store with no unique index gets no structural credit for uniqueness. A second test (`a_weak_keeper_gets_only_what_it_declares`) gives the exporter a keeper that declares almost nothing and asserts that it is credited with nothing more.

## The keepers that ship

| | `mithaq-pg` | `mithaq-sqlite` | the in-memory runner |
|---|---|---|---|
| **store** | PostgreSQL | SQLite, a file or in memory | a map in the process |
| **declare** | `#[store(keeper = postgres)]` (the default) | `#[store(keeper = sqlite)]` | any store |
| **open** | `Shop::connect(pool)` | `Shop::sqlite("shop.db")`, `Shop::sqlite_in_memory()` | `Shop::in_memory()` |
| **how a request commits** | one read round trip, then one auto-compiled PL/pgSQL statement (`land_<hash>`) that takes planned locks, re-checks, and writes ([details](ARCHITECTURE.md#stage-5-how-postgres-compiles-any-command-into-one-commit-statement-vs-sqlite-begin-immediate)) | one `BEGIN IMMEDIATE` transaction in WAL mode: the database's single write lock is held from the first read to the commit | one request at a time |
| **locks it offers** | all five forms, as row locks and advisory locks: requests on different records run together | all five forms, each met by the one write lock: one writer at a time, whatever the plan | none needed |
| **validations** | read, precondition, read-set and granule validation; version and parent-version compare-and-set | read, precondition, read-set and granule validation | — |
| **constraints** | unique keys (partial ones too), foreign keys | unique keys, foreign keys | checked in memory |
| **owed work across stores (outbox), schema evolutions** | yes | not offered | — |
| **use it for** | concurrent production workloads | embedded and single-node applications; tests against a real database file | unit tests in microseconds |

The two database keepers declare different offers, and the same deeds are checked against each. `mithaq-sqlite` declares only what one writer at a time gives it and leaves out what it does not run, so the planner never plans a mechanism SQLite lacks. Its test catalog (`crates/mithaq-sqlite/tests/desk.rs`) passes `mithaq-check` on SQLite's own offer, has its broken controls refused, and keeps every invariant with 16 threads racing on one database file.

### Concrete limits of shipped keepers

- **`mithaq-sqlite`:**
  - **No partial or expression `#[unique]` constraints:** startup fails (`Fault::Schema`) if a kind declares `#[unique(by = ..)]` or a conditional unique constraint (`crates/mithaq-sqlite/src/lib.rs`).
  - **No `Value::List` fields:** storing a list-typed field fails with a SQL conversion error (`to_sql`).
  - **No `Observer` / outbox:** `.observed_by(...)` and cross-store effects (`mithaq_outbox` + relay) are Postgres-only in 0.2.
- **`mithaq-objects` (outside store):**
  - **Single-column text (or integer-as-text) keys only:** `Landing::key_text` uses only the first key field (`<kind>/<key>`), so composite keys are not supported.
  - **Behavior & scope:** `Objects::same()` streams staged and stored objects chunk-by-chunk in O(1) memory, `mithaq_objects::STAGING` (`staging/`) and `mithaq_objects::LANDED` (`landed/`) are both swept by `sweep_staged` (grant S3 IAM permissions on both prefixes alongside kind prefixes), and Postgres deciding arenas support custom `#[store]` arena names (`arena = "..."`; [MULTI-STORE-AND-OUTBOX.md#limits](MULTI-STORE-AND-OUTBOX.md#limits)).

## Proposing a new adapter

Take MySQL, FoundationDB, or TiKV. An adapter is complete when it covers these seven steps:

1. **Declare the keeper.** Write a constructor like `mithaq_pg::postgres(tables, uniques) -> Keeper` or `mithaq_sqlite::sqlite(..)` returning the store's name and an `Offer` listing only what the store really does. The export derives `ArenaOffer` from it and nothing else:

   | You declare | The design is told the arena offers |
   |---|---|
   | `realizes[ExclusionByKey]` | the lock forms `key`, `tuple`, `wholeKind`, `fieldScoped`, `listPerItem`, and `granuleValidation` |
   | `realizes[ConditionalLanding]` | `readValidation`, `preconditionValidation` |
   | `realizes[Uniqueness]`, or any `uniques` | `unique` (`uniqueFiltered` with `nullable` ones) |
   | any `foreign_keys` | `referenceOnWrite`, `referenceIntegrity` |
   | `mechanisms` | exactly the names listed: `readSetValidation`, `versionCas`, `parentVersionCas`, `raises`, `rises`, schema evolutions |

   *Example.* A store with optimistic transactions and no blocking locks realizes `ConditionalLanding` and `Uniqueness`, lists `readSetValidation`, and leaves `ExclusionByKey` out. The planner then plans validations and never a lock.

2. **Name it.** `#[store(keeper = my_store)]` takes any name (`KeeperKind::Custom("my_store")`). Provide an extension trait like `PostgresStore` or `SqliteStore` giving every store its `deployment` and its constructor.

3. **Implement `StoreView`** where the store has guards of its own (five methods); otherwise leave `Keeper::view` empty (`None`), as the SQLite keeper does.

4. **Run a request.** Take at least the planned locks, read, decide, re-check what must be re-checked, and write all or nothing.
   - `mithaq-pg` does this through the `Store` trait of `mithaq-runtime`, with compiled read plans and 2-trip commit statements.
   - `mithaq-sqlite` is the short one to read first, because a store with one writer at a time needs only a `BEGIN IMMEDIATE` transaction around the deed.

5. **Meet the store contract.** [ASSUMPTIONS.md](ASSUMPTIONS.md) is the specification:
   - `valid`: locks exclude, a commit is all or nothing;
   - `ReadsAfterLocks`: lock, then read; or read, then re-check everything under the locks;
   - `HeldToLanding`, `GroupOfValuedAtLanding`, and any other assumption a design reports.

   **The store must take at least every lock the design claims.** Taking more is slower and sound; taking fewer voids the proof.

6. **Set up or check the schema at startup:** verify that every declared kind, unique key, and enforced reference exists in the store before the first request (`Store::connect` checks Postgres's catalog; the SQLite keeper creates what is missing).

7. **Prove it by tests.**
   - The deeds of a small catalog pass `mithaq-check` on *your* offer and their broken controls are refused.
   - Racing threads or connections keep every invariant.
   - For a store with real concurrency, mirror the four suites Postgres passes:

   | Test | What it shows | Postgres's version |
   |---|---|---|
   | forced-order races | under `Planned` the breaking order cannot happen; under `Unprotected` it does | [tests/races](../tests/races/src/lib.rs) |
   | lock contract | the store really holds each planned lock, read from the store's own lock table | [lock_contract.rs](../crates/mithaq-pg/tests/lock_contract.rs) |
   | store and IR parity | every lock the store takes is in the design, or is left out for a listed reason | [lockplan_shadow.rs](../crates/mithaq-pg/tests/lockplan_shadow.rs) |
   | the lock grid | holder against writer against key shape, cell by cell | [lock_grid.rs](../crates/mithaq-cli/tests/lock_grid.rs) |

Open an issue first with the offer you intend to declare before writing the runner: the offer determines what the planner may plan, and it is the part worth agreeing on up front. What 0.3 adds for adapter authors is tracked in [ROADMAP-0.3.md](ROADMAP-0.3.md#pillar-5-more-stores-and-a-keeper-ecosystem).
