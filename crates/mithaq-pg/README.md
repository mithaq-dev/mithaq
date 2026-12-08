# `mithaq-pg`: the Postgres keeper

Runs Mithaq applications on PostgreSQL. It declares what Postgres offers (row and advisory locks,
validations, unique keys, foreign keys), turns a deed's plan into SQL, manages connections, and
retries. Built for concurrent requests.

```rust
use mithaq_pg::{Pool, PostgresStore as _};

let app = School::connect(Pool::connect(&url)?).await?;  // checks the schema
let out = app.run(enroll, req).await?;
```

## How a request runs

**Two round trips:** one that reads, then one commit statement (calling a compiled `land_<hash>`
PL/pgSQL function) that takes the planned locks, re-checks what must be re-checked, and writes. A
lock is held for that one statement only, never across the network.

## The relay

Effects in another store (a charge, a file) are written to `mithaq_outbox` in the commit that
decides them. The relay sends them after:

```rust,ignore
// ignore: `app` is a started application (`Shop::connect(pool).with(adapter).await?`)
let relay = app.relay();       // runs each ending deed whose request implements `FromEnded`
let stop = relay.stopper();
let thread = relay.spawn();    // dedicated thread with a single-threaded Tokio runtime + LocalSet
// ..
stop.stop();
thread.join().unwrap()?;      // Err: the relay may not start (`Relay::check`)
```

- **Claims** due rows with `FOR UPDATE SKIP LOCKED` and a lease (`holding`, 30 s by default), so two
  relays never send one row at once, and a dead relay's rows are taken over.
- **Asks again** under the same key after silence, where the plan says `keep_asking`; from the
  deadline under `give_up_after`; sends a cancel by the key under `cancel_first`.
- **Runs the ending deeds** the plan names, on each answer and at each bound; never on silence,
  except after `nothing_to_undo()`.
- **The module comment** of `src/relay.rs` maps each relay assumption of
  [ASSUMPTIONS.md](../../docs/ASSUMPTIONS.md#outside-stores-and-the-relay) to the code that meets
  it. The full guide is [MULTI-STORE-AND-OUTBOX.md](../../docs/MULTI-STORE-AND-OUTBOX.md#running-the-relay).

## Layout

| path | what it holds |
|---|---|
| `src/app.rs` | the caller API: `deployment()`, `connect(pool)`, `for_test(pool, strategy)` |
| `src/engine.rs` | one request of a deed on Postgres, under every strategy |
| `src/reads.rs` | the read plan: each deed's reads as prepared statements |
| `src/sql/` | the SQL (`mod.rs`, `landing.rs`, `writes.rs`): fetches for the reads, and the one commit statement |
| `src/lockplan_sql.rs` | how each planned lock becomes Postgres locks |
| `src/template.rs` | a commit compiled for one path |
| `src/conn.rs` | the connection, in Postgres's native protocol; round trips are counted |
| `src/schema.rs` | the startup check against `pg_catalog`: tables, unique indexes, foreign keys, required columns |
| `src/relay.rs` | the relay: claims owed `mithaq_outbox` rows, sends them through the adapters, runs the ending deeds |
| `src/pg_process.rs` | a private Postgres cluster for tests and benchmarks |

## Notes

- **Production deployment:** see [PRODUCTION-POSTGRES.md](../../docs/PRODUCTION-POSTGRES.md) for Postgres 15+ and PgBouncer 1.21+ settings, `Send` web server handlers, TLS (`Pool::connect_with_tls`), pre-deployed DDL (`emit_sql` + `Connect::no_ddl`), `RelayObserver`, environment variables, and zero-downtime rolling deploys.
- **`connect` fails fast with `Fault::Schema`** if a declared table, unique index or enforced foreign
  key is missing, or a table has a required column the kind doesn't declare.
- **Tests need `initdb`, `pg_ctl` and `psql` on `PATH`.** `pg_process.rs` starts a throwaway cluster
  per test directory.
- **The store must take at least every lock the design claims.** Its tests check it from Postgres's
  own lock table (`tests/lock_contract.rs`), and that every lock it takes is in the design
  (`tests/lockplan_shadow.rs`).
