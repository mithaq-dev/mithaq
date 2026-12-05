# Friction report: porting the venue desk to Mithaq

Written for the maintainers of `docs/PORTING-AND-GAP-REPORT.md`. Everything here was read from the
guide, the rustdoc, the source and doc comments of `crates/mithaq`, `crates/mithaq-macros`,
`tests/conf`, and the checker's output. Nothing under `crates/mithaq-{planner,runtime,pg}/src`,
`lean/Mithaq`, `lean/MithaqCli`, `tests/bench` or other `docs/` was read. Where I needed more than the
rustdoc gave, I say so below (items G3, G4, G10, G11, G12).

Helper scripts I wrote: `cycle.sh` (export, then check: one cycle) and `show.sh N` (item G2).

## Outcome

| command | result |
|---|---|
| `open_wallet` | ported (1 cycle) |
| `top_up_wallet` | ported (1 cycle) |
| `book_room` | ported (2 cycles; one more fix after the first export, item G4) |
| `cancel_booking` | ported, after 11 further cycles. No fallback rung was needed in the end; rung 1 (a coarser lock) was tried and refused (item G7). The restructure that passed is on the other deed, `set_coupon_cap`: see below |
| `set_coupon_cap` | **ported with a changed shape**: the reference's `if cap < used { BelowUsed }` is no longer a condition read in `decide`; it is the declared constraint `UsedWithinCap` (`impl ConstraintDef`, `#[enforces(UsedWithinCap)]` on `BelowUsed`), refused where the write lands. The behaviour test and the cap-vs-booking race show the same answers. What the port loses: the code is decided at the landing, and a constraint has one `REFUSES` code, so any future deed that breaks `used <= cap` also answers `BelowUsed` |
| `set_room_open` | ported (1 cycle) |
| `room_schedule` | ported (1 cycle) |

Blocked: none. One gap filed, which the restructure above walks around:
`gaps/gap-nullable-dependent-lock/` (the exporter/checker cannot lock through a nullable reference field).

Nothing was left out: every read, write, condition and refusal code of the reference is in a deed or in
the declared constraint. `cancel_booking`'s coupon write is blind, as the reference's
`UPDATE coupons SET used = used - 1` is (it takes no lock; item G5).

Final check, verbatim (`cargo run -q -p mithaq-conf -- check target/venue-desk`):

```
ok       open_wallet
ok       top_up_wallet
ok       book_room
ok       cancel_booking
ok       set_coupon_cap
ok       set_room_open
ok       room_schedule
ok       whole
8 ok, 0 refused
```

Also: `cargo run -q -p mithaq-conf -- run venue-desk` prints
`venue-desk: ok (15 designs pass, 8 breaks refused or recorded, all as expected)` against the
`expect.json` I blessed (item G11).

Tests (`cargo test -p venue-desk`, no warnings):

- `tests/behaviour.rs`: 1 passed (the reference's scenario, same seed, same 24 answers and refusals, same
  final balance/coupon use and four invariants), `Strategy::Planned`.
- `tests/races.rs`: 1 passed (5 races, 4 workers on 4 threads and connections, 12 rounds each, a
  barrier releases them together; the four invariants run after each race):
  (a) 4 users book room 10 on one day: exactly 1 `Ok(40)`, 3 `Taken` per round (I1);
  (b) 4 users take a cap-1 coupon: at most 1 `Ok(25)`, the others `CouponSpent` or `Taken` (I2);
  (c) 2 bookings and 2 `set_coupon_cap(.., 0)` on one coupon (I2);
  (d) 4 workers cancel one booking: 1 refund, 3 `NoBooking` (I4);
  (e) 2 cancels and 2 bookings with the same wallet and coupon (the lock-order case, see "Legacy races").
- Control, to show the races can fail (`VENUE_STRATEGY=unprotected VENUE_RACE=<name> cargo test ..`):
  (a) fails (`left: (4, 0) right: (1, 3)`: all four booked), (b) fails, (c) fails
  (`I2 coupon uses within cap and counted`: left 1, right 0). (d) and (e) do **not** fail under
  `Unprotected`, so they prove "no fault, invariants hold" but do not discriminate.
  `VENUE_STRATEGY=serializable` passes all five. `VENUE_STRATEGY=locking` passes all, but race (e)
  takes 7.3 s instead of 0.5 s (consistent with deadlock waits; I did not look further).

