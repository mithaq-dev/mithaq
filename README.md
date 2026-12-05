# Mithaq

**Write the handler. Mithaq derives the cheapest protection that is enough, and proves it is.**

**Mithaq** (ميثاق, Arabic for a binding covenant) derives the cheapest correct concurrency control
for your transactional backend, then proves it. Write each command once, in plain Rust. Mithaq takes
the narrowest protection each decision needs (a fine-grained lock, a commit-time re-check, or nothing
at all) and runs it in two round trips, holding locks only for the commit step. A checker proved
sound in Lean 4, with no SMT solver, then confirms at build time that no lost update, double booking
or overspent cap is possible under any interleaving, whatever store your adapter targets. Safer than
hand-written locking, and up to 15× faster.

## What you get

| | example |
|---|---|
| **No locks or retry loops to write.** You write the command; Mithaq derives the protection it needs | `use_coupon` below: three lines of plain Rust, and Mithaq picks a lock on that coupon plus a re-check at commit |
| **Races caught at build time, on your source line,** for every interleaving, not just the ones a stress test happened to hit | a refusal shows the race as a timeline (T1, T2, T3) and the fixes to try, in order |
| **The cheapest protection that is enough:** narrow locks, held for one commit statement, not across round trips | on the benchmark with the database 5 ms away: 4,863 requests/s against 322 for hand-written `SELECT … FOR UPDATE`, with no double booking either way ([Measured](#measured)) |
| **Fewer tests to maintain.** Stress tests and pairwise race tests go; business tests stay | [How many tests Mithaq removes](#how-many-tests-mithaq-removes-and-what-stays) |
| **A proof, not a heuristic.** The checker is proved sound in Lean 4, and every pass lists the assumptions about the store it rests on | `ReadsAfterLocks`: the store takes a lock before reading what it protects |
| **One code base, any store.** The same commands run on Postgres or SQLite, or on your own adapter | [docs/CHECKER.md](docs/CHECKER.md), [ONBOARDING §10](docs/ONBOARDING.md#10-keepers-offers-and-a-new-store-adapter) |

## What it asks of you

- **Write each state-changing command as a deed:** a plain Rust function with `#[deed]`, using
  Mithaq's verbs (`world.get`, `require`, `ensure`, `insert`, `update`, `delete`) instead of SQL.
  Reads that decide something must go through Mithaq, so it can see them.
- **Declare each table once,** as a `#[kind]` struct. At startup the store adapter checks that the
  real tables, unique indexes and foreign keys match.
- **Learn a few idioms.** Some shapes have a better form: a loop of deletes becomes one
  `world.delete(selection)`; an upsert becomes `insert_or_skip` plus `update`. When something can't
  be protected as written, `miq check` says so and shows the rewrite.
  [ONBOARDING §7](docs/ONBOARDING.md#7-write-this-not-that) lists them.
- **Keep your business tests.** Mithaq proves your commands behave under concurrency the way their
  code says; it doesn't know whether the code says what your business wants.
- **Accept an alpha:** known gaps ([the list](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha)),
  two stores so far (Postgres, SQLite), and a prebuilt checker for Linux x86_64 only.

Your first passing command takes about ten minutes
([ONBOARDING §2](docs/ONBOARDING.md#2-a-first-deed-in-ten-minutes)).

> **Status: 0.2 alpha.** The proof is complete and machine checked; the Mithaq 0.2 Rust authoring
> surface (`#[store]`, `#[kind]`, `#[deed]`, plain Rust types, 4 handles, 5 verbs) is live across
> every benchmark and conformance suite, with two store keepers (Postgres and SQLite) and known
> gaps. Ports of real applications and gap reports are the most useful thing you can send: see
> [docs/PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md).
>
> **Start here:** [docs/ONBOARDING.md](docs/ONBOARDING.md) takes you from zero to idiomatic deeds.
> [docs/ROADMAP-0.3.md](docs/ROADMAP-0.3.md) says why 0.2 has the limits it has, and what 0.3 changes.
>
> **About the proofs:** the checker is proved sound in Lean 4, and its proofs are re-checked by
> Lean's independent kernel checker on every release. During the alpha, the Lean source (kernel,
> proofs, checker) is private; reviewers can get access on request. It will be published under the
> Business Source License.
>
> **Contributions:** issues and ideas only, no pull requests; see [CONTRIBUTING.md](CONTRIBUTING.md).

## The 30-second version

Tariq and Layla hold the same coupon code, which has one use left. This handler looks fine and passes
every unit test:

```sql
SELECT cap, used FROM coupons WHERE id = 7;     -- used 0 < cap 1: go on
UPDATE coupons SET used = used + 1 WHERE id = 7;
```

Under Postgres's default isolation (`READ COMMITTED`) it breaks like this:

- **T1** Tariq's request reads the coupon: `used = 0`, `cap = 1`. One use left.
- **T2** Layla's request reads the same row: `used = 0`. One use left.
- **T3** Both update and commit. `used = 2`, `cap = 1`. A discount was given that nobody approved.

No test caught it, because a test runs one request at a time.

**The same handler as a Mithaq deed** ([crates/mithaq-cli/examples/use_coupon.rs](crates/mithaq-cli/examples/use_coupon.rs)):

```rust
#[deed]
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
    world.update(c, |c| c.used += 1);
    Ok(())
}
```

The same steps (read, test, write), plain Rust operators, and still no lock in sight. Export it and
run `miq check`:

```text
$ cargo run -q -p mithaq-cli --example use_coupon -- --out target/use-coupon
$ miq check target/use-coupon
ok       use_coupon
ok       whole
deeds: 1 ok, 0 refused
```

You did not write a single lock or retry loop. From the read your decision depends on, Mithaq derived
**two** protections for it: a lock on that one coupon record, and a commit-time re-check of
`used < cap`. The Lean 4 checker proved them sufficient against every other command of the
application, in about 3 ms.

**What does a refusal look like?** Your deed passes, so to see one, ask Mithaq to check the deed
**as if it had no protection**, which is exactly the bare SQL handler above. The `--controls` flag
does that: it checks copies of your deed with Mithaq's derived protections taken away, one at a
time and then together, and expects each to be refused if that protection is needed. (It is an
optional audit, used mostly when you finish a port.)

```text
$ miq check target/use-coupon --controls
ok       use_coupon
ok       whole
controls (each a deed with one protection taken away, inside its whole design; a refusal is that protection doing its work):
ok       use_coupon: without its validation
ok       use_coupon: without its locks
refused  use_coupon: without its locks and its validation
```

Your deed (`ok use_coupon`) still passes; the three lines below it are the copies. Each
protection alone is enough, so removing only one still passes. Removing both leaves the bare SQL
handler, and the checker refuses it and draws the race on your Rust source:

```text
error[M0402]: `use_coupon` decides on a `Coupon` and holds nothing
  --> crates/mithaq-cli/examples/use_coupon.rs:42:5      deed use_coupon
   |
42 | let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ read 0: read by key of `Coupon` {used, cap}, not held until the commit
   |
  ::: crates/mithaq-cli/examples/use_coupon.rs:43:5      precondition crates/mithaq-cli/examples/use_coupon.rs:43:11
   |
43 | world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
   | --------------------------------------------------- precondition 1 `crates/mithaq-cli/examples/use_coupon.rs:43:11` decides on it
   |
   = note: the deeds of this catalog that write `Coupon`: use_coupon (crates/mithaq-cli/examples/use_coupon.rs:44)
   = interleaving (schematic: built from the rule, not a recorded run)
       T1  use_coupon       use_coupon reads the Coupon and decides
       T2  another request  another request changes that Coupon and commits
       T3  use_coupon       use_coupon commits a decision made on the value it read at T1
   = consequence: use_coupon decided on a value that changed before it committed (a check-then-act race).
   = help, in order of preference: ...
```

**In everyday use you run plain `miq check`,** and you see this kind of error only when one of your
real commands can't be protected as written. Then the fixes under `help` say how to rewrite it.
Most of the time Mithaq finds a protection itself, falling back to a coarser lock when no narrow
one fits (`miq check` lists the deeds that hold a whole kind, so you can narrow them).

That is T1 to T3 caught before anything is deployed, with ordered fixes and `miq explain M0402` for
the full guide. (`miq` is this repository's CLI — the [Quickstart](#quickstart) installs it, and
[the onboarding guide](docs/ONBOARDING.md) walks through writing your first deeds.)

### Quickstart

You need Rust 1.82 or later, and the checker `mithaq-check`, a prebuilt binary
([docs/CHECKER.md](docs/CHECKER.md)). PostgreSQL's `initdb`, `pg_ctl` and `psql` are needed only
for the database tests and the benchmark.

```sh
scripts/get-mithaq-check.sh                # download the checker (Linux x86_64) and verify it
cargo install --path crates/mithaq-cli     # install `miq`, the command line

miq check venue-desk                                  # export the example application and check it
miq inspect target/miq/venue-desk --deed book_room    # one deed as the checker read it, with its derived locks
miq test                                              # every conformance suite against its recorded verdicts
```

Without installing, `miq` is `cargo run -q -p mithaq-cli --`: for example
`cargo run -q -p mithaq-cli -- check venue-desk`.

- **`miq check venue-desk`** runs the package's export (Rust deeds to text: the whole application
  as one design, `whole.miq`, under `target/miq/venue-desk`) and the checker, in one step. The
  checker answers that one design with every refusal it finds (`checkAll`), each placed at a deed;
  `miq check` prints `ok` or `REFUSED` for each of the seven deeds by the refusals placed at it, then
  `ok  whole` for the design and `deeds: 7 ok, 0 refused`.
  Change a deed and run it again. It also takes a directory (`miq check target/miq/venue-desk`) or
  one file (`miq check some/whole.miq`).
- **A refusal is drawn on your source.** Where the checker says `read 3 at deed 2, precondition 6`,
  `miq check` prints a code (`error[M0401]`), the Rust line of that read and of the precondition
  that decides on it, a schematic timeline of the race, and what to try; `miq explain M0401` is the
  code's page. The lines are read from the `spans.json` the export writes beside its files, and
  `miq check --raw` prints the checker's own line (`deed 2 (book_room)`, `kind 4 (Coupon)`, the
  names read from `names.txt`).
- **`miq check venue-desk --controls`** also checks each deed with one protection taken away, and
  counts those apart (`deeds: 7 ok, 0 refused`, `controls: 13 broken variants refused, 7 ok`): a
  refused control is the protection doing its work.
- **Regression tracking & anomaly gates:** `--write-verdicts FILE` saves a baseline; `--since FILE`
  highlights newly refused designs and names the newly conflicting writes; `--deny-anomalies
  KIND,..` fails if any deed accepts stale reads (`world.snapshot`) on listed kinds.
- **`miq show`, `miq repro`, `miq inspect`:** `miq show venue-desk book_room` lists the deed's
  traced paths; `miq repro M0401` (or `miq repro venue-desk book_room`) emits a deterministic
  `Conn::pause` race test; `miq inspect target/miq/venue-desk --deed book_room` prints the IR.
- **`miq --help`** lists the rest: `export`, `scrub` (the identifier check of a gap report) and
  `bench`.

`miq` finds `mithaq-check` in the checkout it is run in. From any other directory, set
`MITHAQ_CHECK` to the checker's path or put `mithaq-check` on `PATH`.

## Why use Mithaq?

- **It checks the code that runs.** A deed is the executable Rust handler. Mithaq traces it to learn
  every read and write on every branch; there is no separate model to keep in step with the code.
  *Example:* `book_room` below is both what the checker judged and what executes against Postgres.
- **It covers every interleaving, not the ones a test happened to hit.** The soundness theorem
  quantifies over all histories the store allows, with any number of concurrent requests.
  *Example:* the three races of the venue desk (same room, last coupon use, one wallet paying
  twice) are excluded for 2 requests and for 2,000.
- **It derives narrow protection, so safety does not cost a coarse lock.** The planner knows which
  other commands can write what a decision depends on, and takes the cheapest protection that stops
  exactly those. *Example:* a wallet credit written as `w.balance += amount`, with nothing read
  back, is one atomic increment with no lock at all, because no decision depends on the balance.
  (The venue desk's `top_up_wallet` answers the new balance, so it holds that one record.)
- **A pass says what it assumes.** Each verdict lists the named assumptions about the store that the
  proof used ([docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md)). *Example:* `ReadsAfterLocks`: the adapter
  must take a lock before it reads what the lock protects. At startup, `Store::connect(pool)`
  checks Postgres's catalog against every declared table, column, unique index, and enforced foreign
  key.
- **It is fast enough to run on every save.** `mithaq-check` is a 13 MiB native binary. It starts
  in 3 ms and judges the 15 deeds of SmallBank, a courseware application and TPC-C in under 100 ms
  (measured on this repository, see [Measured](#measured)).

## The same command, written twice

The hand-written version, with the locks a careful reviewer would ask for
([bench/ref-sql](bench/ref-sql/src/lib.rs)):

```rust
let r = tx.query_opt("SELECT price, open FROM rooms WHERE id = $1 FOR UPDATE", &[&room]).await?;
// ... not found, closed ...
let taken: i64 = tx.query_one("SELECT count(*) FROM bookings WHERE room_id = $1 AND day = $2", ..).await?.get(0);
if taken > 0 { return Ok(Err(Refusal::Taken)); }
if let Some(c) = coupon {
    let r = tx.query_opt("SELECT cap, used, amount_off FROM coupons WHERE id = $1 FOR UPDATE", &[&c]).await?;
    if used >= cap { return Ok(Err(Refusal::CouponSpent)); }
}
let r = tx.query_opt("SELECT balance FROM wallets WHERE user_id = $1 FOR UPDATE", &[&user]).await?;
if balance < paid { return Ok(Err(Refusal::Insufficient)); }
// ... three writes ...
```

Whether those three `FOR UPDATE` are the right ones, whether the room row is a sound stand-in for
"the bookings of this room", and whether every *other* handler that touches these tables agrees, is
decided by review. Remove one `FOR UPDATE` and everything still compiles and every test still passes.

The Mithaq 0.2 version ([bench/mithaq-app](bench/mithaq-app/src/lib.rs)):

```rust
#[deed]
pub fn book_room(world: &World<Venue>, req: BookRoom) -> Result<Booked, Refuse> {
    let room = world.require(Room::key(req.room), NoRoom)?;
    world.ensure(room.open, RoomClosed)?;
    let same_day = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
    world.ensure(same_day.is_empty(), Taken)?;

    let coupon = match req.coupon {
        Some(id) => {
            let c = world.require(Coupon::key(id), NoCoupon)?;
            world.ensure(c.used < c.cap, CouponSpent)?;
            Some(c)
        }
        None => None,
    };
    let paid = match coupon {
        Some(c) => (room.price - c.amount_off).max(Cents(0)),
        None => room.price,
    };

    let wallet = funded(world, req.user, paid)?;
    if let Some(c) = coupon {
        world.update(c, |c| c.used += 1);
    }
    wallet.charge(world);
    world.insert(
        Booking::new()
            .id(req.booking)
            .room_id(req.room)
            .day(req.day)
            .user_id(req.user)
            .paid(paid)
            .coupon_id(req.coupon),
    );
    Ok(rec!(Booked { paid }))
}
```

No lock, isolation level, precondition enum, or retry loop appears. Callers pass a plain `BookRoom`
struct and receive `Result<Booked, Refuse>` via `app.run(book_room, req).await?` (on Postgres with
`Venue::connect(pool).await?`, or in memory with `Venue::in_memory()`).

## How many tests Mithaq removes, and what stays

A team that protects its handlers by hand needs tests to defend that protection. Most of those go.

| | Without Mithaq | With Mithaq |
|---|---|---|
| **Concurrency stress tests** (start N threads, `sleep`, hope they collide) | one per risky handler; flaky; pass when the race is merely unlikely | **removed**: the proof covers every interleaving |
| **Pairwise race tests** (handler A against handler B) | grows with the square of the number of handlers: 7 handlers are 28 pairs, 40 handlers are 820 | **removed**: the checker considers every other writer of every deed, and re-checks when one is added |
| **Lock review checklists** ("does every writer of `coupons` take the row lock first?") | a document, enforced by people | **removed**: it is the checker's `LockingDiscipline` rule |
| **Single-request business tests** ("a closed room refuses a booking") | needed | **kept**: Mithaq proves the handler behaves as its code says at commit, not that the code says what the business wants — and `Store::in_memory()` runs them in microseconds |
| **Store assumption tests** ("a commit that re-checks really sees the committed state") | not written; assumed | **kept, but written once in the adapter**, not per application: forced-order tests with two connections ([tests/races](tests/races/src/lib.rs)) |

*Example of what stays.* The test "booking a closed room answers `RoomClosed`" runs one request on
`Venue::in_memory().with(..)` and checks one answer. Mithaq has no opinion on whether closed rooms
should be bookable.

*Example of what goes.* The test "100 threads use a coupon with cap 10; assert `used <= 10`" can
pass for a year on a handler that is wrong. Its Mithaq replacement is the checker's verdict, plus
the adapter's forced-order test that drives two requests into the breaking order deterministically.

## How it compares

These tools are complements more than rivals. The table says what each one checks and what it asks
of you.

| | What is checked | Against what | What you write | Limits |
|---|---|---|---|---|
| **Mithaq** | the executable Rust handlers, as traced | every history the store contract allows; unbounded requests | the handlers, in plain Rust (`#[store]`, `#[kind]`, `#[deed]`) | handlers must fit the traced subset; two keepers so far (Postgres, SQLite); trusts the exporter and the adapters, which are tested, not proved |
| **TLA+ / Quint** | a model of the design | all states within the bounds you set (model checking), or a proof you write | a separate specification, kept in step with the code by hand | the code is not checked; richer properties (liveness, arbitrary protocols) than Mithaq offers |
| **Stateright / Loom / Shuttle** | real Rust code | interleavings of in-process threads or actor messages, exhaustively within bounds (Stateright, Loom) or at random (Shuttle) | test harnesses | built for in-process concurrency and actor protocols; a database's isolation behaviour is outside what they schedule |
| **Postgres `SERIALIZABLE` (SSI)** | nothing ahead of time | every transaction, at run time | retry loops around every transaction | aborts and retries grow with contention; one database only; no help for work that spans a payment provider or an object store |
| **Temporal / saga orchestrators** | nothing about isolation | durable execution of multi-step workflows | workflows and compensations | each step's database transaction is still yours to make safe |

Mithaq's place: where the question is "can these concurrent database commands break an invariant",
the code is the source of truth, and the answer should come at build time.

## Common objections

**"`SERIALIZABLE` already makes every transaction safe."** It does, at run time: the database
aborts one side of each conflict, so every handler needs a retry loop, and the aborts grow with
contention. On the `cloud` benchmark, `SERIALIZABLE` served 162 requests/s, retried 13,537
transactions and failed 165 requests that ran out of retries. Mithaq served 4,863 requests/s and
failed none ([Measured](#measured)). `SERIALIZABLE` also tells you about a conflict only when it
happens in production. Mithaq tells you at build time which command can conflict, and why.

**"My team knows how to write `SELECT … FOR UPDATE`."** Writing the lock is the easy part. The
hard part is keeping it right: remove one `FOR UPDATE` and everything still compiles and passes its
tests. A new handler that writes the same table without the lock silently breaks the old one's
guarantee. Mithaq checks every deed against every other writer, every time one of them changes.
Hand-picked locks also tend to be coarser than needed. The benchmark's hand-written version locks a
room's row to protect that room's bookings, so in `flash-sale` every booking of a room waits for
every other booking of it, whatever the day. Mithaq locks the bookings of that room on that day,
and ran 7.5× faster there.

**"A version column handles it."** A version column protects a row that already exists. Many
decisions are about rows that don't exist yet: "no booking for this room on this day". No column
guards an absence. Mithaq protects what the decision read, including an empty selection.

**"Our traffic is too low for races."** A race needs two requests on the same thing at the same
moment, not a high average load: a double click, a client that retries, a promotion going live. In
`flash-sale`, the hand-written version without locks double-booked 9 rooms, let a coupon past its
cap and overdrew a wallet in one run.

**"I can't read a Lean proof, so why trust it?"** You don't read the proof; you read the verdict.
A pass lists the assumptions about the store it rests on, such as `ReadsAfterLocks` (the store
takes a lock before reading what the lock protects). A refusal shows the race as a timeline on your
source line, with the fixes to try. The proof itself is checked by machines: Lean's kernel, an
independent re-check by `leanchecker`, and an audit that no proof rests on an extra axiom, before
every release.

**"The proofs are private, so this is 'trust me'."** During the alpha, partly yes. What you can
check yourself: run `miq check --controls` and watch the checker refuse copies of your deeds with
their protection taken away. Reviewers can get the Lean source on request. It will be published
under the Business Source License, and each version becomes Apache 2.0 four years after its release.

**"Proved, but what isn't?"** Said plainly: the tracer, the exporter and the store adapters are
tested, not proved. Every assumption about the store is named in
[docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md), and each adapter backs its assumptions with forced-order
tests that drive two connections into the breaking order ([tests/races](tests/races/src/lib.rs)).
And whether a deed's rules are the right ones for your business stays with your tests.

**"Re-checks at commit just move the retries."** Under contention a re-check can fail and the
request runs again. Measured on one hot promotion (`hot-cap`): 1,361 retries and none failed for
Mithaq, against 328,129 retries and 4,528 failed for `SERIALIZABLE`. Where one record is the hot
spot, split it with `hooks::Pool`: 4,868 takes/s with 64 retries.

**"It's a framework; we'd be locked in."** Partly true. Commands that change data go through
Mithaq's verbs, not SQL, so leaving means rewriting those commands. What limits it: deeds are plain
Rust functions, with no separate specification to keep; the tables are your own, checked against
the declarations at startup, so any other tool can still read them; and the kit is MIT.

**"It refuses correct code."** Sometimes, yes; this is an alpha. A refusal is never silent: it names
the rule, the read and the write, and shows the rewrite. *Example:* a lock over a time range
("bookings overlapping 10:00–12:00") has no construct yet, so you lock the room's day instead,
which the checker proves. Every known case is listed with its workaround in
[the known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha). The opposite error, passing a
command that can race, is the one the proof rules out.

## Measured

Everything here was measured in this repository, on one laptop-class machine (Intel Core 5 210H,
12 threads, NVMe SSD, Linux, PostgreSQL 18.7); the commands are next to the numbers. Each table is
one run. Full method, every mode, repeat runs and the caveats: [bench/README.md](bench/README.md).

**The benchmark.** One application (a venue desk: wallets, rooms, bookings, coupons) written twice:
as hand-written SQL transactions, and as Mithaq deeds. Same schema, same load, durable Postgres
(`fsync` on), 64 workers, and an SQL audit of the invariants after every run. `retries` counts
transactions that were run again: one Postgres aborted (a serialization failure or a deadlock), or
for Mithaq a commit-time re-check that found a changed row. A request is retried up to 50 times;
`failed` counts requests that ended in a database error or ran out of retries.

**`cloud`: the database is 5 ms away** (`bench/run.sh`). An application server in one region and
its database in the next; 20 rooms, 4 coupons that every coupon booking writes for the whole run.

| | requests/s | p50 latency | p99 latency | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 314 | 26 ms | 5,581 ms | 18 | 0 | **11** | 0 |
| hand-written SQL, `SELECT … FOR UPDATE` | 322 | 44 ms | 1,930 ms | 11 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 162 | 26 ms | 1,929 ms | 13,537 | 165 | 0 | 0 |
| **Mithaq, planned protection** | **4,863** | **14 ms** | **50 ms** | 2,190 | **0** | **0** | **0** |

What it shows: **fewer round trips, and no lock held across the network.** A hand-written
transaction sends one statement per round trip (nine for a booking with a coupon) and holds every
row lock it took across the trips that follow, so 64 buyers queue behind four coupon rows. Mithaq
sends two trips: one that reads, and one commit statement that locks, re-checks and writes. The
same lock is held for one statement instead of five round trips. The no-locks version is no faster
*and* left 11 rooms double-booked and one wallet overdrawn.

**`flash-sale`: a promotion opens** (`bench/run.sh --scenario flash-sale`). 64 buyers at once,
application and database in one data centre (1 ms); 4 rooms; two promo codes that 70% of the
bookings bring, a doorbuster of 25 uses and a sale-wide code of 500; half of the requests from 16
buyers whose wallets hold the price of one booking.

| | requests/s | p50 latency | p99 latency | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 28 | 11 ms | 18,440 ms | 25 | 0 | **9** | **1** |
| hand-written SQL, `SELECT … FOR UPDATE` | 268 | 41 ms | 2,387 ms | 9 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 482 | 9 ms | 717 ms | 34,931 | 446 | 0 | 0 |
| **Mithaq, planned protection** | **2,016** | **6 ms** | **343 ms** | 1,956 | **0** | **0** | **0** |

What it shows: **narrow locks, and caps that hold under a flood.** The hand-written `FOR UPDATE`
version protects a room's bookings by locking the room's row, so with four rooms every booking of
a room waits for every other, whatever its day. Mithaq derives the lock from what the decision
read, the bookings of that room on that day. It refused 1,970 bookings because their coupon had no
use left, and left no coupon past its cap, no double booking and no overdraft. The no-locks
version let a coupon past its cap, double-booked 9 rooms and overdrew a wallet. With the derived
protection switched off, the same Mithaq deeds run at the same speed (2,002 requests/s) and leave
5 double bookings and a coupon past its cap: here the protection costs nothing measurable.

**`hot-cap`: one promotion, every buyer wants it** (`bench/run.sh --scenario hot-cap`). "The first
5,000 buyers get it": 64 buyers, 1 ms from the database, all taking uses of one promotion until it
sells out, then racing for every use that is given back. The hand-written version keeps the cap
on one row. Mithaq runs twice: the same one-record design, and the cap split over 16 parts with
`hooks::Pool` (one call in the deed).

| | sold out in | takes/s | slowest take | retries | failed | uses past the cap |
|---|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 29.4 s | 172 | 3.2 s | 0 | 0 | **28** |
| hand-written SQL, `SELECT … FOR UPDATE` | 40.2 s | 125 | 38.9 s | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 59.4 s | 84 | 0.6 s | 328,129 | 4,528 | 0 |
| Mithaq, the same one-record design | 7.7 s | 650 | 0.2 s | 1,361 | 0 | 0 |
| **Mithaq, the cap split over 16 parts** | **1.0 s** | **4,868** | 0.6 s | 64 | **0** | **0** |

What it shows: **a hot counter does not have to be a queue.** One row under `FOR UPDATE` is held
across four round trips per take, hands out 125 uses a second, and starves some buyers for 39 s.
The same design as a deed holds the row for one commit statement: 650 a second. Split over 16
parts, takers spread out: 4,868 a second, 39 times the `FOR UPDATE` version, and the most uses
ever seen is exactly 5,000. With 64 parts the same deed hands out 12,905 a second. The no-locks
version sold 28 uses beyond the cap.

A hand-written stored procedure per command could match these numbers, as could a hand-written
sharded counter; the point is that nobody had to write or review one. The reference modes vary
from run to run, because their queues do (in a second run of `cloud`, `FOR UPDATE` measured 453
requests/s and no-locks 189); Mithaq's varied little (4,824 and 1,991 requests/s in second runs of
`cloud` and `flash-sale`; 5,439 and 5,478 takes/s in two more of `hot-cap`).

**The checker.**

| | Measured | How |
|---|---|---|
| `mithaq-check` binary | 13.0 MiB, native, no runtime dependency | `ls -l "$(command -v mithaq-check)"` |
| start-up | 3 ms | `mithaq-check --help` |
| the three whole applications (15 deeds of SmallBank, courseware and TPC-C) | 96 ms | `mithaq-check batch < target/classics/whole.miq` |
| the same, every refusal listed (what `miq check` reads its per-deed verdicts from) | 94 ms | `mithaq-check batch --all < target/classics/whole.miq` |
| 39 broken variants (one deed's protection taken away inside its whole application), every refusal listed | 1.1 s | `mithaq-check batch --all < target/classics/controls.miq` |
| the full proof gate: build, independent re-check, axiom audit, 172 checks | 5 min 26 s from a clean build; 94 s when the proof library is unchanged | run on the checker's Lean source (private during the alpha) before every checker release |

(`cargo test -p mithaq-classics` writes the `target/classics` files; the times are medians of 31
runs.)

**The proof.** 314 Lean modules, 45,993 constants, 6,193 public theorems; no `sorry`, no custom
axiom; every constant rests only on `propext`, `Quot.sound` and `Classical.choice`
(the checker's gate prints this audit before every release).

## How it works

```text
your deeds (Rust)  ──trace──▶  design (text, mithaq-ir 1.0)  ──▶  mithaq-check (Lean)  ──▶  ok / refused
        │                                                                 ▲
        └── plan: locks, validations ──▶ the keeper (Postgres, SQLite)    └── proved sound: 6,193 public theorems
```

- **The checker** is one executable Lean function. The theorems are about that function: if it
  answers `ok`, then on every history the store allows, every committed decision is the one its deed
  would make on the state at its commit. The proof library is 314 modules of pure Lean 4 (`Init` and
  `Std`), with no `sorry` and no axiom beyond Lean's three standard ones (`propext`, `Quot.sound`,
  `Classical.choice`). An independent re-check by `leanchecker` and an axiom audit are part of the
  gate.
- **The text IR** is generated from one grammar, [spec/mithaq-ir-1.0.ebnf](spec/mithaq-ir-1.0.ebnf),
  for both languages.
- **The kit** traces deeds, derives the protection, exports the design and runs it on a keeper.
  The planner, the exporter and the checker name no store: each keeper declares what it offers, and
  the plan is drawn only from that offer. Two keepers ship: `mithaq-pg` (Postgres, row and advisory
  locks, built for concurrency) and `mithaq-sqlite` (SQLite, embedded, one writer at a time), beside
  the in-memory runner for tests.

More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Repository map

| Path | What is there |
|---|---|
| [`spec/`](spec) | the grammar of the text IR |
| the checker `mithaq-check` | a prebuilt binary ([docs/CHECKER.md](docs/CHECKER.md)); its Lean source (the proof library `Mithaq`, the checker, its gate) is private during the alpha |
| [`crates/`](crates) | `mithaq` (authoring), `mithaq-macros`, `mithaq-ir`, `mithaq-planner`, `mithaq-runtime`, `mithaq-pg` and `mithaq-sqlite` (the keepers), `mithaq-cli` (the command line `miq`, with the conformance runner `miq test`) |
| [`tests/`](tests) | `bench`: SmallBank, courseware and TPC-C as deeds; `features`: one case per checker feature; `races`: forced-order race tests |
| [`bench/`](bench) | the venue desk and a hot promotion as hand-written SQL, their Mithaq deeds, and the load generator |
| [`docs/`](docs) | the documents below |

Each of these folders has its own `README.md` with its layout and notes, down to each part of the
crate.

## Documentation

- [docs/ONBOARDING.md](docs/ONBOARDING.md): start here. The mental model, the lock ladder, the
  lock-free playbook, the idioms and pitfalls, the command line, and how to propose a store adapter.
- [docs/PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md): port an application, clear a
  refusal, report a gap. Written for coding agents and people alike.
- [docs/ROADMAP-0.3.md](docs/ROADMAP-0.3.md): why 0.2 refuses some correct shapes, every current
  limit with its workaround, and the plan for 0.3.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): the parts, what is proved and what is only tested.
- [docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md): every named assumption a pass can rest on.
- [docs/MITHAQ-IR.md](docs/MITHAQ-IR.md): the text format and the checker's commands.
- [docs/TESTING.md](docs/TESTING.md): which test guards what; how to add a case.
- [docs/GLOSSARY.md](docs/GLOSSARY.md): every term, with an example.
- [AGENTS.md](AGENTS.md): the gates to run for each kind of change.

## Building and checking everything

```sh
scripts/get-mithaq-check.sh                             # the checker (prebuilt; docs/CHECKER.md)
cargo test --workspace                                  # the Rust gate
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
miq test                                                # Rust to text IR to the Lean checker, end to end
miq bench                                               # the benchmark, bench/run.sh (needs initdb and pg_ctl on PATH)
```

Requirements: Rust 1.82 or later, the checker (above), and for the database tests PostgreSQL's
`initdb`, `pg_ctl` and `psql` on `PATH`. The checker's own gate (build, independent re-check of
every proof, axiom audit, its tests) runs on its private source before every release. Tests that need Postgres skip themselves when it is absent.

## License

Mithaq is licensed in two parts ([LICENSE](LICENSE)):

| part | license | in short |
|---|---|---|
| the kernel and checker `mithaq-check` (its source is not in this repository; the binary ships with its license) | Business Source License 1.1 | run it to check your own applications, in CI and in production. Not allowed: offering it as a hosted or commercial verification service, or in a competing product. Each version becomes Apache 2.0 four years after its first public release |
| everything else: the Rust crates, the IR specification, docs, benchmarks, tests | [MIT](LICENSE-MIT) | use it however you like |

Everything here except the checker's Lean source is under the MIT License ([LICENSE-MIT](LICENSE-MIT)).
