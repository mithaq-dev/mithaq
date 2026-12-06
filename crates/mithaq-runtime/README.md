# `mithaq-runtime`

Runs planned deeds: it decides a request on plain values, sends its reads to the right store, takes
the commit, answers, and retries. It knows no particular store. Each store's adapter implements
its `Store` trait.

It also contains the **in-memory runner**, for unit tests in microseconds:

```rust
use mithaq_runtime::{InMemoryStore as _, Seed};

let app = School::in_memory().with(Seed::new().put(Course { /* .. */ }));
let ans = app.run(enroll, req).await.expect("no store fault");
```

## Layout

| path | what it holds |
|---|---|
| `src/store.rs` | the `Store` trait every adapter implements |
| `src/app.rs` | the in-memory caller API (`in_memory()`, `run`, `run_with_stats`) |
| `src/fast.rs` | deeds run as plain Rust at request time |
| `src/landing.rs`, `src/prog.rs` | a request's commit ("landing"), built from the traced path the run took and the request's values |
| `src/cx.rs` | what a request runs with: the strategies, the shared context, statistics |
| `src/keyed.rs` | retries under a client's idempotency key |
| `src/observe.rs` | one `Outcome` per request, for the service's observer |
| `src/outside.rs` | `OutsideStore`, the trait an outside store's adapter implements (`offer`, `land`, the async `records` and `read`, `answers_within`), the `Landing` it makes (`Insert`, `Delete`, `Replace`, each naming a `deadline` or none), its `Answer` (`Landed`, `Rejected`, `Silence`), and the startup checks of each adapter against its store's declaration and the relay's send timeout |
| `src/relay.rs` | the relay's decisions, with no store: what to do with an owed step now, and after each answer, per the effect's plan; the send timeout and the check that each effect's bounds leave room for the row hold |
| `src/fakes.rs` | in-memory fakes of outside stores (object storage, a payment gateway) that fail on purpose, by seed: test adapters |

## Notes

- **No store names here** (no SQL, no Postgres). An adapter crate adds them. The relay's loop,
  which claims rows and runs ending deeds, is the store's: `mithaq_pg::relay`.
- **The in-memory runner behaves like the real keepers** on what a read sees: every read sees the
  state from before the deed's writes, applied together at the commit.
