# `mithaq-pg`: the Postgres keeper

Runs Mithaq applications on PostgreSQL. It declares what Postgres offers (row and advisory locks,
validations, unique keys, foreign keys), turns a deed's plan into SQL, manages connections, and
retries. Built for concurrent requests.

```rust
use mithaq_pg::{Pool, PostgresStore as _};

let app = School::connect(Pool::new(&url, std::time::Duration::ZERO)).await?;  // checks the schema
let out = app.run(enroll, req).await?;
```

## How a request runs

**Two round trips:** one that reads, then one commit statement (a `DO` block) that takes the planned
locks, re-checks what must be re-checked, and writes. A lock is held for that one statement only,
never across the network.

## Layout

| path | what it holds |
|---|---|
| `src/app.rs` | the caller API: `deployment()`, `connect(pool)`, `for_test(pool, strategy)` |
| `src/engine.rs` | one request of a deed on Postgres, under every strategy |
| `src/reads.rs` | the read plan: each deed's reads as prepared statements |
| `src/sql.rs` | the SQL: fetches for the reads, and the one commit statement |
| `src/lockplan_sql.rs` | how each planned lock becomes Postgres locks |
| `src/template.rs` | a commit compiled for one path |
| `src/conn.rs` | the connection, in Postgres's native protocol; round trips are counted |
| `src/schema.rs` | the startup check against `pg_catalog`: tables, unique indexes, foreign keys, required columns |
| `src/pg_process.rs` | a private Postgres cluster for tests and benchmarks |

## Notes

- **`connect` fails fast with `Fault::Schema`** if a declared table, unique index or enforced foreign
  key is missing, or a table has a required column the kind doesn't declare.
- **Tests need `initdb`, `pg_ctl` and `psql` on `PATH`.** `pg_process.rs` starts a throwaway cluster
  per test directory.
- **The store must take at least every lock the design claims.** Its tests check it from Postgres's
  own lock table (`tests/lock_contract.rs`), and that every lock it takes is in the design
  (`tests/lockplan_shadow.rs`).
