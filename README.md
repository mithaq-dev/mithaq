<p align="center"><img src="docs/assets/logo.svg" width="112" alt="Mithaq: the Arabic letter mim"></p>

# Mithaq | ميثاق

**Write database handlers in plain Rust. Mithaq derives the narrowest sound concurrency protection, proves it in milliseconds, and compiles each commit into a single database statement.**

Double-booked rooms, overspent coupons, and overdrawn wallets pass unit tests because tests run one request at a time. Mithaq moves concurrency verification out of code review and load tests into your build:

- **Plain Rust, zero lock boilerplate:** write state-changing handlers as ordinary Rust functions (called *deeds*); Mithaq symbolically traces every branch and synthesizes the narrowest sound protection—a row/group lock, a commit-time re-check (e.g. a compare-and-swap / `WHERE` guard), or a lock-free route (e.g. an atomic `+= 1` under a `CHECK` constraint).
- **Lean 4–proved checker, zero SMT solver:** `mithaq-check` is a total, decidable verifier backed by 6,193 machine-checked theorems—no timeouts, no flaky seeds, **94 ms** across SmallBank, Courseware, and TPC-C.
- **Two-trip Postgres commits & sharded counters:** locks are acquired inside a single commit statement—never held across network round trips—reaching **15×–103×** the throughput of hand-written `SELECT … FOR UPDATE` with zero invariant violations.
- **Build-time contention & zero-PII traces:** inspect which handlers wait on each other before deploying, and log per-lock wait times, retries, and round trips in production while redacting request fields by default.

