# Frequently Asked Questions & Trade-offs

Direct answers to the engineering objections senior teams raise before adopting Mithaq, followed by when `miq check` refuses code and what the framework asks of you.

## Engineering objections

### Q1. "`SERIALIZABLE` already makes every transaction safe."

It does, at run time, by aborting conflicting transactions after the work has been done. That has three operational costs:

- Every handler needs a retry loop, and abort storms compound under contention. On the [`cloud` benchmark](../README.md#measured) (64 workers, 5 ms RTT), hand-written `SERIALIZABLE` served **162 req/s**, retried **13,537** transactions, and **failed 165 requests** that exhausted 50 attempts. Mithaq served **4,863 req/s** with **0** failed requests.
- Conflicts surface only in production when traffic collides. Mithaq derives the conflict graph at build time (`miq contention`) and names the exact deeds and keys that can queue or collide.
- `SERIALIZABLE` stops at one database boundary. A payment gateway charge made inside an aborted transaction is not rolled back, and a gateway timeout leaves the handler guessing. Mithaq commits an outbox record atomically with the database decision and hands delivery, retries, and endings to a relay ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)).

### Q2. "My team knows how to write `SELECT … FOR UPDATE`."

Placing the lock on day one is easy. Keeping the locking discipline intact across a growing codebase is not.

Remove one `FOR UPDATE` during a refactor and the service still compiles and passes every unit test. Add a new endpoint that updates `coupons` without taking the lock, and every existing handler's guarantee silently breaks. Mithaq checks every deed against every other writer in the catalog on every build, and refuses any writer that bypasses a held lock (`M0301`).