## Timeline

Cycle = one `export` plus one `mithaq-conf check`.

| # | change | result |
|---|---|---|
| 1 | first draft, all seven deeds; optional coupon read with `self.coupon.unwrap_or(0)` | `each`: 7 ok. `whole`: `LockingDiscipline / writerNotLocked [detail "4"] at {"idx":2,"tag":"deed"} {"detail":"4.0","name":"dependentLock","tag":"other"}` and the same at `{"idx":3,..}` (book_room and cancel_booking write coupon `used`; `set_coupon_cap` locks and reads it) |
| 2 | `if let Some(id) = self.coupon.get()`, `#[reference(to = Coupon)]`, `Coupon::at(c)` with the reference accessor | compile error E0277 (item G3) |
| 3 | cancel_booking: `world.expect(Coupon::by_key(&id), ..)` then write | whole: `writerNotLocked [4] dependentLock 4.0` at deed 3 only (book_room is fixed by the `if let`) |
| 4 | `world.lock(Coupon::by_key(&id))`, then blind write | `cancel_booking`: `WellFormedness / unguardedRead [detail "read 0 field 5"]` at `{"idx":0,"tag":"deed"} {"idx":0,"tag":"precondition"}` and at `{"detail":"0","name":"dependent","tag":"other"}` |
| 5 | `if let Some(c) = world.read(Coupon::by_key(&id))` | same two `unguardedRead` |
| 6 | the read inside `world.precondition(P::Coupon, ..)` | same two |
| 7 | the read inside a precondition that refuses (`.ok_or(NoCoupon)?`) | same, precondition idx 1 |
| 8 | `world.lock(Coupon::whole())` (last resort) | `each`: 8 ok. `whole`: `writerNotLocked [4] dependentLock 4.0` |
| 9 | `world.lock(Coupon::whole().exclusive())` | same |
| 10 | `Coupon::by_key(b.coupon_id().unwrap_or(0))` under the `if` | same two `unguardedRead` |
| 11 | `UsedWithinCap` constraint; `set_coupon_cap` no longer reads `used` | `set_coupon_cap` ok; cancel_booking's read form still `unguardedRead` |
| 12 | cancel_booking back to the blind keyed write `Coupon::at(&id).set_with(..)` | `8 ok, 0 refused` |
| 13 | `Wallet`: `ids = derived` instead of `caller_supplied` (item G13) | `8 ok, 0 refused` |

Cycles per command: open_wallet 1, top_up_wallet 1, book_room 1 (+1 fix), cancel_booking 12 (cycles 1
to 12 above, inside the budget), set_coupon_cap 1 (+2 for the restructure), set_room_open 1,
room_schedule 1.

## Where the guide was wrong or missing

**G1. Setup dependencies.** Trying: step 1. The guide's `Cargo.toml` lists `mithaq`, `mithaq-pg`,
`mithaq-conf`; its `lib.rs` has `pub fn deployment() -> mithaq_planner::Deployment`. It does not list
`mithaq-planner`. I added it before building because the signature names the crate (I did not see the
error). Also missing: `tokio` and `tokio-postgres` for the tests, and (for a crate under `bench/`) that
`mithaq-conf`'s path is relative. Add: `mithaq-planner = { workspace = true }   # the type of deployment()`
and, under `[dev-dependencies]`, `tokio`, `tokio-postgres`.

**G2. `mithaq-check text-ir --deed 0 < target/my-app/whole.mithaq` does not work.** The guide
(step 4) says it prints "deed 0 with every shared definition written out". Actual:
`mithaq-check text-ir: --deed requires a single design or envelope`. The export files are batches
(`item "whole" design { .. } offers [ .. ]`). Cutting the `item "whole"` prefix alone gives
`mithaq-check text-ir: input does not parse: mithaq-ir 292:3: in a file: expected a definition (`%name: Type = value`), `item`, `envelope` or `design`, got `offers``.
I only got the text by also cutting the `offers [..]` tail (`show.sh`). Found out by running it.
Suggested: make `--deed N` accept a one-item batch (or add `--item whole`), and until then print in
step 4: "`text-ir --deed N` needs a single design; for an exported batch use `--item <id>`".
Seeing the design text was the only way I could understand any refusal below.

