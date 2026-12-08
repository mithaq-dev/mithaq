# Onboarding: from zero to idiomatic Mithaq 0.2

This guide takes you from an empty crate to idiomatic, proved deeds in about 30 minutes. Every code snippet compiles against this repository, and every CLI verdict and lock line is quoted from a live `miq` run.

| Goal | Read |
|---|---|
| First passing deed & test in 10 minutes | [§1. Your first deed in 10 minutes](#1-your-first-deed-in-10-minutes) |
| Declarations, handles, verbs, read semantics | [§2. The authoring surface](#2-the-authoring-surface) |
| Lock ladder, phantoms, lock-free playbook, capped counters | [§3. Thinking in Mithaq: locks, phantoms & monotonicity](#3-thinking-in-mithaq-locks-phantoms--monotonicity) |
| Sharp idioms, escape hatches, honest 0.2 boundaries | [§4. Write this, not that](#4-write-this-not-that) |
| Errors (`Fault`), subtle semantics, & 0.2 idempotency status | [Error handling & `Fault` taxonomy](#error-handling--fault-taxonomy) · [Subtle semantics callouts](#subtle-semantics-callouts) |
| `miq` workflow, refusals, contention, production logs | [§5. Daily workflow & production visibility](#5-daily-workflow--production-visibility) |
| Payment gateways, object stores, outbox relay | [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md) |
| SQLite keeper or implementing a new store adapter | [KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md) |
| Production Postgres (PgBouncer, TLS, `no_ddl`, relay ops, deploys) | [PRODUCTION-POSTGRES.md](PRODUCTION-POSTGRES.md) |

A **deed** is a state-changing Rust command; a **kind** is a table of records kept in one atomic store (an **arena**) managed by a **keeper** (`mithaq-pg` or `mithaq-sqlite`). See [GLOSSARY.md](GLOSSARY.md) for every term and [ARCHITECTURE.md](ARCHITECTURE.md) for the Lean 4 checker internals.

---

## 1. Your first deed in 10 minutes

You need **Rust 1.82+** and the Linux x86_64 `mithaq-check` binary ([CHECKER.md](CHECKER.md)). Checking and in-memory tests need no database; Postgres is only required when you connect to Postgres.

**1. Install the tools** (from a checkout of this repository):

```sh
scripts/get-mithaq-check.sh                # installs & verifies mithaq-check in ~/.local/bin
cargo install --path crates/mithaq-cli     # installs `miq`
```

**2. Create a crate beside the checkout** (outside the Mithaq workspace, or Cargo rejects the nested package):

```sh
cargo new --lib my-shop && cd my-shop
```

**3. Configure `Cargo.toml`** (assuming `../mithaq` is the checkout):

```toml
[dependencies]
mithaq         = { path = "../mithaq/crates/mithaq" }          # #[store], #[kind], #[deed]
mithaq-runtime = { path = "../mithaq/crates/mithaq-runtime" }  # in-memory runner
mithaq-pg      = { path = "../mithaq/crates/mithaq-pg" }       # Postgres keeper
mithaq-cli     = { path = "../mithaq/crates/mithaq-cli" }      # export_main

[dev-dependencies]
tokio = { version = "1", features = ["full"] }

[[bin]]
name = "my-shop-export"      # always <package>-export: `miq check` invokes it
path = "src/bin/export.rs"
```

**4. Add the export binary** (`src/bin/export.rs`):

```rust
use mithaq_pg::PostgresStore as _;

fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&my_shop::Shop::catalog(), &my_shop::Shop::deployment())
}
```

**5. Write your first deed** (`src/lib.rs`):

```rust
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

#[kind(in = Shop, stored_as = "coupons", ids = natural)]
pub struct Coupon {
    #[key] pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse { NoCoupon, CouponSpent }

#[derive(Request)]
pub struct UseCoupon { pub coupon: CouponId }

#[deed]
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
    world.update(c, |c| c.used += 1);
    Ok(())
}

app! {
    pub Shop {
        kinds: [Coupon],
        deeds: [use_coupon],
    }
}
```

**6. Check it and inspect the derived plan:**

```text
$ miq check
exported 1 deeds to …/my-shop/target/miq/my-shop/whole.miq (…)
ok       use_coupon
ok       whole
deeds: 1 ok, 0 refused
```

Run `miq show use_coupon` to see every traced path and derived lock on your source lines (`lock Coupon src/lib.rs:.. (derived)`), or `miq check --controls` to verify that stripping the derived lock and commit-time validation triggers `error[M0402]` on your source span.

**7. Run business tests in memory** (`tests/first.rs`):

```rust
use mithaq_runtime::{InMemoryStore as _, Seed};
use my_shop::*;

#[tokio::test]
async fn the_second_use_is_refused() {
    let app = Shop::in_memory().with(Seed::new().put(Coupon { id: CouponId(7), cap: 1, used: 0 }));
    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await.unwrap(), Err(Refuse::CouponSpent));
}
```

**8. Connect to Postgres (or SQLite):** Mithaq does not run migrations; `connect` validates your schema against your `#[kind]` declarations at startup and refuses to boot on a mismatch:

```sql
CREATE TABLE coupons (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL);
```

```rust
use mithaq_pg::{Pool, PostgresStore as _};

let app = Shop::connect(Pool::connect(&url)?).await?;
let out: Result<(), Refuse> = app.run(use_coupon, UseCoupon { coupon: CouponId(7) }).await?;
```

For embedded SQLite, switch to `#[store(keeper = sqlite)]`, depend on `mithaq-sqlite`, and open with `Shop::sqlite("shop.db")` ([KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md)).

---

## 2. The authoring surface

### Declarations

| Attribute | Target | Purpose |
|---|---|---|
| `#[store(keeper = postgres)]` | unit struct | Declares an arena and its keeper (`postgres`, `sqlite`, `memory`, or custom name) |
| `#[kind(in = Store, stored_as = "t", ids = ..)]` | struct | Record kind. `ids`: `fresh` (never reused), `natural` (reusable after delete), `store` (store-generated), `counter(K::f)` |
| `#[key]` | field(s) | Primary key; multiple fields form a composite key `K::key(a, b)` |
| `#[group]` | field | Grouping field generating `K::group(v)` over all matching records, present or future |
| `#[owner]` | field | Immutable parent key; children are written through `held.owned::<Child>()` |
| `#[unique]`, `#[unique(f1, f2)]`, `#[unique(by = f(field))]` | field / struct | Store-enforced unique index generating `K::by_<field>(v)` |
| `#[index(f1, ..)]` | struct | Secondary index declaration; created by SQLite (`<table>_<cols>_idx`) and expected for pinned filter lookups |
| `#[reference(to = T)]` | field | Foreign key (`enforced`, `enforced, deferred`, or `may_be_gone`) |
| `#[check(expr, refuses = E::V)]` | struct | Store-enforced per-record bound, e.g. `#[check(used <= cap, refuses = Refuse::BelowUsed)]` |
| `app! { pub Store { .. } }` | module | Registers `kinds`, `deeds`, and optional `constraints` / `arena_predicates` on the catalog |
| `#[deed]`, `#[deed(isolation = serializable)]` | fn | Traced command: `fn(&World<Store>, Req) -> Result<Ans, Refuse>` |
| `#[deed_fn]` | fn / method | Shared helper traced inline with its caller |
| `#[opaque]` | pure fn | Untraced pure logic (pricing, hashing); inputs are protected as read, result is opaque |

Scalars are `i64`, `String`, `bool`, `Instant`, and `Option<T>`, wrapped in newtypes with `#[derive(Stored)]` (`#[stored(fresh)]`, `#[stored(ordered)]`, `#[stored(arithmetic)]`). Enums derive `Finite`; DTOs derive `Request`, `Item`, `Answer`, and `Rejection`. See [PORTING-AND-GAP-REPORT.md §2](PORTING-AND-GAP-REPORT.md#2-model-each-table-as-a-kind-and-each-domain-scalar-as-derivestored) for every form.

### The handles

`Query<K, _>` describes records without reading (`K::key(k)`, `K::by_<unique>(v)`, `K::group(v)`, `K::filter(|r| ..)`, `K::all()`). `Rec<K>` is a single read record (`room.price`). `world.hold(K::key(k))` yields `Held<K>`—an exclusive key lock without reading, used solely for `held.owned::<Child>()`. Multi-record handles differ in four ways worth memorizing once:

| Method | `Sel<K>` (read) | `OwnedSel<K>` (held group slice) | `Group<K>` (held group/owner) | `Whole<K>` (held kind) |
|---|---|---|---|---|
| **Obtained from** | `world.get(filter)`, `sel.filter`, `whole.all()` | `group.filter`, `group.all()` | `world.lock(group)`, `held.owned::<K>()` | `world.lock(K::all())` |
| `.is_empty()`, `.len()`, `.sum(K::f)`, `.any(p)` | yes | yes | yes | yes |
| Universal predicate | `.all(p)` | `.all(p)` | **`.all_match(p)`** | **`.all_match(p)`** |
| All records | — | — | `.all()` → `OwnedSel` | `.all()` → `Sel` |
| `.first(..)` / `.last(K::f)` | `.first(K::f)` / `.last(K::f)` | `.first()` (after `.order_by`) or `.first_by(K::f)` | `.first(K::f)` / `.last(K::f)` | `whole.all().first(K::f)` |
| `.order_by(K::f)`, `.desc()`, `.limit(n)`, `.one()` | `.one()` | all | `.one()` | — |
| `.get(key)` / `.insert(rec)` | — | — | yes / yes (group filled) | yes / yes (`insert_or_skip`) |
| `world.update` / `world.delete` target | yes | yes | yes | yes |

Watch three sharp edges: `.first()` takes no argument on `Query`/`OwnedSel` and a field on `Sel`/`Group`; `.all()` is a boolean predicate on `Sel`/`OwnedSel` but returns all records on `Group`/`Whole` (use `.all_match(p)` there); never iterate with `for r in sel`—write `world.update(sel, ..)` or `world.delete(sel)`.

### The five verbs

| Verb | Forms | Semantics |
|---|---|---|
| **read** | `world.get(query)` | `Option<Rec<K>>` for key/unique queries, `Sel<K>` otherwise |
| **check** | `world.require(one_query, err)?`, `world.ensure(cond, err)?` | Guard a record's existence or predicate; refuses on failure |
| **lock** | `world.lock(target)`, `world.lock_shared(target)`, `world.hold(key)` | Explicit exclusive/shared lock on key, `K::group(v)`, or `K::all()` |
| **write** | `insert`, `insert_or_skip`, `insert_or_same`, `put`, `insert_each`, `insert_each_joined`, `update`, `delete`, `write(hook)` | Buffered writes applied atomically at commit; `+=` / `-=` emit deltas |
| **snapshot** | `world.snapshot(query, "reason")` | Explicitly tolerated stale read (no lock/validation; reported by `miq check`) |

Ordinary Rust control flow (`if`, `match`, `if let`, `let .. else`, `for item in req.items`, `&&`, `||`, `!`) is traced automatically. `.unwrap()` and `.expect()` are compile errors inside `#[deed]` because a panic would hide a path.

### Optional values and pre-commit read semantics

An optional symbolic value is `Val<Option<T>>` (not `Option<Val<T>>`): construct with `v.some()` or `None` (or `Val::<Option<T>>::none()` when unconstrained), unwrap branch-free with `opt.unwrap_or(d)`, guard with `opt.ok_or(Refuse::Missing)?`, or branch with `if let Some(x) = opt`.

**Every read sees the database state before this deed's own writes.** Inserts, updates, and deletes land together at commit, on both Postgres and the in-memory runner:

```rust
world.insert(Entry::new().id(req.id).bin(req.bin).size(req.size));
let n = world.get(Entry::filter(|e| e.bin == req.bin)).len(); // does NOT count the new entry
```

Track local counts or totals in variables rather than reading back your own writes.

---

## 3. Thinking in Mithaq: locks, phantoms & monotonicity

### The lock ladder

You rarely write explicit locks, but understanding the ladder the planner climbs explains every diagnostic and lets you design contention out up front:

| Rung | Held | Derived from / written as | Who waits |
|---|---|---|---|
| **none** | nothing | monotonic write (delta, insert-only lookup, `#[check]`, `#[unique]`) | nobody |
| **validation** | nothing (commit re-check) | precondition over a read field | nobody waits; conflicting request retries |
| **record / per-item** | one key, or one per list item | `world.require(K::key(..))` or `world.lock(K::key(..))` | writers of that key |
| **group** | all records with field value `v` (present & future) | `K::filter(\|r\| r.f == req.v)` or `world.lock(K::group(v))` | writers into/out of that group |
| **owner / region** | parent key covering all children | `#[owner]` + `world.hold(Parent::key(k)).owned::<Child>()` | writers of that parent's children |
| **whole kind** | every record of the kind | `world.lock(K::all())` / `world.lock_shared(K::all())` | every writer of the kind |

**Why group locks beat row locks on phantoms.** Suppose `book_room` checks `Booking::filter(|b| b.room_id == req.room && b.day == req.day).is_empty()` and inserts a booking. At T1, no booking row exists to lock. Without a group lock, Tariq and Layla both see empty results and both insert. Mithaq synthesizes a phantom-free advisory lock on the tuple `(room 10, day 3)`, so Layla waits for Tariq's commit, sees the new booking, and refuses cleanly.

### Shared, exclusive, intent, and two groups in one deed

- **Shared** locks admit other readers and exclude writers. **Exclusive** locks exclude everyone on that granule.
- **Intent** locks solve the cross-granularity problem: when `count_items` holds group `run R`, a deed `resize_item` updating one item by primary key never named `run R`. The planner automatically adds `lock .. groupOf(..) shared intent` on `resize_item` so it conflicts with `count_items` while allowing concurrent item updates on different keys to run in parallel. A writer bypassing a held granule is refused with `M0301`.

A deed can hold one group exclusively and write another group of the same kind without escalating to `K::all()`:

```rust
#[deed]
pub fn rerun(world: &World<Shop>, req: Rerun) -> Result<(), Refuse> {
    let new_items = world.lock(RunItem::group(req.new_run));     // exclusive on new_run
    world.delete(RunItem::filter(|r| r.run_id == req.prev_run)); // intent on prev_run
    new_items.insert(RunItem::new().id(req.id).run_id(req.new_run).size(1));
    Ok(())
}
```

Both keys are acquired in one sorted pass (taking one exclusive lock if `new_run == prev_run`). Note that an intent lock is well-formed beside an *exclusive* lock on the same grouping, not a *shared* one, so the planner upgrades `lock_shared` to exclusive in that shape.

**Deadlock-free lock order** is enforced statically: whole kind before group before record, and request-named locks before read-dependent locks (`M0306`). Any cycle across deeds is refused at build time (`M0305`).

### Designing for no lock at all (monotonicity)

A deed needs zero locks whenever no concurrent write can invalidate what its decision rests on:

1. **Use commuting deltas:** `world.update(Wallet::key(req.user), |w| w.balance += req.amount)` exports as `locked: false`—concurrent top-ups never block or lose updates. (Returning the new balance *does* read the row and therefore locks it.)
2. **Push single-row bounds to `#[check]`:** `#[check(used <= cap, refuses = Refuse::BelowUsed)]` lets cap-editing deeds skip reading `used`.
3. **Make "at most one" a `#[unique]` key** and write with `world.insert_or_skip(..)`.
4. **Split mutable state from immutable versions (insert-only per-item lookups):** put prices, templates, and rules in insert-only versioned kinds:

   ```rust
   #[kind(in = Shop, stored_as = "spec_versions", ids = natural)]
   pub struct SpecVersion { #[key] pub spec: SpecId, #[key] pub version: i64, pub target: i64 }

   #[deed]
   pub fn grade(world: &World<Shop>, req: Grade) -> Result<(), Refuse> {
       for item in req.items {
           let sv = world.require(SpecVersion::key(item.spec, item.ver), Refuse::Missing)?;
           world.insert(Answer::new().sheet(req.sheet).spec(item.spec).target(sv.target));
       }
       Ok(())
   }
   ```

   When other deeds only `insert` `SpecVersion` records (never update or delete), `grade` passes **completely lock-free** (the checker's *found-lookup* route), for both single-field and composite keys. The moment you add a deed that edits `target` or deletes versions, Mithaq automatically adds `perItem(.., [0, 1]) shared` locks so both catalogs stay sound—the first is simply lock-free. Design rule: **changing something means inserting a new version, never mutating an old one.**
5. **Prefer empty-check against deleters:** `sel.is_empty()` needs no lock against deeds that only delete (`FiniteStore`).
6. **Shard hot counters** with `hooks::Pool` instead of serializing on one row.

### Three ways to cap a counter

| Pattern | Held | Overshoot | When to use |
|---|---|---|---|
| **1. Exact, one record** (`c.used < c.cap`, `c.used += 1`) | coupon row | none | tens to hundreds of uses/s per coupon |
| **2. Soft, `world.snapshot`** (count `Order` stale) | nothing on orders | a few under concurrency | product accepts slight overshoot; gate critical kinds with `--deny-anomalies` |
| **3. Sharded, `hooks::Pool`** (`N` `Part` records + `#[check(used <= share)]`) | one free part (`SKIP LOCKED`) | **none** | hot promotions (thousands of takes/s) |

Pattern 3 in full:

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
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    world.write(pool.take(Part::part, Refuse::Exhausted, |part| {
        CouponUse::new().id(req.id).coupon_id(coupon.id).part(part)
    }));
    Ok(())
}
```

Use `pool.give_back(Part::key(coupon, part))` on refunds and `pool.set_total_cap(cap, n, |i, share| ..)` to resize caps (refusing via `#[check]` if any part is already over its new share). Complete catalog: [`crates/mithaq-cli/tests/sharded_pool/mod.rs`](../crates/mithaq-cli/tests/sharded_pool/mod.rs).

Measured on `hot-cap` (64 buyers racing for 5,000 uses, durable Postgres, 1 ms RTT; [bench/README.md](../bench/README.md)):

| Design | Takes/s | Slowest take | Max uses observed |
|---|---:|---:|---:|
| hand-written SQL, no locks | 172 | 3.2 s | 5,028 (**28 past cap**) |
| hand-written SQL, `FOR UPDATE` | 125 | 38.9 s | 5,000 |
| Pattern 1: exact on one record | 650 | 0.2 s | 5,000 |
| Pattern 3: `hooks::Pool` (16 parts) | **4,868** | 0.6 s | **5,000** |
| Pattern 3: `hooks::Pool` (64 parts) | **12,905** | 0.02 s | **5,000** |

---

## 4. Write this, not that

Because `mithaq-check` uses a fixed library of proved rules instead of an SMT solver, it is deterministic and fast—and two equivalent Rust spellings can produce different verdicts. Keep these 11 idioms close while authoring:

1. **Keep traced paths few.** Every `if let Some(r) = world.get(..)` doubles paths (`2^N` for `N` upserts; export warns above 128). Use value-level `.max(0)`, `opt.unwrap_or(d)`, or `if flag { a } else { b }`, and write upserts in one path:

   ```rust
   // 1 path (instead of `if let Some(t) = world.get(..) { update } else { insert }`)
   world.insert_or_skip(Total::new().day(req.day).count(0));
   world.update(Total::key(req.day), |t| t.count += 1);
   ```
2. **Write selections in one call.** `items.all().for_each(|r| world.delete(r))` is refused `M0301` beside another group holder; write `world.delete(items.all())` (same for `world.update(sel, |r| ..)`).
3. **Use `insert_each_joined` on selections, `for` loops on request `Vec`s.** Over a `Sel`/`Group`, `world.insert_each_joined(items.all(), |it| Question::key(it.question_id), |it, q| ..)` exports a per-row locked join. Over `req.items`, write a `for it in req.items` loop with `world.require(..)?` so absent records refuse cleanly instead of faulting.
4. **Running totals in a loop (0.2 limit).** An accumulator built inside `for item in req.items` is not exported as a fold yet: using request totals in a **delta** (`world.update(.., |r| r.total += added)`) is safe (each item's delta sums identically); using it in `.insert`/`set` misrepresents the write in the IR—insert `0` then apply the delta. For totals of stored values read per item, write per-item rows and fold a selection with `.sum(..)`.
5. **Copy the request's key, not the read-back key.** `Order::new().coupon_id(Some(coupon.id))` triggers `M0402` when `Coupon` is otherwise unheld and another deed writes it; pass `Some(req.coupon)` (which is the same key). Copying mutable fields like `room.price` needs no change—the planner holds the row.
6. **`#[deed_fn]` helpers spell `Sym<..>` and `Val<T>`.** `#[deed]` rewrites signatures; `#[deed_fn]` does not:

   ```rust
   #[deed_fn]
   fn redeem(world: &World<Shop>, req: Sym<PlaceOrder>) -> Result<Sym<Placed>, Refuse> {
       let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
       world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
       world.update(c, |c| c.used += 1);
       Ok(rec!(Placed { used: c.used + 1 }))
   }
   ```

   Pass scalar arguments as `Val<T>`, or `impl IntoVal<T>` when callers pass literals.
7. **Guard every nullable field.** Using an `Option<T>` field as a key or value without `if let Some(id) = booking.coupon_id { .. }` triggers `M0101`. Equality checks (`opt == Some(v)`, `opt == None`) are guarded automatically.
8. **Reach for `K::all()` last.** `miq check` prints `whole-kind exclusive locks: ...` for every deed holding a whole kind (including writers forced to match a `lock_shared(K::all())`). Before accepting one, try a pinned filter, `world.lock(K::group(v))`, two groups in one deed, or `#[owner]`.
9. **Keep `world.snapshot` narrow and gated.** Snapshot only the exact query whose staleness product accepts, give an explicit reason, and gate CI with `--deny-anomalies Wallet,Coupon`. Note that per-record writes of a snapshot selection and answer fields copied from a snapshot remain protected/validated.
10. **Always use `Store::connect` in production.** On Postgres it validates tables, unique indexes, enforced FKs, unmapped `NOT NULL` columns, and auto-detects `date`/`jsonb`/`numeric`/enum casts at startup (`Fault::Schema`). `Store::for_test` skips validation. SQLite auto-creates its schema.
11. **Speed up debug exports 3×.** Add `[profile.dev.package."*"] opt-level = 2` to your root `Cargo.toml` so `miq check` runs dependency code optimized.

### Escape hatches & 0.2 boundaries

Every deliberate bypass is surfaced in the exported design or `miq check` output:

| Escape hatch / boundary | Effect & visibility | Workaround / 0.3 status |
|---|---|---|
| `world.snapshot(q, "why")` | Tolerated stale read; listed in `accepted anomalies:` | Gate critical kinds with `--deny-anomalies` |
| `#[opaque] fn` | Pure Rust helper; arguments protected, body untraced | Pass time/rates explicitly as arguments |
| `#[deed(isolation = serializable)]` | Runs under store SSI; export refuses unsafe mixes | Must tag every writer of every read kind |
| `K::key(req.a, item.b)` composite key | Falls back to commit re-checks; `unnamed locks` | Lock `K::group(req.a)` and read through it |
| Range locks, unbounded walks, field×field products | Refused in 0.2 | Coarsen via [the five-rung ladder](PORTING-AND-GAP-REPORT.md#while-a-gap-is-open-the-five-rung-ladder) · [known gaps](PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha) · [ROADMAP-0.3.md](ROADMAP-0.3.md) |
| Keyed idempotency (`PgApp::run_keyed`) | Shipped in `mithaq-pg` (`PgApp::run_keyed`, `KeyedRequest`, `StoredResponse`, `KeyedOutcome`, atomic TTL upsert + business-`23505` replay); `#[deed(idempotency_key)]` macro attr planned for 0.3 | Call [`PgApp::run_keyed`](ERROR-HANDLING.md#5-error--replay-semantics-in-pgapprun_keyed) directly for HTTP `Idempotency-Key` |

---

## Error handling & `Fault` taxonomy

Every `app.run(deed, req)` call returns `Result<Result<Ans, Refuse>, Fault>` (`crates/mithaq-runtime/src/app.rs`):
- **`Ok(Ok(ans))`:** committed with answer `ans`.
- **`Ok(Err(refuse))`:** clean business refusal (`#[derive(Rejection)]`); zero writes applied.
- **`Err(fault)`:** infrastructure, domain, startup, or isolation fault:

| Variant | Cause |
|---|---|
| `Fault::Store(FaultDetail)` | Structured Postgres/store failure carrying `FaultKind` (`Capacity` / `Dependency` / `Constraint` / `Defect`), `sqlstate`, `constraint`, and `during_commit` |
| `Fault::OutsideType(String)` | A request field held a value outside its declared domain; no decision ran |
| `Fault::Runtime(String)` | A non-store runtime defect or exhausted retry budget prevented commit |
| `Fault::Isolation(IsolationError)` | The catalog mixed a `#[deed(isolation = serializable)]` deed with a `planned` writer of a kind it reads |
| `Fault::Schema(String)` | Startup schema validation found a missing/invalid table, unique index (`NULLS [NOT] DISTINCT`), enforced FK, missing `no_ddl` function, or unmapped required column |
| `Fault::Outside(String)` | Startup missing/under-offering outside-store adapter, or running a deed deciding in an outside store without `.with(adapter)` |

See **[ERROR-HANDLING.md](ERROR-HANDLING.md)** for the full deep dive: why domain refusals stay exhaustive inside `#[deed]` (including `#[unique]` races), SQLSTATE → `FaultKind` mapping, `is_during_commit()`, `PgApp::run_keyed`, RFC 9457 HTTP mapping, and zero-PII `DETAIL` sanitization.

---

## Subtle semantics callouts

Keep these eight sharp edges in mind once you move beyond your first deed:

1. **`&&` / `||` and `unwrap_or_else` evaluate the RHS eagerly on `Cond` / `Val`:** inside `#[deed]` and `#[deed_fn]`, `a && b` and `a || b` rewrite to `ops::and(a, || b)` / `ops::or(a, || b)`, which evaluates `rhs()` immediately on `Cond` to build a lazy decision tree—unlike plain Rust short-circuiting. Likewise, `Val<Option<T>>::unwrap_or_else(f)` runs `f()` unconditionally to build a traced `ite`. Never put `world.get`, writes, or side effects on the RHS of `&&`/`||` over `Cond` or inside `unwrap_or_else`; branch with `if a { ... }` instead.
2. **Shared-`Refuse`-enum exhaustive-tracing trap:** in `Tracing::Cover` mode, the tracer aims to reach every variant in `D::Rejection::VARIANTS`. If ten deeds share one large `pub enum Refuse`, each deed has unreachable variants, forcing the tracer into exhaustive search across skipped branches up to `MAX_RUNS` (4,096 paths). Give each deed (or tight group of deeds) a small `#[derive(Rejection)]` enum containing only the variants it can return.
3. **`world.snapshot` silent full-validation fallback:** `world.snapshot` tolerates copied scalar fields and snapshot selection predicates, **except** copying an `Option<T>` snapshot field or returning any snapshot field in `Ok(rec!(Answer { .. }))` falls back to commit-time validation of the *entire read* (`readSetValidation`, `crates/mithaq/src/snapshot.rs`), retrying on any concurrent change to that record.
4. **`#[opaque]` must be pure:** Postgres and SQLite cannot call Rust during commit-time re-checks, so they compare an `#[opaque]` helper's **inputs** and trust equal inputs give equal outputs. Never read clocks, env/config, randomness, or global state inside `#[opaque]`; pass them as explicit arguments (`req.at`, `req.rate`).
5. **`#[derive(Stored)]` on `String` vs. `uuid::Uuid`:** plain `#[derive(Stored)] pub struct FolderName(pub String)` maps to `Ty::Text` (`text` column). For a Postgres `uuid` column, mark a `String` newtype with `#[stored(key)]` / `#[stored(uuid)]` / `#[stored(fresh)]` (`Ty::Key`, `$1::uuid`), or enable `mithaq`'s optional `uuid` feature and wrap `uuid::Uuid` directly (`pub struct UserId(pub uuid::Uuid)`).
6. **Secondary indexes (`#[index]`):** declare `#[index(col1, col2)]` on `#[kind]` structs for filter columns; keepers like SQLite create them automatically so pinned queries avoid table scans.
7. **Catalog-level `app!` sections:** beyond `kinds` and `deeds`, `app!` accepts optional `constraints: [...]` and `arena_predicates: [...]` lists.
8. **Debugging races & generated SQL (`Conn::pause` + `LandingFn::replay()`):** use `Conn::pause` (via `miq repro`; requires `mithaq-pg = { ..., features = ["test-hooks"] }` in `[dev-dependencies]`, as test pause hooks are compiled out of default production builds) to deterministically freeze Connection A mid-commit while Connection B races it, and call `landing_fn.replay()` (`crates/mithaq-pg/src/conn.rs`) to emit the standalone `DO $c$ ... CREATE FUNCTION ...` + `SELECT land_<hash>(...);` block you can paste directly into `psql`.

---

## 5. Daily workflow & production visibility

### The `miq` loop

```sh
miq check my-shop --all                                         # check whole app, list every refusal
miq check my-shop --compact                                     # one-line summary per refusal
miq check my-shop --deed refund,pay                             # full diagnostics for selected deeds
miq show my-shop refund                                         # traced paths, guards, derived locks
miq contention my-shop                                          # waiting pairs, HOT & SAME keys
miq explain M0301                                               # rule explanation, timeline, fixes
miq check my-shop --all --controls --deny-anomalies Wallet,Coupon  # CI gate
```

Useful flags on `miq check`: `--only-refused`, `--write-verdicts FILE` / `--since FILE` (diff regressions against a baseline), `--incremental` (single-deed proved shortcut), `--json` (machine output + named assumptions), `--raw` (raw checker lines). Exit codes: `0` pass, `1` refused or omitted deed, `2` usage/tool error. Other subcommands: `miq inspect DIR --deed NAME` (raw IR), `miq repro CODE | PKG DEED` (scaffolds a `Conn::pause` race test), `miq export PKG --out DIR`, `miq test` (conformance suites).

### Reading a refusal without `--raw`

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

Read top-to-bottom: (1) **headline** names the deed to edit (for `M0301`/`M0302`, that is the *writer*); (2) **`= writer holds:`** tells you whether the writer lacks the lock or used a spelling the checker does not credit; (3) **`= nested read:`** (under `M0404`/`M0405`) identifies reads inside a write or precondition; (4) **`= tip:`** gives a direct one-line rewrite when recognized; (5) **`= help`** lists fixes in preference order.

Watch the summary footer: `controls:` (review any control that unexpectedly passes), `accepted anomalies:`, `unnamed locks (omitted from IR):` (details in `spans.json`), `whole-kind exclusive locks:`, and `warning: deed .. traced N paths (more than 128)`.

### Reading `miq contention`

```text
book_room <-> set_coupon_cap: Coupon row, Coupon#row, clause|coupon_below_used
SAME Coupon row: book_room (id = request.coupon)
```

- **Waiting pairs (`A <-> B`)** share a lock key taken exclusively by at least one side (a deed paired with itself queues on its own concurrent requests).
- **`HOT`** marks a key taken exclusively with no request parameter (whole kind or constant)—every request of that deed serializes behind it.
- **`SAME`** marks a key parameterized by a request value—harmless under spread load, a bottleneck under a flash rush on one key.

### Observing requests in production

Attach an `Observer` once at startup (zero code inside deeds):

```rust
use mithaq_pg::observe::Log;
let app = Shop::connect(Pool::connect(&url)?).observed_by(Log).await?;
```

```text
deed=redeem decided=case:ok landing=compiled attempts=1 retried=[] trips=4 statements=3 took=2586us locks=[Coupon#row|..c1[x]:210us,coupons ..c1[for no key update]:91us,coupons 1,..c1[write]:95us] logged=[coupon:..c1,amount:300]
deed=redeem decided=refused:Exhausted landing=- attempts=1 retried=[] trips=1 statements=1 took=67us locks=[] logged=[coupon:..c1,amount:300]
```

Each `Outcome` reports `deed`, `decided` (`Case`/`Refused`/`OutsideType`/`Failed`), `locks` (ordered lock wait times when `wants_lock_waits()` is enabled—executed via a cached `land_<hash>_t` timed function using `clock_timestamp`), `trips`/`statements`, `attempts`/`retried`, `landing` (`Nothing`/`Compiled`/`Filled`/`Slow`), `took`, and `logged`. Request fields are excluded by default so secrets and PII never leak; mark safe fields explicitly:

```rust
#[derive(Request)]
pub struct Redeem {
    #[logged] pub coupon: CouponId,
    pub card_token: String,          // never told to the observer
    #[logged] pub amount: i64,
}
```

Observer panics are caught and dropped so telemetry can never alter a commit.

---

## Where to go next

- **Production Postgres (PgBouncer, TLS, `no_ddl`, relay ops, rolling deploys):** [PRODUCTION-POSTGRES.md](PRODUCTION-POSTGRES.md)
- **Cross-store effects (payment gateways, webhooks, `mithaq-objects`, outbox relay):** [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)
- **SQLite keeper & building custom store adapters:** [KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md)
- **Porting an existing app & refusal-to-fix table:** [PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md)
- **Redesigning passing deeds for lighter locks:** [DESIGNING-FOR-MITHAQ.md](DESIGNING-FOR-MITHAQ.md)
- **Lean 4 formal core, 3-phase lock planner & TCB:** [ARCHITECTURE.md](ARCHITECTURE.md)
- **Objections & trade-offs:** [FAQ.md](FAQ.md) · **Authoritative API docs:** `cargo doc -p mithaq --open`
