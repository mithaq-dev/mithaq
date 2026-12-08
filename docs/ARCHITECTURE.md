# Architecture

Mithaq splits concurrency verification into an **untrusted, aggressive Rust compiler/planner** and
a **small, decidable Lean 4 checker** joined by one line-oriented text format (`mithaq-ir 1.0`).

```text
 Rust (untrusted planner & runtime)      text IR                   Lean 4 (trusted checker, private in alpha)
 ──────────────────────────────────      ──────────────────        ──────────────────────────────────────────
 your deeds (`mithaq`, `#[deed]`)                                  Mithaq/Check    total executable check
   │ 1. symbolic trace + write index      *.miq                    (87 modules)    `check`, `checkFrom`, `checkAll`
   │ 2. 3-phase lock synthesis           (mithaq-ir 1.0)               │ proved sound by
   ├────────────── export ──────────────▶ LL(1) generated ────────▶  Mithaq/Sound    6,258 public theorems
   │                                      codecs                     (104 modules)   about
   │ 3. compiled 2-trip commit plan                                  Mithaq/Kernel   records, histories,
   ▼                                                                 (88 modules)    store contract `valid`
 mithaq-runtime + keeper (`mithaq-pg`, `mithaq-sqlite`, `mithaq-objects`) ──▶ stores