**G3. A reference to an `Int`-keyed kind.** Trying: step 5, readNotLocked idiom 4 and
referenceNotStable ("declare `#[reference(to = ..)]`"). The guide only shows `Key<K>` fields. For an
`Option<Int>` field (`bookings.coupon_id`, coupons keyed by an `int8`) `#[reference(to = Coupon)]`
compiles and generates `booking.coupon() -> Option<Key<Coupon, Present>>`, which cannot be used:

```
error[E0277]: `mithaq::Key<Coupon>` is not a key of `Coupon`
   --> src/lib.rs:225:36
225 |             world.write(Coupon::at(c).set_with(Coupon::used, |u| u - 1));
    |                         ---------- ^ expected `Key<Coupon>`, `Key<Coupon, Present>`, or a `Coupon` record
    = note: pass `&self.key` or `record.key()`
```

The message lists `Key<Coupon, Present>` as acceptable, but `IntoKey<Coupon>` is implemented for it only
when the kind's own key is a `Key<Coupon>` (found in `world/kinds.rs`). Add to step 2: "A reference
field of an `Int`/`Text`-keyed kind is declared on an `Int`/`Text` (or `Option<..>`) field. The
`Key<K, Present>` accessor works only for `Key<K>`-keyed kinds; for the others use
`record.field().get()` (an `Option<Int>`) and `K::by_key(&id)`."

**G4. Optional request values.** Trying: `book_room(.., coupon: Option<i64>)`. The guide has no
example of an optional request value (step 3: "Request values are traced values (`Int`, `Text`,
`Key<K>`, ..)"). What is true: a request field `Option<Int>` is a `Few<Option<Int>>`;
`if let Some(id) = self.coupon.get()` gives a plain `Int` for `Coupon::by_key(&id)` and takes the
branch the way the original's `if let Some(c) = coupon` does. I found this in `values.rs`. My first
version used `self.coupon.is_some().get()` and `self.coupon.unwrap_or(0)` as the key: it compiled,
`each` passed, and the design carried keys like `ite(not(?in4), 0, in4)`; `whole` was refused
(cycle 1). Add to step 3: "An optional request value: `if let Some(id) = self.coupon.get() { .. }`.
Do not use `unwrap_or(0)` for a key: the design then locks a key `ite(..)`".

**G5. writerNotLocked, idiom 1 "Make its write keyed or pinned so it can take the lock".** Trying:
`Coupon::at(&id).set_with(..)` is keyed and still takes no lock (cycle 3, design text: no `lock` line
for the coupon). What is true: a lock comes from reading the record (`world.read(K::by_key(..))`)
or from `world.lock(..)`, not from a keyed write. The row should say: "A keyed write that is not
preceded by a read or a `world.lock(K::by_key(..))` of the same record holds no lock."

**G6. `WellFormedness / unguardedRead` is in no table.** Trying: cycles 4 to 7, 10, 11. Step 5's
WellFormedness row lists `idsUndeclared`, `counterNotKept`. What it means (from `text-ir`): the
exporter guesses a key that comes from a stored field (`in1` for `r0.5`, "dependent: field(1, 0, 5)")
and re-checks `require r0.5 == in1`; for a nullable field that re-check has no guard, and every form
that locks through the field gets it (a read, `world.lock`, a precondition, a coalesced key). The
guard written in the deed (`if let Some`) is in the `cases` but not in that re-check. Add a row:
"`WellFormedness / unguardedRead`: a lock whose key comes from a nullable stored field. No form
guards it today (gap-nullable-dependent-lock). Take the lock through a non-null key, or make the
other deeds stop needing it (see the `ConstraintDef` idiom below)".

