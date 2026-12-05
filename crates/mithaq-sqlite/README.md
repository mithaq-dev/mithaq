# `mithaq-sqlite`: the SQLite keeper

Runs Mithaq applications on SQLite: embedded, single-node, one writer at a time.

```rust
use mithaq_sqlite::SqliteStore as _;

let app = School::sqlite("school.db")?;   // creates the tables, unique indexes and foreign keys
let out = app.run(enroll, req).await?;
```

`School::sqlite_in_memory()` opens a throwaway database.

## How a request runs

Each request runs inside one `BEGIN IMMEDIATE` transaction. SQLite's single write lock for the whole
database is taken first, then the deed reads, decides and writes, and the transaction commits. No
other writer runs in between, so every lock a design claims is held, and more.

A request reads only what it asks for: a record by its key, or a selection by the equalities its
filter pins. Each `#[index]` and each enforced reference gets an index, so those reads touch only
the rows they return.

## What it offers, and what it doesn't

| offers | doesn't offer |
|---|---|
| every lock form (all met by the one write lock), validations, unique keys, foreign keys | owed work across stores (an outbox), version and parent-version compare-and-set, schema evolutions |

The checker judges your deeds against exactly this offer, so the planner never plans something
SQLite doesn't run.

## Layout

| path | what it holds |
|---|---|
| `src/lib.rs` | the keeper (`sqlite(..)`), its `Offer`, the deployment, and the runner `SqliteApp` |
| `src/reads.rs` | fetching what a request reads |
| `tests/desk.rs` | a test catalog: passes the checker on SQLite's offer, its broken controls are refused, and 16 threads racing on one file keep every invariant |

## Notes

- **Refusals are typed,** as on Postgres. A `UNIQUE` or `FOREIGN KEY` violation the deed declares no
  refusal for is a `Fault::Runtime` naming the constraint.
- **The short adapter to read first** if you're writing your own keeper.