```

## 1. System overview & the verified-validator split

Designing a concurrency verifier forces a choice between three architectures:

1. **Separate formal model (TLA+, Quint).** Expressive for arbitrary protocols, but the model
   lives apart from the production code and drifts the moment a handler is refactored.
2. **SMT solver in the TCB.** Automated over code, but puts a large C++ solver inside the trusted
   computing base, exposes engineers to unpredictable timeouts and seed sensitivity, and surfaces
   opaque counterexamples when a proof search fails.
3. **Verified validator (CompCert, `cake_lpr`, JVM bytecode verifier, Mithaq).** An untrusted
   planner searches freely for the cheapest protection—lock-free deltas, narrow equality groups,
   insert-only lookups, commit-time validations—and a small, total, machine-proved validator
   accepts or refuses the resulting plan.

Because `mithaq-check` is a single total Lean 4 function compiled directly to a 10.0 MiB native
binary—and the exact same function is the subject of the soundness theorems—there is no second
hand-written implementation of the rules. A bug in the Rust planner can cost throughput or cause
a build refusal; it can never pass an unsafe interleaving.

The sole boundary between Rust and Lean is [`spec/mithaq-ir-1.0.ebnf`](../spec/mithaq-ir-1.0.ebnf)
([MITHAQ-IR.md](MITHAQ-IR.md)). Before emitting the Lean reader/printer and Rust printer, the
codec generator proves two structural properties of the grammar:

- every concrete syntax template mentions each field of its construct **exactly once**;
- the grammar is strictly **LL(1)** (next token alone determines the branch).

Both a `mithaq-ir` vendoring drift test (`cargo test -p mithaq-ir`) and byte-for-byte
`mithaq-check text-ir` round-trip checks in `miq test` enforce codec agreement.

---

## 2. The formal core in Lean 4

`Mithaq` is a pure Lean 4 proof library (**334 modules**, **6,258 public theorems**) depending
exclusively on Lean's `Init` and `Std`—zero Mathlib, zero external solvers, zero `Lean.*`
metaprogramming imports in the proof TCB. During the 0.2 alpha, the Lean source is private and
available to reviewers on request.

| Directory | Modules | Responsibility |
|---|---:|---|
| `Mithaq/Kernel/` | 88 | Mathematical model of stores and concurrent histories (`World`, `Effect`, `Protect`, `Contract`) |
| `Mithaq/Strategies/` | 12 | Reusable precondition-preservation strategies proved once against the kernel |
| `Mithaq/IR/` | 2 | Abstract syntax of `mithaq-ir 1.0` and static read/write footprints |
| `Mithaq/Meaning/` | 28 | Denotational translation from IR designs into kernel objects |
| `Mithaq/Check/` | 87 | Executable, total checker (`check`, `checkFrom`, `checkAll`, incremental compose, assumption/reliance reporting, and `Consistency.lean` advisory-agreement & reliance-pruning proofs) |
| `Mithaq/Sound/` | 104 | Soundness proofs per rule family plus top-level & non-vacuity theorems |
| `Mithaq/Exec/` | 6 | Finite store evaluator for `mithaq-check eval` |

*(The remaining 7 modules are the six directory barrel re-exporters and `Mithaq.lean`, summing to 334 modules. Non-proof
code—the generated text codec, JSON formatting, CLI, and 187 executable checks in `mithaq-test`—
lives separately under `MithaqCli/`.)*

### The kernel model (`Mithaq/Kernel/`)

The kernel names no database and knows nothing about SQL or the IR. Its four strictly layered
directories define what concurrent execution and correctness mean:

- **`World`:** records, states, **arenas** (atomic consistency boundaries, one per keeper),
  deeds, reads, leases/seals, and concurrent **histories** (finite and infinite sequences of
  events). Here lives the store contract `valid` (clauses K1–K5):
  - a request's messages arrive in order within its deadline;
  - reads observe a snapshot after the request's locks have landed, at one instant per arena;
  - a held lock excludes every conflicting writer of its granule;
  - accepted messages apply all writes atomically, and refused messages apply none.

  Stores that implement group or key locks using **advisory locks** (like Postgres
  `pg_advisory_xact_lock`, which only blocks callers that request a conflicting lock) satisfy the
  weaker predicate `validCoop` (`History/Coop.lean`). To prove `checkFrom` (and `uniqueInsertCredited`
  for `byFields` locks against unique-anchored inserts) sound without weakening `valid`,
  `Kernel/World/History/Twin/` constructs the **Filter-and-Delay Twin** (`lockDelayTwin`):
  `validCoop_twin_valid` drops blocked/aborted attempts and non-settling lock blocks, delays each
  `SettledPostLock` request's committed lock block to immediately before its `firstRead` (under
  conditions `C0`–`C4`: `preservesTime`, `SettledWithinDeadline`, `NoEarlyReleaseOnBlock`,
  `ActsForAfterDecided`, `LocksPassBefore`), and lifts `serializableButTolerated` via
  `guarantee_relabel` (`TwinGuarantee.lean`, `Sound/TwinBridge.lean`, `Sound/Locking/UniqueCredit.lean`).
- **`Effect`:** request answers, keyed idempotence and retries, compensated multi-store sagas,
  in-flight marks, reader mark policies, and fresh key placement.
- **`Protect`:** mathematical semantics of the three orthogonal protection families (`Pessimistic`,
  `Optimistic`, `Structural`) over a shared read-phase core.
- **`Contract`:** the global concurrency guarantee, the **checklist** of obligations that implies
  it, serializability, liveness, expiry, and written-field invariants.

### Three orthogonal protection families

Every mechanism in Mithaq—across `Kernel/Protect`, `Strategies/`, and `ArenaOffer`—belongs to
exactly one protection family:

| Family | Core mechanism | Strategies proved once in `Mithaq/Strategies/` |
|---|---|---|
| **Pessimistic** | Lock acquired before read blocks conflicting writers | `Pessimistic` (key, tuple/group, whole-kind, field-scoped, per-item, owner/region locks), `Companion` (co-written locked record), `LockedCount` (cardinality bounds under group lock) |
| **Optimistic** | Commit-time validation aborts/retries if read state changed | `Optimistic` (read, precondition, read-set, granule validation; `versionCas`), `ParentVersion` (`parentVersionCas`) |
| **Structural** | Zero locks or re-checks; writes cannot falsify the guard | `Structural` / `Steps` (unseen fields, invariant-directed steps, found-lookup immutability), `Arithmetic` (monotone updates & linear difference bounds), store `unique` / foreign-key enforcement |

Each strategy is proved **once** against the kernel alone (`Strategies/Core.lean`:
`the_strategies_preserve_preconditions`), completely independent of any concrete application. The
checker only has to verify that a design satisfies one strategy's syntactic side conditions.

### Eight orthogonal rule families

`Mithaq/Check/` organizes verification into eight orthogonal rule families, each paired with its
own soundness proof group in `Mithaq/Sound/`:

| Rule family | Checker module(s) | What it enforces |
|---|---|---|
| `WellFormedness` | `Form.lean` | Indices in bounds, supported bulk-write forms, guarded nullable values, declared id sources |
| `InvariantPreservation` | `Invariant.lean`, `Declared`, `Guards`, `Sent`, `Machines`, `Ties`, `Raises` | No write violates a `#[check]` record bound, `hooks::Pool` group fold, state machine, tie, or version rule |
| `LockingDiscipline` | `Locking.lean`, `Locking/` | Every writer honours locks readers rely on (`writerNotLocked`, intent locks, delete-sparing locks); lock acquisitions are cycle-free (`M0305`/`M0306`) |
| `Isolation` | `Isolation.lean`, `Isolation/` | Every read a precondition, write, or answer depends on is protected to commit by a proved strategy |
| `DeclarationConformance` | `Conformance.lean` | Writes, answers, and references conform to kind and deed declarations |
| `Idempotence` | `Idempotence.lean` | Retried keyed requests decide identically and store at most one answer per key |
| `Sagas` | `Sagas.lean` | Every cross-store effect has a valid mark, silence plan, ending deeds, and (under `ifVersion`) rejection compensation |
| `ConstraintEnforcement` | `Enforcement.lean` | Store-enforced unique indexes and foreign keys stay strictly within each arena's `ArenaOffer` |