**G7. "A coarser lock: `world.lock(Kind::whole())`. It passes and costs throughput."** Trying: cycles
8 and 9. It passed `each` and did **not** pass `whole`: `writerNotLocked [detail "4"] ..
dependentLock "4.0"`, shared or `.exclusive()`; the text shows `lock a0 k4 g1 [] shared intent`.
So rung 1 of the ladder does not always exist. Say so in the last-resorts list: "may still be
refused in the whole design".

**G8. A constraint is a way out of `writerNotLocked`, and the guide never says it.** What fixed the
port was not in any row for this refusal: the lock `set_coupon_cap` held was only there to check
`cap >= used`. Declaring that as `impl ConstraintDef` (checked at the landing by every write of the
kind) and dropping the read removed the need for any writer to lock `used`. The guide's
InvariantPreservation row shows the form only in prose: what I had to find in
`world/deeds.rs` is the shape
`impl ConstraintDef for C { type On = Coupon; const NAME: &str = "used_within_cap"; const REFUSES: &str = "BelowUsed"; fn holds(r: &CouponRec, _w: &World) -> bool { r.used() <= r.cap() } }`,
`constraints: [C]` in `catalog!`, and `#[enforces(C)]` on the variant. Suggested additions: that
example, and as writerNotLocked idiom 5: "If the lock is held only to check a bound on one record, declare
the bound as a `ConstraintDef` and read fewer fields." Also unsaid: `REFUSES` is a bare string that
must equal the variant's name (I did not test a mismatch).

**G9. `#[granule]`.** Trying: step 5 `notByKey` idiom 2 and readNotLocked idiom 3 say to declare
`#[granule]` "on those fields". I never needed it: `Booking::select(|b| b.room_id() == self.room &&
b.day() == self.day)` made the exporter infer the group (`granularities: [byKey, byFields([2, 1])]`,
lock `g1 [in2, in1]`). The macro's own doc says `#[granule]` is "the field a staged lock on this kind's
records is keyed by", one field, and it emits one `impl HasGranule for K` per marked field, so two
marked fields would conflict (I did not try it). The guide's plural "on those fields" suggests
otherwise. Please say whether a group is inferred, and when `#[granule]` is needed.

**G10. Getting a plain number out of an answer.** Step 7 shows `Some(Ok(answer)) => { /* committed */ }`.
An answer `Int` is a traced value with no documented accessor. I used
`mithaq::FieldValue::expr(&n).val().and_then(|v| v.as_int())` (`expr` is `#[doc(hidden)]`; found in
`values.rs`/`model.rs`). Request side, also from the source only: `Int::lit(i64)`, `Key::lit(&str)`,
`Few::from_option(Option<Int>)`, `bool.into()` for a `Few<bool>`, `Few::from(..)`. Add to step 7 a
5-line table "plain value in / plain value out", or an `Int::value() -> Option<i64>`.

**G11. `mithaq-conf run`, the controls and `expect.json`.** Step 4 and "Done means" mention only
`check`, which skips `controls.mithaq`. `mithaq-conf run [--bless]` (in `tests/conf`) also checks that
the checker reprints each file byte for byte, and records the one-change breaks of every deed. Its
`SUITES` already names `venue-desk` / `bench/mithaq-app`; I blessed `expect.json` there. Of 15
controls, 8 are refused and 7 pass: `book_room` "without its claims", "without its re-test clauses",
"without its shared lock"; `cancel_booking` "without its claims", "without its re-check"; `top_up_wallet`
"without its claims", "without its re-check". The guide does not say what a passing control means (a
redundant protection, a hole in the checker, or both). I read them as "the landing's re-check alone
holds", but nothing told me. Add a paragraph on `run` and on how to read a surviving control.

**G12. `mithaq-conf scrub` fails the gap directory the guide asks for.** The guide requires
`repro.mithaq` in the directory and scrub to pass. Scrub reports 105 findings, every one an IR keyword
in `repro.mithaq` (`pessimistic`, `optimistic`, `found`, `require`, `granularities`, `offers`,
`permission`, ..): `.../repro.mithaq:2: `cost` (in `CostDefaults`) is not in docs/neutral-vocabulary.txt`.
`repro.rs` and `expected.json` pass. Also, the allow-list is in `docs/`, which a porter is not meant to
read, and rejects ordinary words: `used`, `child`, `release`, `below`, while `parent`, `part`, `cap`,
`count`, `delete` pass. I found the list by rewriting until scrub passed (2 rounds). Suggest: scrub
skips `.mithaq` files (or the IR words join the allow-list), and `scrub --words` prints the list.

