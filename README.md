<p align="center"><img src="docs/assets/logo.svg" width="112" alt="Mithaq: the Arabic letter mim"></p>

# Mithaq | ميثاق

**Write the handler. Mithaq derives the cheapest protection that is enough, and proves it is.**

Two people book the last room. A coupon is used past its cap. A wallet pays twice. These bugs
pass every test, because a test sends one request at a time. They surface in production, on the
day traffic peaks.

**Mithaq turns them into build errors:**

- **You write** each state-changing command as a plain Rust function.
- **Mithaq derives** the narrowest protection it needs: a lock on one record, a re-check at commit,
  or nothing at all.
- **A checker proved sound in Lean 4 confirms** that no ordering of concurrent requests (an
  *interleaving*) can break it.
- **The cheapest locking that is still safe:** no lock where none is needed, a re-check where that's
  enough, and otherwise a lock as narrow and as short as the decision allows.
- **Contention is shown before any load test:** `miq contention` names which commands can make
  each other wait, and on which record, from the code alone.
- **Every decision is observable in production:** one record per request, with the decision, each
  lock and how long it waited, round trips and retries. Request fields appear only where you mark
  them `#[logged]`.

[Quickstart](#quickstart) · [Onboarding](docs/ONBOARDING.md) · [Benchmarks](#measured) ·
[Porting an app](docs/PORTING-AND-GAP-REPORT.md) · [Common objections](#common-objections)

> **0.2 alpha.** The proof is complete and machine checked. Two stores ship (Postgres and SQLite),
> the checker is a prebuilt binary for Linux x86_64, and some shapes are [known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha).
> Issues and ideas are welcome; pull requests are not taken ([CONTRIBUTING.md](CONTRIBUTING.md)).

## The bug

Tariq and Layla hold the same coupon code, which has one use left. This handler looks fine and
passes every unit test:

```sql
SELECT cap, used FROM coupons WHERE id = 7;     -- used 0 < cap 1: go on
UPDATE coupons SET used = used + 1 WHERE id = 7;
```

Under Postgres's default isolation (`READ COMMITTED`) it breaks like this:

- **T1** Tariq's request reads the coupon: `used = 0`, `cap = 1`. One use left.
- **T2** Layla's request reads the same row: `used = 0`. One use left.
- **T3** Both update and commit. `used = 2`, `cap = 1`. A discount was given that nobody approved.

The usual fixes, both enforced only by code review:

- **a `FOR UPDATE`** that someone must remember on every handler that touches coupons;
- **`SERIALIZABLE`** and a retry loop around everything.

## The fix: write it as a deed

The same handler in Mithaq ([crates/mithaq-cli/examples/use_coupon.rs](crates/mithaq-cli/examples/use_coupon.rs)):

```rust
#[deed] // a command Mithaq traces, protects and checks
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    // world: the data, as this command sees it. req: the request's fields.

    // require: read the coupon by its key; if there is none, refuse with NoCoupon
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;

    // ensure: the decision; unless a use is left, refuse with CouponSpent
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;

    // update: the write; it lands at commit, together with the protection Mithaq chose
    world.update(c, |c| c.used += 1);
    Ok(())
}
```

The other verbs are `world.get` (a read that may find nothing), `world.insert` and `world.delete`.

```text
$ cargo run -q -p mithaq-cli --example use_coupon -- --out target/use-coupon
exported 1 deeds to target/use-coupon/{whole,controls}.miq (…)
$ miq check target/use-coupon
ok       use_coupon
ok       whole
deeds: 1 ok, 0 refused
```

(To run these two yourself, do the [Quickstart](#quickstart) first: it installs `miq` and the
checker.)

What happened:

- **You wrote no lock and no retry loop:** the same three steps as the SQL (read, test, write).
- **Mithaq derived two protections** from the one read the decision depends on:
  - a lock on that coupon, held only for the commit statement;
  - a re-check of `used < cap` at commit.
- **The checker proved them enough** against every command of the application (here, `use_coupon`
  running many times at once), in about 3 ms.
- **Add a command that also writes coupons,** and `miq check` judges both against each other again.

## How it works

```text
your deed ──1. trace──▶ what it reads, tests, writes ──2. plan──▶ protection ──3. check──▶ ok / REFUSED
                                                                      │
                                                                      └──4. run──▶ your store
```

1. **Trace.** When you run `miq check`, Mithaq runs each deed on symbolic inputs and records what
   every branch reads, tests and writes.
2. **Plan.** For each read a decision depends on, it finds the other deeds that could change it.
   Then it picks the cheapest protection your store offers that stops them, in this order: nothing,
   a store constraint, a re-check at commit, a narrow lock, a wider lock.
3. **Check.** The deeds and their protections are written to a text file and judged by
   `mithaq-check`. Its `ok` is backed by a proof: under any interleaving, every committed decision
   is the one its deed would make on the data at commit time.
4. **Run.** On Postgres, each request is two round trips: one that reads and decides, and one
   commit statement that takes the locks, re-checks and writes. On SQLite, each request runs in one
   `BEGIN IMMEDIATE` transaction.
5. **Decide in one store, send to the others.** Each deed decides in one store, its *deciding
   store* (an *arena*, in Mithaq's terms), named in its signature: `world: &World<Records>`.
   Everything it writes there commits together, all or nothing. A write to any other store, such
   as a charge at a payment gateway or a file in an object store, cannot join that commit: it is
   recorded in the commit as a step, and a relay sends it afterwards and runs the deeds you named
   to complete or undo it, on the store's answer, never on a guess. A request that rolls back sends
   nothing. This runs on Postgres.

[Under the hood](#under-the-hood) has the details.

## Why it's worth it

- **No locks or retry loops to write, or to review.** You write the decision; Mithaq derives the
  protection, and re-derives it when any other command changes.
- **Every interleaving, not the ones a test hit.** The proof covers any number of concurrent
  requests: the room, coupon and wallet races of the example application are excluded for 2
  requests and for 2,000.
- **Narrow, so safety doesn't cost throughput.** Mithaq locks what the decision read and nothing
  more, and runs each request in two round trips. A wallet credit with nothing read back is one
  atomic increment, with no lock at all.
- **It checks the code that runs.** A deed is the executable handler. There is no separate model to
  keep in step with it.
- **A pass says what it assumes** about the store, by name
  ([docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md)), and the store adapter checks your real schema at
  startup.
- **Fewer tests.** Stress tests and pairwise race tests go: 7 handlers are 28 pairs to test by
  hand. Your business tests stay, and run in memory in microseconds.
- **Fast enough for every save.** `mithaq-check` is a 10 MiB native binary that starts in 3 ms and
  judges three whole applications (15 deeds) in under 100 ms.
- **See every decision in production.** One record per request, with no code in your deeds:

  ```rust
  let app = Shop::connect(pool).observed_by(Log).await?;
  ```

  ```text
  deed=redeem decided=case:ok landing=compiled attempts=1 trips=4 took=1981us locks=[Coupon#row|c1[x]:185us, ..] logged=[coupon:c1,amount:300]
  deed=redeem decided=refused:Exhausted landing=- attempts=1 trips=1 took=55us locks=[] logged=[coupon:c1,amount:300]
  ```

  Only the request fields you mark appear, so a card token never reaches your logs:

  ```rust
  #[derive(Request)]
  pub struct Redeem {
      #[logged] pub coupon: CouponId,
      pub card_token: String,
      #[logged] pub amount: i64,
  }
  ```

  And before any load test, `miq contention` shows which commands can make each other wait, and
  on what:

  ```text
  book_room <-> set_coupon_cap: Coupon row, ..
  SAME Coupon row: book_room (id = request.coupon)     # a rush on one coupon queues on it
  ```

  [ONBOARDING §12](docs/ONBOARDING.md#12-observing-requests) has every field, and
  [§9](docs/ONBOARDING.md#reading-miq-contention) how to read the report.

The benchmark: one booking application, 64 concurrent clients, the database 5 ms away
([full results](#measured)).

| | requests/s | double bookings |
|---|---:|---:|
| hand-written SQL, no locks | 314 | **11** |
| hand-written SQL, `SELECT … FOR UPDATE` | 322 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 162 | 0 |
| **Mithaq** | **4,863** | **0** |

## Quickstart

```sh
scripts/get-mithaq-check.sh                # the checker, into ~/.local/bin: a prebuilt binary, checksum verified (Linux x86_64)
cargo install --path crates/mithaq-cli     # `miq`, the command line
miq check venue-desk                       # export the example application and check it
```

```text
miq: building venue-desk's export (a first build takes a minute or so)...
exported 7 deeds to …/target/miq/venue-desk/whole.miq (…)
miq: built and exported in … s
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

- **You need Rust 1.82 or later.**
- **Without installing,** `miq` is `cargo run -q -p mithaq-cli --`.
- **The first check compiles the example,** which takes about a minute; after that a check takes
  well under a second.
- **`miq` finds the checker on `PATH` or through `MITHAQ_CHECK`.** If `~/.local/bin` isn't on your
  `PATH`, add it, or install elsewhere with `--dir DIR` and set `MITHAQ_CHECK=DIR/mithaq-check`
  ([docs/CHECKER.md](docs/CHECKER.md)).
- **On macOS or Windows:** the kit is Rust, but the checker is a prebuilt binary for Linux x86_64
  only, so `miq check` needs a Linux machine for now. A Linux container or a CI job is the
  workaround, which we have not tested
  ([docs/CHECKER.md](docs/CHECKER.md#other-platforms)).

**Next:** [ONBOARDING §2](docs/ONBOARDING.md#2-a-first-deed-in-ten-minutes) writes your first deed
in about ten minutes, and [§9](docs/ONBOARDING.md#9-the-command-line-and-reading-a-diagnostic)
covers every command.

## Can `miq check` refuse my code?

Yes, in the three cases below. A race in otherwise correct code isn't one of them:

- **When no narrow protection fits,** Mithaq falls back to a coarser lock, at worst the whole kind
  (every coupon).
- **`miq check` names each deed that holds a whole kind,** so you can narrow it.

| case | example | what you do |
|---|---|---|
| **a shape the alpha doesn't support yet** | a loop of deletes, `for_each(\|r\| world.delete(r))` | the rewrite it prints: `world.delete(selection)`. Every case is in [the known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha) |
| **code that is wrong even for one request** | an optional field used as a key without checking it is there | add the guard: `if let Some(id) = booking.coupon_id { .. }` |
| **a store that can neither lock nor re-check** | none ships; it applies to an adapter you write | give the adapter a lock or a conditional write, or run that command on a store that has one |

A refusal is drawn on your Rust source ([how to read one](docs/ONBOARDING.md#reading-a-refusal-without---raw)):

- the line that read, and the line that decided;
- the race as a timeline (T1, T2, T3);
- the fixes to try, in order.

## What it asks of you

- **Write each state-changing command as a deed:** a plain Rust function with `#[deed]`, using
  Mithaq's verbs (`world.get`, `require`, `ensure`, `insert`, `update`, `delete`) instead of SQL.
  Reads that decide something must go through Mithaq, so it can see them.
- **Declare each table once,** as a `#[kind]` struct. At startup the store adapter checks that the
  real tables, unique indexes and foreign keys match.
- **Declare each other store you write to** with what it promises (for example, a gateway that
  acts once per idempotency key: `#[store(keeper = gateway, once_per_key)]`), and give its adapter
  at startup. The application refuses to start without one, or with one that offers less than the
  declaration.
- **Learn a few idioms.** Some shapes have a better form: a loop of deletes becomes one
  `world.delete(selection)`; an upsert becomes `insert_or_skip` plus `update`.
  [ONBOARDING §7](docs/ONBOARDING.md#7-write-this-not-that) lists them.
- **Port your helpers as they are.** A pure function marked `#[opaque]` (pricing, hashing,
  parsing) is called on the request's real values, and the tracer records only the call and its
  arguments, so you can change its body without changing the design. Its arguments count as read
  and are protected; its result is not reasoned about. It must be pure, because a re-check at
  commit runs in the database, which cannot call Rust: it compares the arguments and trusts that
  equal arguments give an equal result. Anything that varies (a rate, the time) is therefore passed
  in as an argument, where the check sees it.
- **Keep your business tests.** Mithaq proves your commands behave under concurrency the way their
  code says; it doesn't know whether the code says what your business wants.
- **Accept an alpha:** known gaps, two keepers so far (Postgres and SQLite), writes to other
  stores sent from Postgres only, a Linux-only checker.

> **About the proofs:** the checker is proved sound in Lean 4, and its proofs are re-checked by
> Lean's independent kernel checker on every release. During the alpha, the Lean source (kernel,
> proofs, checker) is private; reviewers can get access on request.

## Compared with doing it by hand, and with other tools

[docs/COMPARED.md](docs/COMPARED.md) shows:

- **one command written twice:** hand-written SQL with its locks, and the deed;
- **which tests Mithaq removes,** and which stay;
- **how it sits beside other tools:** TLA+, Stateright, `SERIALIZABLE` and saga orchestrators.

## Common objections

### "`SERIALIZABLE` already makes every transaction safe."

It does, at run time, and at a cost:

- **Every handler needs a retry loop,** because the database aborts one side of each conflict, and
  the aborts grow with contention.
- **Measured on the `cloud` benchmark:** `SERIALIZABLE` served 162 requests/s, retried 13,537
  transactions and failed 165 requests that ran out of retries. Mithaq served 4,863 requests/s and
  failed none ([Measured](#measured)).
- **You learn about a conflict only when it happens in production.** Mithaq tells you at build time
  which command can conflict, and why.
- **It covers one database.** A charge made inside the transaction is not undone when the
  transaction aborts, and a timeout on that charge is left to the handler. Mithaq records the
  charge with the decision and sends it after the commit, asking again under the same key when no
  answer comes ([docs/ONBOARDING.md §11](docs/ONBOARDING.md#11-effects-in-another-store)).

### "My team knows how to write `SELECT … FOR UPDATE`."

Writing the lock is the easy part. Keeping it right is the hard part:

- **Remove one `FOR UPDATE`** and everything still compiles and passes its tests.
- **A new handler that writes the same table without the lock** silently breaks the old one's
  guarantee. Mithaq checks every deed against every other writer, every time one of them changes.
- **Hand-picked locks tend to be coarser than needed.** The benchmark's hand-written version locks a
  room's row to protect that room's bookings, so in `flash-sale` every booking of a room waits for
  every other booking of it, whatever the day. Mithaq locks the bookings of that room on that day,
  and ran 7.5× faster there.

### "A version column handles it."

- **A version column protects a row that already exists.**
- **Many decisions are about rows that don't exist yet:** "no booking for this room on this day".
  No column guards an absence.
- **Mithaq protects what the decision read,** including an empty selection.

### "Our traffic is too low for races."

- **A race needs two requests on the same thing at the same moment,** not a high average load: a
  double click, a client that retries, a promotion going live.
- **In `flash-sale`,** the hand-written version without locks double-booked 9 rooms, let a coupon
  past its cap and overdrew a wallet, in one run.

### "I can't read a Lean proof, so why trust it?"

You don't read the proof; you read the verdict:

- **A pass lists the assumptions about the store it rests on,** such as `ReadsAfterLocks` (the store
  takes a lock before reading what the lock protects).
- **A refusal shows the race** as a timeline on your source line, with the fixes to try.
- **The proof itself is checked by machines** before every release: Lean's kernel, an independent
  re-check by `leanchecker`, and an audit that no proof rests on an extra axiom.

### "The proofs are private, so this is 'trust me'."

During the alpha, partly yes. What you can do:

- **Check that it isn't a rubber stamp.** `miq check --controls` strips the protection Mithaq
  derived from copies of your deeds, which turns them back into the bare SQL handler of
  [The bug](#the-bug), and the checker refuses those copies.
- **Ask to review it.** Reviewers can get the Lean source on request.

### "Proved, but what isn't?"

Said plainly:

- **The tracer, the exporter, the store adapters, the relay and the adapters of other stores are
  tested, not proved.** What an adapter of another store must promise, such as reporting a
  timeout as no answer rather than as a refusal, is listed in
  [docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md#outside-stores-and-the-relay).
- **Every assumption about the store is named** in [docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md).
- **Each adapter backs its assumptions with forced-order tests** that drive two connections into the
  breaking order ([tests/races](tests/races/src/lib.rs)).
- **Whether a deed's rules are the right ones for your business** stays with your tests.

### "Re-checks at commit just move the retries."

- **Under contention, a re-check can fail,** and the request runs again.
- **Measured on one hot promotion (`hot-cap`):** 1,361 retries and none failed for Mithaq, against
  328,129 retries and 4,528 failed for `SERIALIZABLE`.
- **Where one record is the hot spot,** split it with `hooks::Pool`: 4,868 takes/s with 64 retries.

### "It's a framework; we'd be locked in."

Partly true: commands that change data go through Mithaq's verbs, not SQL, so leaving means
rewriting those commands. What limits it:

- **Deeds are plain Rust functions,** with no separate specification to keep.
- **The tables are your own,** checked against the declarations at startup, so any other tool can
  still read them.
- **The kit is MIT.**

### "It refuses correct code."

Sometimes, yes; this is an alpha. But:

- **A refusal is never silent:** it names the rule, the read and the write, and shows the rewrite.
  *Example:* a lock over a time range ("bookings overlapping 10:00–12:00") has no construct yet, so
  you lock the room's day instead, which the checker proves.
- **Every known case is listed** with its workaround in
  [the known gaps](docs/PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha).
- **The opposite error,** passing a command that can race, is the one the proof rules out.

## Measured

- **Where:** everything here was measured in this repository, on one laptop-class machine (Intel
  Core 5 210H, 12 threads, NVMe SSD, Linux, PostgreSQL 18.7). The commands are next to the numbers.
- **How often:** each table is one run. Full method, every mode, repeat runs and the caveats are in
  [bench/README.md](bench/README.md).

**The benchmark:**

- **One application,** a venue desk (wallets, rooms, bookings, coupons), written twice: as
  hand-written SQL transactions, and as Mithaq deeds.
- **The same conditions for both:** same schema, same load, durable Postgres (`fsync` on), 64
  workers, and an SQL audit of the invariants after every run.
- **`retries`** counts transactions that were run again: one Postgres aborted (a serialization
  failure or a deadlock), or for Mithaq a commit-time re-check that found a changed row. A request
  is retried up to 50 times.
- **`failed`** counts requests that ended in a database error or ran out of retries.

### `cloud`: the database is 5 ms away

`bench/run.sh`. An application server in one region and its database in the next; 20 rooms, 4
coupons that every coupon booking writes for the whole run.

| | requests/s | p50 latency | p99 latency | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 314 | 26 ms | 5,581 ms | 18 | 0 | **11** | 0 |
| hand-written SQL, `SELECT … FOR UPDATE` | 322 | 44 ms | 1,930 ms | 11 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 162 | 26 ms | 1,929 ms | 13,537 | 165 | 0 | 0 |
| **Mithaq, planned protection** | **4,863** | **14 ms** | **50 ms** | 2,190 | **0** | **0** | **0** |

What it shows: **fewer round trips, and no lock held across the network.**

- **A hand-written transaction** sends one statement per round trip (nine for a booking with a
  coupon), and holds every row lock it took across the trips that follow. So 64 buyers queue behind
  four coupon rows.
- **Mithaq sends two trips:** one that reads, and one commit statement that locks, re-checks and
  writes. The same lock is held for one statement instead of five round trips.
- **The no-locks version is no faster,** *and* it left 11 rooms double-booked and one wallet
  overdrawn.

### `flash-sale`: a promotion opens

`bench/run.sh --scenario flash-sale`:

- 64 buyers at once, application and database in one data centre (1 ms), and 4 rooms;
- two promo codes that 70% of the bookings bring: a doorbuster of 25 uses and a sale-wide code of
  500;
- half of the requests from 16 buyers whose wallets hold the price of one booking.

| | requests/s | p50 latency | p99 latency | retries | failed | double bookings | coupons past cap |
|---|---:|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 28 | 11 ms | 18,440 ms | 25 | 0 | **9** | **1** |
| hand-written SQL, `SELECT … FOR UPDATE` | 268 | 41 ms | 2,387 ms | 9 | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 482 | 9 ms | 717 ms | 34,931 | 446 | 0 | 0 |
| **Mithaq, planned protection** | **2,016** | **6 ms** | **343 ms** | 1,956 | **0** | **0** | **0** |

What it shows: **narrow locks, and caps that hold under a flood.**

- **The hand-written `FOR UPDATE` version** protects a room's bookings by locking the room's row. With
  four rooms, every booking of a room waits for every other, whatever its day.
- **Mithaq derives the lock from what the decision read:** the bookings of that room on that day. It
  refused 1,970 bookings because their coupon had no use left, and left no coupon past its cap, no
  double booking and no overdraft.
- **The no-locks version** let a coupon past its cap, double-booked 9 rooms and overdrew a wallet.
- **With the derived protection switched off,** the same Mithaq deeds run at the same speed (2,002
  requests/s) and leave 5 double bookings and a coupon past its cap. Here the protection costs
  nothing measurable.

### `hot-cap`: one promotion, every buyer wants it

`bench/run.sh --scenario hot-cap`. "The first 5,000 buyers get it":

- 64 buyers, 1 ms from the database, all take uses of one promotion until it sells out, then race
  for every use that is given back;
- the hand-written version keeps the cap on one row;
- Mithaq runs twice: the same one-record design, and the cap split over 16 parts with `hooks::Pool`
  (one call in the deed).

| | sold out in | takes/s | slowest take | retries | failed | uses past the cap |
|---|---:|---:|---:|---:|---:|---:|
| hand-written SQL, no locks (`READ COMMITTED`) | 29.4 s | 172 | 3.2 s | 0 | 0 | **28** |
| hand-written SQL, `SELECT … FOR UPDATE` | 40.2 s | 125 | 38.9 s | 0 | 0 | 0 |
| hand-written SQL, `SERIALIZABLE` + retry | 59.4 s | 84 | 0.6 s | 328,129 | 4,528 | 0 |
| Mithaq, the same one-record design | 7.7 s | 650 | 0.2 s | 1,361 | 0 | 0 |
| **Mithaq, the cap split over 16 parts** | **1.0 s** | **4,868** | 0.6 s | 64 | **0** | **0** |

What it shows: **a hot counter does not have to be a queue.**

- **One row under `FOR UPDATE`** is held across four round trips per take, hands out 125 uses a
  second, and starves some buyers for 39 s.
- **The same design as a deed** holds the row for one commit statement: 650 a second.
- **Split over 16 parts,** takers spread out: 4,868 a second, 39 times the `FOR UPDATE` version, and
  the most uses ever seen is exactly 5,000. With 64 parts the same deed hands out 12,905 a second.
- **The no-locks version** sold 28 uses beyond the cap.

### Caveats

- **Hand-written code could match these numbers:** a stored procedure per command, or a hand-written
  sharded counter. The point is that nobody had to write or review one.
- **The reference modes vary from run to run,** because their queues do: in a second run of `cloud`,
  `FOR UPDATE` measured 453 requests/s and no-locks 189.
- **Mithaq's numbers varied little:** 4,824 and 1,991 requests/s in second runs of `cloud` and
  `flash-sale`; 5,439 and 5,478 takes/s in two more of `hot-cap`.

### The checker

| | Measured | How |
|---|---|---|
| `mithaq-check` binary | 10.0 MiB, native, no runtime dependency | `ls -l "$(command -v mithaq-check)"` |
| start-up | 3 ms | `mithaq-check --help` |
| the three whole applications (15 deeds of SmallBank, courseware and TPC-C) | 96 ms | `mithaq-check batch < target/classics/whole.miq` |
| the same, every refusal listed (what `miq check` reads its per-deed verdicts from) | 94 ms | `mithaq-check batch --all < target/classics/whole.miq` |
| 39 broken variants (one deed's protection taken away inside its whole application), every refusal listed | 1.1 s | `mithaq-check batch --all < target/classics/controls.miq` |
| the full proof gate: build, independent re-check, axiom audit, 172 checks | 5 min 26 s from a clean build; 94 s when the proof library is unchanged | run on the checker's Lean source (private during the alpha) before every checker release |

(`cargo test -p mithaq-classics` writes the `target/classics` files; the times are medians of 31
runs.)

### The proof

314 Lean modules, 45,993 constants, 6,193 public theorems; no `sorry`, no custom
axiom; every constant rests only on `propext`, `Quot.sound` and `Classical.choice`
(the checker's gate prints this audit before every release).

## Under the hood

```text
your deeds (Rust)  ──trace──▶  design (text, mithaq-ir 1.0)  ──▶  mithaq-check (Lean)  ──▶  ok / REFUSED
        │                                                                 ▲
        └── plan: locks, validations ──▶ the keeper (Postgres, SQLite)    └── proved sound: 6,193 public theorems
```

- **The checker** is one executable Lean function, and the theorems are about that function:
  - **what is proved:** if it answers `ok`, then on every history the store allows, every committed
    decision is the one its deed would make on the state at its commit;
  - **the proof library:** 314 modules of pure Lean 4 (`Init` and `Std`), with no `sorry` and no
    axiom beyond Lean's three standard ones (`propext`, `Quot.sound`, `Classical.choice`);
  - **the gate:** an independent re-check by `leanchecker` and an axiom audit.
- **The text IR** is generated from one grammar, [spec/mithaq-ir-1.0.ebnf](spec/mithaq-ir-1.0.ebnf),
  for both languages.
- **The kit** traces deeds, derives the protection, exports the design and runs it on a **keeper**:
  Mithaq's word for a store adapter, the crate that takes the commits of one store.
  - **No store is built in:** the planner, the exporter and the checker name no store. Each keeper
    declares what it offers, and the plan is drawn only from that offer.
  - **Two keepers ship:** `mithaq-pg` (Postgres, row and advisory locks, built for concurrency) and
    `mithaq-sqlite` (SQLite, embedded, one writer at a time), beside the in-memory runner for tests.
  - **Writes to other stores** go through `mithaq_outbox`, written in the deciding commit, and the
    relay of `mithaq-pg`, which claims each row, sends it through the store's adapter
    (`mithaq-objects` for object stores, your own for a gateway) and runs the ending deeds. The
    checker sees each write and its endings in the design.

More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Design: a small trusted checker, an untrusted planner

Mithaq splits the work in two:

- **The planner is untrusted.** It searches for the cheapest protection a deed needs: no lock, a
  re-check at commit, or a lock as narrow and short as possible. It is free to be clever, and a bug
  in it can cost performance but not safety.
- **The checker is trusted.** `mithaq-check` is a single function, proved sound in Lean, that
  accepts or refuses the planner's design. Whatever the planner proposes, an unsafe design is
  refused, never passed.

The same split is common wherever a fast component must be trusted:

| System | Untrusted, fast part | Small trusted part |
|---|---|---|
| Java virtual machine | the compiler that produced the bytecode | the bytecode verifier, run on every class loaded |
| CompCert (verified C compiler) | its heuristic register allocator | a verified validator that checks each allocation |
| SAT solvers (SAT Competition) | the solver | a proof checker (e.g. `cake_lpr`, itself verified) that checks each "unsatisfiable" answer |
| Amazon Cedar (authorization) | the production Rust implementation | a Lean model with proofs; the Rust code is checked against it by differential testing |
| Lean, Coq, AI theorem provers | tactics, automation, AI-written proofs | a small kernel that re-checks every proof |
| Mithaq | the planner | `mithaq-check` |

What this buys: the proof is done once, for the checker, never per project. Checking takes
milliseconds, and a refusal names the read or write it could not protect.

What it does not cover: the checker judges the design Mithaq exports from your code. The tracer
and exporter that produce that design, and the runtime that carries it out, are tested, not
proved. [docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md) lists what they must uphold.

### Toward profile-guided protection (0.3)

The planner may choose any protection; the checker accepts only safe ones. So the planner can use
what production measured, with no risk to correctness. For example:

| Measured | Plan without a profile | Plan chosen from the profile |
|---|---|---|
| `place_order` 10,000/s reads `Product.price` and copies it into the order; `update_price` 1/hour writes it | `place_order` takes a shared lock on each product, so a price update waits behind the queue of orders, and new orders queue behind it | `place_order` takes no lock and the price is re-checked at commit, which almost never fails because the price rarely changes; only the rare `update_price` takes the lock |
| `use_coupon` waits 41 ms at peak on one coupon's row | one record per coupon | the cap split over parts (`hooks::Pool`) |

Both plans in each row are safe: the checker accepts either, and the profile only decides which is
cheaper for your traffic. Each new plan is chosen offline from a recorded profile and proved by
the checker before it ships; a bad profile can cost speed, never correctness. The numbers above are
an example. The plan is
[docs/ROADMAP-0.3.md, Pillar 7](docs/ROADMAP-0.3.md#pillar-7-observability-and-verified-concurrency-pgo).

## Repository map

| Path | What is there |
|---|---|
| [`spec/`](spec) | the grammar of the text IR |
| the checker `mithaq-check` | a prebuilt binary ([docs/CHECKER.md](docs/CHECKER.md)); its Lean source (the proof library `Mithaq`, the checker, its gate) is private during the alpha |
| [`crates/`](crates) | `mithaq` (authoring), `mithaq-macros`, `mithaq-ir`, `mithaq-planner`, `mithaq-runtime`, `mithaq-pg` and `mithaq-sqlite` (the keepers), `mithaq-objects` (the adapter of an object store), `mithaq-cli` (the command line `miq`, with the conformance runner `miq test`) |
| [`tests/`](tests) | `bench`: SmallBank, courseware and TPC-C as deeds; `features`: one case per checker feature; `races`: forced-order race tests |
| [`bench/`](bench) | the venue desk and a hot promotion as hand-written SQL, their Mithaq deeds, and the load generator |
| [`docs/`](docs) | the documents below |

Each of these folders has its own `README.md` with its layout and notes, down to each part of the
crate.

## Documentation

- [docs/ONBOARDING.md](docs/ONBOARDING.md): start here. The mental model, the lock ladder, the
  lock-free playbook, the idioms and pitfalls, the command line, how to propose a store adapter,
  and writes to other stores.
- [docs/PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md): port an application, clear a
  refusal, report a gap, with recipes for writes to other stores (a charge, a deadline, an upload,
  an adapter of your own). Written for coding agents and people alike.
- [docs/DESIGNING-FOR-MITHAQ.md](docs/DESIGNING-FOR-MITHAQ.md): after a port passes, redesign it
  one deed at a time for lighter protection without changing what it does: which changes need no
  one's approval, twin tests that show nothing else changed, and a catalogue of redesigns with the
  protection each one saves.
- [docs/ROADMAP-0.3.md](docs/ROADMAP-0.3.md): why 0.2 refuses some correct shapes, every current
  limit with its workaround, and the plan for 0.3.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): the parts, what is proved and what is only tested.
- [docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md): every named assumption a pass can rest on.
- [docs/MITHAQ-IR.md](docs/MITHAQ-IR.md): the text format and the checker's commands.
- [docs/TESTING.md](docs/TESTING.md): which test guards what; how to add a case.
- [docs/GLOSSARY.md](docs/GLOSSARY.md): every term, with an example.
- [docs/CHECKER.md](docs/CHECKER.md): install the checker, how `miq` finds it, other platforms.
- [docs/COMPARED.md](docs/COMPARED.md): the same command by hand and as a deed, the tests that go,
  and other tools.
- [CHANGELOG.md](CHANGELOG.md) and [CONTRIBUTING.md](CONTRIBUTING.md): what changed, and how to
  report a problem or an idea.
- [AGENTS.md](AGENTS.md): for coding agents and maintainers, the gates to run for each kind of change.

## Building and checking everything

`cargo test --workspace` and `miq test` are the two gates; both need the checker.
[docs/TESTING.md](docs/TESTING.md#the-two-gates) has every command and what each needs.

## License

Mithaq is licensed in two parts ([LICENSE](LICENSE)):

| part | license | in short |
|---|---|---|
| the kernel and checker `mithaq-check` (its source is not in this repository; the binary ships with its license) | Business Source License 1.1 | run it to check your own applications, in CI and in production. Not allowed: offering it as a hosted or commercial verification service, or in a competing product. Each version becomes Apache 2.0 four years after its first public release |
| everything else: the Rust crates, the IR specification, docs, benchmarks, tests | [MIT](LICENSE-MIT) | use it however you like |

Everything here except the checker's Lean source is under the MIT License ([LICENSE-MIT](LICENSE-MIT)).