[Walkthrough](#60-second-walkthrough) · [Architecture](#architecture--theoretical-core) · [Quickstart](#quickstart) · [Benchmarks](#measured) · [Onboarding](docs/ONBOARDING.md) · [FAQ](docs/FAQ.md)

> **0.2 alpha.** The soundness proof is complete and machine-checked. Two database adapters (called **keepers**) ship—Postgres and SQLite—`mithaq-check` ships as a prebuilt Linux x86_64 binary, and remaining limits are tracked in [known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha). Issues and ideas are welcome; pull requests are not taken ([CONTRIBUTING.md](CONTRIBUTING.md)).

## 60-second walkthrough

Take the textbook check-then-act coupon race (`SELECT cap, used …` followed by `UPDATE coupons SET used = used + 1`). Under Postgres `READ COMMITTED`, two concurrent requests both observe `used = 0 < cap = 1` and both commit, landing `used = 2`. Hand-written `FOR UPDATE` works only until someone forgets it on a new endpoint; `SERIALIZABLE` replaces the bug with abort storms under load.

### 1. Write the handler in plain Rust

With Mithaq, you write the handler with no locks and no retry loop ([`crates/mithaq-cli/examples/use_coupon.rs`](crates/mithaq-cli/examples/use_coupon.rs)):

```rust
#[deed] // marks a state-changing handler that Mithaq traces, protects, and verifies
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?; // read by key, or refuse
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;                // business guard
    world.update(c, |c| c.used += 1);                                  // write applied at commit
    Ok(())
}
```

### 2. Plan & verify (`miq check`)

Running `miq` (Mithaq's CLI) executes two separate components in sequence:

1. **Plan (Rust, untrusted):** traces every branch of `use_coupon`, proposes a narrow protection plan, and exports a small text IR of the handler's reads, guards, writes, and proposed protections.
2. **Verify (Lean 4, trusted):** passes that IR to `mithaq-check` (the Lean 4–proved verifier binary), which checks the plan against every concurrent interleaving of every handler in the app and answers `ok` in **~3 ms**.

Conceptually, here is what gets sent to `mithaq-check`—first for your planned handler, and second for an unprotected copy modeling bare `READ COMMITTED` SQL:

```text
-- 1. Planned handler (sent by `miq check` -> ok in ~3 ms)
handler use_coupon:
  reads:        Coupon[req.coupon]
  guards:       found;  coupon.used < coupon.cap
  writes:       Coupon[req.coupon].used += 1
  protections:  LOCK Coupon[req.coupon] at commit   # e.g. lock only this coupon row inside the commit statement, not while reading
                + RECHECK read values at commit     # e.g. confirm `used` and `cap` didn't change since the read (retry if stale)

-- 2. Unprotected control (sent by `miq check --controls` -> REFUSED: error[M0402])
handler use_coupon (protections stripped, matching bare READ COMMITTED SQL):
  reads:        Coupon[req.coupon]
  guards:       found;  coupon.used < coupon.cap
  writes:       Coupon[req.coupon].used += 1
  protections:  NONE
```

Running the normal build check verifies your planned handler (`whole` means every handler in the app checked together):

```text
$ cargo run -q -p mithaq-cli --example use_coupon -- --out target/use-coupon
$ miq check target/use-coupon
ok       use_coupon
ok       whole
deeds: 1 ok, 0 refused
```

### 3. See a refusal (`miq check --controls`)

How do you see what a failure looks like—and know `mithaq-check` isn't a rubber stamp?

- Adding `--controls` tells `miq` to also send synthetic copies of `use_coupon` with its derived protections stripped away, one by one and then together.
- Because the planner gave `use_coupon` **two** defenses—a **commit-time key lock** (locking only `Coupon[req.coupon]` inside the final commit statement, e.g. via a Postgres row/advisory lock on that coupon ID, rather than holding a lock from the initial `SELECT`) and **commit-time read validation** (re-checking inside the commit that `used` and `cap` still match what the handler read, retrying if another request changed them)—removing *only one* still passes because the other still closes the race. Removing **both** leaves bare unprotected SQL, and `mithaq-check` refuses it with `error[M0402]`, mapping the race back onto your exact Rust lines:

```text
$ miq check target/use-coupon --controls
ok       use_coupon
ok       whole
controls (each a deed with one protection taken away, inside its whole design; a refusal is that protection doing its work):
ok       use_coupon: without its validation
ok       use_coupon: without its locks
refused  use_coupon: without its locks and its validation
error[M0402]: `use_coupon` decides on a `Coupon` and holds nothing
  --> crates/mithaq-cli/examples/use_coupon.rs:45:5      deed use_coupon
   |
45 | let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ read 0: read by key of `Coupon` {used, cap}, not held until the commit
   |
  ::: crates/mithaq-cli/examples/use_coupon.rs:48:5      precondition crates/mithaq-cli/examples/use_coupon.rs:48:11
   |
48 | world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
   | --------------------------------------------------- precondition 1 `crates/mithaq-cli/examples/use_coupon.rs:48:11` decides on it
   |
   = note: the deeds of this catalog that write `Coupon`: use_coupon (crates/mithaq-cli/examples/use_coupon.rs:51)
   = interleaving (schematic: built from the rule, not a recorded run)
       T1  use_coupon       use_coupon reads the Coupon and decides
       T2  another request  another request changes that Coupon and commits
       T3  use_coupon       use_coupon commits a decision made on the value it read at T1
   = consequence: use_coupon decided on a value that changed before it committed (a check-then-act race).
   = help, in order of preference:
       1. read the record by its key: `world.get(Coupon::key(req.id))` or `world.require(Coupon::key(req.id), Refuse::NotFound)?`
       2. put the condition in `world.ensure(cond, Refuse::..)?`, so the condition is checked again where the write lands
       3. pin a selection by `==` to request values: `Coupon::filter(|r| r.owner_id == req.owner && r.day == req.day)`; the group of those fields is locked, nothing is declared
   = rule: Isolation / readsFact (read 0)   closest strategy: readsNoFact   `miq explain M0402`
```

Whenever a *real* handler lacks sufficient protection—whether from a missing guard in your Rust code, an unsupported shape, or a bug in the Rust planner itself—`mithaq-check` stops the build with this exact same diagnostic.

> **Why keep *both* a lock and validation if either alone passes `mithaq-check`?**
> "Narrowest" refers to **scope and hold time** (one coupon key, held only inside the commit statement—not the whole table and not across network round trips), not necessarily a single mechanism:
> - **Validation** lets Trip 1 read the coupon lock-free across the network (re-checking inside the commit statement in case the row changed between read and commit).
> - **The brief commit-time lock** avoids retry storms when many requests write the same coupon at once—pure optimistic validation without locks is sound (no overspend), but thrashes under write contention.
> - Because the 0.2 planner sees only the code (not traffic rates), it emits the brief lock uniformly; `mithaq-check` *already* accepts validation-only (`ok use_coupon: without its locks`), and [0.3 Verified PGO](#verified-validator-split) will use production traffic profiles to drop the lock on read-heavy, rarely-written records (e.g. `Product.price`) and re-prove the lock-free plan before shipping.

### 4. Why proved safety runs faster than `FOR UPDATE`

Proving concurrency safety does not slow the database down—it removes the lock-across-RTT and coarse-lock bottlenecks that stall hand-written transactions (durable Postgres 18.7, `fsync = on`, 64 concurrent workers, [full tables below](#measured)):

| Scenario | Hand-written `FOR UPDATE` | **Mithaq (proved)** | Speedup | Violations / failed |
|---|---:|---:|---:|---:|
| `cloud` (5 ms RTT, 20 rooms, 4 hot coupons) | 322 req/s | **4,863 req/s** | **15×** | **0 / 0** |
| `flash-sale` (1 ms RTT, 4 rooms, 2 promo codes) | 268 req/s | **2,016 req/s** | **7.5×** | **0 / 0** |
| `hot-cap` (sharded counter `hooks::Pool`, 16 / 64 parts) | 125 takes/s | **4,868 / 12,905 takes/s** | **39× / 103×** | **0 / 0** |

Three runtime choices drive those numbers:
- **Two round trips, zero locks across the network:** hand-written transactions pay one RTT per statement (9 trips for a booking) and hold row locks across every subsequent RTT; Mithaq takes one snapshot read trip, then one compiled commit statement that locks, re-checks, and writes atomically.
- **Exact group locks:** equality filters like `(room_id, day)` derive narrow per-group locks (e.g. a Postgres advisory lock hashed on `(room_id, day)`) instead of locking the entire parent `Room` row across unrelated days.
- **Built-in sharded counters (`hooks::Pool`):** spreads a single hot cap (like a 5,000-use promo code) across 16–64 part rows claimed with `FOR UPDATE SKIP LOCKED`, eliminating single-row queueing while keeping the global cap exact.

## Architecture & theoretical core

### Verified-validator split

```text
your handlers (Rust) ──trace & plan──▶ IR: reads, guards, writes, plan ──▶ mithaq-check (Lean 4) ──▶ ok / REFUSED
        │             (untrusted Rust)          (mithaq-ir 1.0)                     ▲
        └── compiled 2-trip commit ──▶ keeper (Postgres / SQLite)                   └── proved sound: 6,193 theorems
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

The same split enables **0.3 Verified Profile-Guided Protection (PGO)** ([ROADMAP-0.3.md](docs/ROADMAP-0.3.md#pillar-7-observability-and-verified-concurrency-pgo)), where production metrics guide offline replanning and `mithaq-check` proves the new plan before deployment:

| Measured in production | Default plan | Profile-guided plan (both proved safe) |
|---|---|---|
| `place_order` 10,000/s reads `Product.price`; `update_price` 1/hour writes it | `place_order` takes a shared lock on each product, queueing around rare price edits | `place_order` takes no lock and validates `price` at commit; only rare `update_price` locks |
| `use_coupon` waits 41 ms at peak on one coupon row | single-record counter | cap sharded across parts via `hooks::Pool` |

### What is proved (decidable, zero SMT)

- **Decidable by construction:** `mithaq-check` is a single total Lean 4 function compiled to a 10.0 MiB native binary—no Z3, no external solver, no timeout knob. It verifies a closed library of syntactic proof strategies across three protection families (**pessimistic** locking, **optimistic** commit-time validation, **structural** constraints & monotonicity) and eight orthogonal rule families (*WellFormedness*, *InvariantPreservation*, *LockingDiscipline*, *Isolation*, *DeclarationConformance*, *Idempotence*, *Sagas*, *ConstraintEnforcement*).
- **End-to-end safety theorems (unbounded concurrent histories):**
  - `checked_design_is_kept_forever` & `check_ok_gives_one_guarantee`: if `mithaq-check` returns `ok`, then on every finite or infinite valid store history with any number of concurrent clients, every committed decision matches what its handler would decide on the commit-time state (commit order is a serial order up to explicitly declared tolerances, e.g. a read you explicitly mark as allowed to tolerate bounded staleness).
  - `check_ok_gives_retries`: under keyed idempotency (e.g. a client-supplied idempotency key on a payment or booking request), retries observe the stored first answer or fail with `keyReused` if the payload changed.
- **Proof footprint:** **314** pure Lean 4 modules (`Init`/`Std` only) · **45,993** constants · **6,193** public theorems · **0** `sorry` / `admit` / `native_decide` · every constant audited to depend strictly on `{propext, Quot.sound, Classical.choice}` and re-checked by Lean's independent `leanchecker` before each release. Checking all 15 handlers of SmallBank, Courseware, and TPC-C together takes **94 ms**.
- **Trusted computing base (TCB):** the proof covers `mithaq-check` against the formal store contract (`valid`) and the named hypotheses reported on every pass ([docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md)). The Rust symbolic tracer, exporter, database keepers, and outbox relay are tested rather than proved—backed by deterministic two-connection race tests (`Conn::pause` pauses one connection mid-transaction so another races it; [`tests/races`](tests/races/src/lib.rs)), store/IR parity tests, and startup schema validation. During the alpha, the Lean source is private and available to reviewers on request.

### Systems engineering highlights

- **Symbolic tracing of real Rust:** `#[deed]` functions execute on symbolic inputs against a recording `World` to extract every branch's reads, guards, and writes—no separate TLA+ spec that drifts from production code.
- **Compiled 2-trip Postgres commits:** each traced path compiles once to a reusable PL/pgSQL commit statement that acquires sorted advisory/row locks, re-checks guards, and applies updates atomically in one RTT.
- **Phantom-free group locks & static deadlock freedom:** equality predicates like `b.room_id == req.room && b.day == req.day` synthesize advisory group locks that block concurrent inserts (so two concurrent bookings for the same room and day can't both see "0 rows" and both insert); all lock acquisitions follow a canonical top-down order statically checked against cycles (`M0305`/`M0306`).
- **Lock-free monotonicity:** atomic deltas (`+=`/`-=`), database `#[check]` / `#[unique]` constraints, and insert-only versioned lookups pass with zero locks and zero lock contention (e.g. crediting a wallet with `balance += amount`, debiting under `#[check(balance >= 0)]`, or claiming a unique key via `#[unique]`).
- **Store-agnostic capability offers (`ArenaOffer`):** neither planner nor checker hardcodes any database (enforced by `the_planner_names_no_store`); each keeper declares what it supports (e.g. Postgres offers row/advisory locks and `CHECK` constraints, while an object store offers only optimistic CAS/unique writes), and cross-store writes to payment gateways or object stores run via a transactional outbox (`mithaq_outbox`) + background relay.

Deep dive into the Lean 4 kernel model, 3-phase lock synthesizer, and TCB matrix: **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## Build-time contention & production observability

Before running a load test, `miq contention` inspects your app's lock plan to expose which handlers wait on each other and which keys will become hot:

```text
$ miq contention venue-desk
book_room <-> set_coupon_cap: Coupon row, Coupon#row, clause|coupon_below_used
SAME Coupon row: book_room (id = request.coupon)     # a rush on one coupon queues on it
```

- `book_room <-> set_coupon_cap`: these two handlers contend on the same coupon row and cap guard when run concurrently.
- `SAME Coupon row`: concurrent `book_room` calls targeting the same coupon ID serialize on that coupon—flagging upfront where a sharded `hooks::Pool` pays off.

In production, attach an observer once at startup—no manual instrumentation inside any handler:

```rust
let app = Shop::connect(pool).observed_by(Log).await?;
```

```text
deed=redeem decided=case:ok landing=compiled attempts=1 trips=4 took=1981us locks=[Coupon#row|c1[x]:185us, ..] logged=[coupon:c1,amount:300]
deed=redeem decided=refused:Exhausted landing=- attempts=1 trips=1 took=55us locks=[] logged=[coupon:c1,amount:300]
```

Every call logs its decision, execution path, attempts, database round trips (1 trip / 0 locks on a business refusal; 2 trips on steady-state commits after initial statement setup), per-lock wait times, and request fields. Request fields are redacted by default so secrets and PII never leak—only fields marked `#[logged]` are emitted:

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
miq check venue-desk                       # export and verify the 7-handler benchmark app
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

*Takeaway:* holding one row only for the commit statement gives 5× (`650/s`); sharding with `hooks::Pool` gives 39× at 16 parts and **12,905 takes/s (103×)** at 64 parts, with an exact cap of 5,000.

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
| **Start Here** | [ONBOARDING.md](docs/ONBOARDING.md) (first handler in 10 min, idioms, lock-free playbook) · [FAQ.md](docs/FAQ.md) (objections & trade-offs) · [CHECKER.md](docs/CHECKER.md) (install & platforms) · [COMPARED.md](docs/COMPARED.md) (vs. hand-written SQL, TLA+, SSI, Temporal) |
| **Theory & Systems** | [ARCHITECTURE.md](docs/ARCHITECTURE.md) (Lean 4 core, 3-phase lock planner, 2-trip Postgres, TCB matrix) · [ASSUMPTIONS.md](docs/ASSUMPTIONS.md) (named store & relay hypotheses) · [MITHAQ-IR.md](docs/MITHAQ-IR.md) (`mithaq-ir 1.0` & checker CLI) · [ROADMAP-0.3.md](docs/ROADMAP-0.3.md) (0.2 limits & 0.3 plan) |
| **Guides & Reference** | [MULTI-STORE-AND-OUTBOX.md](docs/MULTI-STORE-AND-OUTBOX.md) (gateways, webhooks, `mithaq-objects`, relay) · [KEEPERS-AND-ADAPTERS.md](docs/KEEPERS-AND-ADAPTERS.md) (`mithaq-pg`, `mithaq-sqlite`, custom keepers) · [PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md) · [DESIGNING-FOR-MITHAQ.md](docs/DESIGNING-FOR-MITHAQ.md) · [TESTING.md](docs/TESTING.md) · [GLOSSARY.md](docs/GLOSSARY.md) |

## License

Mithaq is licensed in two parts ([LICENSE](LICENSE)):

| part | license | in short |
|---|---|---|
| the kernel and checker `mithaq-check` (its source is not in this repository; the binary ships with its license) | Business Source License 1.1 | run it to check your own applications, in CI and in production. Not allowed: offering it as a hosted or commercial verification service, or in a competing product. Each version becomes Apache 2.0 four years after its first public release |
| everything else: the Rust crates, the IR specification, docs, benchmarks, tests | [MIT](LICENSE-MIT) | use it however you like |

Everything here except the checker's Lean source is under the MIT License ([LICENSE-MIT](LICENSE-MIT)).