**G13. `ids = caller_supplied` is a claim nothing checks.** Trying: `Wallet` is keyed by the user's id
(`wallets.user_id`) and `open_wallet` inserts it. Step 2 defines `caller_supplied` as "the request carries
it", so I declared that; it passed, and `open_wallet`'s design then rests on the assumption `FreshIdsUnheld`. The code's own
definition (`world/kinds.rs`) is stronger: "the caller mints a fresh one per insert and never reuses it,
even a deleted record's", which a user id is not; `derived` ("a natural, composite, computed or external
key, which may come back") is the true one and also passes, with that assumption gone from `open_wallet`'s design (the whole design keeps it for `Booking`). Step 2 should
use the code's definition and say that the tool does not check the claim.

**G14. Step 7 details.** (a) "The database needs the application's tables and the runtime's own
(`RUNTIME_TABLES`, plain SQL to run once)": `Pg::fresh_db(db, schema)` already adds them; one line
saying so saves a round. (b) `Pg::start(root, port, durable)`: the guide shows no signature. (c) The
guide's `Conn::connect(.., Duration::ZERO)` second argument is the simulated round-trip time; unsaid.
(d) What worked as the guide says: one thread per worker, a current-thread runtime inside a
`LocalSet` (`LocalSet::block_on(&rt, ..)`), `Arc<Cx>` shared across threads.

**G15. Refusals speak in IR numbers.** `[detail "4"]`, `dependentLock "4.0"`, `read 0 field 5`: kind 4,
field 5. Mapping them to `Coupon` and `coupon_id` took the `text-ir` output and counting `kinds:` (the
design also has one more kind than I declared, kind 2, with 12 fields: I take it to be the answers
store, unexplained). The printed line could carry the names the exporter knows (`k4 Coupon`,
`Booking.coupon_id`). `shared intent` in a lock line (`lock a0 k4 g0 [in4] shared intent`) is not
explained anywhere I was allowed to read.

## Where the API or its error messages cost time

- E0277 `mithaq::Key<Coupon>` is not a key of `Coupon` (item G3): about two cycles, until I read
  `kinds.rs`. The `expected` list in the label names a type that does not work.
- No accessor from an answer to a plain value (G10): found by reading `values.rs`.
- `Few<Option<T>>`: the useful form (`.get()` returning `Option<T>` whose `Some` is a plain `T`) is
  next to `is_some`/`unwrap_or` in the same `impl`, and the doc of `unwrap_or` ("COALESCE") invites
  the keyed misuse of G4.
- The checker's report for the first real refusal named kind and detail by number (G15).
- `world.ensure(P, cond, Err)` exists and is shorter than the guide's `if` plus `precondition`; it is not in
  the guide. Found in `ctx.rs`. (Helpful: I used it for five conditions.)
- Nothing else cost time: no borrow-checker or trait-resolution fights; the only compile error I got in
  the whole port is the E0277 above.

## Legacy races found

Reference: `bench/ref-sql/src/lib.rs`, `Mode::Naive` (READ COMMITTED, no locks), unless a line says
`ForUpdate`. Each is R1 (nothing prevents it in `Naive`). The Mithaq port does not show them
(`tests/races.rs`; under `Unprotected` the first three reproduce).

1. **Double booking (I1)**, `book_room` against `book_room`, same room and day:
   - T1: A `SELECT count(*) FROM bookings WHERE room_id = 10 AND day = 1` -> 0;
   - T2: B the same -> 0 (A has not committed);
   - T3: A `INSERT booking`, commit; T4: B `INSERT booking`, commit (no unique index in `schema.sql`).
   - Consequence: two bookings for room 10 on day 1. `ForUpdate` prevents it: both first lock the room
     row (`SELECT price, open FROM rooms .. FOR UPDATE`), the second waits and then counts 1.
