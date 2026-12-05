# `tests/`: the conformance suites and race tests

Test crates that span the whole kit: they write deeds, export them, check them with the Lean
checker, and run them on Postgres.

| crate | what it is | suite name |
|---|---|---|
| [`bench/`](bench) | classical benchmarks written as deeds: SmallBank, a courseware application, TPC-C. 15 deeds, 3 whole applications, 39 controls | `mithaq-classics` |
| [`features/`](features) | feature cases: the smallest deeds that need one feature of the checker each, with their run on Postgres. 34 deeds, 11 whole applications, 85 controls | `mithaq-features` |
| [`races/`](races) (`mithaq-races`) | forced-order race tests on the Postgres adapter: two requests driven into the interleaving that breaks check-then-act | — |

The third conformance suite, the venue desk (`venue-desk`), lives in [`bench/mithaq-app`](../bench).

## Running them

```sh
miq test                        # every suite: export, check, compare with expect.json
miq test mithaq-features        # one suite
miq test --bless mithaq-features   # rewrite expect.json from the current answers (review the diff)
cargo test -p mithaq-races      # the race tests (needs Postgres's initdb and pg_ctl on PATH)
```

## What a suite checks

Each suite has an `expect.json`. `miq test` checks, exactly:

1. **The whole application passes.**
2. **Every control is judged as recorded.** A control is the design with one protection removed.
   A refused control shows the protection does real work; one that passes shows another
   protection already covers the same read.
3. **The text survives a round trip,** byte for byte.
4. **No design or control is ill formed.** That would be an export defect, never an expected
   verdict.

## Notes

- **A changed verdict shows up as a diff of `expect.json`.** Read it before you bless it: a control
  that used to be refused and now passes is either a new proof or a hole.
- **`schema.sql`** in a suite is the Postgres schema its tests run on.
- **The full map** of what guards what, and how to add a feature case red first, is in
  [docs/TESTING.md](../docs/TESTING.md).