Hand-placed locks also tend to be coarser than necessary because coarse locks are easier to audit in code review. In the [`flash-sale` benchmark](../bench/README.md#flash-sale-1-ms-to-the-database-64-buyers-4-rooms-2-promo-codes), the hand-written `FOR UPDATE` implementation locks the `rooms` row to guard that room's bookings, serializing every booking of a room regardless of day (**268 req/s**). Mithaq derives a group lock on `(room_id, day)` directly from the predicate the deed reads and reaches **2,016 req/s** (7.5× faster).

### Q3. "A version column handles it."

Optimistic concurrency with a version column protects a row that already exists. Many real invariants are about rows that do not exist yet—"no booking exists for room 10 on day 3", or "this user has no active reservation". There is no row to carry a version column.

Mithaq protects whatever the decision actually read, including an empty selection, by deriving a phantom-free equality group lock or commit-time scan validation.

### Q4. "Our traffic is too low for races."

A race does not need high average QPS; it needs two requests touching the same record in the same millisecond—a user double-clicking checkout, a mobile client retrying on a flaky link, or a promotion email landing in inboxes at once. In `flash-sale`, the unlocked `READ COMMITTED` implementation double-booked 9 rooms, pushed a coupon past its cap, and overdrew a wallet in a single 10-second run.

### Q5. "I can't read a Lean proof, so why trust it?"

You never read the Lean proofs in daily work; you inspect the verdict and its assumptions:

- Every passing design prints the exact named assumptions it relies on (for example, `ReadsAfterLocks`—the store acquires a lock before reading what it protects). All of them are catalogued in [ASSUMPTIONS.md](ASSUMPTIONS.md).
- Every refusal renders on your Rust source lines with the read, the decision, a step-by-step `T1`/`T2`/`T3` race timeline, and ordered fixes.
- Before every checker release, the proof library is checked by Lean's kernel, re-checked independently by `leanchecker`, and audited mechanically so that every constant depends only on Lean's three standard axioms (`propext`, `Quot.sound`, `Classical.choice`).

### Q6. "The proofs are private, so this is 'trust me'."

During the 0.2 alpha, partly yes—the Lean source (proof library, checker, release gate) is private while the design settles. Two things keep that honest:

1. **Test that the checker is not a rubber stamp.** Run `miq check --controls` on your own catalog. It systematically strips each derived lock and validation from copies of your deeds—turning them back into unprotected check-then-act handlers—and verifies that `mithaq-check` refuses them.
2. **Request source access for review.** Reviewers can get access to the Lean proof library and checker source on request.

### Q7. "Proved, but what isn't? Can bugs still slip through outside Lean?"

Yes—formal verification moves trust; it never reduces the Trusted Computing Base (TCB—the unproved parts you still have to trust) to zero. Every flagship verified system has an explicit unproved boundary:

| System | What is machine-proved | What remains unproved (the TCB) |
|---|---|---|
| **CompCert** (C compiler, Coq/Rocq) | Semantic preservation from CompCert C AST to assembly AST, plus a Menhir-generated LR(1) parser with a Coq correctness proof | External preprocessor (`cpp`), lexer, parts of C elaboration, external assembler (`as`) and linker (`ld`), Coq extraction and the OCaml compiler/runtime, and the assumption that physical CPU silicon matches the formal ISA model |
| **seL4** (OS microkernel, Isabelle/HOL) | Functional correctness and security proofs of the ~10k-line C kernel, plus binary translation validation against compiled machine code on verified targets (RISC-V RV64 and select ARM configurations) | Early boot/initialization code (~1,200 lines), entry/exit and context-switch assembly (~300–600 lines), hardware and low-level cache/TLB assumptions, the C compiler on targets without binary verification, and the Isabelle/HOL proof kernel |
| **AWS Cedar** (policy engine, Lean 4) | Authorization semantics, type safety, and static validator soundness in an executable **Lean 4** specification | The **production Rust engine** itself (linked to the Lean model via millions of differential random tests, not a proof), the Lean 4 kernel, and the host application's entity/attribute loader |
| **TLA+** (distributed specs) | Safety and liveness invariants over a hand-written mathematical specification (bounded model checking via TLC, or proof-checked via TLAPS) | The production codebase, SQL queries, and database runtime—there is no verified compiler from TLA+ to production code (teams bridge the gap via review, tests, or post-hoc trace checking) |
| **Mithaq** (concurrency verifier, Lean 4) | Soundness of `mithaq-check` (6,258 theorems in Lean 4) over unbounded concurrent histories given the store contract | The Rust symbolic tracer and exporter (`mithaq-planner`), store adapters (`mithaq-pg`, `mithaq-sqlite`), database engines (Postgres/SQLite), and the closed-world write boundary |

Mithaq follows the same **verified-validator** trade-off as CompCert's register-allocator validator and AWS Cedar: prove the hardest, highest-leverage reasoning layer (unbounded concurrent interleavings across an entire application), print every remaining assumption by name on every passing check ([ASSUMPTIONS.md](ASSUMPTIONS.md)), and mechanically fence the unproved layers ([ARCHITECTURE.md](ARCHITECTURE.md#4-trusted-computing-base--verification-matrix)).

Specifically, four failure modes sit outside the Lean proof. Here is how each is fenced today, what formally proving it would require, and why the boundary is drawn there:

#### 7.1 The Rust tracer misses an execution path

- **How Mithaq fences it today:**
  - Every passing check explicitly names this boundary (`tracedPathsOnly` in [ASSUMPTIONS.md](ASSUMPTIONS.md)).
  - Inside `#[deed]`, Mithaq enforces a **Rust compiler type fence**: stored fields and request inputs are opaque `Val<T>` / `Cond` stand-ins, not raw `i64`/`bool`. Plain Rust `if c.used < c.cap`, `match`, or `.unwrap()` are **compile errors** (enforced by `rustc` and tested by the compile-fail suite in `crates/mithaq/tests/ui/`).
  - Every branch on stored or request data *must* go through Mithaq's `Cond`/`World` APIs, so the tracer's oracle tape systematically explores **both** outcomes—unlike fuzzing or unit tests. Loops over stored sets use bounded symbolic combinators (`for_each`, folds) rather than unrolling arbitrary row counts.
  - Because the tracer executes the **exact same compiled Rust function** that runs in production, there is no separate TLA+ specification that drifts out of sync.
- **What proving this layer would require—and the trade-off:**
  - Formally proving that tracing arbitrary Rust functions never misses a path would require a **complete, mechanized formal semantics of Rust** (including `rustc`, MIR, trait resolution, and the borrow checker)—which does not exist.
  - The alternative (inventing a tiny custom DSL with a verified parser and interpreter) would forfeit Rust's type system, editor tooling, crates, and ergonomics. Keeping the tracer in Rust behind a compiler type fence gives you real Rust while narrowing missed-path risk to ambient non-determinism outside `World` or tracer bugs.

#### 7.2 The exported IR differs from actual application behavior

- **How Mithaq fences it today:**
  - Explicitly reported as `runsTheData` in [ASSUMPTIONS.md](ASSUMPTIONS.md)—and the one known 0.2 lowering mismatch is disclosed openly (`L2` in [ROADMAP-0.3.md](ROADMAP-0.3.md): storing a loop accumulator after `for line in req.lines`, prioritized #1 for 0.3).
  - **Single source of truth (`PathLockPlan`) + lock-plan shadow check:** both the exported IR claims (`lockplan::ir`) and the Postgres SQL renderer (`lockplan_sql`) compile from the **same** `PathLockPlan`, and `lockplan_shadow.rs` verifies the store locks **at least** what the IR claims—never less.
  - **Grammar & codec parity:** `spec/mithaq-ir-1.0.ebnf` generates both Rust and Lean codecs with an LL(1) proof, and `miq test` verifies byte-for-byte round-trip parity (`mithaq-check text-ir`).
  - **Differential & mutation suites:** `differential.rs` runs compiled PL/pgSQL landings against the direct model landing on SmallBank and Courseware; `api_equivalence.rs` tests twin spellings; `miq test` runs 60 deeds and 154 `--controls` mutation variants verifying stripped protections are caught.
- **What proving this layer would require—and the trade-off:**
  - The Rust planner's optimization heuristics do **not** need to be proved: because `mithaq-check` re-verifies every proposed plan independently, a planner bug that chooses too weak a lock is **rejected at build time**, never silently passed. Keeping the planner unproved lets Mithaq iterate rapidly on narrower locks, lock-free routes, and 0.3 profile-guided replanning (PGO) without re-proving heuristics in Lean.
  - Proving the *lowering* from Rust to IR once for all programs would again require formalizing Rust's semantics. Single-plan generation, codec round-trips, and differential testing keep the gap small without freezing language expressiveness.

#### 7.3 A store adapter incorrectly implements a lock or validation

- **How Mithaq fences it today:**
  - Explicitly reported as `valid` / `validCoop` and `ReadsAfterLocks` in [ASSUMPTIONS.md](ASSUMPTIONS.md).
  - **Live `pg_locks` contract tests (`lock_contract.rs`):** inspect Postgres's real `pg_locks` view to confirm the runtime acquires the exact advisory and row locks the plan claims.
  - **Deterministic two-connection forced-order race tests ([`tests/races`](../tests/races/src/lib.rs), `Conn::pause`):** pause Connection A mid-transaction and force Connection B to race it—asserting **both** that `Unprotected` reproduces the bug and `Planned` prevents it.
  - **Startup schema validation (`Fault::Schema`):** `Store::connect` checks live `pg_catalog` mapped tables and column types (recording casts for non-native text-modeled columns), `UNIQUE` constraints/indexes (enforced and `NULLS [NOT] DISTINCT` semantics), enforced foreign keys (including `DEFERRABLE` status), and unmapped required (`NOT NULL` with no default/identity/generated) columns at boot so missing or mismatched DB constraints fail loudly at startup. (It does not inspect `CHECK` constraints.)
  - **Store-agnostic capability fence:** `the_planner_names_no_store` and `a_weak_keeper_gets_only_what_it_declares` guarantee the planner never credits a store for a lock or check its adapter did not declare.
- **What proving this layer would require—and the trade-off:**
  - Formally proving `mithaq-pg` end-to-end would require a **formal semantics of PostgreSQL itself** (~1.5M lines of C: MVCC snapshots, `pg_advisory_xact_lock`, row-lock modes, `SKIP LOCKED`, PL/pgSQL execution, and WAL crash recovery)—which does not exist.
  - Proving against an explicit abstract store contract (`valid`) and pinning real Postgres and SQLite to that contract via `pg_locks`, `pg_catalog`, and `Conn::pause` race tests is the practical way to bring formal concurrency verification to real production databases.

#### 7.4 Another service modifies database records without following the locking protocol

- **Honest reality—and what Lean proves here:**
  - Advisory locks are cooperative, and Mithaq models this explicitly: [ASSUMPTIONS.md](ASSUMPTIONS.md) distinguishes unconditional locks (`valid`) from cooperative advisory locks (`validCoop`). The Lean theorem `validCoop_is_valid` proves advisory locks recover full safety **if and only if** every writer into the locked granule follows the protocol (`othersRunTheirBodies`).
  - If an uncoordinated external service executes a raw `INSERT INTO bookings` directly against Postgres, **no application-level locking protocol—neither Mithaq's nor hand-written `SELECT … FOR UPDATE`—can stop it.**
- **What still holds against uncoordinated writers, and how to enforce the boundary:**
  - **DB-enforced constraints hold against *every* client:** anything Mithaq delegates to Postgres `UNIQUE`, `CHECK` (e.g. `balance >= 0`, `used <= share` on `hooks::Pool`), or `FOREIGN KEY` is enforced by Postgres itself—even against raw `psql` writes.
  - **Row locks & Trip-2 re-checks still protect keyed updates:** Postgres row locks serialize against raw `UPDATE`s on the same row, and commit-time re-checks catch rows modified between Trip 1 and Trip 2. The cooperative-lock gap is specifically **phantom/group advisory locks** against uncoordinated raw `INSERT`s.
  - **Standard DB-level write ownership:** Mithaq keeps ordinary SQL tables so other services and analytics can **read** freely. Granting `INSERT`/`UPDATE`/`DELETE` on Mithaq-guarded tables *only* to the owning service's Postgres role—while giving other services `SELECT` or calling the owning service's API—turns `othersRunTheirBodies` into a database-enforced guarantee.
- **The trade-off:** The only way to defend against arbitrary uncoordinated raw-SQL writers *without* DB write-ownership roles is `SERIALIZABLE` everywhere (abort storms under contention) or wrapping the database behind an opaque proprietary store (which kills direct SQL analytics and migrations).

Finally, **business correctness stays yours:** Mithaq proves your commands behave under concurrency as their Rust code specifies; your unit tests (`Store::in_memory()`) verify that the code specifies what the business wants.

### Q8. "Re-checks at commit just move the retries."

Optimistic validation retries only when a concurrent writer actually mutated the read value in the narrow window between read and commit. Measured on a single hot promotion (`hot-cap`, 64 concurrent buyers):

| Implementation | Retries | Failed requests | Takes/s |
|---|---:|---:|---:|
| Hand-written `SERIALIZABLE` + retry | 328,129 | 4,528 | 84 |
| Mithaq, one record | 1,361 | 0 | 650 |
| Mithaq, 16-part `hooks::Pool` | 64 | 0 | 4,868 |

When a single record truly becomes a hot spot, sharding the cap with `hooks::Pool` eliminates the single-row queue while keeping the exact total cap proved.

### Q9. "It's a framework; we'd be locked in."

Partly true: state-changing commands use Mithaq's `World` verbs instead of raw SQL, so migrating away means rewriting those command bodies. Three design choices bound the lock-in:

- Deeds are ordinary Rust functions—there is no external DSL or separate specification to maintain.
- Your database tables remain ordinary SQL tables owned by your migrations; Mithaq validates the schema at startup rather than wrapping it in opaque storage, so any other service or analytics tool reads them directly.
- The entire Rust kit, IR specification, benchmarks, and tests are MIT-licensed.

### Q10. "It refuses correct code."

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
