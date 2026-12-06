# Onboarding: from zero to idiomatic Mithaq 0.2

This guide takes a backend engineer, or a coding assistant writing deeds on their behalf, from
nothing to an application whose commands are proved correct under concurrency. It is broad on
purpose: read it once, then keep [section 7](#7-write-this-not-that) open while you write.

| If you have | Read |
|---|---|
| 10 minutes | sections [1](#1-what-mithaq-is-and-how-it-works) and [2](#2-a-first-deed-in-ten-minutes) |
| an afternoon, and deeds to write | sections 3 to 8, in order |
| a refusal on screen | [section 9](#9-the-command-line-and-reading-a-diagnostic), then [the refusal table of the porting guide](PORTING-AND-GAP-REPORT.md#5-fix-a-refusal) |
| a store other than Postgres | [section 10](#10-keepers-offers-and-a-new-store-adapter) |
| a payment gateway or an object store to write to | [section 11](#11-effects-in-another-store) |
| a service to watch in production | [section 12](#12-observing-requests) |

The deeds shown here compile against this repository, and every verdict and lock line quoted was
printed by `miq check` or read from an exported design.

## What to expect

**What you will do,** in a loop, one command at a time:

1. **Write the command as a deed:** plain Rust, using Mithaq's verbs instead of SQL.
2. **Run `miq check`.** It answers in milliseconds: `ok`, or `REFUSED` with the race drawn on your
   source line and the fixes to try, in order.
3. **Fix what it refuses,** usually by rewriting one line into an idiom from
   [section 7](#7-write-this-not-that).
4. **Run your business tests** in memory (microseconds each) or on Postgres or SQLite.

**What you get for it:**

| instead of | you get |
|---|---|
| choosing locks, isolation levels and retry loops by hand, and reviewing them | Mithaq derives the cheapest protection that is enough, and the checker proves it covers every interleaving |
| stress tests that pass when a race is merely unlikely | a verdict at build time, before anything is deployed |
| pairwise race tests between handlers (7 handlers: 28 pairs, each also against itself) | the checker considers every other writer of everything a command decides on, and re-checks when you add one |
| `FOR UPDATE` held across round trips | locks held for one commit statement: on the benchmark, 15 times the throughput of the hand-written version |

**What it doesn't do:**

- **It doesn't judge your rules.** Whether your rules are the right ones is not its question: a
  closed room being unbookable is your business test, not a proof.
- **It isn't an HTTP framework.**
- **It doesn't migrate your schema.**
- **It can't see writes made outside Mithaq.** Every command that changes the data must be a deed,
  or be declared as outside Mithaq (rung 5 of
  [the five-rung ladder](PORTING-AND-GAP-REPORT.md#while-a-gap-is-open-the-five-rung-ladder)).

**How long:**

- **About ten minutes** to a first passing deed ([section 2](#2-a-first-deed-in-ten-minutes)).
- **An afternoon** to read sections 3 to 8 and write real ones.

---

## 1. What Mithaq is, and how it works

Mithaq is a **store-agnostic** framework that verifies and executes the commands of an application
under concurrency. You write each command once, as a plain Rust function. From that one function:

```text
            trace every path                 mithaq-ir 1.0 (text)              Lean 4
your deed  ───────────────────▶  design  ──────────────────────────▶  mithaq-check  ──▶ ok / REFUSED
(Rust)      derive the narrowest             the reads, the writes,     proved sound      on your
   │        sound protection                 the planned locks          (no solver)       source line
   │
   └── the same function, on real values ──▶ the keeper's commit (one Postgres or SQLite transaction)
```

1. **Trace.** The function runs on symbolic inputs against a recording `World`. Each branch is one
   **path**: what it read, what it tested, what it wrote.
2. **Plan.** Knowing every write of every command, the planner derives for each decision the
   cheapest protection that stops exactly the writers that could break it: nothing, a store
   constraint, a validation at commit, a narrow lock, a wider lock.
3. **Check.** The traced commands and their planned protection are exported as text and judged by
   `mithaq-check`: one executable Lean 4 function. Machine-checked theorems say what a pass means:
   - every committed decision is the one the command would make on the state at its commit;
   - on **every** interleaving the store allows;
   - for any number of concurrent requests.
4. **Run.** The same Rust function executes on real values. The keeper takes the planned locks,
   re-checks what must be re-checked, and applies the writes atomically.

There is no second model to keep in step with the code: the function that is checked is the
function that runs.

**The words used below**, each defined once ([GLOSSARY.md](GLOSSARY.md) has all of them):

| Word | Meaning | Example | Nearest familiar term |
|---|---|---|---|
| **deed** | one command, a Rust function that reads, tests and writes | `use_coupon` | a transaction's body, but traced |
| **kind** / **record** | a type of stored value / one stored value | `Coupon` / coupon 7 | table / row |
| **arena** | a set of kinds one store keeps, inside which a commit is atomic | everything in one database | a database |
| **keeper** | whatever keeps an arena and takes its commits | Postgres through `mithaq-pg`; SQLite through `mithaq-sqlite` | a store adapter: a database driver plus its transactions |
| **design** | the whole application as the checker reads it | `whole.miq` | — |
| **precondition** | a test a decision depends on | `c.used < c.cap` | a guard |
| **protection** | what keeps a precondition true from its read to the commit | a lock on coupon 7 | isolation |
| **validation** | a re-check at commit of what a decision read; if it changed, the request decides again | `used < cap` is read again in the commit statement | the version check of optimistic locking |

Protection comes in three families, kept apart everywhere:

- **pessimistic**: a lock taken before the read stops conflicting writers;
- **optimistic**: a validation at commit re-reads what the decision used, and the request decides
  again if it changed;
- **structural**: nothing is taken, because no writer can break the precondition (an increment, a
  unique key the store enforces).

*Example.* `use_coupon` reads coupon 7, tests `used < cap`, and adds 1 to `used`.

- **Without protection:** run twice at once, both read `used = 0` under `cap = 1` and both commit:
  `used = 2`.
- **With Mithaq:** it derives a lock on that one coupon record and a re-check at commit, and the
  checker proves them sufficient against every other deed of the application.

### What a refusal can mean

A pass is never wrong about your design. A refusal is one of three things, in this order of
likelihood:

1. the deed is in a shape Mithaq has no rule for yet, and another spelling passes;
2. the application has a real race;
3. Mithaq cannot express something legitimate: a **gap**, worth reporting.

The first exists because the checker accepts only the patterns it has a proved rule for, so two
spellings that mean the same thing can get different verdicts.
[Section 8](#why-some-correct-code-is-refused-a-checker-with-no-solver) says what that design buys.

*Example of the first.* This deed is safe, since a key never changes, and it is refused `M0402`
when another deed writes any field of `Coupon`:

```rust
let coupon = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
world.insert(Order::new().id(req.order).coupon_id(Some(coupon.id)).paid(true));   // refused
world.insert(Order::new().id(req.order).coupon_id(Some(req.coupon)).paid(true));  // passes
```

- **Why it is refused:** the planner holds nothing for a key that cannot change; the checker has no
  rule that says a write may copy a value read from an unheld record.
- **The fix:** writing the request's value, which is the same key, passes, and `miq check` prints
  that rewrite as a `= tip:` under the refusal.
- **How to avoid it:** knowing the idioms of sections 5 to 7 in advance avoids most such detours,
  and [ROADMAP-0.3.md](ROADMAP-0.3.md) explains how 0.3 removes this class of refusal.

Two more things a pass does **not** say, so that nothing is over-read:

- **The exporter and the store adapter are tested, not proved.** The theorems are about the
  exported design and assume the store keeps its contract. [ARCHITECTURE.md](ARCHITECTURE.md) and
  [TESTING.md](TESTING.md) say how each is tested.
- **A pass lists what it assumed.** Each verdict names the assumptions about the store and the
  runtime that the proof used ([ASSUMPTIONS.md](ASSUMPTIONS.md)).

---

## 2. A first deed in ten minutes

This section takes you from an empty folder to a deed that `miq check` passes and a test that runs
it. Each step is one command or one file.

**Before you start,** you need:

- **Rust 1.82 or later.**
- **The checker `mithaq-check`,** a prebuilt binary ([CHECKER.md](CHECKER.md)). The checker binary
  is Linux x86_64 only for now ([other platforms](CHECKER.md#other-platforms)).
- **No database** for checking and for the in-memory runner. Postgres is needed only to run on
  Postgres.

**1. Install the tools.** In a checkout of this repository, once:

```sh
scripts/get-mithaq-check.sh                # the checker, into ~/.local/bin: download and verify it
cargo install --path crates/mithaq-cli     # `miq`, the command line
```

**2. Make a crate beside the checkout.** Not inside it: Cargo would stop with `current package
believes it's in a workspace when it's not`.

```sh
cargo new --lib my-shop && cd my-shop
```

**3. Add these lines to its `Cargo.toml`.** The paths assume the checkout is the folder `mithaq` next to
`my-shop`:

```toml
[dependencies]
mithaq         = { path = "../mithaq/crates/mithaq" }          # authoring: #[store], #[kind], #[deed]
mithaq-runtime = { path = "../mithaq/crates/mithaq-runtime" }  # the in-memory runner
mithaq-pg      = { path = "../mithaq/crates/mithaq-pg" }       # the Postgres keeper
mithaq-cli     = { path = "../mithaq/crates/mithaq-cli" }      # export_main

[dev-dependencies]
tokio = { version = "1", features = ["full"] }                 # deeds run async

[[bin]]
name = "my-shop-export"      # always <package>-export: `miq check` runs it
path = "src/bin/export.rs"
```

**4. Add the export binary.** `miq check` runs it to get your deeds as text:

```rust
// src/bin/export.rs: prints the application as the checker reads it
use mithaq_pg::PostgresStore as _;

fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&my_shop::Shop::catalog(), &my_shop::Shop::deployment())
}
```

**5. Write the deed,** as the whole of `src/lib.rs`:

```rust
use mithaq::prelude::*;

// The application's store, and the keeper (the store adapter) that keeps it.
#[store(keeper = postgres)]
pub struct Shop;

// A key type of your own: a newtype that can be stored.
#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

// One kind of record. `stored_as` names its table.
#[kind(in = Shop, stored_as = "coupons", ids = natural)]
pub struct Coupon {
    #[key] // the primary key
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}

// The refusals a deed can answer with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoCoupon,
    CouponSpent,
}

// What a caller passes in.
#[derive(Request)]
pub struct UseCoupon {
    pub coupon: CouponId,
}

// A command. Mithaq traces this function and derives its protection from it.
#[deed]
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    // require: read the record by its key; refuse with NoCoupon where it is absent
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    // ensure: a precondition; refuse with CouponSpent where it does not hold
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
    // update: the write; `+=` is a delta applied at the commit
    world.update(c, |c| c.used += 1);
    Ok(())
}

// The catalog: every kind and every deed of the store. `Shop::catalog()` comes from it.
app! {
    pub Shop {
        kinds: [Coupon],
        deeds: [use_coupon],
    }
}
```

- **No lock, isolation level or retry loop is written.**
- **`ids = natural`** says a coupon's id may be used again after a delete;
  [section 3](#declarations) lists the other choices.

**6. Check it,** in the crate's folder. The first build takes about a minute, a later check well
under a second:

```text
$ miq check
exported 1 deeds to …/my-shop/target/miq/my-shop/whole.miq (…)
ok       use_coupon
ok       whole
deeds: 1 ok, 0 refused
```

**7. Look at what was derived.** `miq show use_coupon` prints what was traced and derived, on your
source lines:

- the deed's three paths: it commits, it refuses `CouponSpent`, it refuses `NoCoupon`;
- the lock its commit takes:

```text
locks its commit takes (in the whole design; a derived lock comes from the read at its line):
  lock         Coupon           src/lib.rs:37  (derived)
```

`miq inspect target/miq/my-shop --deed use_coupon` shows the same deed as the checker read it, in
numbers:

- `lock a0 k0 g0 [in0]` is that lock on the coupon record the request names;
- `readSetValidation()` is the validation of its read.

**8. Run it with no database.** Callers pass plain structs and get plain results:

```rust
// tests/first.rs
use mithaq_runtime::{InMemoryStore as _, Seed};
use my_shop::*;

#[tokio::test]
async fn the_second_use_is_refused() {
    let app = Shop::in_memory().with(Seed::new().put(Coupon { id: CouponId(7), cap: 1, used: 0 }));
    let first = app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await.expect("no store fault");
    assert_eq!(first, Ok(()));
    let second = app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await.expect("no store fault");
    assert_eq!(second, Err(Refuse::CouponSpent));
}
```

`cargo test` answers `test result: ok. 1 passed`.

**9. Then run it on Postgres.**

- **Mithaq doesn't create or migrate Postgres tables:** you create them.
- **`connect` checks them at startup:** that they match the kinds, and it refuses to start where
  they don't.

```sql
CREATE TABLE coupons (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL);
```

```rust
use mithaq_pg::{Pool, PostgresStore as _};

// the second argument is a delay added to every round trip (the benchmarks use it to model a
// distant database); an application passes zero
let app = Shop::connect(Pool::new(&url, std::time::Duration::ZERO)).await?;   // checks the schema
let out: Result<(), Refuse> = app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await?;
```

**The same deeds run embedded on SQLite**
([section 10](#10-keepers-offers-and-a-new-store-adapter)):

1. declare `#[store(keeper = sqlite)]`;
2. depend on `mithaq-sqlite`;
3. open the database with `Shop::sqlite("shop.db")`.

---

## 3. The authoring surface

This is the reference for what you write in a deed crate: the attributes that declare data and
commands, the handles a read gives you, and the five verbs. Skim it once, then come back to it.

### Declarations

| Attribute | On | What it declares |
|---|---|---|
| `#[store(keeper = postgres)]` | a unit struct | the application's store. `keeper` names its keeper: `postgres` (the default), `sqlite`, `memory`, or the name of any other adapter |
| `#[kind(in = Store, stored_as = "name", ids = ..)]` | a struct | one kind of record. `ids` says where keys come from: `fresh` (a new value per insert, never reused), `natural` (may be reused after a delete), `store` (the store generates it), `counter(K::f)` (drawn from a stored counter raised in the same deed) |
| `#[key]` | one field, or several | the primary key. Several fields make a composite key, read as `K::key(a, b)` |
| `#[group]` | a field | a grouping field. Generates `K::group(v)`: all records with that value, present or future |
| `#[owner]` | a field | the record's immutable owner. The kind is then written only through its owner (`held.owned::<Child>()`) |
| `#[unique]`, `#[unique(f1, f2)]`, `#[unique(by = f(field))]` | a field / the struct | a unique key the store enforces. Generates `K::by_<field>(v)`, `K::by_<f1>_and_<f2>(a, b)` |
| `#[reference(to = T)]` | a field | the field holds a key of `T`. Add `enforced` where the store enforces the foreign key (`enforced, deferred` for a deferred one), or `may_be_gone` where a dangling key is accepted |
| `#[check(expr, refuses = E::V)]` | the struct | a bound on one record, checked by the store at every commit: `#[check(used <= cap, refuses = Refuse::BelowUsed)]` |
| `#[deed]` | a function | a command: `fn(world: &World<Store>, req: Req) -> Result<Ans, Refuse>` |
| `#[deed_fn]` | a function or method | a helper shared by deeds, traced with its caller |
| `#[opaque]` | a pure function | logic the tracer does not look into (hashing, case folding); its inputs are held as read |
| `#[deed(isolation = serializable)]` | a deed | run this deed under the store's serializable isolation with retry, instead of the planned locks |

- **Scalars** are `i64`, `String`, `bool`, `Instant` and `Option<T>`, wrapped in newtypes with
  `#[derive(Stored)]` (`#[stored(fresh)]`, `#[stored(ordered)]`, `#[stored(arithmetic)]`).
- **Enums** take `#[derive(Finite)]`.
- **Requests, list items, answers and refusals** derive `Request`, `Item`, `Answer` and
  `Rejection`.
- **Every form** is listed in the porting guide
  ([step 2](PORTING-AND-GAP-REPORT.md#2-model-each-table-as-a-kind-and-each-domain-scalar-as-derivestored)).

### The handles

A handle is what a query or a read gives you:

- **A `Query<K, _>`** describes records and reads nothing: `K::key(k)`, `K::by_<unique>(v)`,
  `K::group(v)`, `K::filter(|r| ..)`, `K::all()`.
- **A `Rec<K>`** is one record read, with its fields as plain members (`room.price`).
- **The other four** hold several records, and their methods differ in ways worth learning once:

| | `Sel<K>` | `OwnedSel<K>` | `Group<K>` | `Whole<K>` |
|---|---|---|---|---|
| **what it is** | records read | records of a held group | one owner's or one group's records, held | every record of the kind, held |
| **you get it from** | `world.get(K::filter(..))`, `sel.filter(..)`, `whole.filter(..)`, `whole.all()` | `group.filter(..)`, `group.all()` | `world.lock(K::group(v))`, `world.lock_shared(K::group(v))`, `held.owned::<K>()`, `rec.owned::<K>()` | `world.lock(K::all())`, `world.lock_shared(K::all())` |
| `.is_empty()` `.len()` `.sum(K::f)` `.any(\|r\| ..)` | yes | yes | yes | yes |
| every record satisfies `p` | `.all(p)` | `.all(p)` | **`.all_match(p)`** | **`.all_match(p)`** |
| all the records | — | — | `.all()` → `OwnedSel` | `.all()` → `Sel` |
| `.filter(p)` gives | `Sel` | `OwnedSel` | `OwnedSel` | `Sel` |
| the first record | **`.first(K::f)`** (same as `.first_by(K::f)`) | **`.first()`**, in a prior `.order_by(K::f)`'s order; or `.first_by(K::f)` | **`.first(K::f)`** (same as `.first_by(K::f)`) | — (`whole.all().first(K::f)`) |
| the last record | `.last(K::f)` | `.last(K::f)` | `.last(K::f)` | — |
| `.order_by(K::f)` `.desc()` `.limit(n)` | — | yes | — | — |
| `.one()` | yes | yes | yes | — |
| `.get(key)` | — | — | **yes**: the record at `key` if it is in the group | **yes**: the record at `key` |
| `.insert(rec)` | — | — | yes, the group's field filled in | yes (also `.insert_or_skip`, `.insert_or_same`) |
| `.replace_with(src, \|x\| rec)` | — | — | yes | — |
| `.for_each(\|r\| ..)` | yes | yes | yes | yes |
| a target of `world.update` / `world.delete` | yes | yes | yes | yes |

Three things trip people up:

- **`.first()` takes no argument on a `Query` and an `OwnedSel`, and a field on a `Sel` and a
  `Group`.** `K::filter(..).order_by(K::rank).first()` is a query for one record;
  `sel.first(K::rank)` picks from records already read.
- **`.all()` means two things.** On a `Sel` it asks whether every record satisfies a condition; on
  a `Group` or a `Whole` it gives all the records, and the condition is spelled `.all_match(..)`.
- **A selection is written as a whole.** `for r in sel` does not compile; write
  `world.update(sel, |r| ..)`, `world.delete(sel)` or `world.insert_each(sel, |r| ..)`.

`world.hold(K::key(k))` gives a `Held<K>`: the key held exclusively without reading the record,
whose only use is `held.owned::<Child>()`.

### The five verbs

| Verb | Forms | What it does |
|---|---|---|
| **read** | `world.get(query)` | `Option<Rec<K>>` for one record, a `Sel<K>` otherwise |
| **check** | `world.require(one_record_query, refusal)?` | the record, or the deed refuses |
| | `world.ensure(condition, refusal)?` | the condition holds, or the deed refuses |
| **lock** | `world.lock(target)` | exclusive: `K::key(k)` → `Option<Rec<K>>`, `K::group(v)` → `Group<K>`, `K::all()` → `Whole<K>` |
| | `world.lock_shared(target)` | the same three targets, asked shared |
| | `world.hold(K::key(k))` | a key held exclusively, unread → `Held<K>` |
| **write** | `world.insert(rec)`, `insert_or_skip`, `insert_or_same`, `put` | one record: refused if the key exists / nothing if it exists / accepted if identical / overwritten |
| | `world.insert_each(src, \|x\| rec)`, `put_each` | one record per item of a request list, a `Sel`, an `OwnedSel`, a `Group` or a `Whole` |
| | `world.insert_each_joined(src, \|x\| J::key(x.f), \|x, j\| rec)` | the same, each record also built from the record of `J` the item names |
| | `world.update(target, \|r\| ..)` | `r.f += d` and `r.f -= d` are deltas applied at commit; `r.f.set(v)` overwrites |
| | `world.delete(target)` | a record, a key, or every record of a query or selection |
| | `world.write(spec)` | a write built by a hook, such as a `hooks::Pool` take |
| **snapshot** | `world.snapshot(query, "reason")` | a read whose staleness the deed accepts: no lock, no validation, listed by `miq check` |

- **Ordinary Rust is traced** inside `#[deed]` and `#[deed_fn]`: comparisons, `!`, `&&`, `||`, `if`,
  `match`, `if let`, `let .. else`, `for item in req.items`.
- **`.unwrap()` and `.expect(..)` are compile errors there,** because a traced panic would hide a
  path.

### Values that may be absent

An optional value is one `Val<Option<T>>`, not a Rust `Option<Val<T>>`.

| You want | Write |
|---|---|
| wrap a value as present | `v.some()` |
| an absent value | bare `None` where a branch or a builder expects one; `Val::<Option<T>>::none()` elsewhere |
| a default without branching | `opt.unwrap_or(d)`, `opt.unwrap_or_else(\|\| d)` (the closure runs once either way, so it must not write) |
| refuse where absent | `opt.ok_or(Refuse::Missing)?` |
| a condition | `opt.is_some()`, `opt.is_none()` |
| branch on it | `if let Some(x) = opt { .. }` |

```rust
let note = if req.keep { memo.note } else { None };                        // Val<Option<String>>
let label = if let Some(n) = memo.note { n.some() } else { None };         // the same type
let shown: Val<String> = memo.note.unwrap_or("none");                      // no branch at all
```

A bare `Val::none()` in one branch beside `v.some()` in the other does not infer its type; write
`None`, or name the type.

### What a read sees: the state before this deed's writes

- **Every read of a deed sees the stored state as it was when the deed started.**
- **Its own inserts, updates and deletes are applied together at the commit,** and no later read
  of the same deed sees them.
- **The in-memory runner and Postgres behave the same.**

```rust
world.insert(Entry::new().id(req.id).bin(req.bin).size(req.size));
let n = world.get(Entry::filter(|e| e.bin == req.bin)).len();   // does NOT count the new entry
```

So count or total what the deed writes in a local value, and never read back a record the deed
just wrote.

---

## 4. The lock hierarchy and the conflict model

You rarely write a lock. It helps all the same to know the ladder the planner climbs, because a
refusal usually means "one rung coarser would pass".

| Rung | What is held | How you get it | Who waits | Example |
|---|---|---|---|---|
| **none** | nothing | derived, when no writer can break the decision | nobody | a wallet top-up, `w.balance += amount` |
| **validation** | nothing; the read is re-checked at commit | derived | nobody waits; a request that lost decides again | a precondition on a field another deed sets |
| **record / per item** | one record by key, or one per item of a request list | derived from a decision on `world.require(K::key(..))`; or `world.lock(K::key(k))`, `world.lock_shared(..)`, `world.hold(..)` | writers of that record | `use_coupon` holds coupon 7 |
| **group** | all records sharing a field value, present or future | derived from a decision on `K::filter(\|r\| r.f == req.v)`; or `world.lock(K::group(v))` | whoever inserts into, updates or deletes from that group | "no booking of room 10 on day 3" |
| **owner / region** | one parent key, standing for all its children | `#[owner]` on the child, then `world.hold(Parent::key(k)).owned::<Child>()` | every writer of that parent's children | the notes of one holder |
| **whole kind** | every record of a kind | `world.lock_shared(K::all())`, `world.lock(K::all())` | every writer of the kind | a rare bulk update |

A group lock is what makes "check, then insert" safe:

- **T1** Tariq's `book_room` asks for the bookings of room 10 on day 3 and finds none.
- **T2** Layla's `book_room` asks the same and finds none.
- **T3** Both insert. One room, one day, two bookings.

With the group `(room 10, day 3)` held, T2 waits for T1's commit, then finds the booking and
refuses. A lock on existing rows could not do this: at T1 there is no row to lock.

### Shared, exclusive, intent

| Mode | Taken by | Admits beside it | Excludes |
|---|---|---|---|
| **shared** | a reader that needs a granule to stay as read | other shared holders | exclusive holders and writers of the granule |
| **exclusive** | a deed that decides on a granule and writes it | nobody | everyone else asking for the granule |
| **intent** | a **writer of one record**, on the group or kind that encloses the record | other intent holders (they write different records, and meet at the record if not) | a holder of the whole group or kind |

Why a writer owes an intent lock:

- **The problem:** a holder of group `(room 10, day 3)` must be able to stop a deed that updates
  one booking by its key, and that deed never asked for the group.
- **The rule:** so every writer of a record marks the enclosing granule that some deed holds, and
  the group's holder conflicts with the mark.

The same in a timeline:

- **T1** `count_items` holds the group of run `R`.
- **T2** `resize_item` wants to update item `i` of run `R`. It asks its intent lock on run `R`'s
  group first, and waits for T1.
- **T3** `count_items` commits a count that was true at its commit.

- **The planner adds the writer's intent lock for you.** In the exported design it reads
  `lock .. groupOf(..) shared intent` on the writer.
- **A writer that skips a lock is refused.** Where a deed's write would skip a lock another deed
  holds, the checker refuses the writer with `M0301`.

### Two groups of one kind in one deed

A deed may hold one group exclusively and write into another group of the same kind. It does not
need the whole kind:

```rust
#[deed]
pub fn rerun(world: &World<Shop>, req: Rerun) -> Result<(), Refuse> {
    // lock: hold a group to the commit
    let new_items = world.lock(RunItem::group(req.new_run));               // exclusive, by value
    world.delete(RunItem::filter(|r| r.run_id == req.prev_run));           // intent on the old run
    new_items.insert(RunItem::new().id(req.id).run_id(req.new_run).size(1));
    Ok(())
}
```

The design holds two locks:

- `lock a0 k1 g1 [in1]`: the new run, exclusive;
- `lock a0 k1 g1 [in2] shared intent`: the old run.

Both are named by request values and taken in one sorted pass, so where the two runs are the same
the key is taken once, exclusively.

The checker's rule is exactly that narrow:

| An intent lock beside | is |
|---|---|
| an **exclusive** lock by values of the same grouping | well formed |
| a **shared** lock by values of the same grouping | not well formed |

The planner therefore does not emit the second: asked for
`world.lock_shared(RunItem::group(req.new_run))` beside that delete, it holds the new run
exclusively.

### Lock order

The order locks are taken in is fixed:

- **Top down:** the whole kind before a group before a record.
- **Request before read:** locks named by the request before locks named by a value read (`M0306`
  refuses the other order).
- **No cycles:** two deeds that could wait on each other in opposite orders are refused (`M0305`),
  so a passing design holds no such cycle among its own locks.

---

## 5. Designing for no lock at all

The fastest protection is none. A deed needs no lock when no concurrent write can change what its
decisions rest on.

The usual name for this is **monotonicity**: the facts the deed uses only ever move in a direction
that keeps its decision right.

| Pattern | Why no lock is needed | Write |
|---|---|---|
| **an atomic delta** | the deed decides nothing on the old value, and two deltas commute | `world.update(Wallet::key(req.user), \|w\| w.balance += req.amount)` |
| **a bound the store keeps** | the store checks `used <= cap` at every commit, so a deed that edits `cap` need not read `used` | `#[check(used <= cap, refuses = Refuse::BelowUsed)]` on the kind |
| **insert-if-absent on a unique key** | the store's unique index decides, atomically | `world.insert_or_skip(..)` with `#[unique]` or the key |
| **an insert-only table** | a record that is never updated and never deleted stays as it was read | versions, ledger entries, audit rows |
| **"none exists" against deleters** | a delete cannot make "none found" false | `sel.is_empty()` where the other deeds only delete |
| **a sharded counter** | takers spread over parts; each part is an atomic bounded increment | `hooks::Pool` ([section 6](#6-the-three-ways-to-cap-a-counter)) |

*Example of the first.*

- **One line, no lock.** A top-up written as that one line exports as `locked: false` with the
  single write `set k2[in0].1 += in1`: concurrent top-ups of one wallet take no lock and lose no
  update.
- **Reading back costs a lock.** The moment the deed also *answers* the new balance
  (`Ok(wallet.balance + req.amount)`), it reads the record and holds it: what a deed reads back is
  part of what it must protect.

### Insert-only lookups per item

A common shape: a request lists items, and each item names a version of something whose value
must be copied.

```rust
#[kind(in = Shop, stored_as = "spec_versions", ids = natural)]
pub struct SpecVersion {
    #[key] pub spec: SpecId,
    #[key] pub version: i64,
    pub target: i64,
}

#[deed]
pub fn grade(world: &World<Shop>, req: Grade) -> Result<(), Refuse> {
    for item in req.items {
        // one read by key per listed item; refuse with Missing where a version is absent
        let sv = world.require(SpecVersion::key(item.spec, item.ver), Refuse::Missing)?;
        // copy the value read into a new record
        world.insert(Answer::new().sheet(req.sheet).spec(item.spec).target(sv.target));
    }
    Ok(())
}

#[deed]
pub fn add_version(world: &World<Shop>, req: AddVersion) -> Result<(), Refuse> {
    // insert: refused if the key already exists
    world.insert(SpecVersion::new().spec(req.spec).version(req.ver).target(req.target));
    Ok(())
}
```

Where the other deeds only **insert** `SpecVersion` records:

- **`grade` passes with no lock.** A version that was found stays at its key with the value read
  (the checker's *found-lookup* route).
- **A single-field key and a composite key behave alike.**
- **The route closes as soon as the premise does:**

- **T1** `grade` finds version `(S, 3)` with `target = 40`.
- **T2** a deed `retarget` sets that version's `target` to 50 and commits.
- **T3** `grade` commits an answer with the stale 40.

So add a deed that updates the copied field, or one that deletes versions, and:

- **the same `grade` is held `perItem(.., [0, 1]) shared`:** one shared lock per listed version,
  which the updater waits for;
- **both designs pass;** the first is lock free.

The rule to design by: **changing something means inserting a new version, never editing an old
one.**

### The playbook

Six habits that keep deeds lock free:

- **Split each record.** Split a record into the part that changes and the part that does not. Put
  prices, rules and templates in insert-only versioned kinds; keep counters and statuses in small
  mutable kinds.
- **Use deltas.** Update counters with `+=` and `-=`, never by reading and setting.
- **Declare bounds.** State single-record bounds as `#[check]`, not as a read before every write.
- **Make "at most one" a key.** Make "at most one" a `#[unique]` key and write with
  `insert_or_skip`.
- **Don't delete what others look up.** Never delete what other deeds look up; mark it instead, or
  let the lookups be of a version.
- **Shard hot counters.** Cap hot counters with `hooks::Pool` rather than one contended record.

---

## 6. The three ways to cap a counter

"A coupon is used at most `cap` times" has three forms. Pick by how hot the counter is and whether
a slight overshoot is acceptable.

| | Exact, one record | Soft, a stale count | Sharded, exact |
|---|---|---|---|
| **what is held** | the coupon's record | nothing on the uses | one part of the cap |
| **takers of one coupon** | wait for each other | never wait | wait only when every part with room is busy |
| **overshoot** | none | a few, under concurrency | none |
| **cost to write** | 3 lines | 3 lines and a product decision | a parts kind and three small deeds |
| **when** | a few uses per second per coupon | the product owner accepts overshoot | many uses per second per coupon |

**1. Exact, on one record.** The counter and its cap sit on the record the deed decides on.

```rust
// the decision and the write are on one record: that record is what is held
let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
world.update(c, |c| c.used += 1);
```

**2. Soft, on a snapshot.** The uses are counted without a lock, and the staleness is declared.

```rust
let coupon = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
// snapshot: a read with no lock and no commit-time check; `miq check` lists it with this reason
let uses = world
    .snapshot(Order::filter(|o| o.coupon_id == Some(req.coupon) && o.paid), "soft cap: a few uses past the cap are accepted")
    .len();
world.ensure(uses < coupon.cap, Refuse::CouponSpent)?;
world.insert(Order::new().id(req.order).coupon_id(Some(req.coupon)).paid(true));
```

- **T1** and **T2**: two requests count 9 uses under a cap of 10.
- **T3**: both insert. 11 uses. That is the accepted anomaly, and it is the only one: only the
  snapshot's kind (`Order`) is read stale, and `coupon.cap` stays protected as any other read.

`miq check` lists the read under `accepted anomalies:` with its reason and line, and
`--deny-anomalies Wallet,Coupon` fails the run if a deed reads one of the named kinds stale.

**3. Sharded, with a pool.** The cap is split over `N` part records, each with its own bound; the
store picks a part with room, so takers spread over the parts.

```rust
use mithaq::hooks::Pool;

#[kind(in = Desk, stored_as = "parts", ids = natural)]
#[check(used <= share, refuses = Refuse::BelowUsed)]
pub struct Part {
    #[key] #[group] pub coupon_id: CouponId,
    #[key] pub part: i64,
    pub used: i64,
    pub share: i64,
}

#[deed]
pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    // the pool: this coupon's parts, each counting `used` up to its own `share`
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    // take: `used += 1` on one part with room; refuse with Exhausted where no part has room
    world.write(pool.take(Part::part, Refuse::Exhausted, |part| {
        CouponUse::new().id(req.id).coupon_id(coupon.id).part(part)   // record the part taken from
    }));
    Ok(())
}
```

| Pool call | What it writes |
|---|---|
| `pool.take(Part::part, refusal, \|part\| taken_record)` | `used += 1` on one part with room, and the taken record; no part with room: the refusal |
| `pool.give_back(Part::key(coupon, part))` | `used - 1` on that part |
| `pool.set_total_cap(cap, n, \|i, share\| Part::new()..)` | part `i` gets share `(cap + i) / n`; a part already past its new share refuses the whole change through the kind's `#[check]` |

- *Example.* A cap of 100 over 8 parts: after any sequence of takes, give-backs and cap edits, the
  eight `used` values add up to at most 100.
- The complete catalog is
  [crates/mithaq-cli/tests/sharded_pool/mod.rs](../crates/mithaq-cli/tests/sharded_pool/mod.rs).

**What the choice costs, measured.** 64 buyers taking one promotion of 5,000 uses on durable
Postgres, 1 ms away (`bench/run.sh --scenario hot-cap`, one run;
[bench/README.md](../bench/README.md) has the method):

| Design | Takes per second | Slowest take | Most uses ever seen |
|---|---:|---:|---:|
| hand-written SQL, no locks | 172 | 3.2 s | 5,028: 28 past the cap |
| hand-written SQL, `SELECT … FOR UPDATE` on the one row | 125 | 38.9 s | 5,000 |
| pattern 1, exact on one record | 650 | 0.2 s | 5,000 |
| pattern 3, the cap over 16 parts | 4,868 | 0.6 s | 5,000 |
| pattern 3, over 64 parts | 12,905 | 0.02 s | 5,000 |

- **Pattern 1 is already 5 times the hand-written lock,** because the record is held for one
  commit statement and not across round trips.
- **It is still one queue:** reach for the pool when one counter takes hundreds of writes a second.

---

## 7. Write this, not that

Each entry is a spelling that costs time, the spelling that works, and the reason.

### Keep the paths few

- **Each branch doubles the paths.** Every `if let Some(r) = world.get(..) { .. } else { .. }`
  doubles the traced paths.
- **The growth is exponential.** Four upserts in a row are 16 paths; N are 2^N, and the export's
  time and memory grow with them.
- **The export warns above 128 paths.**

```rust
// not that: 2 paths per upsert, 2^N for N of them
if let Some(t) = world.get(Total::key(req.day)) {
    world.update(t, |t| t.count += 1);
} else {
    world.insert(Total::new().day(req.day).count(1));
}

// write this: 1 path, however many follow
world.insert_or_skip(Total::new().day(req.day).count(0));   // nothing where the key is taken
world.update(Total::key(req.day), |t| t.count += 1);        // a delta, applied at the commit
```

- **Check it:** `miq show my-shop <deed>` prints `path 1 of 16` for the first form and
  `path 1 of 1` for the second.
- **Pick a value without branching** where an operator does it: `total.max(0)`, a value-level
  `if flag { a } else { b }`, `opt.unwrap_or(d)`.

### Write a selection in one call

A write over many records is one call on the selection, not a loop over its records.

```rust
let items = world.lock(RunItem::group(req.run));
items.all().for_each(|r| world.delete(r));   // not that: refused M0301 beside another holder of the group
world.delete(items.all());                    // write this
```

- **The one-call form** is checked as one write over the locked group.
- **The loop** is one write per record, and the checker does not yet count the group's lock for
  it; `miq check` says so under the refusal (`= tip:`).
- **An exception:** a `for_each` of updates under a whole-kind lock passes, and
  `world.update(sel, |r| ..)` is still the clearer spelling.

### `insert_each_joined`: over a selection, not over a request list

Over a `Sel` or a group it exports a join, held per row:

```rust
// lock_shared: read the template's group and hold it shared to the commit
let items = world.lock_shared(TemplateItem::group(req.template));
// one new record per item, each also built from the Question the item names by key
world.insert_each_joined(items.all(), |it| Question::key(it.question_id), |it, q| {
    RunItem::new().id(it.id).run(req.run).answer_ver(q.answer_ver)
});
```

Over a request's `Vec` it is the per-item loop, and that loop is the spelling to prefer, since it
refuses an absent record instead of faulting:

```rust
for it in req.items {
    let q = world.require(Question::key(it.question_id), Refuse::Missing)?;
    world.insert(RunItem::new().id(it.id).run(req.run).answer_ver(q.answer_ver));
}
```

### Running totals in a loop: an open limit

- **Not yet a fold.** A local accumulator filled inside `for item in req.items` and used after the
  loop is **not yet exported as a fold**.
- **What the design says instead.** The design repeats the later write once per item, each with
  that item's own term.

What happens depends on how the total is used:

| The total is built from | and used after the loop as | In 0.2 |
|---|---|---|
| request values (`added += line.size`) | a delta: `world.update(Bin::key(req.bin), \|b\| b.used += added)` | **safe.** Exported as one delta per item, which adds up to the same change |
| request values | a stored value: `world.insert(Receipt::new()..total(added))`, `.set(added)` | **avoid.** The design describes one insert per item holding that item's size; the code runs one insert holding the sum. The verdict is then about a different write |
| stored values read per item (`acc += sv.target`) | a stored value | **avoid**, for the same reason |
| stored values read per item | a delta | refused `M0404` |

For a total of request values, insert zero and add the total as a delta:

```rust
let mut added: Val<i64> = Val::zero();
for line in req.lines {
    world.insert(Entry::new().id(line.id).bin(req.bin).size(line.size));
    added += line.size;
}
world.insert(Receipt::new().bin(req.bin).total(0));           // the stored value starts at zero
world.update(Receipt::key(req.bin), |r| r.total += added);    // the total arrives as a delta
```

For a total of stored values:

- keep each value on its own item's record;
- fold a selection where the total is needed:
  `world.get(Answer::filter(|a| a.sheet == req.sheet)).sum(Answer::target)` is a real fold, held by
  the sheet's group.

[ROADMAP-0.3.md](ROADMAP-0.3.md#pillar-2-early-canonical-lowering) describes the fix.

### Copy the request's value, not the key you read back

A key you read back is the same value as the one the request gave you; write the request's.

```rust
let coupon = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
// not that: M0402 beside a deed that writes Coupon
world.insert(Order::new().id(req.order).coupon_id(Some(coupon.id)).paid(true));
// write this
world.insert(Order::new().id(req.order).coupon_id(Some(req.coupon)).paid(true));
```

Where a write must copy a field that can change (`room.price`), nothing special is needed: the
planner holds the record. Only the key read back from an otherwise unheld record trips this.

### `#[deed_fn]` signatures name the symbolic types

`#[deed]` rewrites its signature; `#[deed_fn]` does not. A helper that takes a request or gives an
answer spells `Sym<..>`:

```rust
// in a helper, the request and the answer are spelled in their symbolic form, `Sym<..>`
#[deed_fn]
fn redeem(world: &World<Shop>, req: Sym<PlaceOrder>) -> Result<Sym<Placed>, Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
    world.update(c, |c| c.used += 1);
    Ok(rec!(Placed { used: c.used + 1 }))
}

#[deed]
pub fn place_order(world: &World<Shop>, req: PlaceOrder) -> Result<Placed, Refuse> {
    redeem(world, req)
}
```

A helper that takes plain values takes `Val<T>`, or `impl IntoVal<T>` where callers pass literals.

### Guard every nullable field

A field of type `Option<T>` used in a comparison, a key or a copy without a guard is `M0101`.

```rust
world.update(Coupon::key(booking.coupon_id), ..);          // not that: the field may be absent
if let Some(id) = booking.coupon_id {                      // write this
    let c = world.require(Coupon::key(id), Refuse::NoCoupon)?;
    world.update(c, |c| c.used -= 1);
}
```

Comparisons written `opt == Some(v)` and `opt == None` are guarded for you.

### Reach for the whole kind last

`world.lock(K::all())` serializes every writer of `K` behind the holder. `miq check` ends with a
line naming each one, so they cannot hide:

```text
whole-kind exclusive locks: retire_coupon (Coupon)
```

Before accepting a name on that line, try in order:

1. a pinned selection (the group lock is derived);
2. `world.lock(K::group(v))`;
3. two groups in one deed ([section 4](#two-groups-of-one-kind-in-one-deed));
4. an `#[owner]`.

**`world.lock_shared(K::all())` suits a kind that is read often and written rarely.** Where the
catalog also has a writer of `K`, that writer takes the whole kind too and the deed appears on the
same line, so check the line rather than assume the lock stayed shared.

### Keep a snapshot narrow

`world.snapshot` exempts one read from protection. Three rules:

- **Snapshot the exact query** whose staleness the product accepts.
- **Give a reason** a reviewer can judge.
- **Never snapshot money, caps or stock by default.**

Gate CI with the kinds that must never be read stale:

```sh
miq check my-shop --all --controls --deny-anomalies Wallet,Coupon
```

Two limits to know:

- a write **per record** of a snapshot selection is protected, not tolerated;
- an optional field copied from a snapshot, or an answer field read from one, is still validated
  at commit.

### Let the store check its schema at startup

`Store::connect(pool)` on Postgres reads the catalog once, at startup, so a schema mistake stops
the application before the first request.

- **It refuses to start (`Fault::Schema`)** where:
  - a declared table, unique index or enforced foreign key is missing or invalid;
  - a column is `NOT NULL` with no default and no field of the kind maps to it, which would
    otherwise fail the first insert with error `23502`.
- **It records a cast** for every `String` field over a column that text does not assign to
  (`date`, `jsonb`, `numeric`, an enum), so such fields need no configuration.
- **`Store::for_test` verifies nothing;** use `connect` in production paths.
- **SQLite needs none of this:** the SQLite keeper creates its tables, unique indexes and foreign
  keys itself when it opens a file.

### Make the export fast

`miq check` runs your export binary in a debug build. Optimizing only the dependencies makes it
about three times faster with the same output:

```toml
[profile.dev.package."*"]
opt-level = 2
```

In a workspace this goes in the root `Cargo.toml`.

---

## 8. Escape hatches and honest boundaries

An escape hatch is a deliberate, visible way to say what the tool cannot derive. Each is listed in
the design or by `miq check`, so a reviewer sees it.

| Hatch | What you assert | What it costs | Where it shows |
|---|---|---|---|
| `world.snapshot(query, "reason")` | this read may be stale | the anomaly the reason names | `accepted anomalies:`, `--deny-anomalies` |
| `#[opaque] fn` | this function is pure | its inputs are held as read; its result is not reasoned about | the design (`fn` terms) |
| `#[reference(to = T, enforced)]` | the store enforces this foreign key | trust in a constraint, verified at startup by `Store::connect` | the offer, an assumption |
| `#[reference(to = T, may_be_gone)]` | a dangling key is acceptable here | readers must handle an absent target | the kind |
| `world.lock_shared(K::all())` | this deed needs the whole kind stable | every writer of `K` takes the whole kind | `miq show`; the whole-kind line once a writer exists |
| `world.lock(K::all())` | this deed needs the whole kind to itself | every other deed on `K` waits | `whole-kind exclusive locks:` |
| `#[deed(isolation = serializable)]` | run under the store's serializable isolation | retries; every writer of every kind the deed reads must be marked the same | the export refuses an unsafe mix |
| `impl Effect` + `world.send`, `hooks::state_machine`, `hooks::Pool` | an effect in another store ([section 11](#11-effects-in-another-store)); typed transitions; a sharded counter | their own declarations; for an effect, a relay to run | the design |

### Why some correct code is refused: a checker with no solver

Most verification tools hand the hard part to an SMT solver such as Z3 (a program that searches
for a proof on its own, and may time out). Mithaq does not. The checker is a fixed set of rules,
each proved sound once, and it always answers.

| What that buys | What it costs |
|---|---|
| **A small trusted base.** No solver sits between your code and the verdict; the proof rests on Lean's kernel and three standard axioms. | **Sound, and incomplete by design.** The checker accepts the patterns it has a proved rule for. A correct deed written in a shape with no rule is refused. |
| **Determinism.** The same design gets the same verdict in the same time: milliseconds for an application, about a second for dozens of broken variants. There is no solver timeout to tune and no flaky run. | **Idioms matter.** Two spellings that mean the same thing can get different verdicts ([section 7](#7-write-this-not-that)). |
| **Explainable refusals.** A refusal names a rule, a read and a write, and is drawn on your source line. | **Some shapes need an explicit escape hatch** (the table above). |

One optional hook, `hooks::ArenaPredicate` with `PredicateTrust::SmtChecked`, lets an application
declare an invariant certified by an external solver; it is then reported by name
(`SmtCheckedPredicatesValid`), never trusted silently. Nothing else involves a solver.

### The boundaries of 0.2

Each with what to do today. [ROADMAP-0.3.md](ROADMAP-0.3.md) says why each
exists and which change removes it.

| Boundary | What you see | Today |
|---|---|---|
| a loop of deletes over a locked group | `M0301` | `world.delete(sel)` |
| a running total used after a loop as a stored value | a pass about a different write | insert zero, then a delta; or fold a selection |
| a key built from a request value and an item value, `K::key(req.a, item.b)` | passes on commit-time re-checks; `unnamed locks (omitted from IR)` | lock `K::group(req.a)` and read through it |
| a key read back and copied into a write | `M0402`, with a `= tip:` naming the value | copy the request's value |
| many sequential `if let Some` | 2^N paths, an export warning | `insert_or_skip` then `update`; value-level choices |
| a fine-grained plan with no proved rule | a refusal, not a coarser pass | coarsen by hand: [the five-rung ladder](PORTING-AND-GAP-REPORT.md#while-a-gap-is-open-the-five-rung-ladder) |
| a lock over a range; a walk of unknown depth; products of stored fields | refusals | [known gaps](PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha) |
| two keepers | Postgres (built for concurrency) and SQLite (one writer at a time); any other store needs an adapter | [section 10](#10-keepers-offers-and-a-new-store-adapter); a payment gateway or object store written to from a deed is an outside store ([section 11](#11-effects-in-another-store)) |

---

## 9. The command line and reading a diagnostic

`miq` is `cargo run -q -p mithaq-cli --` in a checkout, or `miq` after
`cargo install --path crates/mithaq-cli`.

### The daily loop

```sh
miq check my-shop --all                 # export and check; every refusal; controls skipped (fast)
miq check my-shop --compact             # one line per refusal: the first look at many
miq check my-shop --deed refund,pay     # only these deeds, in full; the whole design still counts
miq show my-shop refund                 # the deed's traced paths: locks, questions, writes
miq contention my-shop                  # who can wait on whom: HOT keys, SAME keys, waiting pairs
miq explain M0301                       # a code's page: plain words, a timeline, fixes in order
miq check my-shop --all --controls --deny-anomalies Wallet,Coupon    # the close-out, in CI
```

| Flag of `miq check` | What it does |
|---|---|
| *(none)* | one `ok` / `REFUSED` line per deed, the first refusal of each drawn on your source |
| `--all` | every refusal, not only the first |
| `--only-refused` | no `ok` lines |
| `--compact` | one line per refusal: code, `file:line`, deed, what it is. Implies `--all` and `--only-refused` |
| `--deed a,b` | only these deeds, every refusal of each drawn in full |
| `--controls` | also checks each deed with one protection taken away, counted apart. A refused control is the protection doing its work |
| `--deny-anomalies KIND,..` | exit 1 where a deed reads one of these kinds stale |
| `--write-verdicts FILE` / `--since FILE` | save a baseline / say which designs are newly refused, and by which new writes |
| `--raw` | the checker's own line, for scripts |
| `--json` | the checker's answers, with every assumption a pass rests on |
| `--incremental` | answer from a cache where a design is unchanged |

- **A target** is a package (`my-shop`, exported to `target/miq/my-shop`), a directory holding an
  export, or one `.miq` file; with none, it is the package of `./Cargo.toml`.
- **A deed's line** says `ok` or `REFUSED`; a control's says `ok` or `refused` in small letters,
  because a refused control is the expected answer.

| Exit code | Meaning |
|---|---|
| 0 | everything passes |
| 1 | something is refused or was left out of the export |
| 2 | usage or a failed tool |

| Command | Use it to |
|---|---|
| `miq show PKG deed [deed..]` | see a deed's paths. Several deeds export once; `miq show target/miq/PKG deed` reads the last export with no export at all |
| `miq contention [PKG \| DIR]` | see the contention the planner predicts, before any load test ([below](#reading-miq-contention)) |
| `miq inspect DIR --deed NAME` | read one deed as the checker read it, in the design's numbers, with its locks. `miq show` is the same deed in Rust names |
| `miq explain [CODE]` | read a code's page, or list all codes |
| `miq repro CODE` or `miq repro PKG DEED` | print a forced-order race test for Postgres (`Conn::pause`) to adapt |
| `miq export PKG [--out DIR]` | export only, with controls |
| `miq test` | run the conformance suites against their recorded verdicts |

### Reading `miq contention`

`miq contention` prints, for the whole design, every lock key the commits take and who takes it,
then three summaries. An excerpt of `miq contention venue-desk`:

```text
## Each lock key: who takes it, how, from which values
Coupon row
  book_room Exclusive from id = request.coupon (set Coupon by mithaq::verb (lib.rs:209:15))
  cancel_booking Exclusive from id = Booking.coupon_id (read) (set Coupon by mithaq::verb (lib.rs:242:15))
  set_coupon_cap Exclusive from id = request.coupon (set Coupon by mithaq::verb (lib.rs:258:11))
..
## Deeds that can wait on each other (a key both take, one exclusively)
book_room <-> set_coupon_cap: Coupon row, Coupon#row, clause|coupon_below_used
..
## Hot keys: taken exclusively with no value of the request (every request of the deed shares it)

## Keys a deed takes exclusively from a request value: its requests naming the same value wait on each other (hot under a rush on that value)
SAME Coupon row: book_room (id = request.coupon)
```

- **A key's name** says what is held: `Coupon row` is the record's row lock (or a lock the deed
  takes itself, `claims it`), `Coupon#row` a lock on the record's key, `Booking(day,room_id)` a lock
  on a group, a bare `Note` the whole kind, `clause|coupon_below_used` the records a `#[check]`
  covers. `from` says which values pick the key: `request.coupon`, a value read
  (`Booking.coupon_id (read)`), or `the kind (no value)`.
- **A waiting pair** (`book_room <-> set_coupon_cap`) is two deeds that can queue behind each
  other: a booking and a cap change on the same coupon. A deed paired with itself queues behind its
  own other requests.
- **`HOT`** is a key every request of a deed takes with no value of the request: a whole kind, a
  constant. Every request of that deed queues on it, whatever it asks. The venue desk has none;
  `add_note` with a whole-kind lock reads `HOT Note row: add_note (the kind (no value))`.
- **`SAME`** is a key taken from a request value: requests naming the same value queue on it,
  different values do not. Harmless until a rush lands on one value: a flash sale on one coupon.

It is a prediction from the planner's index, not a measurement: it says who *can* wait, not how
often. [Designing for Mithaq](DESIGNING-FOR-MITHAQ.md#step-1-measure) uses it to rank the deeds to
redesign.

### Reading a refusal without `--raw`

A refusal is drawn like a compiler error. This one is for a loop of deletes:

```text
REFUSED  clear_run_loop
error[M0301]: `clear_run_loop` changes a `RunItem` while `count_items` decides on it
    = note: lock 0 of count_items: holds this `RunItem` (lock) from here to its commit (src/lib.rs:232)
    = writer holds: on `RunItem`: lock 0 (lock on group (run_id), src/lib.rs:266); the lock it skips
      is on group (run_id) (it holds a lock on the same, and the checker does not count it for this write)
    = tip: the write is a loop over `RunItem` records (`sel.for_each(|r| world.delete(r))`) ..
    = interleaving (schematic: built from the rule, not a recorded run)
        T1  count_items     count_items locks the RunItem, reads it and decides
        T2  clear_run_loop  clear_run_loop writes that RunItem and commits, without waiting for the lock
        T3  count_items     count_items commits a decision made on the value it read at T1
    = help, in order of preference:
        1. make clear_run_loop wait: ..
    = rule: LockingDiscipline / writerNotLocked (kind RunItem)   `miq explain M0301`
```

Read it in this order:

1. **The headline** names the deed to change and the deed it disturbs. For `M0301` and `M0302`
   the deed to change is the *writer*, which may not be the deed you were editing.
2. **`= writer holds:`** answers "I locked it; why is it refused?". It says what the writer holds
   on the kind and what the skipped lock is on: `no lock on Coupon; the lock it skips is on group
   (owner_id)` means take that group; `it holds a lock on the same, and the checker does not count
   it for this write` means the spelling of the write is the problem.
3. **`= nested read:`** (under `M0404` and `M0405`) says whether a read is nested inside a write,
   once per record written, or inside a precondition, and names the fix for each.
4. **`= tip:`** is a one-line rewrite when the tool recognizes the shape.
5. **`= help`** lists fixes in order of preference. Try them in order.

`M0500` names its declaration in the headline (``does not keep declaration `reference 9` (a
reference to another kind)``) and its page says what each kind of declaration asks.

### The summary lines

| Line | Meaning | Act on it |
|---|---|---|
| `deeds: 12 ok, 1 refused` | the verdict | fix the refused |
| `controls: 13 broken variants refused, 7 ok` | with `--controls`. A control that passes means another protection already covers that read | review the ones that pass |
| `accepted anomalies:` | every `world.snapshot`, with its reason and line | review each reason; gate with `--deny-anomalies` |
| `unnamed locks (omitted from IR): 3 across 2 deeds` | the store takes locks the design could not name, so the proof does not count them; details in `spans.json` under `unnamed_locks` | make the lock nameable, usually by locking a group |
| `whole-kind exclusive locks: deed (Kind), ..` | each deed that holds a whole kind | justify or narrow each |
| `warning: deed .. traced N paths (more than 128)` | the deed branches too much | [keep the paths few](#keep-the-paths-few) |

---

## 10. Keepers, offers, and a new store adapter

**No store's name appears in the planner, the exporter or the checker.**

- Everything they know about a store enters through what its keeper declares.
- A test in `mithaq-planner` (`the_planner_names_no_store`) scans the planner's source and fails on
  a store's name.

The pieces:

| Piece | Where | What it is |
|---|---|---|
| `Arena` | `mithaq` | the part of the world one keeper keeps. Every kind names its arena |
| `Keeper` | `mithaq-planner` | a store's name, its `Offer`, its name for each kind, and an optional `StoreView` |
| `Offer` | `mithaq-planner` | what the store can do, in three parts. `realizes` maps each generic `Need` (`ConditionalLanding`, `Uniqueness`, `ExclusionByKey`, `HoldInputs`) to the mechanism that meets it. `uniques`, `nullable`, `foreign_keys` and `bounds` list the constraints it enforces. `mechanisms` (`Mechanisms { pessimistic, optimistic, structural, schema_evolutions }`) names whatever it runs beyond those |
| `Deployment` | `mithaq-planner` | which keeper keeps each arena. Deployment configuration, never in a deed |
| `ArenaOffer` | `mithaq-ir` | the offer as exported beside the design: the lock forms, validations and constraints of each arena, per protection family, with relative costs. Built from the `Offer` alone |
| `StoreView` | `mithaq-planner` | the store's own view of a commit, which the lock plan is built with: its group writes, the questions its own guards keep, the records a conditional write already holds |
| `KeeperKind` | `mithaq` | what `#[store(keeper = ..)]` records: `Postgres`, `Memory`, or `Custom("name")` for any other keeper |

**The planner picks protection only from what the keeper offers.**

- A store with no locks gets no pessimistic plan.
- A store with no unique index gets no structural credit for uniqueness.
- A second test (`a_weak_keeper_gets_only_what_it_declares`) gives the exporter a keeper that
  declares almost nothing and checks that it is credited with exactly that.

### The keepers that ship

| | `mithaq-pg` | `mithaq-sqlite` | the in-memory runner |
|---|---|---|---|
| **store** | PostgreSQL | SQLite, a file or in memory | a map in the process |
| **declare** | `#[store(keeper = postgres)]` (the default) | `#[store(keeper = sqlite)]` | any store |
| **open** | `Shop::connect(pool)` | `Shop::sqlite("shop.db")`, `Shop::sqlite_in_memory()` | `Shop::in_memory()` |
| **how a request commits** | one read round trip, then one commit statement that takes the planned locks, re-checks and writes | one `BEGIN IMMEDIATE` transaction in WAL mode: the database's single write lock is held from the first read to the commit | one request at a time |
| **locks it offers** | all five forms, as row locks and advisory locks: requests on different records run together | all five forms, each met by the one write lock: one writer at a time, whatever the plan | none needed |
| **validations** | read, precondition, read-set and granule validation; version and parent-version compare-and-set | read, precondition, read-set and granule validation | — |
| **constraints** | unique keys (partial ones too), foreign keys | unique keys, foreign keys | checked in memory |
| **owed work across stores (outbox), schema evolutions** | yes | not offered | — |
| **use it for** | concurrent production workloads | embedded and single-node applications; tests against a real database file | unit tests in microseconds |

**The two database keepers declare different offers, and the same deeds are checked against
each.**

- **`mithaq-sqlite` declares only what one writer at a time gives it** and leaves out what it does
  not run, so the planner never plans a mechanism SQLite lacks.
- **Its test catalog** (`crates/mithaq-sqlite/tests/desk.rs`):
  - passes `mithaq-check` on SQLite's own offer;
  - has its broken controls refused;
  - keeps every invariant with 16 threads racing on one database file.

### Proposing a new adapter

Take MySQL, FoundationDB or TiKV. An adapter is done when it has all of this:

1. **Declare the keeper.** A function like `mithaq_pg::postgres(tables, uniques) -> Keeper` or
   `mithaq_sqlite::sqlite(..)`: the store's name and an `Offer` that lists only what the store
   really does. The export derives the `ArenaOffer` from it and from nothing else:

   | You declare | The design is told the arena offers |
   |---|---|
   | `realizes[ExclusionByKey]` | the lock forms `key`, `tuple`, `wholeKind`, `fieldScoped`, `listPerItem`, and `granuleValidation` |
   | `realizes[ConditionalLanding]` | `readValidation`, `preconditionValidation` |
   | `realizes[Uniqueness]`, or any `uniques` | `unique` (`uniqueFiltered` with `nullable` ones) |
   | any `foreign_keys` | `referenceOnWrite`, `referenceIntegrity` |
   | `mechanisms` | exactly the names listed: `readSetValidation`, `versionCas`, `parentVersionCas`, `raises`, `rises`, schema evolutions |

   *Example.* A store with optimistic transactions and no blocking locks realizes
   `ConditionalLanding` and `Uniqueness`, lists `readSetValidation`, and leaves `ExclusionByKey`
   out. The planner then plans validations and never a lock.
2. **Name it.** `#[store(keeper = my_store)]` takes any name (`KeeperKind::Custom("my_store")`);
   an extension trait like `PostgresStore` or `SqliteStore` gives every store its `deployment` and
   its constructor.
3. **Implement `StoreView`** where the store has guards of its own (five methods); otherwise
   leave `Keeper::view` empty, as the SQLite keeper does.
4. **Run a request.** Take at least the planned locks, read, decide, re-check what must be
   re-checked, and write all or nothing.
   - `mithaq-pg` does it through the `Store` trait of `mithaq-runtime`, with compiled read plans
     and commit statements.
   - `mithaq-sqlite` is the short one to read first, because a store with one writer at a time
     needs only a transaction around the deed.
5. **Meet the store contract.** [ASSUMPTIONS.md](ASSUMPTIONS.md) is the specification:
   - `valid`: locks exclude, a commit is all or nothing;
   - `ReadsAfterLocks`: lock, then read; or read, then re-check everything under the locks;
   - `HeldToLanding`, `GroupOfValuedAtLanding`, and the rest a design can report.

   **The store must take at least every lock the design claims.** Taking more is slower and
   sound; taking fewer voids the proof.
6. **Set up or check the schema at startup**: every declared kind, unique key and enforced
   reference exists in the store before the first request (`Store::connect` checks Postgres's
   catalog; the SQLite keeper creates what is missing).
7. **Prove it by tests.**
   - The deeds of a small catalog pass `mithaq-check` on *your* offer and their broken controls
     are refused.
   - Racing threads or connections keep every invariant.
   - For a store with real concurrency, the tests Postgres passes:

   | Test | What it shows | Postgres's version |
   |---|---|---|
   | forced-order races | under `Planned` the breaking order cannot happen; under `Unprotected` it does | [tests/races](../tests/races/src/lib.rs) |
   | lock contract | the store really holds each planned lock, read from the store's own lock table | [lock_contract.rs](../crates/mithaq-pg/tests/lock_contract.rs) |
   | store and IR parity | every lock the store takes is in the design, or is left out for a listed reason | [lockplan_shadow.rs](../crates/mithaq-pg/tests/lockplan_shadow.rs) |
   | the lock grid | holder against writer against key shape, cell by cell | [lock_grid.rs](../crates/mithaq-cli/tests/lock_grid.rs) |

- **Open an issue first,** with the offer you intend to declare, before writing the runner: the
  offer decides what the planner may plan, and it is the part worth agreeing on first.
- **What 0.3 adds for adapter authors** is listed in
  [ROADMAP-0.3.md](ROADMAP-0.3.md#pillar-5-more-stores-and-a-keeper-ecosystem).

---

## 11. Effects in another store

A deed commits in one database. Some commands must also act somewhere else: charge a card at a
`PaymentGateway`, put a file in an object store, delete it later. Those writes cannot commit
together with the database.

Mithaq records such a write with the decision, in the same commit, and a **relay** sends it
afterwards. A command that rolls back leaves nothing to send.

This section explains the model. The how-to, one recipe per case (a charge, a deadline, an avatar,
an approval with its stamped PDF, webhooks, timeouts, an adapter of your own), is in
[the porting guide](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes).

### The idea, in one timeline

`book_paid_room` books a room and owes a charge at the gateway:

1. **T1:** `book_paid_room` commits, in one database transaction, the `Booking`, a `Payment`
   record whose `settled_at` is empty, and a row saying "charge payment 7 at the gateway".
2. **T2:** the relay claims that row and sends the charge, keyed by the payment's id.
3. **T3:** the gateway answers "charged". The relay runs the deed `confirm_payment`, which sets
   `settled_at`. The effect is over.

If T1 rolls back (the room was taken), there is no row and nothing is ever sent.

| Term | What it is | In the example |
|---|---|---|
| **effect** | a write this application asks another store to make, declared once by type | `PayForBooking` |
| **step** | the write itself, of a kind kept in the other store | `Charge::insert(..)` at `Payments` |
| **mark** | a record here, written in the same commit, that says the effect is in flight | the `Payment` whose `settled_at` is empty |
| **outside store** | a store a deed never commits in, declared with what it promises | `#[store(keeper = gateway, once_per_key, readable)] Payments` |
| **adapter** | the code that talks to an outside store (`OutsideStore`), given at startup | a gateway client wrapped in `impl OutsideStore` |
| **relay** | the loop that sends owed steps and runs the deeds that end them | `app.relay().spawn()` |
| **ending deed** | an ordinary deed that closes the effect: completes it, undoes it, or flags it | `confirm_payment`, `cancel_unpaid_booking`, `flag_stuck` |

### The four answers to silence

**Silence** is the hard case: the relay sent the step and got no answer (a timeout, a lost
response). The charge may or may not have happened. Every plan starts by saying what to do then,
and there is no default.

| First word of the plan | What it means | The store must declare | Example |
|---|---|---|---|
| `keep_asking(lease)` | send again, `lease` after each silence, until the store answers; never undo on silence | `once_per_key` | a charge under an idempotency key |
| `give_up_after(d)` | the store makes no first commit from `d` on; from `d` the relay asks it once more (a resend under the same key, or a read by key) and ends on that answer | `honours_deadline`, and `once_per_key` or `readable` | a payment link that expires |
| `cancel_first()` | on silence the relay sends a cancel by the same key; the first to land refuses the other, and the endings run on the cancel's answer | `cancel_wins` | "void" by the key before "create" |
| `nothing_to_undo()` | nothing here is undone, whatever the store answers | nothing | deleting an object; an email |

**Why the choice matters.** Undoing on silence at a store that keeps its own pace:

1. **T1:** `book_paid_room` commits the booking and the owed charge.
2. **T2:** the relay sends the charge. The gateway charges the card, and the response is lost.
3. **T3:** a timer sees no answer and undoes: the booking is cancelled.
4. **T4:** the gateway's webhook arrives. The card was charged for a booking that no longer exists.

**Silence is never an answer.** Under `keep_asking`, `give_up_after` and `cancel_first`, no
ending runs on a row whose step is unanswered: at a bound the relay asks the store first (the next
resend; the ask at the deadline; the cancel) and the ending runs on what it says, late if the store
stays silent (`stuck_after` still runs at its bound, for a person). Only `nothing_to_undo()` ends on
silence, where nothing depends on the answer. An undo runs only on a definite rejection
(`undone_on_rejection_by`): there is no undo at a bound. Asking again at a store not declared
`once_per_key` does not compile
(`crates/mithaq/tests/ui/effect_keep_asking_not_once_per_key.stderr`):

```text
error[E0277]: `Mail` is not declared to act at most once per key, so asking it again could act twice
   = note: if the store deduplicates by key, declare it: `#[store(.., once_per_key)]`; otherwise choose `.give_up_after(..)` or `.cancel_first()`
```

### Scenario 1: pay for a booking

Quoted from `tests/features/src/pay_for_booking_send.rs`, which compiles, passes the checker, and
runs on Postgres with the relay (`tests/features/tests/pay_for_booking_relay.rs`).

1. **Declare the outside store and the kind kept there.** The properties are what the gateway
   really does: a second charge with the same key does nothing new, and a charge can be read back.

   ```rust
   #[store(keeper = gateway, once_per_key, readable)]
   pub struct Payments;

   /// The step: a charge at the gateway, keyed by our payment id (its idempotency key).
   #[kind(in = Payments, ids = natural)]
   pub struct Charge {
       #[key]
       pub id: PaymentId,
       pub amount: i64,
   }
   ```

2. **Declare the effect once.** `Step` is what is sent, `Mark` is the in-flight record here, and
   `plan` is a chain: the answer to silence first, then the endings.

   ```rust
   pub struct PayForBooking;
   impl Effect for PayForBooking {
       type Step = Charge;
       type Mark = Payment;
       fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
           e.keep_asking(Duration::from_secs(30)) // the relay asks again after 30 s without an answer
               .open_while_absent(Payment::settled_at)
               .open_while_absent(Payment::flagged_at)
               .done_by(confirm_payment)
               .undone_on_rejection_by(cancel_unpaid_booking)
               .stuck_after(Duration::from_secs(86_400), flag_stuck)
       }
   }
   ```

   | Call | Means |
   |---|---|
   | `.open_while_absent(Payment::settled_at)` | the effect is in flight while this field is empty |
   | `.done_by(confirm_payment)` | the deed that completes it once the store said yes |
   | `.undone_on_rejection_by(cancel_unpaid_booking)` | the deed that undoes this side when the store definitely said no |
   | `.stuck_after(1 day, flag_stuck)` | the deed that flags it for a person if it is still open after a day |
   | `.done_within(d, deed)` | a completion due by a bound: at once on the store's answer; at the bound, on the answer the relay asks for first (only after `nothing_to_undo()` on silence, outcome `AtBound`) |

3. **Send it from a deed** with `world.send(effect, step, mark)`. The step and the mark commit with
   the booking, or not at all.

   ```rust
   #[deed]
   pub fn book_paid_room(world: &World<Records>, req: BookPaidRoom) -> Result<(), Refuse> {
       world.insert(Booking::new().id(req.booking).room(req.room).price(req.price));
       world.send(
           PayForBooking,
           Charge::insert(Charge::new().id(req.payment).amount(req.price)),
           Payment::insert(Payment::new().id(req.payment).booking(req.booking).amount(req.price)),
       );
       Ok(())
   }
   ```

4. **Write the ending deeds** as ordinary deeds. A request that implements `FromEnded` can be built
   by the relay from what it knows (the mark's key, the time), so the relay runs that deed itself.

   ```rust
   impl FromEnded for ConfirmPayment {
       fn from_ended(e: &Ended) -> Option<Self> {
           Some(ConfirmPayment { payment: e.key::<PaymentId>()?, at: e.at() })
       }
   }

   #[deed]
   pub fn confirm_payment(world: &World<Records>, req: ConfirmPayment) -> Result<(), Refuse> {
       let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
       world.ensure(payment.settled_at.is_none() && payment.flagged_at.is_none(), Refuse::NotOpen)?;
       world.update(payment, |p| p.settled_at.set(req.at));
       Ok(())
   }
   ```

- **No in-flight record:** `type Mark = NoMark`, sent with `NoMark`
  (`crates/mithaq-cli/tests/effect_forms.rs`).
- **The older API,** `hooks::OutboxEntry` and `world.outbox`, is deprecated. `pay_for_booking`
  written with it exports byte for byte the same design (`tests/features/tests/pay_for_booking.rs`).

### A check on a kind kept in another store

A `#[check]` belongs to the store that holds its kind, and is kept by that store's keeper. For a
kind kept in an outside store, the runtime tests the check on the record about to land, just
before it calls the adapter. It is never tested in the deciding database's commit.

```rust
#[kind(in = Payments, ids = natural)]
#[check(amount > 0, refuses = Refuse::BadAmount)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
    pub amount: i64,
}
```

`book_paid_room` sends `Charge { amount: price - discount }`. With a price of 100 and a discount
of 100:

1. **T1:** `book_paid_room` commits the booking, the payment and the owed charge of 0.
2. **T2:** the relay takes the row and tests `amount > 0` on the charge. It fails, so the step is
   `Rejected("BadAmount")`. The gateway is not called.
3. **T3:** the relay runs the effect's rejection ending, `cancel_unpaid_booking`.

A deed that decides in the outside store itself (`World<Payments>`) is refused with the check's
code instead, and nothing lands: there, the write is the decision.

**The trade-off.** A check of a sent step fires after the decision has committed: the booking
existed between T1 and T3. A refusal you want before the commit belongs in the deed:
`world.ensure(req.price > req.discount, Refuse::BadAmount)?`.

**Only a check on the record's own fields is kept.** The keeper tests a check on the record it is
writing, with nothing else to read. A check that reads other records (another kind, a selection)
is not kept: `miq check` leaves every deed writing the kind out with `M0010`, "the keeper of
`Payments` cannot check it when the record is written". Check it in the deed instead.

Tested in `tests/features/tests/outside_check.rs`.

### Running the relay

The relay runs in the application's process, on a thread of its own (a deed's run is not `Send`).
Quoted from `tests/features/tests/pay_for_booking_relay.rs`:

```rust
let r = relay(&app).every(Duration::from_millis(20)); // relay(&app) is app.relay()
let stop = r.stopper();
let thread = r.spawn();
// ..
stop.stop();
thread.join().expect("the relay's thread stops").expect("the relay starts");
```

| Knob | Default | What it sets |
|---|---|---|
| `.every(d)` | 1 s | the wait between two passes |
| `.holding(d)` | 30 s | how long a claim holds a row; every send is cut at the hold minus 5 s (`.send_timeout()`) |
| `.claiming(n)` | 64 | how many rows one pass claims at most |
| `.left_to_app()` | | the ending deeds the relay cannot run (their request has no `FromEnded`): the application requests them |
| `.step(now)` | | one pass, for tests: claimed, sent, ran, ended, faults |

**Timeouts and deadlines nest.** Whenever a bound's ending runs, the answer of every send of its
row is already recorded. Each level sits inside the one above:

| Level | Set by | Rule | Checked |
|---|---|---|---|
| send timeout `s` | the relay: the hold minus 5 s (25 s by default) | an adapter may only declare a shorter bound of its own (`answers_within`) | the relay cuts every send at `s` as silence; it refuses to start where an adapter declares `>= s` |
| row hold `H` | `.holding(d)` (30 s) | `s < H` | the relay refuses to start where `H` is 5 s or less |
| effect bound `B` (`done_within`, `give_up_after`, `stuck_after`) | the effect's plan | `B >= H + lease` under `keep_asking(lease)`, else `B > H`; a `done_within` after `give_up_after(d)` `B >= d + H`, after `cancel_first()` `B >= 2H` | `miq check` refuses `B <= lease` (both in the plan); the relay refuses the rest as it starts, naming both values |

The 5 s margin is a fixed time, not a fraction of the hold: it covers recording the answer and the
drift between two relays' clocks, and neither grows with the hold. The sends of one pass share
their rows' claim, so a send is not started when less time is left than the adapter's own bound.

A bound's ending never races a send of its row. With `.nothing_to_undo().done_within(60 s, sweep)`:

1. **T1 (55 s):** the relay claims the row until 85 s and sends the step.
2. **T2 (60 s):** the bound comes. Another relay cannot claim the row: its claim runs to 85 s.
3. **T3 (62 s):** the store answers "done"; the relay records it and releases the row.
4. **T4 (next pass):** the row is landed, so `sweep` runs with the outcome `Landed`, not `AtBound`.

The ending can run up to `s` after its bound (here at 62 s, not 60 s), never while the send is in
flight. That holds because the claim is the only way to the row, and a send always ends inside it.

**What the relay guarantees,** each tested in `pay_for_booking_relay.rs`:

- **No send without a commit.** A row is written only by its opener's commit. A request that rolls
  back sends nothing.
- **Asked again under the same key.** Under `keep_asking`, silence three times then "charged" is
  four sends and one charge.
- **No ending on silence.** Under `give_up_after`, a charge whose answer was lost at 55 s is asked
  about at the 60 s deadline: made at 56 s, it answers `Landed` and the booking is kept; not made,
  `PastDeadline`, and the seat is released. Under `cancel_first`, the silence sends a cancel by the
  key, and the ending waits for its answer (`crates/mithaq-runtime/src/relay.rs`, its tests).
- **One relay at a time per row.** Rows are claimed with `FOR UPDATE SKIP LOCKED` and a lease. Two
  relays over 40 rows make 40 charges. A relay that dies mid-send leaves its row to another once
  the lease passes.
- **Bounds run.** A charge with no answer for a day gets `flag_stuck`, and is not sent again.

How each of these meets a row of [ASSUMPTIONS.md](ASSUMPTIONS.md#outside-stores-and-the-relay) is
written in the module comment of [`mithaq-pg`'s relay](../crates/mithaq-pg/src/relay.rs).

### The webhook pattern

Many gateways also call you back (a webhook) when a charge settles. The handler is yours; it runs
the same ending deed as the relay:

```rust,ignore
// ignore: the HTTP framework and the event's parsing are yours; only the last line is Mithaq's
async fn on_payment_settled(event: GatewayEvent) -> Result<(), Error> {
    let req = ConfirmPayment { payment: PaymentId(event.idempotency_key), at: event.settled_at };
    app.run(confirm_payment, req).await?; // Ok(Err(Refuse::NotOpen)) when already settled
    Ok(())
}
```

**Why `confirm_payment` must `ensure` the payment is still open.** Webhooks are delivered more than
once, and the relay may see the same charge land:

1. **T1:** the relay sends the charge; the gateway charges it and answers "charged".
2. **T2:** the relay runs `confirm_payment`: `settled_at` is set.
3. **T3:** the gateway's webhook for the same charge arrives; the handler runs `confirm_payment`.
4. **T4:** the gateway retries the webhook (it got no 200 in time); the handler runs it again.

Without the `ensure`, T3 and T4 each settle the payment again and move `settled_at`. With it, they
are refused `NotOpen`, and the handler can answer the gateway with success all the same.

A deed whose request does not implement `FromEnded` is listed by `relay.left_to_app()`: the relay
never runs it, so a webhook (or a poll) must. Until it does, the row waits for its next bound.

### Writing an adapter for your own payment gateway

An adapter is a type that implements `OutsideStore` for one declared store.

1. **Declare only what the gateway really does.** Each property is a promise the design relies on.

   | Property | The store's promise | It allows |
   |---|---|---|
   | `once_per_key` | a second request with the same key does nothing new (an idempotency key) | `keep_asking` |
   | `readable` | a record can be read back by its key | a deed's read of it, such as `world.snapshot(File::key(k), ..)` |
   | `written_once` | a write over an existing key is refused | uniqueness by key |
   | `honours_deadline` | no first commit after the deadline a request names | `give_up_after` |
   | `cancel_wins` | a cancel by the key refuses a later create | `cancel_first` |
   | `version_match` | a write may name the version it read, and lands only while it is current | the read-set validation of a deed deciding in the store that replaces the one record it read; a step replacing a snapshot-read record at the version read, kept where it lands (see "Replacing an object") |

   **`honours_deadline` is kept by the service, not the adapter.** For an effect planned
   `give_up_after(d)`, the relay names the deadline on every landing it sends
   (`Landing::deadline()`: the row's `opened_at + d`, in µs of the runtime's clock); from the
   deadline on it sends the same landing once more (or reads the record by key, at a store not
   `once_per_key`) to learn whether the step was made, and the service must make nothing new. An adapter offering `honours_deadline` must pass it to the
   service, so that the service itself refuses to act after it: a payment gateway's request
   expiry, say, set no later than the deadline (allow for drift between the two clocks). Checking
   the deadline only in the adapter is not enough: a request received at 55 s whose answer is lost
   may still be committed by the service at 61 s, after the relay's ask at 60 s was answered
   `PastDeadline` and the booking released.
   An adapter that cannot pass a deadline to its service must not offer `honours_deadline`.
   Answer a refusal for the deadline `Rejected("PastDeadline: ..")`, and a resend of a write made
   before the deadline `Landed`.

2. **Implement `OutsideStore`.** `offer` states the properties; `land` makes one write and maps
   the gateway's result to an `Answer`.

   ```rust,ignore
   // ignore: `GatewayClient` and its results stand for your gateway's own SDK
   impl OutsideStore for MyGateway {
       type Arena = Payments;
       fn offer(&self) -> mithaq_planner::Offer {
           mithaq_planner::promised(mithaq::Promises { once_per_key: true, readable: true, ..Default::default() })
       }
       async fn land(&self, write: Landing, _now: i64) -> Answer {
           let (Some(key), Some(Value::Int(amount))) = (write.key_text(), write.get("amount")) else {
               return Answer::Rejected("not a charge".into());
           };
           match self.client.charge(&key, *amount).await {           // key = the idempotency key
               Ok(_) => Answer::Landed,                               // made now, or made before under this key
               Err(GatewayError::Declined(why)) => Answer::Rejected(why), // definitely not made
               Err(_) => Answer::Silence,                             // a timeout, a 5xx: unknown
           }
       }
   }
   ```

   | Answer | Return it only when | The relay then |
   |---|---|---|
   | `Landed` | the write is made, now or earlier under the same key | runs the completion |
   | `Rejected(why)` | the store definitely did not act | runs the undo, if the plan has one |
   | `Silence` | anything else: a timeout, a lost response, an unclassified error | asks again (`keep_asking`), from the deadline (`give_up_after`), or sends a cancel (`cancel_first`); never ends on it. Only after `nothing_to_undo()` it waits for a bound |

   A store offering `cancel_wins` also receives `Landing::Cancel { kind, key }`: answer `Landed`
   where the cancel stands (and refuse a later create with the key), `Rejected` only where the
   create was made first.

   **When unsure, answer `Silence`.** A wrong `Rejected` undoes a booking whose card was charged
   (the timeline above). A wrong `Silence` costs one more send, which `once_per_key` absorbs.
3. **Override `read`** where the store reads one record cheaply. The default searches `records`,
   the whole listing.
4. **Give it at startup.** The application refuses to start without it, or when its offer gives
   less than the store declares (`crates/mithaq-pg/tests/outside_stores.rs`):

   ```rust,ignore
   // ignore: `pool`, `gateway` and `objects` are built by your startup code
   let app = Shop::connect(pool).with(gateway).with(objects).await?;
   ```

   ```text
   the kind `File` is kept in the outside store `Media`, and no adapter keeps it: start the application `.with(..)` an adapter whose `Arena` is `Media`
   ```

5. **Test it with failures on purpose.** `mithaq_runtime::fakes` has a gateway and an object store
   that lose answers and decline by seed; `pay_for_booking_relay.rs` shows how to wrap one.

### The object-store adapter: `mithaq-objects`

`mithaq-objects` keeps an outside store on any backend of the `object_store` crate: memory, a local
directory, an S3-compatible store, and GCS or Azure per that crate. A record of kind `File` at key
`k` is the object `File/<k>`, so a key must be one path segment (no `/`).

**A server upload goes through staging**, so a commit never carries the bytes, only a blob id:

1. The handler puts the bytes at `staging/<blob id>` with `objects.stage(bytes)` and gets the id.
2. The deed sends the step with that id: `File::insert(File::new().key(k).staged(blob).size(n))`.
3. The relay sends it: the adapter copies the blob to `File/<k>` only if nothing is there, then
   removes the staged copy.

**A crash at any point leaves at most an orphaned staged blob:**

| Crash or answer | What is left | What happens next |
|---|---|---|
| before step 2 commits, or the deed refused | a staged blob | swept |
| between the copy and the removal | the object, and the staged blob | the resend finds the object with the same bytes: `Landed` |
| the copy made, its answer lost | the object | the resend finds it: `Landed`, one object |
| another object already at the key | both | `Rejected("ObjectExists")`, the undo runs, the blob is swept |

`objects.sweep_staged(age, now)` removes staged blobs older than `age`. **Keep `age` longer than the
effect's `stuck_after`:** a blob swept before its step lands makes the step `StagedMissing`.

**A direct upload** (the client puts the bytes itself): `objects.upload_url(kind, key, expires_in)`
(feature `cloud`) signs a URL for `PUT File/<k>`. A deed then confirms it. Quoted from
`crates/mithaq-objects/tests/relay_pg.rs`:

```rust
#[deed]
pub fn confirm_upload(world: &World<Shop>, req: ConfirmUpload) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "an object is written once, and only this application removes it").ok_or(Refuse::NotUploaded)?;
    world.insert(Upload::new().key(req.key).size(f.size));
    Ok(())
}
```

- **It reads with `world.snapshot`.** No lock or validation protects a read of another store while
  the deed commits here. Where some deed deletes `File`, a plain `require` is refused
  (`readElsewhere`).
- **The key comes from the request,** not from the record read back (a copied key is refused,
  `readsFact`).
- **Sweep the uploads never confirmed.** `objects.older_than("File", age, now)` lists the keys
  older than `age`; send a delete for each one you hold no record of.
- **Keep that `age` longer than the URL's expiry plus the time a confirmation may take,** or a slow
  client's upload is removed under it.

**A delete** is an effect too, idempotent: an object already gone is `Landed`.

```rust
pub struct RemoveFile;
impl Effect for RemoveFile {
    type Step = File;
    type Mark = Removal;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30)).open_while_absent(Removal::removed_at).done_by(file_removed)
    }
}
// in the deed `detach`:
world.send(RemoveFile, File::delete_if_present(req.key), Removal::insert(Removal::new().key(req.key)));
```

**Replacing an object.** A replace writes new bytes at a key that may already hold an object.
It has three forms.

1. **Blind replace**, sent as a step: the object is overwritten, whatever is there. Quoted from
   `crates/mithaq-objects/tests/replace_pg.rs`:

   ```rust
   world.send(SetAvatar, File::put(File::new().key(req.key).staged(req.blob).size(req.size)), Change::insert(Change::new().id(req.id).file(req.key)));
   ```

   The relay sends it after the commit; the adapter overwrites `File/<k>` with the staged blob. A
   resend after silence lands once: the staged blob is gone after the first landing, and an object
   at the key is `Landed`.

2. **Versioned replace**, by a deed deciding in the object store itself (`World<Media>`):

   ```rust
   #[deed]
   pub fn retouch(world: &World<Media>, req: Retouch) -> Result<(), Refuse> {
       let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
       world.ensure(f.size > 0, Refuse::Empty)?;
       world.update(f, |f| f.staged.set(req.blob));
       Ok(())
   }
   ```

   The runtime sends the replace with the version it read (`version_match`), so it lands only
   where the object still stands as read:

   - T1 `retouch` reads `File/u1` at version v1 and decides to replace it;
   - T2 another writer replaces `File/u1`, now v2;
   - T3 `retouch`'s replace names v1: the store refuses it (`VersionMismatch`), and the request
     fails with nothing landed. Without the condition, T3 would silently discard T2's object.

   The checker credits this as the deed's read-set validation, **in this shape only**: the deed
   reads one record by key and, on every path that writes, only sets fields of that record. A
   deed deciding there that deletes what it read (no conditional delete), reads two records, or
   writes another is refused. The deed runs with `app.run(retouch, ..)`, as any deed the
   application's `app!` lists does, once the application is started `.with(..)` the store's
   adapter; without one the call is `Fault::Outside`, naming the store.

3. **Versioned replace sent from a deed deciding in the database**, at the version of a snapshot
   read. Example: `approve_invoice` decides in the database (the invoice is open, the approver may
   approve it) and replaces the invoice's PDF in the object store with the approved copy, at the
   version it read. Quoted from `crates/mithaq-objects/tests/versioned_step_pg.rs`, where the deed
   is `trim`:

   ```rust
   let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
   world.ensure(f.size > 0, Refuse::Empty)?;
   world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(req.size).version(f.version)), Swap::insert(Swap::new().key(req.key)));
   ```

   with `ReplaceFile` planned `keep_asking(..).done_by(swapped).undone_on_rejection_by(swap_refused)`.
   The relay sends the replace after the deed's commit, naming the version read:

   - T1 the deed reads `File/k` at v1 (a snapshot), decides, and commits its mark `Swap/k`;
   - T2 another writer replaces `File/k`, now v2;
   - T3 the relay sends the replace naming v1: the store refuses it (`VersionMismatch`), and the
     effect's rejection ending `swap_refused` runs. The deed's decision is undone, never applied
     to v2. Had nothing changed, the replace lands once and `swapped` runs.

   The exporter conditions the step on that version (`ifVersion: r0.3 key .0`, docs/MITHAQ-IR.md),
   and the checker keeps the copied version where the step lands. `miq check` says so under the
   deed (`kept at landing: ..`), and the pass rests on the named assumption
   `stepLandsOnlyAtItsVersion` ([ASSUMPTIONS.md](ASSUMPTIONS.md)). It credits exactly this shape:

   - the read is a snapshot (`world.snapshot`, its staleness declared), never a plain
     `world.require`/`world.get`: with a plain read the deed is refused as before
     (`readNotLocked` at the precondition and at the outbox entry);
   - the step replaces the record read (same kind, same key), carrying its `version` field as read;
   - the store declares `version_match`, and the effect has a rejection ending
     (`undone_on_rejection_by`);
   - every other value of the step reads only what the deed keeps (a copied `f.size` is refused).

   **When to decide in the store instead** (`retouch`, form 2): when the decision must hold at the
   replace itself, not be undone after it. Form 3 commits the deed first and may undo it later:
   between T1 and T3, other deeds see the mark (`Swap/k` open) and the decision as made. Use it
   where the deed also writes the database (the approval, the mark) and an undo by the rejection
   ending is an acceptable outcome; decide in the store where the replace is the whole decision.
   The relay refuses to send a replace naming its field `version` without a version (a fault,
   never a blind overwrite).

**Reads.** A deed's read by key is one `HEAD` of `File/<k>`. A selection over the store lists every
object: its cost grows with everything the store holds, so read by key.

**Which backend gives what** (from the crate's docs; only memory and the local directory run in
this repository's default tests):

| Backend | conditional create (`written_once`, `once_per_key`) | `version_match` | signed upload URL |
|---|---|---|---|
| memory | yes | yes | no |
| local directory | yes | no | no |
| S3-compatible | with conditional put by ETag configured (`S3ConditionalPut::ETagMatch`) | with `ETagMatch` | yes |
| GCS, Azure (per `object_store`'s docs; not tested here) | yes | yes | yes |

The S3-compatible test is gated on environment variables
([TESTING.md](TESTING.md#effects-in-another-store-family-06)); it has not been run against a real
server in this repository.

**How backend errors become answers:**

| Backend result | Answer |
|---|---|
| done; `NotFound` on a delete | `Landed` |
| `AlreadyExists` on an insert | `Landed` with the same bytes, else `Rejected("ObjectExists")` |
| `Precondition` or `NotFound` on a replace naming a version (the object moved, or is gone) | `Rejected("VersionMismatch")`, unless the object holds the staged bytes (a resend): `Landed` |
| `PermissionDenied`, `Unauthenticated`, `InvalidPath`, `NotSupported`, .. | `Rejected` |
| `Generic` (a network or server error), a timeout (10 s by default), anything else | `Silence` |

`Generic` counts as silence because it also covers an HTTP refusal the backend does not classify.
That is the safe side: the step is sent again, and the conditional create lands it at most once.

### Limits

| Limit | Example | Today |
|---|---|---|
| **Postgres only.** The outbox table and the relay exist in `mithaq-pg` alone | an application on `mithaq-sqlite` that sends a charge | run it on Postgres; SQLite's offer lists no outbox |
| **The outbox keeps keys as JSON text** | `mark_key` holds `[["id",{"Text":"…"}]]` | fine for the relay; a native key layout is on the [roadmap](ROADMAP-0.3.md#pillar-5-more-stores-and-a-keeper-ecosystem) |
| **Bounds are whole seconds** | `.done_within(Duration::from_millis(1500), ..)` | `miq check` leaves the deed out as `M0008` ("no path that commits"); only `miq show <deed>` prints why: "`.done_within(..)` takes whole seconds (the design stores seconds), not 1.5s" |
| **`version_match` protects two shapes** | a deed deciding in the database that reads a `File` with a plain `world.require` and sends a replace naming its version: refused (`readNotLocked`) | decide in the object store and replace the one record read (`retouch`); or read it with `world.snapshot` and send the replace at the version read (form 3, `trim`) |
| **A selection lists the whole store** | `world.get(File::filter(..))` over an object store | read by key |
| **An undo runs only on a rejection** | there is no `.undone_within(..)` (removed in fx/14: the checker never accepted its deed, `Sagas / endingKind`) | one completion that tells the outcomes apart, plus `undone_on_rejection_by` ([recipe 2](PORTING-AND-GAP-REPORT.md#recipe-2-a-payment-that-must-not-land-after-a-deadline)) |
| **A silent store delays the ending** | a gateway down from the deadline on: the relay asks again each row hold, and `close_reservation` runs late, on the answer | `stuck_after(..)` hands it to a person |
| **One effect per deed, no chains** | an ending deed that sends a refund: `M0700`, `Sagas / opensAndEnds` | chain the effects in your workflow ([recipe 8](PORTING-AND-GAP-REPORT.md#recipe-8-sagas-of-several-steps)); the other gaps are [listed there](PORTING-AND-GAP-REPORT.md#gaps-what-does-not-fit-yet) |

---

## 12. Observing requests

A service is told of each request it runs: one `Outcome` per request, given to the observer it
attaches where it starts the application. A deed's author writes nothing for it.

```rust
use mithaq_pg::observe::Log;   // one line per request on standard error
use mithaq_pg::{Pool, PostgresStore as _, Strategy};

// beside `.with(adapter)`, before the `.await`
let app = Shop::connect(Pool::new(&url, Duration::ZERO)).observed_by(Log).await?;
// a test handle, the same way
let test = Shop::for_test(Pool::new(&url, Duration::ZERO), Strategy::Locking).observed_by(Log);
```

Your own observer implements `mithaq_pg::observe::Observer` (`decided(&self, &Outcome)`, and
`wants_lock_waits()` to time the locks). These are two lines `Log` printed for a coupon with one use
left, redeemed twice (`crates/mithaq-pg/tests/observe.rs`):

```text
deed=redeem decided=case:ok landing=compiled attempts=1 retried=[] trips=4 statements=3 took=2586us locks=[Coupon#row|00000000-0000-0000-0000-0000000000c1[x]:210us,coupons 00000000-0000-0000-0000-0000000000c1[for no key update]:91us,coupons 1,00000000-0000-0000-0000-0000000000c1[write]:95us] logged=[coupon:00000000-0000-0000-0000-0000000000c1,amount:300]
deed=redeem decided=refused:Exhausted landing=- attempts=1 retried=[] trips=1 statements=1 took=67us locks=[] logged=[coupon:00000000-0000-0000-0000-0000000000c1,amount:300]
```

| Field of `Outcome` | What it is |
|---|---|
| `deed` | the deed's name |
| `decided` | `Case(variant)` (the answer's case, or `ok`), `Refused(code)` (a precondition's code, never the values it carries), `OutsideType` (refused at the boundary), `Failed(why)` (the runtime's own fault) |
| `locks` | each lock the commit took, in order, and how long it waited for it. Empty unless the observer asks (`wants_lock_waits`) |
| `trips`, `statements` | round trips to the store (prepares included) and statements sent (`BEGIN` and `COMMIT` included) |
| `attempts`, `retried` | how many times the request ran, and why each retry happened |
| `landing` | how the writes landed: `Nothing`, `Compiled` (the path's compiled commit), `Filled` (its values from the model), `Slow(why)` |
| `took` | the request's time in the runtime: deciding, its round trips and its retries |
| `logged` | the request fields marked `#[logged]`, by name, in order, and nothing else |

**`#[logged]`.** A request's fields are excluded by default: a request carries card tokens,
e-mail addresses and free text, and an observer usually writes to a log that outlives them. Mark
the fields that are safe to keep:

```rust
#[derive(Request)]
pub struct Redeem {
    #[logged]
    pub coupon: CouponId,
    pub card_token: String,   // never told to the observer
    #[logged]
    pub amount: i64,
}
```

**What it costs.** With no observer attached, a request pays one branch. With one, it counts the
statements, clones the `#[logged]` values and calls `decided` once; a panic in the observer is
caught and dropped, so it cannot change an answer. Asking for lock waits sends the commit's timed
copy instead: the same statements, each lock timed around it (`clock_timestamp`), in a function of
its own made once per shape (`land_<hash>_t`), whose waits come back with the commit's answer.

`miq contention` ([section 9](#reading-miq-contention)) predicts who can wait on whom before you
deploy; `locks` measures it after.

---

## 13. Reading map

| Document | Read it for |
|---|---|
| [ONBOARDING.md](ONBOARDING.md) | this guide: the model, the idioms, the pitfalls |
| [PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md) | the step-by-step loop for porting an application, the refusal-to-fix table, every authoring form, how to report a gap |
| [DESIGNING-FOR-MITHAQ.md](DESIGNING-FOR-MITHAQ.md) | phase 2 of a port: redesigning deed by deed for lighter protection, each change proved by a twin test, and the catalogue of redesigns |
| [ROADMAP-0.3.md](ROADMAP-0.3.md) | why 0.2 has the limits it has, and how 0.3 removes them |
| [ARCHITECTURE.md](ARCHITECTURE.md) | the parts, the headline theorems, what is proved and what is only tested |
| [ASSUMPTIONS.md](ASSUMPTIONS.md) | every named assumption a pass can rest on: the store's contract |
| [GLOSSARY.md](GLOSSARY.md) | every term, with an example and the nearest familiar term |
| [MITHAQ-IR.md](MITHAQ-IR.md) | the text format of a design and the checker's own commands |
| [TESTING.md](TESTING.md) | which test guards what, and how to add a case |
| [../crates/mithaq-objects/README.md](../crates/mithaq-objects/README.md) | the object-store adapter: its writes, its backends, its features |
| [../README.md](../README.md) | the coupon race and its fix, the comparison with other tools, the measurements |
| [../bench/README.md](../bench/README.md) | the benchmark: its method, three scenarios, every mode and what the numbers do not say |
| [../AGENTS.md](../AGENTS.md) | the gates to run for each kind of change to this repository |
| `cargo doc -p mithaq --open` | the rustdoc, which is authoritative over every guide |