### Why checking is decidable in milliseconds (zero SMT)

Checking SmallBank, Courseware, and TPC-C together (15 deeds) takes **94 ms** because the checker
never invokes a general-purpose solver or searches unbounded state spaces. Each family reduces
concurrency safety to finite syntactic, algebraic, or graph checks proved sound once in Lean:

- **Static read/write footprints & lock coverage:** matching each precondition's read footprint
  and equality-pinned grouping fields against the deed's held granules, then checking across the
  catalog's write index that every peer writer of that kind takes a conflicting or intent lock—or
  is explicitly spared (e.g., deleters spared from an empty-selection lock under `FiniteStore`).
- **Linear difference & bound fragments (pure-Lean solver):** verifying `#[check]` record bounds
  and `groupFolds` via a self-contained difference-bound feasibility solver proved sound and complete
  in Lean (`Kernel/Protect/Structural/Difference/Solver.lean`: `infeasible_iff_not_feasible`, used by
  `Check/Declared.lean` and `Sound/Declared/`) rather than invoking an external SMT solver.
- **Verified `@[csimp]` compilation:** simple, proof-friendly definitions (`check`, `checkFrom`,
  `checkAll`, `dependentLockWritersFrom`, `lockingRefusalsFrom`, `modularPassFrom`, `normReads`,
  `normKinds`, `sparingEmits`) are paired with shared-`DesignIndex` / sparse fast evaluators via
  machine-proved `@[csimp]` equality theorems (`check_eq_fast`, `checkFrom_eq_fast`). Lean's
  compiler swaps in the fast implementations automatically while every proof reasons over the
  simple specification.
- **Found-lookup monotonicity:** when the write index contains no updates or deletes to a kind,
  any key lookup that succeeded remains unchanged through commit with zero locks.
- **Static wait-graph acyclicity:** enforcing top-down granularity ordering (`wholeKind` → `group`
  → `key`) plus request-before-read ordering (`M0306`) and finite cycle detection across deeds
  (`M0305`).
- **Proved incremental checking (`Compose/`):** when a single deed changes relative to a cached
  passing design, `mithaq-check incremental` verifies only the obligations affected by that edit
  (`incrementalPass_sound` / `incrementalPassFrom_sound`), falling back to a full check on any
  refusal or multi-deed change.

### What is proved, and about what

The headline theorems in `Mithaq/Sound/` state the exact contract for
`check : Design → Except Refusal Unit` (with `checkAll d = [] ↔ check d = .ok ()`) and
cooperative v2 `checkFrom` (with `checkAllFrom d = [] ↔ checkFrom d = .ok ()`), parameterized by
`valid` / `validCoop` and the named assumptions emitted in every passing verdict
([ASSUMPTIONS.md](ASSUMPTIONS.md)):

