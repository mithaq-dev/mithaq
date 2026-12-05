# Architecture

Mithaq has two halves joined by one text file.

```text
 Rust                                   text                         Lean
 ─────────────────────────────          ───────────────────          ──────────────────────────────
 your deeds (mithaq)                                                 Mithaq/Check   executable check
   │ traced by mithaq-planner            *.miq                      │ proved sound by
   ├─────────── export ───────────────▶ (mithaq-ir 1.0) ──────────▶  Mithaq/Sound   theorems
   │                                                                   │ about
   │ plan (locks, validations, SQL)                                  Mithaq/Kernel  the model of
   ▼                                                                              requests and stores
 mithaq-runtime + a keeper's adapter (mithaq-pg, mithaq-sqlite)  ──▶ the store
```

- The **Rust kit** is where an application is written and run. A deed's body is ordinary Rust; the
  kit traces it to learn exactly what it reads and writes, derives the locks and validations it
  needs, and runs it on a store.
- The **Lean checker** judges the exported design. It is a total function, compiled to the native
  executable `mithaq-check`, and the same function is the subject of the soundness theorems. There
  is no second, hand-written copy of the rules.
- The **text IR** ([MITHAQ-IR.md](MITHAQ-IR.md)) is the only interface between them.

*Example.* `book_room` reads a room, checks that no booking holds the same room and day, and inserts
one.

- **What the kit exports:** "read room by key; scan bookings where room and day match; insert
  booking" plus the lock it plans to take.
- **What the checker asks:** can another request insert a matching booking between this request's
  scan and its commit?
- **With a lock on the room/day group** it cannot, and the design passes.
- **Without it,** the checker refuses and names the scan.

## What is proved, and about what

The checker proves a statement about the **design**, under named **assumptions** about whatever runs
it ([ASSUMPTIONS.md](ASSUMPTIONS.md)). The headline theorems are in the proof library's `Sound/` (the checker's Lean source (private during the alpha)):

| Theorem | File | In words |
|---|---|---|
| `check_ok_gives_every_obligation` | `Sound/Core.lean` | a pass gives the obligation of each of the eight rule families |
| `check_ok_gives_the_guarantee` | `Sound/Top.lean` | those obligations give the kernel's guarantee |
| `checked_design_is_kept` | `Sound/Top.lean` | on every finite valid history of the design's actors, the guarantee holds |
| `checked_design_is_kept_forever` | `Sound/Top.lean` | the same on every endless history, prefix by prefix |
| `check_ok_gives_one_guarantee` | `Sound/Top.lean` | every accepted decision that commits is decided as at its commit: the commit order is a serial order, up to the declared tolerances |
| `check_ok_gives_retries` | `Sound/Retries.lean` | while a request's first answer is stored, a retry under the same request key is given that answer, or refused `keyReused` if it is a different request; a key is stored once |

"Valid history" is the store's contract, the definition `valid`: locks exclude, a message applies
all its writes or none, a request reads after it locks. It is an assumption, met by an adapter and
exercised by tests; the proof starts from it.

What is **not** proved: that the Rust kit exports the design your code really runs (the exporter and
the planner are tested, not verified), and that a store and its adapter keep the store contract.
[TESTING.md](TESTING.md) says how each of these is tested.

## The Lean side (the checker's source, private during the alpha)

`Mithaq` is the proof library: 314 modules, pure Lean 4 `Init` and `Std`, no other dependency.

| Directory | Modules | What it holds |
|---|---|---|
| `Mithaq/Kernel/` | 88 | the model. `World`: records, states, requests, histories and the store contract `valid`. `Effect`: answers, retries, compensated effects. `Protect`: the three protection families. `Contract`: the guarantee and the checklist that implies it |
| `Mithaq/Strategies/` | 12 | each way of protecting a precondition, proved once against the kernel |
| `Mithaq/IR/` | 2 | the abstract syntax of a design, and its static footprint (what a term reads and writes) |
| `Mithaq/Meaning/` | 28 | the meaning of an IR design as kernel objects |
| `Mithaq/Check/` | 67 | the executable check: `check : Design → Except Refusal Unit` and `checkAll` |
| `Mithaq/Sound/` | 104 | the soundness proofs, one group per rule family, and the top theorems |
| `Mithaq/Exec/` | 6 | a finite store and write application, for `mithaq-check eval` |

The three **protection families** are kept apart everywhere, in the kernel and in the IR:

