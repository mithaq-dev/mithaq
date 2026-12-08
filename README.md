<p align="center"><img src="docs/assets/logo.svg" width="112" alt="Mithaq: the Arabic letter mim"></p>

# Mithaq | ميثاق

**Unbounded concurrency verification for real Rust backends. Write plain logic over any store—Mithaq derives the narrowest locking or validation protocol and proves it for any number of concurrent requests in milliseconds, with no SMT solver.**

Double-booked rooms, overspent coupons, and overdrawn wallets pass unit tests because tests run one request at a time. Mithaq moves concurrency verification into your build:

- **Store-agnostic plain Rust:** write commands (*deeds*) over any store or arena (SQL databases, object stores, payment gateways, or custom adapters); Mithaq traces every branch and synthesizes locks, commit-time validations, or lock-free routes.
- **Unbounded verification in milliseconds (zero SMT):** proves safety for *any* number of clients, records, and steps—unlike bounded model checkers (e.g. 3 clients, depth 10)—backed by **6,258 Lean 4 theorems** ([what is proved vs. TCB](docs/FAQ.md#q7-proved-but-what-isnt-can-bugs-still-slip-through-outside-lean)), with no solver timeouts or flaky seeds (**94 ms** across SmallBank, Courseware, and TPC-C) and **no quadratic pairwise race-test matrix** (40 commands = 820 handler pairs checked automatically on every build).
- **Fast Postgres execution (5×–15× vs. `FOR UPDATE`):** compiles every commit into one statement—zero locks held across network RTTs—plus opt-in sharded counters (`hooks::Pool`, up to **12,905 takes/s**).
- **Build-time contention & zero-PII traces:** inspect waiting command pairs before deploy, and log lock waits, retries, and store trips while redacting request fields by default.

[Walkthrough](#60-second-walkthrough) · [Architecture](#architecture--theoretical-core) · [Quickstart](#quickstart) · [Benchmarks](#measured) · [Onboarding](docs/ONBOARDING.md) · [FAQ](docs/FAQ.md)

> **0.2 alpha.** Soundness proof complete and machine-checked. Store adapters (**keepers**) ship for Postgres, SQLite, object stores (`mithaq-objects`), and outbox-backed external gateways; `mithaq-check` ships as a Linux x86_64 binary. See [known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha) and [CONTRIBUTING.md](CONTRIBUTING.md) (issues welcome; PRs not taken).

## 60-second walkthrough

Consider the classic double-booking race: check whether a room is free on a given day, then insert a booking.

- **Why `SELECT … FOR UPDATE` fails:** when the room is free, **there is no row to lock**, so two concurrent requests both see 0 rows and both insert.
- **What engineers usually do:** lock the whole parent `Room` row (blocking every other day of that room) or use `SERIALIZABLE` (abort storms under load).
- **What Mithaq does:** derives an exact `(room_id, day)` advisory group lock from your plain Rust code and proves it sound at build time.

### 1. Write the command in plain Rust

No locks, no retry loop ([`crates/mithaq-cli/examples/book_room.rs`](crates/mithaq-cli/examples/book_room.rs)):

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

Running `miq` (Mithaq's CLI) executes two separate components:

1. **Plan (Rust, untrusted):** traces every branch of `book_room`, derives an advisory group lock on `(room_id, day)` (e.g. `pg_advisory_xact_lock(hashtext('Booking|day|room'))`), and exports a small text IR.
2. **Verify (Lean 4, trusted):** passes that IR to `mithaq-check`, which verifies **unbounded** concurrent interleavings (any number of clients and records, without state-space exploration) in **~3 ms**.

Here is conceptually what gets sent to `mithaq-check`—planned vs. unprotected:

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

Running the build check verifies your planned command (`whole` = all commands in the app checked together):

```text
$ cargo run -q -p mithaq-cli --example book_room -- --out target/book-room
$ miq check target/book-room
ok       book_room
ok       whole
deeds: 1 ok, 0 refused
```

### 3. See a refusal (`miq check --controls`)

Adding `--controls` sends a copy of `book_room` with its derived lock stripped away (bare unprotected SQL). `mithaq-check` refuses it immediately and maps the phantom race onto your exact Rust lines:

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

Any time a *real* command lacks sufficient protection—a range predicate, a missing guard, or even a bug in the Rust planner—`mithaq-check` stops the build with this same diagnostic.

### 4. How it runs fast on Postgres (without locks across the network)

Hand-written transactions hold row locks across every network round trip (9 trips for a booking). Mithaq's Postgres keeper works differently for **every** `#[deed]` command:

```text
Trip 1 (read & decide, ZERO locks):
  client ── snapshot SELECTs ────────────────▶ Postgres
  client ◀─ rows ────────────────────────────  if Err(Refuse::..) -> return immediately (1 trip, 0 locks)
  (Rust runs your real logic & picks a branch)

Trip 2 (ONE compiled statement, server-side in < 0.5 ms):
  client ── SELECT land_<hash>($1..$6) ──────▶ Postgres runs inside one implicit transaction:
                                               1. sorted advisory locks (canonical hash order)
                                               2. sorted row locks (ORDER BY pk FOR SHARE / UPDATE)
                                               3. re-check guards on live rows (if stale -> retry Trip 1)
                                               4. all writes (UPDATE / INSERT / DELETE / SKIP LOCKED / outbox)
  client ◀─ Ok(answer) ──────────────────────  COMMIT & release every lock immediately
```

- **Auto-compiled on first use:** once Rust picks a branch, `mithaq-pg` compiles the remaining SQL once into a reusable, content-addressed PL/pgSQL function `land_<hash>` (SHA-256 of the parameterized SQL template, so functions scale with code paths, never traffic) and caches it per connection—no manual SQL or migrations ([details in ARCHITECTURE.md](docs/ARCHITECTURE.md#stage-5-how-postgres-compiles-any-command-into-one-commit-statement-vs-sqlite-begin-immediate)).
- **Exact group locks & opt-in sharded counters:** filters like `(room_id, day)` lock only that pair instead of the whole `Room` row, and `hooks::Pool` splits hot caps across 16–64 part rows via `FOR UPDATE SKIP LOCKED`.

Measured on durable Postgres 18.7 (`fsync = on`, 64 concurrent workers, [full tables below](#measured)):

| Scenario (same schema unless noted) | Hand-written `FOR UPDATE` | **Mithaq (proved)** | Speedup | Violations / failed |
|---|---:|---:|---:|---:|
| `cloud` (5 ms RTT, 20 rooms, 4 hot coupons) | 322 req/s | **4,863 req/s** | **15×** | **0 / 0** |
| `flash-sale` (1 ms RTT, 4 rooms, 2 promo codes) | 268 req/s | **2,016 req/s** | **7.5×** | **0 / 0** |
| `hot-cap` (single-row, 1 ms RTT, 5,000 uses) | 125 takes/s | **650 takes/s** | **5.2×** | **0 / 0** |
| `hot-cap` + opt-in `hooks::Pool` (sharded, 16 / 64 parts) | — *(single-row above)* | **4,868 / 12,905 takes/s** | *sharded* | **0 / 0** |

## Architecture & theoretical core

### Verified-validator split

```text
your commands (Rust) ──trace & plan──▶ IR: reads, guards, writes, plan ──▶ mithaq-check (Lean 4) ──▶ ok / REFUSED
        │             (untrusted Rust)          (mithaq-ir 1.0)                     ▲
        └── store execution ──▶ keeper (Postgres / SQLite / objects / gateways)     └── proved sound: 6,258 theorems
```

Mithaq separates **optimization** from **soundness**:

| System | Untrusted, aggressive component | Small trusted validator |
|---|---|---|
| CompCert | heuristic register allocator | verified allocator validator |
| SAT Competition | CDCL solver | verified proof checker (`cake_lpr`) |
| JVM | bytecode-emitting compiler | bytecode verifier at class load |
| Lean / Coq | tactics and proof search | small kernel re-checking proof terms |
| **Mithaq** | **Rust planner & lock synthesizer** | **`mithaq-check` (proved in Lean 4)** |

A planner bug can hurt throughput or cause a refusal, but it can never pass a racy design.

### What is proved (decidable, zero SMT)

`mithaq-check` is a single total Lean 4 function compiled to a **10.0 MiB** native binary—no Z3, no solver, no timeout knob.

| Metric | Measured |
|---|---|
| Pure Lean 4 core (`Init`/`Std` only) | **334** modules · **6,258** public theorems ([TCB comparison](docs/FAQ.md#q7-proved-but-what-isnt-can-bugs-still-slip-through-outside-lean)) |
| Proof hygiene | **0** `sorry` / `admit` / `native_decide` · axioms strictly `{propext, Quot.sound, Classical.choice}` |
| Strategy & rule coverage | 3 protection families (**pessimistic**, **optimistic**, **structural**) · 8 orthogonal rule families |
| Independent re-check | Lean's `leanchecker` + generated axiom audit before every release |
| Guarantee scope | **Unbounded** — any number of clients, records, and finite or infinite steps (not bounded state exploration) |
| Verification speed | **94 ms** for all 15 commands of SmallBank, Courseware, and TPC-C |

- **Unbounded safety (`checked_design_is_kept_forever`, `check_ok_gives_one_guarantee`):** on every valid history with any number of concurrent clients, every committed decision matches the commit-time state (serializable up to declared tolerances, e.g. an explicitly allowed bounded-stale read).
- **Idempotence (`check_ok_gives_retries`):** under keyed idempotency (e.g. a client idempotency key on a payment), retries return the stored first answer or fail with `keyReused` on mismatched payloads.
- **Trusted computing base (TCB):** the proof covers `mithaq-check` against the store contract (`valid`) and named pass hypotheses ([docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md)).
- **Tested runtime layer:** the Rust tracer, exporter, store keepers, and outbox relay are backed by two-connection forced-order race tests (`Conn::pause`; [`tests/races`](tests/races/src/lib.rs)), store/IR parity tests, and startup schema validation.
- **Lean source:** private during alpha and available to reviewers on request.

### 0.3 Verified Profile-Guided Protection (PGO)

Because `mithaq-check` proves multiple protection strategies safe, 0.3 adds offline replanning guided by production traffic profiles ([ROADMAP-0.3.md](docs/ROADMAP-0.3.md#pillar-7-observability-and-verified-concurrency-pgo)):

- **0.2 static default:** without traffic rates, a keyed read-modify-write like [`examples/use_coupon.rs`](crates/mithaq-cli/examples/use_coupon.rs) emits a brief commit-time key lock alongside read validation so concurrent writers queue cleanly.
- **Already proved lock-free:** `miq check target/use-coupon --controls` prints `ok use_coupon: without its locks`, confirming `mithaq-check` already accepts validation-only plans.
- **0.3 PGO:** feeds production metrics into the offline planner to choose between strategies per workload—and re-proves the new plan before deploy:

| Measured in production | Default 0.2 plan | Profile-guided 0.3 plan (both proved safe) |
|---|---|---|
| `place_order` 10,000/s reads `Product.price`; `update_price` 1/hour writes it | `place_order` takes a shared lock on each product, queueing around rare edits | `place_order` takes no lock and validates `price` at commit; only rare `update_price` locks |
| `use_coupon` waits 41 ms at peak on one coupon row | single-record counter | cap sharded across parts via `hooks::Pool` |

### Systems engineering highlights

- **Symbolic tracing of real Rust:** `#[deed]` functions run on symbolic inputs against a recording `World`—no separate TLA+ spec that drifts from code.
- **Phantom-free group locks & deadlock freedom:** `==` filters (e.g. `b.room_id == req.room_id && b.day == req.day`) synthesize advisory group locks blocking concurrent inserts; lock order is statically checked against cycles (`M0305`/`M0306`).
- **Lock-free monotonicity:** atomic deltas (`balance += amount`), store `#[check]` / `#[unique]` constraints, and insert-only lookups pass with zero locks.
- **Store-agnostic `ArenaOffer`:** neither planner nor checker hardcodes any store (`the_planner_names_no_store`); each keeper declares its capabilities (Postgres locks/`CHECK`, object-store CAS/`unique`), and cross-store effects run via `mithaq_outbox` + relay.

Full kernel model, 3-phase lock planner, compiled landings, and TCB matrix: **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## Build-time contention & production observability

Before running a load test, `miq contention` inspects your lock plan to show which commands wait on each other and which keys will run hot:

```text
$ miq contention venue-desk
book_room <-> set_coupon_cap: Coupon row, Coupon#row, clause|coupon_below_used
SAME Coupon row: book_room (id = request.coupon)     # a rush on one coupon queues on it
```

- `book_room <-> set_coupon_cap`: these two commands contend on the same coupon row and cap guard.
- `SAME Coupon row`: concurrent `book_room` calls targeting the same coupon ID serialize—flagging where a sharded `hooks::Pool` pays off.

In production, attach an observer once at startup—zero instrumentation inside any command:

```rust
let app = Shop::connect(pool).observed_by(Log).await?;
```

```text
deed=redeem decided=case:ok landing=compiled attempts=1 trips=4 took=1981us locks=[Coupon#row|c1[x]:185us, ..] logged=[coupon:c1,amount:300]
deed=redeem decided=refused:Exhausted landing=- attempts=1 trips=1 took=55us locks=[] logged=[coupon:c1,amount:300]
```

- **Per-call telemetry:** decision, landing path, attempts, store round trips (`trips=1` with 0 locks on refusal; `trips=4` on a connection's first call when auto-creating `land_<hash>` + `PREPARE`, dropping to steady-state **`trips=2`** on warm connections—1 read trip + 1 commit trip), and per-lock wait times.
- **Zero-PII by default:** request fields are redacted unless explicitly opted in with `#[logged]`:

```rust
#[derive(Request)]
pub struct Redeem {
    #[logged] pub coupon: CouponId,
    pub card_token: String,          // never emitted to observers
    #[logged] pub amount: i64,
}
```

## Quickstart

Requires **Rust 1.82+** and **Linux x86_64** for the prebuilt `mithaq-check` binary ([docs/CHECKER.md](docs/CHECKER.md) for `MITHAQ_CHECK` and other platforms). Without installing `miq`, substitute `cargo run -q -p mithaq-cli --`.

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

First compile takes ~1 minute; subsequent checks finish well under a second. Workspace gates: `cargo test --workspace` and `miq test` ([docs/TESTING.md](docs/TESTING.md#the-two-gates)).

## Measured

Hardware: Intel Core 5 210H (12 threads), NVMe SSD, Linux, PostgreSQL 18.7 (`fsync = on`), 64 concurrent workers, audited by SQL invariant queries after every run ([bench/README.md](bench/README.md)).

### `cloud` — 5 ms RTT, 20 rooms, 4 hot coupons (`bench/run.sh`)

| Mode | req/s | p50 | p99 | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 314 | 26 ms | 5,581 ms | 18 | 0 | **11** | 0 |
| hand-written SQL, `SELECT … FOR UPDATE` | 322 | 44 ms | 1,930 ms | 11 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 162 | 26 ms | 1,929 ms | 13,537 | 165 | 0 | 0 |
| **Mithaq, planned protection** | **4,863** | **14 ms** | **50 ms** | 2,190 | **0** | **0** | **0** |

*Takeaway:* eliminating locks held across network RTTs (2 trips vs. 9) cuts p99 from 1.9 s to 50 ms and raises throughput **15×**.

### `flash-sale` — 1 ms RTT, 4 rooms, 2 promo codes (`bench/run.sh --scenario flash-sale`)

| Mode | req/s | p50 | p99 | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 28 | 11 ms | 18,440 ms | 25 | 0 | **9** | **1** |
| hand-written SQL, `SELECT … FOR UPDATE` | 268 | 41 ms | 2,387 ms | 9 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 482 | 9 ms | 717 ms | 34,931 | 446 | 0 | 0 |
| **Mithaq, planned protection** | **2,016** | **6 ms** | **343 ms** | 1,956 | **0** | **0** | **0** |

*Takeaway:* derived `(room_id, day)` group locks avoid locking unrelated days (**7.5×** over `FOR UPDATE`) and match unprotected Mithaq throughput (2,002 req/s, 5 double bookings).

### `hot-cap` — 1 promotion of 5,000 uses, 64 buyers (`bench/run.sh --scenario hot-cap`)

| Mode | sold out in | takes/s | slowest take | retries | failed | uses past cap |
|---|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 29.4 s | 172 | 3.2 s | 0 | 0 | **28** |
| hand-written SQL, `SELECT … FOR UPDATE` | 40.2 s | 125 | 38.9 s | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 59.4 s | 84 | 0.6 s | 328,129 | 4,528 | 0 |
| Mithaq, single-record deed | 7.7 s | 650 | 0.2 s | 1,361 | 0 | 0 |
| **Mithaq, `hooks::Pool` (16 parts)** | **1.0 s** | **4,868** | 0.6 s | 64 | **0** | **0** |

- **Apples-to-apples (1 row, starvation fix):** hand-written `SELECT … FOR UPDATE` suffered a **38.9 s** slowest-take starvation tail under unqueued Postgres row waiters; holding locks only at commit cuts that tail **194×** (`0.2 s` vs. `38.9 s`) and raises throughput **5.2×** (`650/s` vs. `125/s`).
- **Opt-in sharding (`hooks::Pool`):** reaches **4,868 takes/s** at 16 parts (**7.5×** over Mithaq's single-row command) and **12,905 takes/s** at 64 parts, with an exact cap of 5,000.

### `mithaq-check` latency (medians of 31 runs)

| Measurement | Result | Command |
|---|---|---|
| Binary size & startup | **10.0 MiB** native · **3 ms** startup | `mithaq-check --help` |
| 3 whole applications (15 deeds: SmallBank, Courseware, TPC-C) | **96 ms** (`--all`: **94 ms**) | `mithaq-check batch --all < target/classics/whole.miq` |
| 39 broken control variants (`--all`) | **1.1 s** | `mithaq-check batch --all < target/classics/controls.miq` |
| Full release proof gate (build, `leanchecker`, axiom audit, 187 checks) | **5 m 26 s** clean · **94 s** cached | run on private Lean source before each release |

- **Caveat:** hand-written stored procedures or custom sharded SQL can match these numbers—Mithaq's value is synthesizing and proving them from plain Rust.
- **Repeat variance:** reference runs shift as lock queues move (`cloud` repeat: `FOR UPDATE` 453, naive 189); Mithaq stayed within ~1% (`cloud` 4,824, `flash-sale` 1,991, `hot-cap` 5,439 / 5,478). See [bench/README.md](bench/README.md).

## Documentation

| Group | Documents |
|---|---|
| **Start Here** | [ONBOARDING.md](docs/ONBOARDING.md) (first command in 10 min, idioms, lock-free playbook) · [FAQ.md](docs/FAQ.md) (objections & trade-offs) · [CHECKER.md](docs/CHECKER.md) (install & platforms) · [COMPARED.md](docs/COMPARED.md) (vs. hand-written SQL, TLA+, SSI, Temporal) |
| **Theory & Systems** | [ARCHITECTURE.md](docs/ARCHITECTURE.md) (Lean 4 core, 3-phase lock planner, 2-trip Postgres, TCB matrix) · [ASSUMPTIONS.md](docs/ASSUMPTIONS.md) (named store & relay hypotheses) · [MITHAQ-IR.md](docs/MITHAQ-IR.md) (`mithaq-ir 1.0` & checker CLI) · [ROADMAP-0.3.md](docs/ROADMAP-0.3.md) (0.2 limits & 0.3 plan) |
| **Guides & Reference** | [PRODUCTION-POSTGRES.md](docs/PRODUCTION-POSTGRES.md) (PgBouncer, TLS, `no_ddl`, `ReadPool`, relay ops, deploys) · [ERROR-HANDLING.md](docs/ERROR-HANDLING.md) (exhaustive refusals, `FaultKind`, `run_keyed`, RFC 9457) · [LISTEN-AND-NOTIFY.md](docs/LISTEN-AND-NOTIFY.md) (direct-URL `Listener`, reconnect catch-up, SSE hub) · [MULTI-STORE-AND-OUTBOX.md](docs/MULTI-STORE-AND-OUTBOX.md) (gateways, webhooks, `mithaq-objects`, relay) · [KEEPERS-AND-ADAPTERS.md](docs/KEEPERS-AND-ADAPTERS.md) (`mithaq-pg`, `mithaq-sqlite`, custom keepers) · [PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md) · [DESIGNING-FOR-MITHAQ.md](docs/DESIGNING-FOR-MITHAQ.md) · [TESTING.md](docs/TESTING.md) · [GLOSSARY.md](docs/GLOSSARY.md) |

## License

Mithaq is licensed in two parts ([LICENSE](LICENSE)):

| part | license | in short |
|---|---|---|
| the kernel and checker `mithaq-check` (its source is not in this repository; the binary ships with its license) | Business Source License 1.1 | run it to check your own applications, in CI and in production. Not allowed: offering it as a hosted or commercial verification service, or in a competing product. Each version becomes Apache 2.0 four years after its first public release |
| everything else: the Rust crates, the IR specification, docs, benchmarks, tests | [MIT](LICENSE-MIT) | use it however you like |

Everything here except the checker's Lean source is under the MIT License ([LICENSE-MIT](LICENSE-MIT)).