| Theorem | File | Systems meaning |
|---|---|---|
| `check_ok_gives_every_obligation` | `Sound/Core.lean` | A pass discharges the obligations of all eight rule families |
| `check_ok_gives_the_guarantee` | `Sound/Top.lean` | Those obligations imply the kernel's concurrency guarantee |
| `checked_design_is_kept` / `checked_design_is_kept_forever` | `Sound/Top.lean` | On every finite valid history (and every prefix of an infinite history), the guarantee holds |
| `check_ok_gives_one_guarantee` | `Sound/Top.lean` | Every committed decision matches what its deed would decide on the commit-time state: commit order is a serial order up to declared tolerances (`world.snapshot`) |
| `checkFrom_ok_gives_one_guarantee_offered` / `_forever` | `Sound/Top.lean` | Same serializability guarantee on finite and infinite histories under cooperative advisory locks (`validCoop (formsOf d)` + `uniqueInsertCredited`) via the Filter-and-Delay Twin |
| `check_ok_gives_retries` / `check_ok_gives_retries_forever` | `Sound/Retries.lean` | While a keyed request's first answer is stored, retries receive that answer (or `keyReused` on a mismatched payload), and each key is stored at most once |
| `a_declared_key_is_stored` *(non-vacuity)* | `Sound/Retries.lean` | An admitted request of a keyed deed actually stores its key, proving `check_ok_gives_retries` is non-vacuous |
| `no_vacuous_pass` (`Coverage`) *(non-vacuity)* | `Sound/Isolation/Coverage.lean` | Without declared `windows`, every precondition carries a non-vacuous strategy witness |
| `checkFrom_ok_gives_advisory_writers_locked` / `checkFrom_ok_gives_reliance_writer_consistency` | `Check/Consistency.lean` | Every passing cooperative v2 design agrees with the CLI's advisory-lock report (`advisoryWritersLockedIdx`), and pruning writer locks down to `Reliance`-reported indices preserves passing under `checkFrom` |

### Release proof gate

Before every checker release, the Lean gate runs six mandatory steps and fails on the first error:

1. Static bans on `sorry`, `admit`, custom `axiom`, `native_decide`, `import Lean`, and
   `import Mathlib` across `Mithaq/`.
2. Grammar-to-codec consistency check against `spec/mithaq-ir-1.0.ebnf`.
3. Full `lake build`.
4. Independent kernel re-verification of every module via Lean's `leanchecker`.
5. Automated axiom audit confirming every constant depends strictly on
   `{propext, Quot.sound, Classical.choice}`.
6. All 187 executable checks in `mithaq-test` (including checking that every reported assumption
   name is documented in [ASSUMPTIONS.md](ASSUMPTIONS.md)).

---

## 3. The Rust compiler & planner pipeline

| Crate | Responsibility |
|---|---|
| `mithaq` | Authoring API (`#[store]`, `#[kind]`, `#[deed]`, `World`, queries, `Effect`, `hooks::Pool`). Only crate deeds import |
| `mithaq-macros` | Proc macros rewriting `#[deed]` bodies for dual symbolic/concrete execution |
| `mithaq-ir` | Rust IR AST, generated text printer, and negative control generator (`controls.miq`) |
| `mithaq-planner` | Symbolic tracer, write `Index`, 3-phase lock synthesizer (`lockplan/`), contention report, IR exporter, `spans.json` |
| `mithaq-runtime` | Store-agnostic request runner, in-memory test store, and outbox relay state machine |
| `mithaq-pg` | Postgres keeper: `Offer`, `PgStore` (`StoreView`), compiled 2-trip landings (`sql`, `lockplan_sql`), `PoolConfig`, `ReadPool`, native `Listener`/`notify`, `PgApp::run_keyed`, schema validator, `Send` relay, `Observer`/`TelemetryObserver` |
| `mithaq-sqlite` | SQLite keeper: WAL `BEGIN IMMEDIATE` runner, schema setup, SQLite-specific `Offer` |
| `mithaq-objects` | Outside-store adapter over `object_store` (staged puts, conditional create, versioned `If-Match` replace, signed URLs) |
| `mithaq-cli` | `miq` CLI (`check`, `show`, `contention`, `explain`, `repro`, `export`, `emit`, `inspect`, `test`, `scrub`, `bench`) |

### End-to-end trace of `book_room`