2. **Coupon over-use (I2)**, `book_room` against `book_room`, coupon cap 1:
   - T1: A `SELECT cap, used` -> 1, 0; T2: B -> 1, 0;
   - T3: A `UPDATE coupons SET used = used + 1`, commit; T4: B the same, commit.
   - Consequence: `used = 2 > cap = 1`.
3. **Overdraft (I3)**, `book_room` against `book_room`, one user, balance 40, two rooms of 40:
   - T1: A `SELECT balance` -> 40 >= 40; T2: B -> 40 >= 40;
   - T3: A `UPDATE .. balance = balance - 40`; T4: B the same.
   - Consequence: balance -40 (the arithmetic is atomic, the check is not).
4. **Cap below uses (I2)**, `set_coupon_cap` against `book_room`, cap 1, used 0:
   - T1: B (`set_coupon_cap 7 0`) `SELECT used` -> 0, so 0 is allowed;
   - T2: A (`book_room` with coupon 7) `SELECT cap, used` -> 1, 0: a use is left;
   - T3: A `UPDATE used = used + 1`, commit; T4: B `UPDATE cap = 0`, commit.
   - Consequence: `used = 1 > cap = 0`. Race (c) in `tests/races.rs`.
5. **Lock-order inversion in `ForUpdate` (a deadlock hazard)**, `book_room` against `cancel_booking`,
   one user and one coupon. Found by reading the two functions, **not reproduced against the
   reference**; the reference's `retryable()` (40P01) shows its authors know the class:
   - T1: A (`book_room`, coupon C, user U) `SELECT .. FROM coupons WHERE id = C FOR UPDATE`;
   - T2: B (`cancel_booking` of U's booking that holds C) `UPDATE wallets .. WHERE user_id = U` (wallet U locked);
   - T3: A `SELECT balance FROM wallets WHERE user_id = U FOR UPDATE` -> waits for B;
   - T4: B `UPDATE coupons .. WHERE id = C` -> waits for A.
   - Consequence: deadlock; Postgres aborts one with 40P01. Race (e) is the Mithaq version; under
     `Planned` it ran without a fault, under `Locking` it took 7.3 s (hypothesis: deadlock waits).

Not races: `top_up_wallet` (one atomic `UPDATE`), `cancel_booking` against itself (`DELETE .. RETURNING`
decides), `open_wallet` (the primary key decides).

## Gaps

- `gaps/gap-nullable-dependent-lock/`: `REPORT.md`, `repro.rs` (2 deeds, 2 kinds), `repro.mithaq`,
  `expected.json`; `cargo run -q -p venue-desk --example gap_repro -- --out DIR` exports it.
  Scrub: `repro.rs` and `expected.json` pass, `repro.mithaq` fails (item G12). Layer: exporter, most
  likely. The port walks around it (above), so it is not blocking here, but any deed that must lock a
  record through a nullable reference field has no way out except a constraint.

## What worked well

- Most of the port compiled and passed on the first export: `open_wallet`, `top_up_wallet`,
  `set_room_open`, `room_schedule` and, with one correction, `book_room`, written from the step 3
  example. The "carry over" / "leave behind" list is exactly right; I wrote no lock.
- The `each` / `whole` split earned its place: every real problem showed in `whole` first
  (cycle 1), and the guide's sentence "a deed can pass alone and be refused in the whole, because of
  what another deed writes" is exactly what happened.
- The exporter inferred the `(room_id, day)` group from a plain `select` (item G9), so the double booking
  needed no declaration at all.
- The refusal line (rule / lack / place / item / closest strategy) is easy to group; step 6's timeline
  discipline made it quick to tell which refusals were real (the stale `BelowUsed` read is benign;
  the lock order is not).
- `Strategy` as a switch is a good test instrument: the same races under `Unprotected` fail, under
  `Serializable` and `Planned` pass. The controls from `mithaq-conf run` are a second check I did not
  expect to get for free.
- `cargo doc` rendered with `pandoc -t plain` was enough to read `mithaq_pg`'s API without opening its
  source.
