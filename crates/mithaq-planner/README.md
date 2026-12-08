# `mithaq-planner`

Plans every deed of a catalog for a store, and exports the catalog as a `mithaq-ir 1.0` design for
the checker.

## What it does

1. **Traces every deed** across all its branches, recording each read, precondition
   (`world.require`, `world.ensure`), lock (`world.lock`, `world.hold`) and write.
2. **Indexes every write** across the catalog: which deed can write which kind and field. It also
   finds writes no path reaches, and deeds no path of which commits.
3. **Derives the protection** of each decision: key locks, group locks, owner-region locks
   (`#[owner]`), and commit-time validations, choosing the cheapest one the keeper's `Offer`
   provides that stops exactly the writers that can break the decision.
4. **Exports the design:** the deeds, their planned protection, and each store's offer, as IR.

## Layout

| path | what it holds |
|---|---|
| `src/lib.rs`, `src/deployment.rs`, `src/index.rs`, `src/verdict.rs` | the entry points, keeper model (`Keeper`, `Offer`, `Deployment`, `Need`), catalog write `Index`, and checker verdict/refusal mapping |
| `src/export/` | turning traced deeds into IR: expressions, writes, guards, per-item and per-row locks, sagas, well-formedness |
| `src/lockplan/` | the lock plan: which locks each landing takes, reconciled with what the design claims |
| `src/checks.rs` | checks over the traces, the index and the deployment, before the export |
| `src/regions.rs` | the records a lock on their owner keeps (the planner's half of the checker's region credit) |
| `src/difference.rs` | the difference way: bounded differences of a record's fields (`x - y <= c`) |
| `src/machines.rs` | the declared state machines, checked over every traced path |
| `src/spans.rs` | `spans.json`: where in the Rust source each item of a design comes from |
| `src/report.rs`, `src/contention.rs`, `src/diagram.rs` | the report per deed, predicted lock contention, and mermaid diagrams |
| `src/canon.rs` | canonical formatting of expressions |

## Notes

- **No store names here.** `the_planner_names_no_store` fails the build's tests if one appears.
  Store knowledge enters only through a keeper's `Offer`.
- **The export is tested, not proved.** Its guards are the conformance suites (`miq test`), their
  negative controls, and differential tests ([docs/TESTING.md](../../docs/TESTING.md)).
- **A deed traced into more than 128 paths gets a warning.** Each `if let` on a read doubles the
  paths; see "Keep the paths few" in [docs/PORTING-AND-GAP-REPORT.md](../../docs/PORTING-AND-GAP-REPORT.md).
