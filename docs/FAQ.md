# Frequently Asked Questions & Trade-offs

Direct answers to the engineering objections senior teams raise before adopting Mithaq, followed by when `miq check` refuses code and what the framework asks of you.

## Engineering objections

### "`SERIALIZABLE` already makes every transaction safe."

It does, at run time, by aborting conflicting transactions after the work has been done. That has three operational costs:

- Every handler needs a retry loop, and abort storms compound under contention. On the [`cloud` benchmark](../README.md#measured) (64 workers, 5 ms RTT), hand-written `SERIALIZABLE` served **162 req/s**, retried **13,537** transactions, and **failed 165 requests** that exhausted 50 attempts. Mithaq served **4,863 req/s** with **0** failed requests.
- Conflicts surface only in production when traffic collides. Mithaq derives the conflict graph at build time (`miq contention`) and names the exact deeds and keys that can queue or collide.
- `SERIALIZABLE` stops at one database boundary. A payment gateway charge made inside an aborted transaction is not rolled back, and a gateway timeout leaves the handler guessing. Mithaq commits an outbox record atomically with the database decision and hands delivery, retries, and endings to a relay ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)).

### "My team knows how to write `SELECT … FOR UPDATE`."

Placing the lock on day one is easy. Keeping the locking discipline intact across a growing codebase is not.

Remove one `FOR UPDATE` during a refactor and the service still compiles and passes every unit test. Add a new endpoint that updates `coupons` without taking the lock, and every existing handler's guarantee silently breaks. Mithaq checks every deed against every other writer in the catalog on every build, and refuses any writer that bypasses a held lock (`M0301`).