- **Pessimistic**: a lock taken before reading stops conflicting writers.
- **Optimistic**: a validation at commit detects that something read has changed, and the request is
  refused or retried.
- **Structural**: nothing is taken or re-checked, because the writes cannot break the precondition
  (an increment under a bound that only grows, a uniqueness the store itself enforces).

The check is organised as eight **rule families**, each with its obligation and its soundness
theorem: well-formedness, invariant preservation, locking discipline, isolation, declaration
conformance, idempotence, sagas and constraint enforcement.

(The table counts the modules under each directory: 307. The other seven are the six barrel
modules that re-export a directory and `Mithaq.lean` itself.)

`MithaqCli` is everything that is not proof: the generated text codec, JSON answers, the command
line, and the executable tests (`mithaq-test`). Two tools beside it generate the codecs from the
grammar and list the axioms under every constant.

The checker's gate runs on its source (private during the alpha) before every release. It:

1. bans `sorry`, `admit`, custom axioms and `native_decide`;
2. checks the generated codecs against the grammar;
3. builds;
4. re-checks every module with Lean's independent `leanchecker`;
5. audits that every constant rests only on `propext`, `Quot.sound` and `Classical.choice`;
6. runs `mithaq-test`.

## The Rust side (`crates/`)

| Crate | What it is |
|---|---|
| `mithaq` | the authoring kit: `#[kind]`, `#[deed]`, `World`, typed values and queries. The only crate an application's deeds import |
| `mithaq-macros` | its procedural macros |
| `mithaq-ir` | the IR as Rust types, the generated text printer, and the control generator |
| `mithaq-planner` | traces every deed, builds the index of all writes, derives each deed's protections, and exports the design |
| `mithaq-runtime` | runs a request: decide, commit, answer; knows no store |
| `mithaq-pg` | the Postgres keeper: what Postgres offers, the SQL for a plan, connections, retries. Row and advisory locks, built for concurrent requests |
| `mithaq-sqlite` | the SQLite keeper: what SQLite offers, and a runner that commits each request inside one `BEGIN IMMEDIATE` transaction. One writer at a time, embedded |

**The layering rule:**

- the planner knows no store;
- an adapter per store declares what it offers (`Offer`) and translates plans;
- the runtime knows no store either.

Everything that knows Postgres lives in `mithaq-pg`, everything that knows SQLite in
`mithaq-sqlite`.

**The rule is enforced:**

- the export builds each arena's offer from the keeper's `Offer` alone;
- a test in `mithaq-planner` (`the_planner_names_no_store`) fails if a store's name appears in the
  planner's source.

`#[store(keeper = ..)]` takes any keeper's name.

### From a deed to a transaction

1. **Trace.** The deed's function runs against a recording `World` on symbolic inputs. Each branch gives one
   path: the reads it made, the preconditions it tested, the writes it produced.
2. **Index.** The paths of all deeds give the index: every write any deed can make to every kind.
3. **Plan.** For each precondition and each read a write depends on, the planner asks which writers
   in the index could change it and picks the cheapest protection the store offers that stops
   them: nothing, a store constraint, a validation, a narrow lock, a wider lock.
4. **Export.** The traced deeds, their planned protections and the store's offers are written as
   `mithaq-ir 1.0`. `mithaq-check` accepts or refuses.
5. **Run.**
   - **Postgres:** the plan becomes one transaction per request: take the planned locks, re-read
     what must be validated, apply the writes, answer.
   - **SQLite:** the request runs inside one `BEGIN IMMEDIATE` transaction, whose single write
     lock is at least every lock the plan names.

On Postgres a deed runs under a **strategy**, chosen per call:

| Strategy | What protects the request |
|---|---|
| `Planned` | the locks and validations the planner derived, and nothing more. This is what `mithaq-check` judged |
| `Locking` | row locks on everything read |
| `Serializable` | Postgres `SERIALIZABLE`, with retries |
| `Unprotected` | nothing. A baseline that loses updates, for measurements only |

## Repository layout

```text
spec/     the grammar of mithaq-ir 1.0, and the generated Rust printer
scripts/  get-mithaq-check.sh: the prebuilt checker (its Lean source is private during the alpha)
crates/   the Rust kit, and the command line `miq` with its conformance runner (crates/mithaq-cli)
tests/    the classical benchmarks as designs (tests/bench), feature cases (tests/features),
          forced-order race tests against Postgres (tests/races)
bench/    a plain-SQL application (ref-sql), its Mithaq port (mithaq-app), and the load driver (driver)
docs/     this documentation
```