Follow `book_room` ([`bench/mithaq-app/src/lib.rs`](../bench/mithaq-app/src/lib.rs))—which reads
`Room`, ensures no `Booking` exists for `(room_id, day)`, optionally checks `Coupon.used < Coupon.cap`,
debits `Wallet`, increments `Coupon.used`, and inserts `Booking`—through all five pipeline stages:

#### Stage 1: Symbolic path tracing

`mithaq-planner` runs `book_room` against a recording `World` on symbolic inputs, forking at every
branch (with coupon vs. without coupon, each refusal path). Each path records its reads, `require`
/ `ensure` preconditions, explicit locks, and buffered writes, while emitting `spans.json` mapping
each IR read/lock/precondition/write back to Rust file:line spans. Pure helpers marked `#[opaque]`
record only the function call and its arguments so inputs stay protected while the helper body
remains free to evolve.

#### Stage 2: Catalog write indexing & breaker analysis

After tracing every deed in `app!`, the planner builds a catalog-wide `Index` mapping every
`(kind, field)` to all deeds and write kinds (`Insert`, `Update`, `Delete`, `DeleteWhere`, `Take`)
that touch it. For every read and precondition on every path of `book_room`, breaker analysis asks
which peer writers can invalidate it—for example, concurrent `book_room` inserts into
`Booking(room_id, day)`, `set_coupon_cap` editing `Coupon.cap`, or `cancel_booking` decrementing
`Coupon.used`.

#### Stage 3: Three-phase lock synthesis (`crates/mithaq-planner/src/lockplan/`)

One store-independent `PathLockPlan` feeds **both** the IR claims (`lockplan::ir` → `whole.miq`)
and the Postgres SQL renderer (`mithaq_pg::lockplan_sql`). Every `PlannedLock` carries an explicit
`Granularity` (`Key`, `WholeKind`, `Fields { cols, call }`, `Join { col, target, target_col }`),
`LockMode` (`Exclusive`, `Shared`, `Intent`—making "intent but not shared" unrepresentable),
`LockTarget` (`Values`, `Record`, `SelectionKey`, `SelectionRows`, `SelectionGroups`,
`StoredGroup`, `PerItem`, `TakeParts`), and `LockPhase` (`Sorted` advisory pass vs. `Rows`
key-ordered row pass). Synthesis runs in three phases:

1. **`obligations`:** reads the trace, `Index`, and `Deployment` through the keeper's `StoreView`
   trait (five methods describing store-native guards such as conditional writes and enforced FKs)
   to emit `SelectionGuard`, key-read, `WriterOwes`, `Region`, and `Explicit` obligations.
2. **`synthesize`:** a total function mapping every obligation and write form to its `PlannedLock`
   list (recording a named refusal if no lock form discharges an obligation). For row locks,
   `strength_of` computes the strongest mode needed on the path (`SHARE` → `NO KEY UPDATE` →
   `UPDATE`) so Postgres never attempts a deadlock-prone lock upgrade mid-transaction.
3. **`reconcile` (`reconcile.rs`):** merges duplicate locks across origins; enforces `I17` (a writer's
   exclusive key lock on a key read by the path also serves as its holder lock), `I10`
   (`lockModesOverlap`: drops claimed intent locks beside non-intent claims on the same
   `(arena, kind, grouping)` unless allowed by `intent_beside_values`), and `I18`
   (`hasSharedWriter`: upgrades unshadowed `Shared` key claims on kinds the deed writes to
   `Exclusive` / `RowStrength::Update`); sorts locks into canonical deadlock-free order; and enforces
   the soundness gate **`S1`**: every lock the store acquires must conflict with at least everything
   the IR claim conflicts with (the store may lock strictly more, never less).

#### Stage 4: Store-agnostic `ArenaOffer` & keeper layering

Neither `mithaq-planner`, `mithaq-runtime`, nor `mithaq-check` contains any store name. Each
keeper provides a `Keeper { name, offer, tables, view }` whose `Offer` (`realizes`, `uniques`,
`nullable`, `foreign_keys`, `bounds`, `mechanisms`) is the sole input for building the exported
`ArenaOffer`. Two planner tests guard this invariant mechanically:

- `the_planner_names_no_store` scans planner source and fails if a store name leaks in;
- `a_weak_keeper_gets_only_what_it_declares` confirms a minimal keeper receives zero unoffered
  mechanisms ([KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md)).