Hand-placed locks also tend to be coarser than necessary because coarse locks are easier to audit in code review. In the [`flash-sale` benchmark](../bench/README.md#flash-sale-1-ms-to-the-database-64-buyers-4-rooms-2-promo-codes), the hand-written `FOR UPDATE` implementation locks the `rooms` row to guard that room's bookings, serializing every booking of a room regardless of day (**268 req/s**). Mithaq derives a group lock on `(room_id, day)` directly from the predicate the deed reads and reaches **2,016 req/s** (7.5× faster).

### "A version column handles it."

Optimistic concurrency with a version column protects a row that already exists. Many real invariants are about rows that do not exist yet—"no booking exists for room 10 on day 3", or "this user has no active reservation". There is no row to carry a version column.

Mithaq protects whatever the decision actually read, including an empty selection, by deriving a phantom-free equality group lock or commit-time scan validation.

### "Our traffic is too low for races."

A race does not need high average QPS; it needs two requests touching the same record in the same millisecond—a user double-clicking checkout, a mobile client retrying on a flaky link, or a promotion email landing in inboxes at once. In `flash-sale`, the unlocked `READ COMMITTED` implementation double-booked 9 rooms, pushed a coupon past its cap, and overdrew a wallet in a single 10-second run.

### "I can't read a Lean proof, so why trust it?"

You never read the Lean proofs in daily work; you inspect the verdict and its assumptions:

- Every passing design prints the exact named assumptions it relies on (for example, `ReadsAfterLocks`—the store acquires a lock before reading what it protects). All of them are catalogued in [ASSUMPTIONS.md](ASSUMPTIONS.md).
- Every refusal renders on your Rust source lines with the read, the decision, a step-by-step `T1`/`T2`/`T3` race timeline, and ordered fixes.
- Before every checker release, the proof library is checked by Lean's kernel, re-checked independently by `leanchecker`, and audited mechanically so that every constant depends only on Lean's three standard axioms (`propext`, `Quot.sound`, `Classical.choice`).

### "The proofs are private, so this is 'trust me'."

During the 0.2 alpha, partly yes—the Lean source (proof library, checker, release gate) is private while the design settles. Two things keep that honest:

1. **Test that the checker is not a rubber stamp.** Run `miq check --controls` on your own catalog. It systematically strips each derived lock and validation from copies of your deeds—turning them back into unprotected check-then-act handlers—and verifies that `mithaq-check` refuses them.
2. **Request source access for review.** Reviewers can get access to the Lean proof library and checker source on request.

### "Proved, but what isn't?"

The boundary is explicit and never hidden:

- **Proved (machine-checked in Lean 4):** the executable checker `mithaq-check` against the kernel concurrency model and store contract `valid` ([ARCHITECTURE.md](ARCHITECTURE.md#4-trusted-computing-base--verification-matrix)).
- **Tested, not proved:** the Rust symbolic tracer, the planner and IR exporter, the runtime, the Postgres and SQLite keepers, the outbox relay, and outside-store adapters. Every assumption those layers must uphold is listed by name in [ASSUMPTIONS.md](ASSUMPTIONS.md).
- **How the adapters are tested:** deterministic forced-order race tests (`Conn::pause` in [`tests/races`](../tests/races/src/lib.rs)) pause connection A just before commit while connection B runs to completion, verifying that `Planned` prevents the race and `Unprotected` triggers it.
- **Business correctness stays yours.** Mithaq proves your handlers behave under concurrency as their Rust code specifies; your unit tests verify that the code specifies what the business wants.

### "Re-checks at commit just move the retries."

Optimistic validation retries only when a concurrent writer actually mutated the read value in the narrow window between read and commit. Measured on a single hot promotion (`hot-cap`, 64 concurrent buyers):

| Implementation | Retries | Failed requests | Takes/s |
|---|---:|---:|---:|
| Hand-written `SERIALIZABLE` + retry | 328,129 | 4,528 | 84 |
| Mithaq, one record | 1,361 | 0 | 650 |
| Mithaq, 16-part `hooks::Pool` | 64 | 0 | 4,868 |

When a single record truly becomes a hot spot, sharding the cap with `hooks::Pool` eliminates the single-row queue while keeping the exact total cap proved.

### "It's a framework; we'd be locked in."

Partly true: state-changing commands use Mithaq's `World` verbs instead of raw SQL, so migrating away means rewriting those command bodies. Three design choices bound the lock-in:

- Deeds are ordinary Rust functions—there is no external DSL or separate specification to maintain.
- Your database tables remain ordinary SQL tables owned by your migrations; Mithaq validates the schema at startup rather than wrapping it in opaque storage, so any other service or analytics tool reads them directly.
- The entire Rust kit, IR specification, benchmarks, and tests are MIT-licensed.

### "It refuses correct code."

Sometimes, yes. `mithaq-check` is sound and intentionally incomplete: it uses a fixed library of decidable, machine-proved rules rather than an SMT solver, so it accepts only shapes covered by a proved rule.

A refusal is never silent—it names the rule, the read, the competing write, and the rewrite. For example, a lock over an arbitrary time range ("bookings overlapping 10:00–12:00") has no construct in 0.2, so you lock the room's day instead, which the checker proves. Every known 0.2 gap is documented with its workaround in [PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha) and tracked in [ROADMAP-0.3.md](ROADMAP-0.3.md). The opposite error—passing a command that can race—is what the proof rules out.

---

## Can `miq check` refuse my code?

Yes, in three situations. A race in otherwise well-typed code is not one of them: when no narrow protection fits, the planner automatically climbs to a coarser lock—at worst the whole kind (every record of that table)—and `miq check` prints every deed holding a whole-kind lock so you can narrow it deliberately.

| Case | Concrete example | What you do |
|---|---|---|
| **A shape the 0.2 alpha does not cover yet** | A loop of deletes, `for_each(\|r\| world.delete(r))` | Apply the printed rewrite: `world.delete(selection)`. Every case is in [known gaps](PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha) |
| **Code that is wrong even for one request** | Using an `Option<T>` field as a key without guarding its presence (`M0101`) | Add the guard: `if let Some(id) = booking.coupon_id { .. }` |
| **A store that can neither lock nor re-check** | Only possible with a custom adapter you write | Give the adapter a lock or conditional write, or run the deed on a keeper that offers one |

Every refusal is rendered directly on your Rust source ([how to read a refusal](ONBOARDING.md#reading-a-refusal-without---raw)): the line that read, the line that decided, the race timeline (`T1`, `T2`, `T3`), and ordered fixes.

---

## What Mithaq asks of you

- **Write state-changing commands as deeds:** plain Rust functions marked `#[deed]`, using Mithaq's verbs (`world.get`, `require`, `ensure`, `insert`, `update`, `delete`) instead of raw SQL so the tracer sees every read a decision depends on.
- **Declare each table once as a `#[kind]` struct.** At startup, `Store::connect` verifies that the real tables, unique indexes, and enforced foreign keys match your declarations.
- **Declare outside stores honestly.** Any external service a deed writes to (a payment gateway, an object store) is declared with the exact properties it guarantees—for example, `#[store(keeper = gateway, once_per_key)]`—and supplied at startup via `.with(adapter)`. The application refuses to start without an adapter or with one offering less than declared.
- **Learn a handful of idioms.** A loop of deletes becomes `world.delete(selection)`; an upsert becomes `insert_or_skip` plus `update`. [ONBOARDING.md §4](ONBOARDING.md#4-write-this-not-that) lists all of them.
- **Mark pure helpers `#[opaque]`.** Pricing, hashing, or parsing functions run on real values while the tracer records only the call and its arguments, letting you change their implementation without changing the checked design. Because commit-time re-checks run in the database (which cannot call Rust), an `#[opaque]` function must be pure: the database compares arguments and relies on equal arguments producing equal results. Pass any varying input (a rate, the clock) as an explicit argument.
- **Keep your business unit tests.** They run in memory in microseconds via `Store::in_memory()`.
- **Accept 0.2 alpha scope:** known gaps, two database keepers (Postgres and SQLite), outbox relay on Postgres only, and a Linux x86_64 prebuilt checker binary ([CHECKER.md](CHECKER.md)).
