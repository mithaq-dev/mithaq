# Mithaq compared: by hand, by test, and with other tools

Three comparisons that the [README](../README.md) only summarizes: one command written twice,
the tests a team stops writing, and where Mithaq sits beside other tools. The measured numbers are
in the README's [Measured](../README.md#measured) section.

## The same command, written twice

The hand-written version, with the locks a careful reviewer would ask for
([bench/ref-sql](../bench/ref-sql/src/lib.rs)):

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

The Mithaq 0.2 version ([bench/mithaq-app](../bench/mithaq-app/src/lib.rs)):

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

No lock, isolation level or retry loop appears.

- **`funded` and `charge`** are helpers shared by several deeds (`#[deed_fn]`).
- **`rec!`** builds the answer.
- **`NoRoom`, `Taken` and the others** are variants of the application's `Refuse` enum.
- **Callers** pass a plain `BookRoom` struct and receive `Result<Booked, Refuse>` via
  `app.run(book_room, req).await?` (on Postgres with `Venue::connect(pool).await?`, or in memory
  with `Venue::in_memory()`).

## How many tests Mithaq removes, and what stays

A team that protects its handlers by hand needs tests to defend that protection. Most of those go.

| | Without Mithaq | With Mithaq |
|---|---|---|
| **Concurrency stress tests** (start N threads, `sleep`, hope they collide) | one per risky handler; flaky; pass when the race is merely unlikely | **removed**: the proof covers every interleaving |
| **Pairwise race tests** (handler A against handler B) | grows with the square of the number of handlers: 7 handlers are 28 pairs, 40 handlers are 820 | **removed**: the checker considers every other writer of every deed, and re-checks when one is added |
| **Lock review checklists** ("does every writer of `coupons` take the row lock first?") | a document, enforced by people | **removed**: it is a rule of the checker (every writer honours the locks other deeds rely on; `LockingDiscipline` in a refusal) |
| **Single-request business tests** ("a closed room refuses a booking") | needed | **kept**: Mithaq proves the handler behaves as its code says at commit, not that the code says what the business wants — and `Store::in_memory()` runs them in microseconds |
| **Store assumption tests** ("a commit that re-checks really sees the committed state") | not written; assumed | **kept, but written once in the adapter**, not per application: forced-order tests with two connections ([tests/races](../tests/races/src/lib.rs)) |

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
| **Mithaq** | the executable Rust handlers, as traced, and the effects they send to other stores (each with its in-flight record and the deeds that end it) | every ordering of requests the store allows; any number of requests | the handlers, in plain Rust (`#[store]`, `#[kind]`, `#[deed]`, `impl Effect`) | handlers must be written in the Rust shapes Mithaq can trace; two database keepers (Postgres, SQLite); effects in a payment gateway or an object store go through an adapter, and their relay runs on Postgres only; trusts the export step, the store adapters and the outside adapters, which are tested, not proved |
| **TLA+ / Quint** | a model of the design | all states within the bounds you set (model checking), or a proof you write | a separate specification, kept in step with the code by hand | the code is not checked; richer properties (liveness, arbitrary protocols) than Mithaq offers |
| **Stateright / Loom / Shuttle** | real Rust code | interleavings of in-process threads or actor messages, exhaustively within bounds (Stateright, Loom) or at random (Shuttle) | test harnesses | built for in-process concurrency and actor protocols; a database's isolation behaviour is outside what they schedule |
| **Postgres `SERIALIZABLE` (SSI)** | nothing ahead of time | every transaction, at run time | retry loops around every transaction | aborts and retries grow with contention; one database only: a charge at a payment provider or a file in an object store is outside its transaction, and a timeout there is yours to resolve |
| **Temporal / saga orchestrators** | nothing about isolation | durable execution of multi-step workflows | workflows and compensations | each step's database transaction is still yours to make safe; richer workflows than Mithaq's effects (long-running, arbitrary code between steps), which are one step each, with its endings, checked with the deeds that send and end it |

Mithaq's place: where the question is "can these concurrent database commands break an invariant",
the code is the source of truth, and the answer should come at build time.