#### Stage 5: How Postgres compiles any command into one commit statement (vs. SQLite `BEGIN IMMEDIATE`)

This mechanism is general across **every** Postgres `#[deed]` command—not special-cased to one
benchmark. Hand-written Postgres transactions pay one network RTT per statement (9 trips for a
coupon booking) and hold row locks across every subsequent RTT. Mithaq separates decision logic
(lock-free in Rust) from state commit (one compiled Postgres statement), holding zero locks across
the network:

```text
Client / mithaq-pg                              PostgreSQL
──────────────────                              ──────────
1. Trip 1 (read & decide)  ── SELECTs ────────▶ snapshot reads (no locks held)
   run Rust deed on real   ◀─ rows ───────────  if business refusal → return immediately (1 trip, 0 locks)
   values; select path P

2. Trip 2 (compiled land)  ── SELECT ─────────▶ single implicit transaction inside land_<hash>($1..$6)
                              land_<hash>(...)  ├─ 1. lock_pass: sorted pg_advisory_xact_lock[_shared]
                                                │     (e.g. Booking|day|room; Wait on try 1, Try on retry)
                                                ├─ 2. sorted_row_locks: per-table ORDER BY key FOR <mode>
                                                ├─ 3. commit-time re-checks into row vars r1, r2, ..
                                                │     (if changed → RAISE recheck → retry from Trip 1)
                                                ├─ 4. atomic writes, +=/-= deltas, hooks::Pool SKIP LOCKED
                                                └─ 5. INSERT into mithaq_outbox (if cross-store effect)
                           ◀─ Ok(answer) ─────  COMMIT (all locks released after 1 statement)
```

- **Concrete generated function (`book_room`):** once Trip 1 picks a branch, `shape(body)` replaces
  all concrete request values with six typed array parameters (`_u uuid[]`, `_z timestamptz[]`,
  `_d date[]`, `_i int8[]`, `_t text[]`, `_b boolean[]`, `crates/mithaq-pg/src/conn.rs:124`):

  ```sql
  -- Auto-created once per branch shape (idempotent under concurrent startup):
  CREATE FUNCTION land_a3f9c012e8b47109d2c5f01a(
    _u uuid[], _z timestamptz[], _d date[], _i int8[], _t text[], _b boolean[]
  ) RETURNS void LANGUAGE plpgsql AS $f$
  BEGIN
    PERFORM pg_advisory_xact_lock(
      hashtext(concat_ws('|', 'Booking', coalesce(_i[1]::text, '\N'), coalesce(_i[2]::text, '\N')))
    );
    IF EXISTS (SELECT 1 FROM bookings WHERE room_id = _i[2] AND day = _i[1]) THEN
      RAISE EXCEPTION 'recheck:book_room';
    END IF;
    INSERT INTO bookings (id, room_id, day) VALUES (_i[3], _i[2], _i[1]);
  END $f$;

  -- Every steady-state commit is a single prepared call:
  SELECT land_a3f9c012e8b47109d2c5f01a('{}', '{}', '{}', '{20261210, 5, 9001}', '{}', '{}');
  ```

- **Content-addressed hash & lifecycle (zero manual SQL or migrations):**
  1. **Build time (`miq check`):** no Postgres functions are created; `mithaq-check` verifies only the abstract IR.
  2. **App startup (`Shop::connect`):** traces the catalog in memory, computes the lock plan, and validates the live Postgres schema—still no `CREATE FUNCTION`.
  3. **Request #1 (first time a branch shape runs):** `mithaq-runtime::fast` calls `template::template` to compile the branch into a reusable `Template` cached in process memory (`crates/mithaq-pg/src/template.rs`). The function name is `land_<24_hex>` = first 12 bytes of `SHA-256("{declare}\n{parameterized_body}")` (`conn.rs:1874-1875`). The connection checks its local `FUNCS` set; on a miss, it sends one idempotent `DO $c$ BEGIN CREATE FUNCTION …; EXCEPTION WHEN duplicate_function OR unique_violation THEN NULL; END $c$` and prepares `SELECT land_<hash>($1..$6)`.
  4. **Requests #2..N:** zero SQL generation, zero `CREATE FUNCTION`, zero `PREPARE`—just Trip 1 (lock-free snapshot read) + Trip 2 (`SELECT land_<hash>($1..$6)`).
