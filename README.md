<p align="center"><img src="docs/assets/logo.svg" width="112" alt="Mithaq: the Arabic letter mim"></p>

# Mithaq | ميثاق

**Write state-changing commands in plain Rust. Mithaq derives the narrowest sound concurrency protection—across databases, object stores, and external gateways—and proves it in milliseconds.**

Double-booked rooms, overspent coupons, and overdrawn wallets pass unit tests because tests run one request at a time. Mithaq moves concurrency verification out of code review and load tests into your build:

- **Store-agnostic plain Rust, zero lock boilerplate:** write state-changing commands as ordinary Rust functions (called *deeds*) over any store or arena (SQL databases, object stores, payment gateways, or custom adapters); Mithaq symbolically traces every branch and synthesizes the narrowest sound protection each store supports—a narrow lock, a commit-time validation (e.g. CAS / conditional write), or a lock-free route (e.g. an atomic `+= 1` under a bound check).
- **Lean 4–proved checker, zero SMT solver:** `mithaq-check` is a total, decidable verifier backed by 6,193 machine-checked theorems—no timeouts, no flaky seeds, **94 ms** across SmallBank, Courseware, and TPC-C.
- **Fast store execution (5×–15× vs. `FOR UPDATE` on Postgres):** the Postgres adapter compiles each commit into a single statement—holding zero locks across network round trips—and includes opt-in sharded counters (`hooks::Pool`, splitting hot caps across multiple rows to reach up to **12,905 takes/s**) with zero invariant violations.
- **Build-time contention & zero-PII traces:** inspect which commands wait on each other before deploying, and log per-lock wait times, retries, and store round trips in production while redacting request fields by default.

