# `crates/`: the Rust kit

The Rust half of Mithaq: where an application's commands (deeds) are written, traced, planned,
exported for the checker, and run on a store. Everything here is MIT-licensed.

## The crates, in the order a deed meets them

| crate | role | readme |
|---|---|---|
| [`mithaq`](mithaq) | the authoring kit: `#[store]`, `#[kind]`, `#[deed]`, `World`, typed values and queries. **The only crate an application's deeds import** | [README](mithaq/README.md) |
| [`mithaq-macros`](mithaq-macros) | the procedural macros behind `mithaq` | [README](mithaq-macros/README.md) |
| [`mithaq-planner`](mithaq-planner) | traces every deed, indexes every write, derives each deed's protection, exports the design | [README](mithaq-planner/README.md) |
| [`mithaq-ir`](mithaq-ir) | the design as Rust types, and its `mithaq-ir 1.0` text printer | [README](mithaq-ir/README.md) |
| [`mithaq-cli`](mithaq-cli) | `miq`, the command line: export, check, explain, test | [README](mithaq-cli/README.md) |
| [`mithaq-runtime`](mithaq-runtime) | runs a request (decide, commit, answer); knows no store. Also the in-memory runner for tests | [README](mithaq-runtime/README.md) |
| [`mithaq-pg`](mithaq-pg) | the Postgres keeper: its offer, its SQL, connections, retries | [README](mithaq-pg/README.md) |
| [`mithaq-sqlite`](mithaq-sqlite) | the SQLite keeper: its offer, and a runner inside one `BEGIN IMMEDIATE` per request | [README](mithaq-sqlite/README.md) |
| [`mithaq-objects`](mithaq-objects) | an outside store's adapter over any `object_store` backend: files put through staging, replaced (blind or at the version read), deleted, read by key | [README](mithaq-objects/README.md) |

```text
your deeds ──▶ mithaq (+ macros) ──▶ mithaq-planner ──▶ mithaq-ir ──▶ .miq ──▶ mithaq-check (prebuilt)
                                          │
                                          └─▶ plan ──▶ mithaq-runtime ──▶ a keeper (mithaq-pg, mithaq-sqlite, yours)
                                                              │
                                                              └─▶ the relay (mithaq-pg) ──▶ outside stores: mithaq-objects, your gateway adapter
```

## The layering rule

**The planner knows no store, and the runtime knows no store.** Each store has an adapter crate
that declares what it offers (its `Offer`: locks, validations, constraints) and translates plans
into its own statements. Everything that knows Postgres lives in `mithaq-pg`, everything that knows
SQLite in `mithaq-sqlite`. An outside store (a payment gateway, an object store) has an adapter
too, `OutsideStore`: `mithaq-objects` for object stores, your own for a gateway.

The rule is enforced by tests in `mithaq-planner`:
- `the_planner_names_no_store` fails if a store's name appears in the planner's source;
- `a_weak_keeper_gets_only_what_it_declares` checks that a keeper is credited with exactly what it
  declares.

## Notes

- **Gate for any Rust change:** `cargo test --workspace` and
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`. For a change to a deed, the planner
  or the exporter, also run `miq test` (`cargo run -q -p mithaq-cli -- test`).
- **A new store needs only a new adapter crate,** not a change here.
  [ONBOARDING.md §10](../docs/ONBOARDING.md#10-keepers-offers-and-a-new-store-adapter) is the recipe.