- **Schema placement, rolling deploys, & operations:**
  - **Regular schema (not `pg_temp`):** `pg_temp` functions are private to one backend session and break under PgBouncer transaction pooling. Creating `land_<hash>` in the active schema lets Connection #1 install it once for the entire pool and all app instances.
  - **Bounded catalog size & safe rolling deploys:** because `<hash>` hashes the *parameterized template* (never request values), the count of `land_*` functions scales strictly with distinct command branch shapes (~10–20 for `venue-desk`), never with traffic. During rolling deploys, old and new pods run side-by-side (`land_<v1_hash>` vs. `land_<v2_hash>`) without colliding.
  - **Timed observer twin (`land_<hash>_t`):** when `.observed_by(...)` is attached, `mithaq-pg` compiles a parallel instrumented function `land_<hash>_t` that records `clock_timestamp()` per lock wait (`conn.rs:2404-2416` `timed`, `:2591-2611` `timed_create`), keeping untimed connections overhead-free.
  - **Permissions & cleanup:** by default (lazy DDL), the Postgres role needs `CREATE` privilege on its target schema (or a dedicated schema in `search_path`). For least-privilege production roles, pre-deploy DDL (including timed `_t` twins and array-parameterized dynamic writes) with `miq emit --keeper postgres`, `emit_sql()`, or cast-aware `emit_sql_for_pool(&pool)` and start pods with `Connect::no_ddl()` ([PRODUCTION-POSTGRES.md](PRODUCTION-POSTGRES.md)). Stale `land_<old_hash>` rows left after deploys are tiny (~1 KB in `pg_proc`, O(1) indexed lookup, zero runtime cost) and can be pruned during deploy/maintenance windows once old pods have drained.
- **Single-statement per-request compilation & dependent reads:** when a declared scan or value
  read depends on a request input (`template.rs:328-337`), `template` returns `Ok(None)` instead of
  caching a parameterized `Template`. `mithaq-pg` renders the exact same lock → re-check → write
  sequence with the request's values and compiles a per-request PL/pgSQL function (`LandingFn::new`
  -> `land_<hash>`, `lib.rs:575-585`, `engine.rs:1496-1514`; the inline `DO $$` path is disabled)—still
  one commit statement with zero locks across network RTTs. Sequential read-after-read chains take
  extra lock-free read trips during Trip 1 while keeping Trip 2 a single statement.

- **Compiled read planner (10 strategies) & `Prog` register VM:**
  - `crates/mithaq-pg/src/reads.rs` compiles every path's reads into one of **10 shaped read
    strategies** (`Rec`, `Derived`, `Site`, `Inst`, `Figures`, `PerRec`, `PerItem`, `ItemSel`,
    `RecSel`, `RecKey`), batching per-item key lookups (`ANY(list)`), outer-selection semi-joins,
    and aggregate-only `Figures` queries into minimal Trip 1 round trips.
  - `crates/mithaq-runtime/src/prog.rs` compiles each traced path once into a register VM (`Prog`)
    extracting landing slots directly from concrete read values without rebuilding the symbolic
    model. On every compiled template (`fast.rs`), a **shadow trace verifier** checks `Prog`'s
    slots and owed writes byte-for-byte against the reference model's `collect_slots`, calling
    `plan.drop_prog(i)` to retire `Prog` permanently for that path on any divergence.
- **Adaptive hot-key escalation (`engine::hot`, `crates/mithaq-pg/src/engine.rs`):** when a
  request-parameterized advisory key encounters `>= 3` commit conflicts (`hot_after`) inside a
  `2,000 ms` sliding window (`window`), `engine::hot` marks that `(deed, key)` hot for `5 s`
  (`HOT_FOR`). Concurrent requests targeting that key automatically acquire the hot key in a sorted
  pass before reading, preventing repeated Trip-2 retry storms without altering the static plan.
- **Retry safety (`Take::Try`):** on a retry that already holds pre-acquired locks, `lock_pass`
  uses `pg_try_advisory_xact_lock[_shared]`; if a newly discovered key sorts before a held key and
  is contended, Postgres raises `recheck:lock_order` immediately rather than risking a deadlock,
  and the next attempt acquires the full sorted set in one pass.
