# The venue desk benchmark

One small application, written twice, under the same load:

- [`ref-sql/`](ref-sql/src/lib.rs): the traditional way. One hand-written SQL transaction per
  command, in three modes: `ref-naive` (`READ COMMITTED`, check then act, no locks),
  `ref-for-update` (`READ COMMITTED` with a hand-placed `SELECT … FOR UPDATE` on every row a
  decision depends on) and `ref-serializable` (`SERIALIZABLE`, the caller retries).
- [`mithaq-app/`](mithaq-app/src/lib.rs): the same seven commands as Mithaq deeds, with no lock
  written anywhere. It runs under `mithaq-planned` (the protection `mithaq-check` proved), and
  under three baselines the adapter offers for comparison: `mithaq-locking` (row locks on
  everything read), `mithaq-serializable` and `mithaq-unprotected`.

The port was not written by the authors of Mithaq: see [the dogfood note](#who-wrote-the-port).

A third scenario, [`hot-cap`](#hot-cap-one-promotion-64-buyers-1-ms-to-the-database), is a second,
smaller application: one promotion of a fixed number of uses that every buyer wants.

- **The reference** ([`ref-sql/src/promo.rs`](ref-sql/src/promo.rs)) keeps it on one row.
- **The deeds** ([`mithaq-app/src/promo.rs`](mithaq-app/src/promo.rs)) keep it on one record, and
  again split over the parts of a `hooks::Pool`.

## Reproduce

```sh
bench/run.sh                           # scenario cloud: the database is 5 ms away
bench/run.sh --scenario flash-sale     # scenario flash-sale: a rush on four rooms and two promo codes
bench/run.sh --scenario hot-cap        # scenario hot-cap: 64 buyers on one promotion of 5,000 uses
```

`run.sh` needs PostgreSQL's `initdb`, `pg_ctl` and `psql` on `PATH`. What it does:

1. creates a private cluster under `target/bench-pgdata` with Postgres's durable defaults
   (`fsync = on`, synchronous commit);
2. runs one unmeasured priming pass;
3. runs each mode for 10 s after a 2 s warm-up on a fresh database;
4. deletes the cluster.

With `DATABASE_URL` set it uses that server instead and **drops the venue desk's tables there
first**.

Other flags:

- `--workers`, `--rtt-us` (both change a scenario's own value);
- `--seconds`, `--warmup`, `--modes a,b`, `--port`;
- for `hot-cap` also `--cap` and `--parts` (it runs until the promotion sells out, so `--seconds`
  and `--warmup` do not apply).

## The application and what is audited

Five tables with primary keys only ([`ref-sql/schema.sql`](ref-sql/schema.sql)): there is no unique
index on `(room_id, day)`, no `CHECK` and no foreign key, so what keeps the invariants is the
application's concurrency control, which is the thing compared. Four invariants are audited by SQL
after every run of every mode:

| | Invariant | A violation is |
|---|---|---|
| I1 | no two bookings share a room and a day | a double booking |
| I2 | a coupon's `used` is at most its `cap`, and equals the bookings that hold it | a discount beyond the cap |
| I3 | no wallet balance is negative | an overdraft |
| I4 | wallets plus payments equal everything ever paid in | money lost or created |

Each worker is a thread with its own connection, sending one request at a time. A request counts
once it has an answer or a business refusal ("taken", "coupon spent"). A transaction Postgres
aborts (serialization failure, deadlock) is retried, up to 50 times; `failed` counts requests that
ended in a database error or ran out of retries.

`--rtt-us` is the network between the application and its database: both applications wait that
long before every round trip.

| | Round trips |
|---|---|
| a hand-written transaction | one per statement: nine for a booking that brings a coupon (`BEGIN`, four reads, three writes, `COMMIT`), three for a top-up |
| `mithaq-planned` | two for every command: one that reads, and one commit statement that takes the derived locks, re-checks what the decision depended on, and writes |

## The two venue desk scenarios

Both are meant to be what a real deployment meets, and both keep the load contended for the whole
run. (The third scenario, `hot-cap`, has its own section below.) (An earlier table measured 16 workers on the same host as the database with four coupons of 25
uses. The coupons were spent in the first 0.05 s of the warm-up, after which no request waited on
another and every mode sat at the disk's flush rate. It showed nothing and was removed.)

| | `cloud` (the default) | `flash-sale` |
|---|---|---|
| the picture | an application server in one region, its database in the next | a promotion opens: every buyer arrives at once, application and database in one data centre |
| round trip to the database | 5 ms | 1 ms |
| workers | 64 | 64 |
| rooms | 20 | 4 |
| popular days (half of the bookings ask for one) | 4, so 80 popular room/day slots | 7, so 28 popular slots |
| coupons | 4 of 50,000 uses each: never spent, so every coupon booking writes one of four rows, all run | 2: a doorbuster of 25 uses and a sale-wide code of 500 |
| bookings that bring a coupon | 40% | 70% |
| requests from users whose wallet holds one booking's price | 25%, from 8 users | 50%, from 16 users |
| mix | 55% `book_room`, 20% `cancel_booking`, 15% `top_up_wallet`, 10% `room_schedule` | 55% `book_room`, 20% `cancel_booking`, 20% `top_up_wallet`, 5% `room_schedule` |
| what it shows | what a round trip costs, and what holding a row lock across round trips costs | how wide each lock is, how long a hot row is held, and whether the caps hold under a flood |

A cancellation cancels one of the worker's own earlier bookings (it books instead where the worker
has none yet).

- **In `flash-sale`** that is what keeps the caps under test for ten seconds: the doorbuster is
  spent at once, each cancellation of a booking that holds it frees one use, and every buyer who
  asks races for that use.
- **The column `coupon spent`** counts the bookings refused because the coupon had no use left:
  where it is above zero, the cap was reached and decided requests.

## Results

Measured on one laptop-class machine (Intel Core 5 210H, 12 threads, NVMe SSD, Linux) with
PostgreSQL 18.7, using the commands above. The tables are one run each, printed by the driver;
"another run" quotes a second run of the same command, to show what varies.

### `cloud`: 5 ms to the database, 64 workers

```sh
bench/run.sh
```

| mode | req/s | p50 ms | p99 ms | booked | coupon spent | retries | failed | I1 | I2 | I3 | I4 broken |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| ref-naive | 314 | 25.91 | 5,581 | 984 | 0 | 18 | 0 | **11** | 0 | **1** | no |
| ref-for-update | 322 | 44.35 | 1,930 | 978 | 0 | 11 | 0 | 0 | 0 | 0 | no |
| ref-serializable | 162 | 25.77 | 1,929 | 468 | 0 | 13,537 | 165 | 0 | 0 | 0 | no |
| **mithaq-planned** | **4,863** | 14.15 | 49.98 | 13,675 | 0 | 2,190 | 0 | 0 | 0 | 0 | no |
| mithaq-locking | 34 | 35.69 | 87,060 | 130 | 0 | 567 | 1 | 0 | 0 | 0 | no |
| mithaq-serializable | 158 | 48.41 | 4,801 | 529 | 0 | 3,102 | 0 | 0 | 0 | 0 | no |
| mithaq-unprotected | 3,971 | 14.59 | 27.09 | 11,180 | 0 | 0 | 102 | **6** | 0 | 0 | no |

Reading it:

- **Fewer round trips.** `mithaq-planned` answers in 14 ms at the median: two round trips of 5 ms
  and the commit's disk flush. The hand-written transactions make one trip per statement, and
  their medians are 26 to 44 ms (nine trips are 45 ms).
- **No lock is held across the network.** A hand-written transaction takes a row lock in one
  statement and keeps it through every round trip that follows, 5 ms each. Here is one coupon row
  under `ref-for-update`:
  - T1: buyer A sends `SELECT … FROM coupons WHERE id = 3 FOR UPDATE` and holds the row;
  - T2: buyer B sends the same statement and waits;
  - T3: A sends its wallet read, its `UPDATE coupons`, its `UPDATE wallets`, its `INSERT` and its
    `COMMIT`: five more round trips, 25 ms, with the row held;
  - T4: B gets the row, at least 25 ms after it asked, and C is already waiting behind it.

  With four coupon rows and 64 buyers the queues decide everything: 322 requests/s and a p99 of
  1.9 s. `mithaq-planned` takes the same lock inside its one commit statement, so the row is held
  for one statement, not for five round trips: 4,863 requests/s, a p99 of 50 ms, and no violation.
  Its 2,190 retries are commit-time re-checks that found a changed row and decided again; no
  request ran out of them.
- `ref-naive` is no faster *and* wrong: 11 rooms double-booked and one wallet overdrawn. Its
  unlocked `UPDATE`s still take row locks and still queue, and its deadlocks wait for Postgres's
  detector.
- `ref-serializable` stays correct by aborting: 13,537 retries for 1,620 answers, and 165 requests
  gave up after 50 attempts.
- `mithaq-unprotected` is the control for the audit: the same deeds with the derived protection
  switched off leave 6 double bookings, and 102 requests end in a fault on the broken data.
- The coupons are never spent here (`coupon spent` is 0), so this scenario does not test the cap.
  The next one does.
- Another run: `mithaq-planned` 4,824 requests/s (p99 51.32 ms); `ref-for-update` 453 (p99
  1,493 ms); `ref-naive` 189 with 6 double bookings and two wallets overdrawn. The reference modes
  vary from run to run, because their queues do; `mithaq-planned` varied by under 1%.

### `flash-sale`: 1 ms to the database, 64 buyers, 4 rooms, 2 promo codes

```sh
bench/run.sh --scenario flash-sale
```

| mode | req/s | p50 ms | p99 ms | booked | coupon spent | retries | failed | I1 | I2 | I3 | I4 broken |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| ref-naive | 28 | 10.78 | 18,440 | 68 | 24 | 25 | 0 | **9** | **1** | **1** | no |
| ref-for-update | 268 | 40.86 | 2,387 | 628 | 256 | 9 | 0 | 0 | 0 | 0 | no |
| ref-serializable | 482 | 8.98 | 717 | 871 | 513 | 34,931 | 446 | 0 | 0 | 0 | no |
| **mithaq-planned** | **2,016** | 6.43 | 343 | 4,126 | 1,970 | 1,956 | 0 | 0 | 0 | 0 | no |
| mithaq-locking | 10 | 2,995 | 5,007 | 44 | 0 | 4 | 0 | 0 | 0 | 0 | no |
| mithaq-serializable | 374 | 17.85 | 2,205 | 870 | 349 | 2,811 | 0 | 0 | 0 | 0 | no |
| mithaq-unprotected | 2,002 | 6.66 | 307 | 4,115 | 1,925 | 0 | 73 | **5** | **1** | 0 | no |

Reading it:

- **Narrow locks.** The hand-written `FOR UPDATE` version protects a room's bookings by locking the
  room's row, the lock a reviewer can see is enough. With four rooms, every booking of a room
  waits for every other, whatever its day, across the transaction's round trips: 268 requests/s
  and a p99 of 2.4 s, with the network at 1 ms. Mithaq derives the lock from what the decision
  read, the bookings of that room *on that day*, so two bookings of one room on different days do
  not meet: 2,016 requests/s.
- **The caps held under the flood.** `mithaq-planned` refused 1,970 bookings because their coupon
  had no use left, and after ten seconds no coupon is past its cap, no room is double-booked and
  no wallet is overdrawn. `ref-naive` let one coupon past its cap, double-booked 9 rooms and
  overdrew one wallet.
- **Protection costs nothing measurable here.** `mithaq-planned` runs at the speed of
  `mithaq-unprotected` (2,016 against 2,002 requests/s), which left 5 double bookings and a coupon
  past its cap. Both have a p99 of about 0.3 s, so the derived locks are not what bounds them. The
  likely bound, which was not profiled: a row that most bookings write (a promo code's `used`, a
  hot wallet) is held by Postgres until its writer's commit is flushed to disk, so its writers
  pass one flush at a time, with or without Mithaq.
- `ref-serializable` aborts its way through: 34,931 retries for 4,820 answers, and 446 requests
  gave up.
- `ref-naive` is the slowest of all (28 requests/s, a p99 of 18 s). 25 of its transactions
  deadlocked (its `retries`: `READ COMMITTED` aborts for nothing else), and a deadlock stands until
  Postgres's detector looks, 1 s by default, with the requests behind it waiting.
- Another run: `mithaq-planned` 1,991 requests/s (p99 312 ms, no violation); `ref-for-update`
  296; `ref-serializable` 452 with 445 requests failed; `ref-naive` 52 with 8 double bookings;
  `mithaq-unprotected` 1,980 with 5 double bookings and one coupon off.

### `hot-cap`: one promotion, 64 buyers, 1 ms to the database

```sh
bench/run.sh --scenario hot-cap
```

"The first 5,000 buyers get it": one promotion with a cap, and 64 buyers who all want a use. This
is the hot counter row of every flash promotion. A run has two parts:

1. **Until it sells out**, every request takes a use. The table reports the time to sell out, as
   takes per second, and how long a take took.
2. **At the cap**, for 3 s more, one request in 8 gives one of the buyer's uses back and the
   others ask for a use, so every freed use is raced for by many.

The audit counts the uses every 20 ms throughout and at the end: **P1** is the most uses seen
beyond the cap, **P2** counts counters that disagree with the uses there are.

Three designs are compared:

- **The reference** keeps `cap` and `used` on one row and redeems with `SELECT`, check, `UPDATE`,
  `INSERT`, in its three modes.
- **`mithaq-planned`** is the same design as a deed: one record, three lines, no lock written.
- **`mithaq-pool`** is the cap split over 16 part records with `hooks::Pool`: a take increments
  one part that has room, and the store picks one no other buyer is using
  (`FOR UPDATE SKIP LOCKED`).

Both deed catalogs pass `mithaq-check` ([`mithaq-app/tests/promo.rs`](mithaq-app/tests/promo.rs)).

| mode | sold out in | takes/s | take p50 ms | take p99 ms | slowest take ms | at the cap: req/s | retries | failed | most uses seen | P1 past the cap | P2 counter off |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| ref-naive | 29.42 s | 172 | 263.80 | 1,711 | 3,187 | 950 | 0 | 0 | 5,028 | **28** | 0 |
| ref-for-update | 40.15 s | 125 | 24.36 | 576 | 38,944 | 428 | 0 | 0 | 5,000 | 0 | 0 |
| ref-serializable | 59.38 s | 84 | 187.10 | 597 | 614 | 898 | 328,129 | 4,528 | 5,000 | 0 | 0 |
| mithaq-planned | 7.69 s | 650 | 96.20 | 143 | 173 | 1,376 | 1,361 | 0 | 5,000 | 0 | 0 |
| **mithaq-pool** | **1.03 s** | **4,868** | 4.29 | 204 | 595 | 1,286 | 64 | 0 | 5,000 | 0 | 0 |
| mithaq-unprotected | 7.58 s | 667 | 96.08 | 103 | 115 | 2,971 | 0 | 0 | 5,062 | **62** | 0 |

Reading it:

- **One row is a queue, however it is locked.** Every take writes the same row, and Postgres holds
  a written row until its writer commits. What differs is how long each design holds it.
  `ref-for-update` holds it across four round trips (`SELECT … FOR UPDATE`, `UPDATE`, `INSERT`,
  `COMMIT`): 125 takes a second. `mithaq-planned` takes the lock, re-checks and writes in its one
  commit statement: 650 a second from the same three lines of design, 5 times the hand-written
  lock.
- **The queue is not fair.** Under `ref-for-update` the median take is 24 ms and the slowest
  waited 38.9 s: the row's waiters are not served in order, and some buyers lose again and again.
  Under `mithaq-planned` the median is 96 ms (64 buyers taking turns) and the
  slowest take 173 ms.
- **Split the counter and the queue goes away.** `mithaq-pool` keeps the same cap as 16 part
  records. A take increments one part that has room and that nobody else is writing, so 16 takes
  proceed at once: 4,868 takes a second and a median take of 4.3 ms, which is two round trips and
  a disk flush. That is 39 times `ref-for-update` and 7 times the one-record deed. Its slowest
  take was 0.6 s; where in the run was not profiled.
- **The cap is exact in both deeds.** The most uses the sampler ever saw is 5,000 for
  `mithaq-planned` and for `mithaq-pool`, through three seconds of refunds and re-takes at the
  cap. `ref-naive` reached 5,028: 28 buyers were given a use that did not exist.
  `mithaq-unprotected`, the control, reached 5,062, which shows the audit can fail.
- `ref-serializable` is correct and nearly useless here: every take conflicts with every other.
  328,129 transactions were aborted and run again for 5,000 takes, and 4,528 requests gave up
  after 50 attempts.
- **At the cap** the request mix is mostly refusals. `ref-for-update` still locks the row to
  refuse (428 requests/s); `mithaq-planned` answers 1,376. `mithaq-pool` is not faster there
  (1,286 in this run, 213 and 838 in two others): a take that finds no free part waits for a busy
  one before it refuses. The pool pays off while there is room, not at the cap.
- **More parts, more takers at once.** The same run with `--parts 4`: 1,387 takes a second; with
  `--parts 64`: 12,905, and a p99 take of 10 ms. A promotion of 50,000 uses (`--cap 50000`) sold
  out in 9.07 s with the pool (5,512 a second, sustained) and in 76.4 s on one record (654).
- Two more runs of `mithaq-pool`: 5,439 and 5,478 takes a second. The other modes moved by under 3%
  across three runs (`ref-for-update` 124 to 125, `mithaq-planned` 650 to 666).

### `mithaq-locking` and `mithaq-serializable`

These are baselines the adapter offers so that the planned protection can be compared with
something on the same runtime.

- **What `mithaq-locking` does:** it locks every row a request reads, in the order read; requests
  then wait on each other's row locks until the adapter's 2 s lock timeout ends the wait and the
  request starts again (34 and 19 requests/s).
- **What is not known:** the cause was not investigated further for this release; the port's
  report traces one pair of commands that take a coupon and a wallet in opposite orders.
- **Why it is kept:** as the baseline that shows why the planner derives narrow locks instead of
  locking everything read.

### What these numbers do not say

- A hand-written stored procedure per command would also need one round trip and would hold its
  locks as briefly. Mithaq's claim is not that such code cannot be written; it is that the kit
  writes it for you from the handler, and the checker proves the result.
- The reference's `FOR UPDATE` placement is one reasonable reviewer's choice (it locks the room row
  to protect the room's bookings). A narrower hand-made scheme, for example an advisory lock on
  `(room, day)`, would do better in `flash-sale` and is exactly the kind of lock nobody can check
  by reading.
- In `hot-cap`, a hand-written sharded counter with `FOR UPDATE SKIP LOCKED` would match
  `mithaq-pool`. It is more SQL to write and to review, with a cap that holds only if every
  writer of the parts gets it right; the pool is one call, and the checker proves the cap against
  every other deed.
- With application and database on one host and no contention, a request's time is the commit's
  disk flush and every mode, sound or not, is within about 30% of the others. Neither scenario
  measures that case, because it says nothing about concurrency control.
- The round trip is simulated: a wait before each trip, not a real network with loss and jitter.
- This is one application and one machine. The classical benchmarks under `tests/bench` (SmallBank,
  a courseware application, TPC-C) are checked as designs but not load-tested here.

## Who wrote the port

`mithaq-app/` was written by a coding agent (Claude Sonnet 5.5).

- **What it was given:** only `ref-sql/`, the guide
  [docs/PORTING-AND-GAP-REPORT.md](../docs/PORTING-AND-GAP-REPORT.md), the rustdoc of the kit and
  the checker binary.
- **What it was told:** not to read the planner, the runtime, the adapter or the proofs.
- **Its unedited report** is [mithaq-app/FRICTION.md](mithaq-app/FRICTION.md):
  - seven of seven commands ported, one of them with a changed shape;
  - fifteen places where the guide or the tools got in its way;
  - one gap filed with a reproduction
    ([mithaq-app/gaps/gap-nullable-dependent-lock](mithaq-app/gaps/gap-nullable-dependent-lock/REPORT.md)).
- **Afterwards** the guide and the tools were fixed for each point; the report keeps the names the
  tools had when it was written.

The deeds of the `hot-cap` scenario (`mithaq-app/src/promo.rs`) were added afterwards, modelled on
the kit's own pool test, and are not part of that experiment.