[Walkthrough](#60-second-walkthrough) · [Architecture](#architecture--theoretical-core) · [Quickstart](#quickstart) · [Benchmarks](#measured) · [Onboarding](docs/ONBOARDING.md) · [FAQ](docs/FAQ.md)

> **0.2 alpha.** The soundness proof is complete and machine-checked. Store adapters (called **keepers**) ship for Postgres, SQLite, and object stores (`mithaq-objects`, plus outbox-backed external gateways); `mithaq-check` ships as a prebuilt Linux x86_64 binary, and remaining limits are tracked in [known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha). Issues and ideas are welcome; pull requests are not taken ([CONTRIBUTING.md](CONTRIBUTING.md)).

## 60-second walkthrough

Take the textbook double-booking race: check whether a room is free on a given day (`SELECT … FROM bookings WHERE room_id = $1 AND day = $2`), then `INSERT INTO bookings`. Even `SELECT … FOR UPDATE` fails here—when the room is free, **there is no row to lock**, so two concurrent requests both see 0 rows and both insert a booking. Engineers usually fall back to locking the entire parent `Room` row (blocking every other day of that room) or `SERIALIZABLE` (abort storms under load).

### 1. Write the command in plain Rust

With Mithaq, you write the command with no locks and no retry loop ([`crates/mithaq-cli/examples/book_room.rs`](crates/mithaq-cli/examples/book_room.rs)):

```rust
#[deed] // marks a state-changing command that Mithaq traces, protects, and verifies
pub fn book_room(world: &World<Hotel>, req: BookRoom) -> Result<(), Refuse> {
    let taken = world.get(Booking::filter(|b| b.room_id == req.room_id && b.day == req.day));
    world.ensure(taken.is_empty(), Refuse::AlreadyBooked)?; // refuse if already booked
    world.insert(Booking::new().id(req.id).room_id(req.room_id).day(req.day));
    Ok(())
}
```

### 2. Plan & verify (`miq check`)

Running `miq` (Mithaq's CLI) executes two separate components in sequence:

1. **Plan (Rust, untrusted):** traces every branch of `book_room`, derives the narrowest protection—an advisory group lock on `(room_id, day)` (e.g. `pg_advisory_xact_lock(hashtext('Booking|day|room'))`, taken only inside the commit statement)—and exports a small text IR of the command's reads, guards, writes, and proposed lock.
2. **Verify (Lean 4, trusted):** passes that IR to `mithaq-check` (the Lean 4–proved verifier binary), which checks the plan against every concurrent interleaving of every command in the app and answers `ok` in **~3 ms**.

Conceptually, here is what gets sent to `mithaq-check`—first for your planned command, and second for an unprotected copy with the lock stripped out:

```text
-- 1. Planned command (sent by `miq check` -> ok in ~3 ms)
command book_room:
  reads:        Booking where room_id == req.room_id && day == req.day
  guards:       result is empty
  writes:       INSERT Booking(req.id, req.room_id, req.day)
  protections:  LOCK Booking(req.room_id, req.day) at commit   # e.g. Postgres advisory lock on (room_id, day); Monday never blocks Tuesday

-- 2. Unprotected control (sent by `miq check --controls` -> REFUSED: error[M0403])
command book_room (lock stripped, matching bare READ COMMITTED SQL):
  reads:        Booking where room_id == req.room_id && day == req.day
  guards:       result is empty
  writes:       INSERT Booking(req.id, req.room_id, req.day)
  protections:  NONE
```

Running the normal build check verifies your planned command (`whole` means every command in the app checked together):

```text
$ cargo run -q -p mithaq-cli --example book_room -- --out target/book-room
$ miq check target/book-room
ok       book_room
ok       whole
deeds: 1 ok, 0 refused
```

### 3. See a refusal (`miq check --controls`)

Adding `--controls` sends a synthetic copy of `book_room` with its derived `(room_id, day)` lock stripped away—modeling bare unprotected SQL. `mithaq-check` refuses it immediately with `error[M0403]`, mapping the phantom double-booking race back onto your exact Rust lines:

```text
$ miq check target/book-room --controls
ok       book_room
ok       whole
controls (each a deed with one protection taken away, inside its whole design; a refusal is that protection doing its work):
refused  book_room: without its locks
error[M0403]: `book_room` selects `Booking` records that no lock can name
  --> crates/mithaq-cli/examples/book_room.rs:50:5      deed book_room
   |
50 | let taken = world.get(Booking::filter(|b| b.room_id == req.room_id && b.day == req.day));
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ read 0: selection of `Booking`, not held until the commit
   |
  ::: crates/mithaq-cli/examples/book_room.rs:51:5      precondition crates/mithaq-cli/examples/book_room.rs:51:11
   |
51 | world.ensure(taken.is_empty(), Refuse::AlreadyBooked)?;
   | ------------------------------------------------------- precondition 0 `crates/mithaq-cli/examples/book_room.rs:51:11` decides on it
   |
   = note: the deeds of this catalog that write `Booking`: book_room (crates/mithaq-cli/examples/book_room.rs:52)
   = interleaving (schematic: built from the rule, not a recorded run)
       T1  book_room        book_room selects the Booking records and decides on them
       T2  another request  another request writes a Booking the selection would have found, and commits
       T3  book_room        book_room commits a decision made on the records it found at T1
   = consequence: book_room decided on a set of records that changed before it committed.
   = help, in order of preference:
       1. pin the selection by `==` on request values or on fields of a record read earlier; a comparison other than `==` (a range) pins nothing
       2. for a lock keyed by a group field, mark it `#[group]` and lock with `world.lock(Booking::group(v))`
       3. for children owned by a parent, mark the parent reference `#[owner]` and lock the owner with `world.hold(Owner::key(id))` or `world.lock(Owner::key(id))`
   = rule: Isolation / notByKey (read 0)   closest strategy: confluent   `miq explain M0403`
   = at:   precondition 0

deeds: 1 ok, 0 refused
controls: 1 broken variants refused, 0 ok
```

Whenever a *real* command lacks sufficient protection—whether from a range predicate that no group lock can pin, a missing guard in your Rust code, or a bug in the Rust planner itself—`mithaq-check` stops the build with this exact same diagnostic.

### 4. Why proved safety runs faster than `FOR UPDATE`

On Postgres, proving concurrency safety does not slow the database down—it removes the lock-across-RTT and coarse-lock bottlenecks that stall hand-written transactions (durable Postgres 18.7, `fsync = on`, 64 concurrent workers, [full tables below](#measured)):

| Scenario (same schema unless noted) | Hand-written `FOR UPDATE` | **Mithaq (proved)** | Speedup | Violations / failed |
|---|---:|---:|---:|---:|
| `cloud` (5 ms RTT, 20 rooms, 4 hot coupons) | 322 req/s | **4,863 req/s** | **15×** | **0 / 0** |
| `flash-sale` (1 ms RTT, 4 rooms, 2 promo codes) | 268 req/s | **2,016 req/s** | **7.5×** | **0 / 0** |
| `hot-cap` (single-row, 1 ms RTT, 5,000 uses) | 125 takes/s | **650 takes/s** | **5.2×** | **0 / 0** |
| `hot-cap` + opt-in `hooks::Pool` (sharded, 16 / 64 parts) | — *(single-row above)* | **4,868 / 12,905 takes/s** | *sharded* | **0 / 0** |

Three runtime choices drive those numbers:
- **Two round trips, zero locks across the network:** hand-written transactions pay one RTT per statement (9 trips for a booking) and hold row locks across every subsequent RTT; Mithaq takes one snapshot read trip, then one compiled commit statement that locks, re-checks, and writes atomically.
- **Exact group locks:** equality filters like `(room_id, day)` derive narrow per-group locks (e.g. a Postgres advisory lock hashed on `(room_id, day)`) instead of locking the entire parent `Room` row across unrelated days.
- **Built-in sharded counters (`hooks::Pool`):** spreads a single hot cap (like a 5,000-use promo code) across 16–64 part rows claimed with `FOR UPDATE SKIP LOCKED`, eliminating single-row queueing while keeping the global cap exact.

## Architecture & theoretical core

### Verified-validator split

```text
your commands (Rust) ──trace & plan──▶ IR: reads, guards, writes, plan ──▶ mithaq-check (Lean 4) ──▶ ok / REFUSED
        │             (untrusted Rust)          (mithaq-ir 1.0)                     ▲
        └── store execution ──▶ keeper (Postgres / SQLite / objects / gateways)     └── proved sound: 6,193 theorems
```

Mithaq separates **optimization** from **soundness**, the same architecture used wherever an aggressive compiler or solver must be trusted:

| System | Untrusted, aggressive component | Small trusted validator |
|---|---|---|
| CompCert | heuristic register allocator | verified allocator validator |
| SAT Competition | CDCL solver | verified proof checker (`cake_lpr`) |
| JVM | bytecode-emitting compiler | bytecode verifier at class load |
| Lean / Coq | tactics and proof search | small kernel re-checking proof terms |
| **Mithaq** | **Rust planner & lock synthesizer** | **`mithaq-check` (proved in Lean 4)** |

Because the planner is untrusted, it can search aggressively for lock-free routes, narrow group keys, or optimistic validations: a planner bug can hurt throughput or cause a refusal, but it can never pass a racy design.

The same split enables **0.3 Verified Profile-Guided Protection (PGO)** ([ROADMAP-0.3.md](docs/ROADMAP-0.3.md#pillar-7-observability-and-verified-concurrency-pgo)), where production metrics guide offline replanning and `mithaq-check` proves the new plan before deployment. For a keyed read-modify-write such as [`examples/use_coupon.rs`](crates/mithaq-cli/examples/use_coupon.rs), 0.2 sees only the code (not traffic rates) and emits a brief commit-time key lock alongside commit-time read validation to avoid retry storms under write contention—yet `mithaq-check` *already* proves the lock-free validation-only plan safe (`miq check target/use-coupon --controls` reports `ok use_coupon: without its locks` and refuses only when both are removed). In 0.3, production profiles let the planner pick between those proved strategies per workload:

| Measured in production | Default 0.2 plan | Profile-guided 0.3 plan (both proved safe) |
|---|---|---|
| `place_order` 10,000/s reads `Product.price`; `update_price` 1/hour writes it | `place_order` takes a shared lock on each product, queueing around rare price edits | `place_order` takes no lock and validates `price` at commit; only rare `update_price` locks |
| `use_coupon` waits 41 ms at peak on one coupon row | single-record counter | cap sharded across parts via `hooks::Pool` |

### What is proved (decidable, zero SMT)

- **Decidable by construction:** `mithaq-check` is a single total Lean 4 function compiled to a 10.0 MiB native binary—no Z3, no external solver, no timeout knob. It verifies a closed library of syntactic proof strategies across three protection families (**pessimistic** locking, **optimistic** commit-time validation, **structural** constraints & monotonicity) and eight orthogonal rule families (*WellFormedness*, *InvariantPreservation*, *LockingDiscipline*, *Isolation*, *DeclarationConformance*, *Idempotence*, *Sagas*, *ConstraintEnforcement*).
- **End-to-end safety theorems (unbounded concurrent histories):**
  - `checked_design_is_kept_forever` & `check_ok_gives_one_guarantee`: if `mithaq-check` returns `ok`, then on every finite or infinite valid store history with any number of concurrent clients, every committed decision matches what its command would decide on the commit-time state (commit order is a serial order up to explicitly declared tolerances, e.g. a read you explicitly mark as allowed to tolerate bounded staleness).
  - `check_ok_gives_retries`: under keyed idempotency (e.g. a client-supplied idempotency key on a payment or booking request), retries observe the stored first answer or fail with `keyReused` if the payload changed.
- **Proof footprint:** **314** pure Lean 4 modules (`Init`/`Std` only) · **45,993** constants · **6,193** public theorems · **0** `sorry` / `admit` / `native_decide` · every constant audited to depend strictly on `{propext, Quot.sound, Classical.choice}` and re-checked by Lean's independent `leanchecker` before each release. Checking all 15 commands of SmallBank, Courseware, and TPC-C together takes **94 ms**.
- **Trusted computing base (TCB):** the proof covers `mithaq-check` against the formal store contract (`valid`) and the named hypotheses reported on every pass ([docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md)). The Rust symbolic tracer, exporter, store keepers, and outbox relay are tested rather than proved—backed by deterministic two-connection race tests (`Conn::pause` pauses one connection mid-transaction so another races it; [`tests/races`](tests/races/src/lib.rs)), store/IR parity tests, and startup schema validation. During the alpha, the Lean source is private and available to reviewers on request.

### Systems engineering highlights

- **Symbolic tracing of real Rust:** `#[deed]` functions execute on symbolic inputs against a recording `World` to extract every branch's reads, guards, and writes—no separate TLA+ spec that drifts from production code.
- **Compiled 2-trip Postgres commits:** each traced path compiles once to a reusable PL/pgSQL commit statement that acquires sorted advisory/row locks, re-checks guards, and applies updates atomically in one RTT.
- **Phantom-free group locks & static deadlock freedom:** equality predicates like `b.room_id == req.room_id && b.day == req.day` synthesize advisory group locks that block concurrent inserts (so two concurrent bookings for the same room and day can't both see "0 rows" and both insert); all lock acquisitions follow a canonical top-down order statically checked against cycles (`M0305`/`M0306`).
- **Lock-free monotonicity:** atomic deltas (`+=`/`-=`), store-enforced `#[check]` / `#[unique]` constraints, and insert-only versioned lookups pass with zero locks and zero lock contention (e.g. crediting a wallet with `balance += amount`, debiting under `#[check(balance >= 0)]`, or claiming a unique key via `#[unique]`).
- **Store-agnostic capability offers (`ArenaOffer`):** neither planner nor checker hardcodes any store (enforced by `the_planner_names_no_store`); each keeper declares what it supports (e.g. Postgres offers row/advisory locks and `CHECK` constraints, while an object store offers only optimistic CAS/unique writes), and cross-store writes to payment gateways or object stores run via a transactional outbox (`mithaq_outbox`) + background relay.

Deep dive into the Lean 4 kernel model, 3-phase lock synthesizer, and TCB matrix: **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## Build-time contention & production observability

Before running a load test, `miq contention` inspects your app's lock plan to expose which commands wait on each other and which keys will become hot:

```text
$ miq contention venue-desk
book_room <-> set_coupon_cap: Coupon row, Coupon#row, clause|coupon_below_used
SAME Coupon row: book_room (id = request.coupon)     # a rush on one coupon queues on it
```

- `book_room <-> set_coupon_cap`: these two commands contend on the same coupon row and cap guard when run concurrently.
- `SAME Coupon row`: concurrent `book_room` calls targeting the same coupon ID serialize on that coupon—flagging upfront where a sharded `hooks::Pool` pays off.

In production, attach an observer once at startup—no manual instrumentation inside any command:

```rust
let app = Shop::connect(pool).observed_by(Log).await?;
```

```text
deed=redeem decided=case:ok landing=compiled attempts=1 trips=4 took=1981us locks=[Coupon#row|c1[x]:185us, ..] logged=[coupon:c1,amount:300]
deed=redeem decided=refused:Exhausted landing=- attempts=1 trips=1 took=55us locks=[] logged=[coupon:c1,amount:300]
```

Every call logs its decision, execution path, attempts, store round trips (1 trip / 0 locks on a business refusal; 2 trips on steady-state Postgres commits after initial statement setup), per-lock wait times, and request fields. Request fields are redacted by default so secrets and PII never leak—only fields marked `#[logged]` are emitted:

```rust
#[derive(Request)]
pub struct Redeem {
    #[logged] pub coupon: CouponId,
    pub card_token: String,          // never emitted to observers
    #[logged] pub amount: i64,
}
```

## Quickstart

Requires **Rust 1.82+** and **Linux x86_64** for the prebuilt `mithaq-check` binary ([docs/CHECKER.md](docs/CHECKER.md) covers `MITHAQ_CHECK` and other platforms). Without installing `miq`, substitute `cargo run -q -p mithaq-cli --`.

```sh
scripts/get-mithaq-check.sh                # download & checksum-verify mithaq-check into ~/.local/bin
cargo install --path crates/mithaq-cli     # install `miq`
miq check venue-desk                       # export and verify the 7-command benchmark app
```

```text
exported 7 deeds to …/target/miq/venue-desk/whole.miq (…)
ok       open_wallet
ok       top_up_wallet
ok       book_room
ok       cancel_booking
ok       set_coupon_cap
ok       set_room_open
ok       room_schedule
ok       whole
deeds: 7 ok, 0 refused
```

First compile takes ~1 minute; subsequent checks finish well under a second. Full workspace gates: `cargo test --workspace` and `miq test` ([docs/TESTING.md](docs/TESTING.md#the-two-gates)).

## Measured

Measured on one laptop-class machine (Intel Core 5 210H, 12 threads, NVMe SSD, Linux, PostgreSQL 18.7, `fsync = on`), 64 concurrent workers, audited by SQL invariant queries after every run. Full methodology, repeat variance, and all 7 modes are in [bench/README.md](bench/README.md).

### `cloud` — 5 ms RTT, 20 rooms, 4 hot coupons (`bench/run.sh`)

| Mode | req/s | p50 | p99 | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 314 | 26 ms | 5,581 ms | 18 | 0 | **11** | 0 |
| hand-written SQL, `SELECT … FOR UPDATE` | 322 | 44 ms | 1,930 ms | 11 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 162 | 26 ms | 1,929 ms | 13,537 | 165 | 0 | 0 |
| **Mithaq, planned protection** | **4,863** | **14 ms** | **50 ms** | 2,190 | **0** | **0** | **0** |

*Takeaway:* eliminating locks held across network round trips (2 trips vs. 9) cuts p99 from 1.9 s to 50 ms and raises throughput 15×.

### `flash-sale` — 1 ms RTT, 4 rooms, 2 promo codes (`bench/run.sh --scenario flash-sale`)

| Mode | req/s | p50 | p99 | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 28 | 11 ms | 18,440 ms | 25 | 0 | **9** | **1** |
| hand-written SQL, `SELECT … FOR UPDATE` | 268 | 41 ms | 2,387 ms | 9 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 482 | 9 ms | 717 ms | 34,931 | 446 | 0 | 0 |
| **Mithaq, planned protection** | **2,016** | **6 ms** | **343 ms** | 1,956 | **0** | **0** | **0** |

*Takeaway:* derived `(room_id, day)` group locks avoid serializing unrelated days of the same room (7.5× over `FOR UPDATE`), and match unprotected Mithaq throughput (2,002 req/s, 5 double bookings) with zero overhead.

### `hot-cap` — 1 promotion of 5,000 uses, 64 buyers (`bench/run.sh --scenario hot-cap`)

| Mode | sold out in | takes/s | slowest take | retries | failed | uses past cap |
|---|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 29.4 s | 172 | 3.2 s | 0 | 0 | **28** |
| hand-written SQL, `SELECT … FOR UPDATE` | 40.2 s | 125 | 38.9 s | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 59.4 s | 84 | 0.6 s | 328,129 | 4,528 | 0 |
| Mithaq, single-record deed | 7.7 s | 650 | 0.2 s | 1,361 | 0 | 0 |
| **Mithaq, `hooks::Pool` (16 parts)** | **1.0 s** | **4,868** | 0.6 s | 64 | **0** | **0** |

*Takeaway:* apples-to-apples on one row, holding the lock only for the commit statement gives **5.2×** (`650/s` vs. `125/s`, slowest take `0.2 s` vs. `38.9 s`); opting into sharded `hooks::Pool` parts removes the single-row queue, reaching **4,868 takes/s** at 16 parts (**7.5×** over Mithaq's single-row command) and **12,905 takes/s** at 64 parts, with an exact cap of 5,000.

### `mithaq-check` latency (medians of 31 runs)

| Measurement | Result | Command |
|---|---|---|
| Binary size & startup | **10.0 MiB** native · **3 ms** startup | `mithaq-check --help` |
| 3 whole applications (15 deeds: SmallBank, Courseware, TPC-C) | **96 ms** (`--all`: **94 ms**) | `mithaq-check batch --all < target/classics/whole.miq` |
| 39 broken control variants (`--all`) | **1.1 s** | `mithaq-check batch --all < target/classics/controls.miq` |
| Full release proof gate (build, `leanchecker`, axiom audit, 172 checks) | **5 m 26 s** clean · **94 s** cached | run on private Lean source before each release |

*Caveats:* hand-written stored procedures or custom sharded SQL can match these numbers—the point is synthesizing and proving them from plain Rust. Reference runs vary across repeats as lock queues shift (`cloud` second run: `FOR UPDATE` 453, naive 189); Mithaq stayed within ~1% (`cloud` 4,824, `flash-sale` 1,991, `hot-cap` 5,439 / 5,478). See [bench/README.md](bench/README.md).

## Documentation

| Group | Documents |
|---|---|
| **Start Here** | [ONBOARDING.md](docs/ONBOARDING.md) (first command in 10 min, idioms, lock-free playbook) · [FAQ.md](docs/FAQ.md) (objections & trade-offs) · [CHECKER.md](docs/CHECKER.md) (install & platforms) · [COMPARED.md](docs/COMPARED.md) (vs. hand-written SQL, TLA+, SSI, Temporal) |
| **Theory & Systems** | [ARCHITECTURE.md](docs/ARCHITECTURE.md) (Lean 4 core, 3-phase lock planner, 2-trip Postgres, TCB matrix) · [ASSUMPTIONS.md](docs/ASSUMPTIONS.md) (named store & relay hypotheses) · [MITHAQ-IR.md](docs/MITHAQ-IR.md) (`mithaq-ir 1.0` & checker CLI) · [ROADMAP-0.3.md](docs/ROADMAP-0.3.md) (0.2 limits & 0.3 plan) |
| **Guides & Reference** | [MULTI-STORE-AND-OUTBOX.md](docs/MULTI-STORE-AND-OUTBOX.md) (gateways, webhooks, `mithaq-objects`, relay) · [KEEPERS-AND-ADAPTERS.md](docs/KEEPERS-AND-ADAPTERS.md) (`mithaq-pg`, `mithaq-sqlite`, custom keepers) · [PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md) · [DESIGNING-FOR-MITHAQ.md](docs/DESIGNING-FOR-MITHAQ.md) · [TESTING.md](docs/TESTING.md) · [GLOSSARY.md](docs/GLOSSARY.md) |

## License

Mithaq is licensed in two parts ([LICENSE](LICENSE)):

| part | license | in short |
|---|---|---|
| the kernel and checker `mithaq-check` (its source is not in this repository; the binary ships with its license) | Business Source License 1.1 | run it to check your own applications, in CI and in production. Not allowed: offering it as a hosted or commercial verification service, or in a competing product. Each version becomes Apache 2.0 four years after its first public release |
| everything else: the Rust crates, the IR specification, docs, benchmarks, tests | [MIT](LICENSE-MIT) | use it however you like |

Everything here except the checker's Lean source is under the MIT License ([LICENSE-MIT](LICENSE-MIT)).