- **Per-call execution strategies:** Postgres exposes `Planned` (the proved plan), `Locking`
  (row-lock everything read), `Serializable` (Postgres SSI + retry), and `Unprotected` (no locks,
  for benchmark/race baselines).
- **3-stage `Pool::Take` & outbox relay:** `hooks::Pool::take` (`crates/mithaq-pg/src/sql/writes.rs`)
  runs three stages inside `land_<hash>`—(1) a lock-free `IF NOT EXISTS (... used < share)` check
  that refuses exhausted pools immediately without waiting, (2) a non-blocking `FOR UPDATE SKIP
  LOCKED` pass ordered by `hashtext(part_key, taker_key)` to spread takers across shards, and (3)
  a deterministic primary-key-ordered blocking `FOR UPDATE` fallback if all open parts are busy—so
  takers never deadlock while `#[check(used <= share)]` keeps the global cap exact. Cross-store
  steps written into `mithaq_outbox` are claimed post-commit by `mithaq_pg::relay`
  (`FOR UPDATE SKIP LOCKED` + lease + nested send timeout) and delivered to `OutsideStore` adapters
  ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)).
- **SQLite (`mithaq-sqlite`):** runs the entire deed inside one WAL-mode `BEGIN IMMEDIATE`
  transaction whose database-wide write lock dominates every lock the plan names.

---

## 4. Trusted computing base & verification matrix

Mithaq keeps a sharp boundary between what is **machine-checked in Lean 4** and what is
**mechanically verified by tests**:

| Layer | Status | Verification mechanism |
|---|---|---|
| **Checker rules & kernel model** (`mithaq-check`, 334 Lean modules) | **Machine-proved** | 6,258 theorems in Lean 4 + independent `leanchecker` + axiom audit `{propext, Quot.sound, Classical.choice}` + 187 checks in `mithaq-test` |
| **IR grammar & codecs** (`spec/mithaq-ir-1.0.ebnf`) | **Mechanically checked** | Generator proves LL(1) + single field occurrence; `mithaq-ir` drift test; byte-for-byte `mithaq-check text-ir` round-trip in `miq test` |
| **Symbolic tracer, planner & exporter** (`mithaq-planner`) | **Tested (in TCB)** | Conformance suites (`miq test`: 60 deeds, 154 `--controls` mutation variants), `lock_grid.rs` (15-cell Holder×Writer×KeyShape matrix), `api_equivalence.rs` (8 twin-spelling pairs), `the_planner_names_no_store`, `a_weak_keeper_gets_only_what_it_declares` |
| **Lock plan ↔ Postgres SQL parity** (`lockplan_sql`) | **Tested (in TCB)** | `lockplan_shadow.rs` (landing matches planned lock set, 0 undocumented omitted locks, lock-plan soundness gate), `lock_contract.rs` (live `pg_locks` inspection), `differential.rs` (compiled PL/pgSQL landing vs. direct model landing) |
| **Store contract `valid` & `ReadsAfterLocks`** (`mithaq-pg`, `mithaq-sqlite`) | **Tested (in TCB)** | Deterministic two-connection `Conn::pause` forced-order race tests ([`tests/races`](../tests/races/src/lib.rs), `writer_locks.rs`, `parent_lock_children.rs`, `nullable_lock.rs`) asserting `Planned` prevents and `Unprotected` triggers each race; 16-thread SQLite race suite (`crates/mithaq-sqlite/tests/desk.rs`) |
| **Live database schema alignment** | **Verified at startup** | `Store::connect` checks tables, unique indexes, enforced FKs, unmapped `NOT NULL` columns, and column casts against `pg_catalog` (`Fault::Schema`) |
| **Outbox relay & `OutsideStore` adapters** | **Tested (in TCB)** | `pay_for_booking_relay.rs` (silence, crashes, multi-relay, deadlines, rollbacks), `mithaq-objects` suites, startup offer-promise validation ([ASSUMPTIONS.md](ASSUMPTIONS.md#outside-stores-and-the-relay)) |
| **Application business rules** | **Application tests** | Single-request business tests in microseconds via `Store::in_memory()` |

See [TESTING.md](TESTING.md) for every test suite and how to run `cargo test --workspace` and
`miq test`.
