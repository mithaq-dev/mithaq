# Designing for Mithaq: redesigning a port, deed by deed, with the same behaviour

You have a port that maps the original application one to one and passes `miq check`
([PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md)). This guide is phase 2: redesign it, one
deed at a time, so each deed needs the lightest protection the checker credits, ideally none, and
**behaves exactly as before**.

- **Who it is for:** a coding agent, or a person, working through a ported catalog.
- **Porting and redesigning stay separate jobs.** The port copies the original's shapes, races
  included; a redesign changes shapes, never answers.
- **Every code snippet below compiles.** Each is quoted from
  [`tests/features/tests/designing.rs`](../tests/features/tests/designing.rs), where every entry is
  a pair of modules (`e1::ported`, `e1::redesigned`, ...) and a test asserts the protection quoted
  here. Snippets marked `ignore` are code that is yours (a handler), and say so on their first line.

**Words used here** (the first three are also in [GLOSSARY.md](GLOSSARY.md); the twin words are this guide's):

| Word | Meaning | Example |
|---|---|---|
| **deed** | one command: a Rust function that reads, tests and writes | `top_up` |
| **protection** | what keeps a decision's reads true from the read to the commit | a lock on wallet `u1` |
| **validation** | a re-check at commit of what the deed read; if it changed, the request decides again | the balance read is compared again in the commit statement |
| **twin** | the deed as ported, kept beside its redesign to compare behaviour | `e1::ported::top_up` |
| **twin test** | both deeds run on the same states and requests; every answer and the final state must match | [`top_up_twin`](#3-twin-tests) |

---

## 1. The core rule

**First a faithful port, then a redesign of one deed at a time.** Every change proves that the
behaviour did not change: same answers, same refusal codes, same final state, for every request.

Three classes decide who may make a change:

| Class | What changes | Example | Who decides |
|---|---|---|---|
| **A** | the code only: same behaviour, same schema | read-then-set becomes `+=` ([4.1](#41-read-then-set-becomes-a-delta)) | the agent, with a twin test |
| **B** | the schema too, behaviour the same | one hot counter becomes a pool of parts ([4.7](#47-one-hot-counter-becomes-a-pool-of-parts)) | the agent proposes; the team approves the migration |
| **C** | behaviour | an exact cap becomes a soft cap ([4.12](#412-an-exact-cap-becomes-a-soft-cap-class-c-always-asked)); a charge moved after the commit ([4.13](#413-a-call-inside-the-handler-becomes-an-effect-class-c)) | never the agent alone: a product decision |

- **Class C is a product decision even when it is safer.** Moving a charge after the commit fixes a
  real crash window, and the client still sees a different thing: an order that exists before its
  payment does.
- **A migration (class B) carries data.** A new unique index fails on existing duplicates; a pool
  needs the existing count split over its parts. The proposal says how the data moves.

---

## 2. The agent's loop

Work one deed at a time, in this order.

| Step | You do | Done when |
|---|---|---|
| 1. Measure | read each deed's protection; rank the deeds | you have a ranked list |
| 2. Pick | take the top deed | one deed is chosen |
| 3. Find its pattern | match it to an entry of [the catalogue](#4-the-catalogue) | an entry fits, or none does and you stop |
| 4. Apply | rewrite the deed, and the schema for class B | the crate compiles |
| 5. Measure again | the same reads as step 1 | protection before and after are recorded |
| 6. Prove the behaviour | a twin test | it passes |
| 7. Report | one row per change | the row is written, the commit holds the deed and its twin test |

### Step 1: measure

Three commands give a deed's protection. `miq check` gives the verdicts and the coarsest locks;
`miq show` and `miq inspect` give the rest. A fourth, `miq contention`, says who can wait on whom.

| Command | What it shows | Example line |
|---|---|---|
| `miq check my-app --all` | verdicts; `whole-kind exclusive locks:` names each deed holding a whole kind; `accepted anomalies:` lists each stale read | `whole-kind exclusive locks: add_note (Note)` |
| `miq show my-app <deed>` | under `locks its commit takes`, each lock and the line that asks for it | `shared lock  Product  tests/features/tests/designing.rs:563` |
| `miq inspect target/miq/my-app --deed <deed>` | the `protections:` line: `readSetValidation()` is a validation at commit; `deedProtections()` is none | `protections: deedProtections()` |
| `miq contention my-app` | the planner's predicted contention: the pairs of deeds that can wait on each other, `HOT` keys (every request of a deed queues on them), `SAME` keys (requests naming one value queue on them); how to read it: [ONBOARDING §5](ONBOARDING.md#reading-miq-contention) | `HOT Note row: add_note (the kind (no value))` |

The protections, from coarsest to lightest:

| Protection | What it holds | Who waits | How it reads in `miq inspect` |
|---|---|---|---|
| **whole kind** | every record of a kind | every writer of the kind | `lock a0 k0 g2 []` |
| **owner** | one parent key, standing for its children | writers of that parent's children | a lock on the parent's key, `#[owner]` |
| **group** | every record sharing a field value, present or future | inserts, updates and deletes in the group | `lock a0 k0 g1 [in1]` |
| **record** (exclusive, or `shared`) | one record by key | writers of that record | `lock a0 k0 g0 [in1]`, `.. shared` |
| **per item** | one record per item of a request list | writers of those records | `perItem(..) shared` |
| **validation** | nothing; the read is re-checked at commit | nobody waits; a request that lost decides again | `readSetValidation()` |
| **none** | nothing | nobody | `deedProtections()` |

*Example.* `top_up` as ported (entry 1), quoted from `miq show` and `miq inspect` on
`target/tmp/designing-e1-ported`, where the test writes the export:

```text
locks its commit takes (in the whole design; a derived lock comes from the read at its line):
  none
 protections: deedProtections(optimistic=[
   readSetValidation()
 ])
```

**Rank** by two things, in this order:

1. **Coarseness:** whole kind first, then owner, group, record, per item, validation.
2. **What `miq contention` predicts:** among equals, a deed with a `HOT` key first, then one in a
   waiting pair on a whole kind, then one with a `SAME` key your traffic rushes (one coupon in a
   flash sale). Each points at an entry:

   | `miq contention` prints | Try |
   |---|---|
   | `HOT` on a counter every request writes | a pool of parts ([4.7](#47-one-hot-counter-becomes-a-pool-of-parts)), or a soft cap if the owner accepts it ([4.12](#412-an-exact-cap-becomes-a-soft-cap-class-c-always-asked)) |
   | `HOT` on a whole kind (`the kind (no value)`), or a waiting pair joined by it | a group or owner lock ([4.8](#48-a-whole-kind-lock-becomes-a-group-or-owner-lock)) |
   | `SAME` on a record a rush lands on | a pool of parts ([4.7](#47-one-hot-counter-becomes-a-pool-of-parts)) |
   | a waiting pair between a reader and a writer of a field it does not need held | split the record ([4.5](#45-split-a-record-into-its-unchanging-and-changing-parts)), or insert-only versions ([4.4](#44-edited-reference-data-becomes-insert-only-versions)) |

   It is a prediction from the design, not a measurement: how often a pair waits is still your
   knowledge of the traffic (or, in production, the `locks` of each `Outcome`:
   [ONBOARDING §5](ONBOARDING.md#observing-requests-in-production)).

### Step 7: the report

One row per change:

| Deed | Protection before | Protection after | Class | Twin test | Migration | Product questions |
|---|---|---|---|---|---|---|
| `top_up` | validation | none | A | `top_up_twin`: 200 states x 6 requests, equal | none | none |
| `set_cap` | record `Coupon`, validation | record `Coupon` | B | `set_cap_twin`: equal | add the check; existing rows must hold `used <= cap` | none |
| `redeem` | record `Coupon`, group `Order` | none, one accepted anomaly | C | not applicable: the answers differ by design | none | "may a coupon go a few uses past its cap?" |

---

## 3. Twin tests

A twin test proves that a redesign kept the behaviour.

- **Keep the ported deed as a twin.** Copy the ported module (its store, kinds and deed) into a
  test, unchanged.
- **Run both on the same generated states and requests, one at a time.** Compare every answer and
  the final state.
- **Concurrency is the checker's job, behaviour is the twin test's.** A twin test runs requests one
  at a time, so it says nothing about races; `miq check` says nothing about whether the deed still
  answers what it used to.

The repository already compares in these ways:

| Test | Compares |
|---|---|
| [`crates/mithaq-cli/tests/api_equivalence.rs`](../crates/mithaq-cli/tests/api_equivalence.rs) | two spellings of one deed, in twin catalogs: the same verdict, deed by deed and control by control |
| `bench/mithaq-app/tests/behaviour.rs`, `bench/ref-sql/tests/behaviour.rs` | the Mithaq port and the hand-written SQL on one scenario: every answer and final table |
| [`tests/features/tests/designing.rs`](../tests/features/tests/designing.rs) | each redesign below and its twin: every answer and the final state, on generated inputs |

**The example to copy** is `top_up_twin`, entry 1's test. It runs in memory, in milliseconds
(`cargo test -p mithaq-features --test designing top_up_twin`).

It needs `mithaq-runtime` and `tokio` as dev-dependencies, and one import:

```rust
use mithaq_runtime::{InMemoryStore as _, Memory, Seed};
```

Two helpers: a seeded generator, so a failing case replays from its number, and the store's
records as sorted lines, comparable across two catalogs:

```rust
/// A small deterministic generator, so a failing case replays from its number.
struct Gen(u64);
impl Gen {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// A store's records, comparable across two catalogs: one line per record, sorted.
fn state(m: &Memory) -> Vec<String> {
    let mut out: Vec<String> = m.recs.iter().flat_map(|(kind, rows)| rows.iter().map(move |r| {
        let mut fields: Vec<String> = r.iter().map(|(f, v)| format!("{f}={v:?}")).collect();
        fields.sort();
        format!("{kind} {{{}}}", fields.join(", "))
    })).collect();
    out.sort();
    out
}
```

The test:

```rust
/// The twin test of entry 1: the ported `top_up` and the redesigned one, on 200 generated states,
/// each followed by 6 generated requests run one at a time on both. Every answer and the final
/// state must be equal.
#[tokio::test]
async fn top_up_twin() {
    use e1::{ported as old, redesigned as new};
    let users = ["u1", "u2", "u3"];
    for case in 0..200 {
        let mut g = Gen(case);
        // a generated state: each user has a wallet or not, with a balance
        let (mut was, mut is) = (Seed::new(), Seed::new());
        for u in users {
            if g.below(3) > 0 {
                let balance = g.below(100) as i64;
                was = was.put(old::Wallet { user: old::UserId(u.into()), balance });
                is = is.put(new::Wallet { user: new::UserId(u.into()), balance });
            }
        }
        let (was, is) = (old::Shop::in_memory().with(was), new::Shop::in_memory().with(is));
        for step in 0..6 {
            // a generated request: any user, wallet or not; any amount, negative too
            let user = users[g.below(3) as usize];
            let amount = g.below(200) as i64 - 100;
            let a = was.run(old::top_up, old::TopUp { user: old::UserId(user.into()), amount }).await.expect("no store fault");
            let b = is.run(new::top_up, new::TopUp { user: new::UserId(user.into()), amount }).await.expect("no store fault");
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "case {case}, step {step}: the answers differ");
        }
        assert_eq!(state(&was.memory()), state(&is.memory()), "case {case}: the final states differ");
    }
}
```

- **Generate the edges.** A missing record (`NoWallet`), a negative amount, a refusal that only
  some states reach: a twin test that never reaches a refusal proves nothing about it.
- **Compare answers as text** (`format!("{a:?}")`): the two modules have their own `Refuse` types,
  and `Err(NoWallet)` prints alike in both.
- **For class B, compare what the client can see.** The two schemas differ, so compare the answers
  and a projection of the state (for a pool: the uses per coupon, not the parts).
- **It catches a wrong redesign.** With `+=` mistyped as `-=` in the redesign, `top_up_twin` fails;
  with the `#[check]` of entry 2 left out, `set_cap_twin` fails with
  `case 0, step 3: the answers differ`.

---

## 4. The catalogue

Each entry gives:

- the code before (as ported) and after (redesigned), from
  [`designing.rs`](../tests/features/tests/designing.rs);
- the protection before and after, as `miq show` and `miq inspect` print it, asserted by the test
  named;
- the contention before and after, as `miq contention` prints it, asserted by the same test
  (entries 11 and 13 have no export there, so none is quoted);
- the class, what proves the behaviour, and the trap.

| # | Pattern | Protection before | After | Class |
|---|---|---|---|---|
| [1](#41-read-then-set-becomes-a-delta) | read-then-set becomes a delta | validation | none | A |
| [2](#42-a-bound-read-before-every-write-becomes-a-check) | a bound read before a write becomes `#[check]` | record, validation | record | B |
| [3](#43-check-none-exists-then-insert-becomes-unique-and-insert_or_skip) | "none exists, then insert" becomes `#[unique]` + `insert_or_skip` | group | none | B |
| [4](#44-edited-reference-data-becomes-insert-only-versions) | edited reference data becomes insert-only versions | per item shared, validation | none | B |
| [5](#45-split-a-record-into-its-unchanging-and-changing-parts) | split a record into its unchanging and changing parts | record shared | none | B |
| [6](#46-deleting-what-others-look-up-becomes-marking-it-gone) | deleting becomes marking gone | record shared, validation | the same | A in behaviour if every reader checks the mark; the new field is B |
| [7](#47-one-hot-counter-becomes-a-pool-of-parts) | one hot counter becomes `hooks::Pool` | record, validation | none on the coupon | B |
| [8](#48-a-whole-kind-lock-becomes-a-group-or-owner-lock) | whole-kind lock becomes a group or owner lock | whole kind | group | A |
| [9](#49-get-branch-insert-becomes-insert_or_skip-and-update) | get / branch / insert becomes `insert_or_skip` + `update` | validation, 2 paths | none, 1 path | A |
| [10](#410-an-inlined-helper-becomes-an-opaque-call) | an inlined helper becomes an `#[opaque]` call | record shared, validation | the same | A |
| [11](#411-a-file-write-decide-in-the-object-store-or-at-the-version-read) | a file write: decide in the object store, or at the version read | see the porting guide | | A or C |
| [12](#412-an-exact-cap-becomes-a-soft-cap-class-c-always-asked) | exact cap becomes soft cap | record, group | none | **C** |
| [13](#413-a-call-inside-the-handler-becomes-an-effect-class-c) | a call inside the handler becomes an effect | not protected | the step commits with the decision | **C** |

### 4.1 Read-then-set becomes a delta

**Before.** The handler read the balance, added, and wrote the sum back:

```rust
// as ported: the handler read the balance, added, and wrote the sum back
#[deed]
pub fn top_up(world: &World<Shop>, req: TopUp) -> Result<(), Refuse> {
    let w = world.require(Wallet::key(req.user), Refuse::NoWallet)?;
    world.update(w, |x| x.balance.set(w.balance + req.amount));
    Ok(())
}
```

**After.** The sum is a delta, applied at the commit:

```rust
// redesigned: the sum is a delta, applied at the commit
#[deed]
pub fn top_up(world: &World<Shop>, req: TopUp) -> Result<(), Refuse> {
    world.require(Wallet::key(req.user), Refuse::NoWallet)?;
    world.update(Wallet::key(req.user), |w| w.balance += req.amount);
    Ok(())
}
```

- **Protection:** validation (`readSetValidation()`) → none (`deedProtections()`).
- **Contention** (`miq contention`): `top_up <-> top_up: Wallet row, Wallet#row` → `top_up <->
  top_up: Wallet row`. The key lock the validation held goes; two top-ups of one wallet still meet
  on the row the update writes.
- **Why it is credited:** the deed decides nothing on the old balance, and two deltas commute.
- **Class A.** Proved by `top_up_twin`; protection asserted by `e1_a_delta_needs_no_validation`.
- **The trap: answering the new value reads it back.** This deed answers the new balance, and is
  held again: record `Wallet` and validation.

  ```rust
  // the trap: answering the new balance reads it back, and the read is protected again
  #[deed]
  pub fn top_up_answering(world: &World<Shop>, req: TopUp) -> Result<Balance, Refuse> {
      let w = world.require(Wallet::key(req.user), Refuse::NoWallet)?;
      world.update(Wallet::key(req.user), |x| x.balance += req.amount);
      Ok(rec!(Balance { balance: w.balance + req.amount }))
  }
  ```

  If the original answered the balance, the redesign must too (rule 1 of
  [section 5](#5-hard-rules-for-agents)), so this deed stays held.

### 4.2 A bound read before every write becomes a `#[check]`

**Before.** `set_cap` reads `used` and tests the bound before it writes the cap:

```rust
// as ported: the bound `used <= cap` is read and tested before the write
#[deed]
pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.ensure(c.used <= req.cap, Refuse::BelowUsed)?;
    world.update(c, |c| c.cap.set(req.cap));
    Ok(())
}
```

**After.** The bound is declared once on the kind, with the same refusal code, and the deed no
longer reads `used`:

```rust
// the bound, declared once: the store refuses any commit that breaks it, with `BelowUsed`
#[kind(in = Desk, stored_as = "coupons", ids = natural)]
#[check(used <= cap, refuses = Refuse::BelowUsed)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub used: i64,
    pub cap: i64,
}
```

```rust
// redesigned: no read of `used`; the store's check answers `BelowUsed`
#[deed]
pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
    world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.update(Coupon::key(req.coupon), |c| c.cap.set(req.cap));
    Ok(())
}
```

- **Protection of `set_cap`:** record `Coupon` and validation → record `Coupon`.
- **Contention:** does not change. `set_cap <-> use_coupon: Coupon row, Coupon#row` stays, and each
  pair gains the check's key (`clause|coupon_below_used`).
- **Why the lock stays:** `use_coupon` decides on `cap` (`c.used < c.cap`), so a writer of `cap`
  must wait for it. The check removes the validation, not the lock.
- **Class B:** the store keeps a check constraint, and every existing row must already satisfy
  `used <= cap` before it is added.
- **Proved by** `set_cap_twin`; asserted by `e2_a_check_kept_by_the_store_drops_the_validation`.
- **The trap: the refusal code must be the same.** `refuses = Refuse::BelowUsed` is what the client
  saw before; a different code is class C. A check that reads other records is not kept by the
  store ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md#a-check-on-a-kind-kept-in-another-store), `M0010`).

### 4.3 "Check none exists, then insert" becomes `#[unique]` and `insert_or_skip`

**Before.** Look for the pair; insert where there is none. Following twice answers `Ok`:

```rust
// as ported: look for the pair, insert it where there is none; following twice is fine
#[deed]
pub fn follow(world: &World<Social>, req: FollowUser) -> Result<(), Refuse> {
    let same = world.get(Follow::filter(|f| f.follower == req.follower && f.followee == req.followee));
    if same.is_empty() {
        world.insert(Follow::new().id(req.id).follower(req.follower).followee(req.followee));
    }
    Ok(())
}
```

**After.** "At most one follow per pair" is a unique index, and the store decides:

```rust
// "at most one follow per pair" is now a unique index the store keeps
#[kind(in = Social, stored_as = "follows", ids = natural)]
#[unique(follower, followee)]
pub struct Follow {
    #[key]
    pub id: FollowId,
    pub follower: UserId,
    pub followee: UserId,
}
```

```rust
// redesigned: the store's unique index decides; nothing where the pair is taken
#[deed]
pub fn follow(world: &World<Social>, req: FollowUser) -> Result<(), Refuse> {
    world.insert_or_skip(Follow::new().id(req.id).follower(req.follower).followee(req.followee));
    Ok(())
}
```

- **Protection:** group `Follow` (the pair `(follower, followee)`) → none.
- **Contention:** `follow <-> follow: Follow(followee,follower)`, with `SAME
  Follow(followee,follower)` → no pair and no key: two follows of the same pair no longer queue; the
  unique index decides.
- **Class B:** a unique index. **Clean the existing duplicates first,** or the index cannot be
  built; the migration says which row of each duplicate stays.
- **Proved by** `follow_twin`; asserted by `e3_a_unique_index_replaces_the_group_lock`.
- **The trap: `insert_or_skip` answers `Ok` where the pair exists.** It fits only an original that
  also answered `Ok`. An original that refused (`AlreadyFollowing`) keeps its read and its group
  lock: the refusal is what the client sees.

### 4.4 Edited reference data becomes insert-only versions

**Before.** A new price overwrites the old one, so every order line holds the price it copies:

```rust
#[deed]
pub fn place_order(world: &World<Shop>, req: PlaceOrder) -> Result<(), Refuse> {
    for line in req.lines {
        let p = world.require(Price::key(line.product), Refuse::NoPrice)?;
        world.insert(OrderLine::new().order(req.id).product(line.product).amount(p.amount));
    }
    Ok(())
}

// as ported: a new price overwrites the old one
#[deed]
pub fn set_price(world: &World<Shop>, req: SetPrice) -> Result<(), Refuse> {
    world.require(Price::key(req.product), Refuse::NoPrice)?;
    world.update(Price::key(req.product), |p| p.amount.set(req.amount));
    Ok(())
}
```

**After.** One record per price ever set; each line names the version the client was shown:

```rust
// one record per price ever set; none is updated or deleted
#[kind(in = Shop, stored_as = "price_versions", ids = natural)]
pub struct PriceVersion {
    #[key]
    pub product: ProductId,
    #[key]
    pub version: i64,
    pub amount: i64,
}
```

```rust
#[deed]
pub fn place_order(world: &World<Shop>, req: PlaceOrder) -> Result<(), Refuse> {
    for line in req.lines {
        let p = world.require(PriceVersion::key(line.product, line.version), Refuse::NoPrice)?;
        world.insert(OrderLine::new().order(req.id).product(line.product).amount(p.amount));
    }
    Ok(())
}

// a new price is a new version
#[deed]
pub fn add_price(world: &World<Shop>, req: AddPrice) -> Result<(), Refuse> {
    world.insert(PriceVersion::new().product(req.product).version(req.version).amount(req.amount));
    Ok(())
}
```

- **Protection of `place_order`:** a shared lock per item on `Price`, and validation → none.
- **Contention:** `place_order <-> set_price: Price#row` → no pair: an order no longer waits for a
  price change, nor a price change for an order.
- **Why it is credited:** a record found by its key in a kind no deed updates or deletes stays at
  that key with the value read (the checker's found-lookup route,
  [ONBOARDING §3](ONBOARDING.md#designing-for-no-lock-at-all-monotonicity)).
- **Class B, and the request changes:** each line gains `version`. That is a change to what the
  client sends, so the team approves it with the migration; where clients cannot send it, leave the
  deed as ported.
- **Asserted by** `e4_insert_only_versions_need_no_lock`.
- **Trap 1: the route closes as soon as one deed edits or deletes a version.** Add a `retarget`
  that updates `amount`, and the lock per item comes back.
- **Trap 2: one lookup outside a request list is refused today.** The same read, not in a
  `for line in req.lines` loop (`place_one` in the test), beside `add_price` inserting versions,
  holds nothing and is refused `M0402` ("decides on a `PriceVersion` and holds nothing"). Keep
  that deed as ported until the checker has the rule; the test fails, on purpose, when it does.

### 4.5 Split a record into its unchanging and changing parts

**Before.** One table: the title never changes, the stock changes on every sale. Printing a label
copies the title, and the original read the product `FOR SHARE`:

```rust
// as ported: one table; the title never changes, the stock changes on every sale
#[kind(in = Shop, stored_as = "products", ids = natural)]
pub struct Product {
    #[key]
    pub id: ProductId,
    pub title: String,
    pub stock: i64,
}
```

```rust
// as ported: the original read the product `FOR SHARE`
#[deed]
pub fn print_label(world: &World<Shop>, req: PrintLabel) -> Result<(), Refuse> {
    let p = world.lock_shared(Product::key(req.product)).ok_or(Refuse::NoProduct)?;
    world.insert(Label::new().id(req.id).title(p.title));
    Ok(())
}

#[deed]
pub fn sell(world: &World<Shop>, req: Sell) -> Result<(), Refuse> {
    let p = world.require(Product::key(req.product), Refuse::NoProduct)?;
    world.ensure(p.stock > 0, Refuse::OutOfStock)?;
    world.update(p, |p| p.stock -= 1);
    Ok(())
}
```

**After.** The unchanging part is written once and never updated or deleted; the changing part
has its own kind under the same key:

```rust
// the unchanging part: inserted once, never updated or deleted
#[kind(in = Shop, stored_as = "products", ids = natural)]
pub struct Product {
    #[key]
    pub id: ProductId,
    pub title: String,
}

// the changing part, under the same key
#[kind(in = Shop, stored_as = "stocks", ids = natural)]
pub struct Stock {
    #[key]
    pub product: ProductId,
    pub count: i64,
}
```

```rust
#[deed]
pub fn print_label(world: &World<Shop>, req: PrintLabel) -> Result<(), Refuse> {
    let p = world.require(Product::key(req.product), Refuse::NoProduct)?;
    world.insert(Label::new().id(req.id).title(p.title));
    Ok(())
}

#[deed]
pub fn sell(world: &World<Shop>, req: Sell) -> Result<(), Refuse> {
    let s = world.require(Stock::key(req.product), Refuse::NoProduct)?;
    world.ensure(s.count > 0, Refuse::OutOfStock)?;
    world.update(s, |s| s.count -= 1);
    Ok(())
}
```

- **Protection of `print_label`:** a shared lock on `Product` → none. No deed writes `Product`
  any more, so the title read cannot change. `sell` keeps its record lock, now on `Stock`, and no
  longer waits for label printers.
- **Contention:** `print_label <-> sell: Product row` → gone. What remains is `sell <-> sell: Stock
  row, Stock#row`: sales of one product still queue on its stock.
- **Class B:** a new table, filled from the old one's column.
- **Asserted by** `e5_the_unchanging_part_needs_no_lock`.
- **Why the plain `require` was not the port.** In the one-table design, `print_label` written with
  `world.require` holds nothing and is refused `M0402` ("decides on a `Product` and holds
  nothing"), because `sell` writes `Product`. The `FOR SHARE` read is what passes.
- **The trap: a delete of the unchanging part.** A deed that deletes `Product` (a discontinued
  product) makes every reader of it held again. Delete the changing part instead, and let a reader
  that must refuse a discontinued product read `Stock` too: then it is held on `Stock`, and the
  split buys nothing for it.

### 4.6 Deleting what others look up becomes marking it gone

**Before.** A closed room is deleted; `book` requires the room and copies its price:

```rust
#[deed]
pub fn book(world: &World<Venue>, req: Book) -> Result<(), Refuse> {
    let r = world.require(Room::key(req.room), Refuse::NoRoom)?;
    world.insert(Booking::new().id(req.id).room(req.room).price(r.price));
    Ok(())
}

// as ported: a closed room is deleted
#[deed]
pub fn close_room(world: &World<Venue>, req: CloseRoom) -> Result<(), Refuse> {
    world.require(Room::key(req.room), Refuse::NoRoom)?;
    world.delete(Room::key(req.room));
    Ok(())
}
```

**After.** The room stays, marked; every reader checks the mark and answers as if the room were
gone:

```rust
// every reader checks the mark, and answers as if the room were gone
#[deed]
pub fn book(world: &World<Venue>, req: Book) -> Result<(), Refuse> {
    let r = world.require(Room::key(req.room), Refuse::NoRoom)?;
    world.ensure(!r.closed, Refuse::NoRoom)?;
    world.insert(Booking::new().id(req.id).room(req.room).price(r.price));
    Ok(())
}

// redesigned: a closed room is marked
#[deed]
pub fn close_room(world: &World<Venue>, req: CloseRoom) -> Result<(), Refuse> {
    let r = world.require(Room::key(req.room), Refuse::NoRoom)?;
    world.ensure(!r.closed, Refuse::NoRoom)?;
    world.update(r, |r| r.closed.set(true));
    Ok(())
}
```

- **Protection of `book`, measured:** shared lock on `Room` and validation → **the same**. A reader
  that checks the mark reads a field another deed writes, so it is held as before.
- **Contention:** `close_room <-> close_room: Room row, Room#row` → the same, plus `book <->
  close_room: Room#row`: the mark is a write to the room that `book`'s hold on it meets.
- **Class A in behaviour,** if every reader checks the mark with the same refusal (`NoRoom`); the
  new field is a migration (B).
- **Asserted by** `e6_a_mark_keeps_the_protection_of_the_readers_that_check_it`.
- **When to do it anyway:** for what the delete broke, not for protection. Records that name the
  room (bookings, invoices) keep a room to point at, and a reader that must see closed rooms (a
  history page) can.
- **The trap: a reader that skips the mark.** It now answers `Ok` for a closed room where it used
  to refuse `NoRoom`: class C. And because `close_room` updates `Room`, such a reader is not lock
  free either: a found record stays lock free only in a kind no deed updates or deletes
  ([4.4](#44-edited-reference-data-becomes-insert-only-versions)).

### 4.7 One hot counter becomes a pool of parts

**Before.** One counter per coupon, held by every use of that coupon:

```rust
// as ported: one counter per coupon, held by every use of that coupon
#[deed]
pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    world.ensure(c.used < c.cap, Refuse::Exhausted)?;
    world.update(c, |c| c.used += 1);
    world.insert(CouponUse::new().id(req.id).coupon_id(req.coupon));
    Ok(())
}
```

**After.** The cap is split over parts, each with its own bound; a use takes from any part with
room:

```rust
// the cap split over parts, each with its own bound
#[kind(in = Desk, stored_as = "parts", ids = natural)]
#[check(used <= share, refuses = Refuse::BelowUsed)]
pub struct Part {
    #[key]
    #[group]
    pub coupon_id: CouponId,
    #[key]
    pub part: i64,
    pub used: i64,
    pub share: i64,
}
```

```rust
// redesigned: one use from any part with room; none: `Exhausted`, as before
#[deed]
pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    world.write(pool.take(Part::part, Refuse::Exhausted, |part| CouponUse::new().id(req.id).coupon_id(req.coupon).part(part)));
    Ok(())
}
```

- **Protection:** record `Coupon` and validation → none on the coupon. The store picks a part with
  room and takes that part's row (`FOR UPDATE SKIP LOCKED` on Postgres), so takers spread over the
  parts.
- **Contention:** `use_coupon <-> use_coupon: Coupon row, Coupon#row` with `SAME Coupon row:
  use_coupon (id = request.coupon)` → `use_coupon <-> use_coupon: clause|part_below_used` and no
  `SAME` key: a rush on one coupon no longer queues on one row.
- **Measured:** 650 takes per second on one record, 4,868 over 16 parts, 12,905 over 64, with no
  overshoot ([ONBOARDING §3](ONBOARDING.md#three-ways-to-cap-a-counter)).
- **Class B:** a parts table, and **the existing count split over the parts:** a coupon with
  `cap = 100, used = 37` becomes parts whose shares add up to 100 and whose `used` values add up
  to 37, each `used <= share`.
- **What proves it:** a twin test that compares answers and the uses per coupon (the states
  differ: parts instead of one counter). Asserted by `e7_a_pool_holds_no_coupon`; the complete
  catalog (`take`, `give_back`, `set_total_cap`) is
  [`crates/mithaq-cli/tests/sharded_pool/mod.rs`](../crates/mithaq-cli/tests/sharded_pool/mod.rs).
- **The trap: a take is not ordered.** Which part is taken depends on timing; an answer or a record
  that names the part (`CouponUse.part`) differs between runs. Keep the part out of anything the
  client sees.

### 4.8 A whole-kind lock becomes a group or owner lock

**Before.** The original locked the whole table before counting one holder's notes:

```rust
// as ported: the original locked the whole table before counting one holder's notes
#[deed]
pub fn add_note(world: &World<Notes>, req: AddNote) -> Result<(), Refuse> {
    let all = world.lock(Note::all());
    let mine = all.filter(|n| n.holder == req.holder).len();
    world.ensure(mine < 3, Refuse::TooMany)?;
    world.insert(Note::new().id(req.id).holder(req.holder));
    Ok(())
}
```

**After.** A selection pinned to the holder (`holder` is `#[group]` on `Note`); its group is what
is held:

```rust
// redesigned: a selection pinned to the holder; its group is what is held
#[deed]
pub fn add_note(world: &World<Notes>, req: AddNote) -> Result<(), Refuse> {
    let mine = world.get(Note::filter(|n| n.holder == req.holder)).len();
    world.ensure(mine < 3, Refuse::TooMany)?;
    world.insert(Note::new().id(req.id).holder(req.holder));
    Ok(())
}
```

- **Protection:** whole kind `Note` (`lock a0 k0 g2 []`; `miq check` prints
  `whole-kind exclusive locks: add_note (Note)`) → group `Note` of that holder
  (`lock a0 k0 g1 [in1]`). Two holders' notes no longer wait for each other.
- **Contention:** `HOT Note row: add_note (the kind (no value))` → no `HOT` key. `add_note <->
  add_note: Note(holder)` and `SAME Note(holder)` remain: notes of one holder queue, two holders do
  not.
- **Class A.**
- **Proved by** `add_note_twin`; asserted by `e8_a_pinned_selection_holds_one_group`.
- **When the records hang off a parent** (a holder's notes, an order's lines), `#[owner]` on the
  child holds the parent's key for all of them:
  [`tests/features/src/parent_lock_children.rs`](../tests/features/src/parent_lock_children.rs)
  and [ONBOARDING §3](ONBOARDING.md#the-lock-ladder).
- **The trap: the pin must be `==`.** A selection filtered by a range pins no group (a lock over a
  range is a [known gap](PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha)); try the order of
  [ONBOARDING §4](ONBOARDING.md#4-write-this-not-that) instead.

### 4.9 Get, branch, insert becomes `insert_or_skip` and `update`

**Before.** Two paths:

```rust
// as ported: two paths
#[deed]
pub fn count(world: &World<Stats>, req: Count) -> Result<(), Refuse> {
    if let Some(t) = world.get(Total::key(req.day)) {
        world.update(t, |t| t.count += 1);
    } else {
        world.insert(Total::new().day(req.day).count(1));
    }
    Ok(())
}
```

**After.** One path:

```rust
// redesigned: one path
#[deed]
pub fn count(world: &World<Stats>, req: Count) -> Result<(), Refuse> {
    world.insert_or_skip(Total::new().day(req.day).count(0));
    world.update(Total::key(req.day), |t| t.count += 1);
    Ok(())
}
```

- **Protection:** validation → none. **Paths:** 2 → 1 (`miq show` prints `path 1 of 1`). N such
  blocks in a row are 2^N paths before and 1 after
  ([ONBOARDING §4](ONBOARDING.md#4-write-this-not-that)).
- **Contention:** `count <-> count: Total row, Total#row` → `count <-> count: Total row`. Counts of
  one day still meet on the row they add to.
- **Class A.**
- **Proved by** `count_twin`; asserted by `e9_one_path_and_no_validation`.
- **The trap: the two branches must end alike.** Here "absent" inserts 1 and "present" adds 1, so
  inserting 0 and adding 1 is the same. A branch that answers differently, or writes another
  field, is not this pattern.

### 4.10 An inlined helper becomes an `#[opaque]` call

**Before.** The original's pricing helper, rewritten inline as deed arithmetic:

```rust
// as ported: the original's pricing helper, rewritten inline as deed arithmetic
#[deed]
pub fn add_line(world: &World<Shop>, req: AddLine) -> Result<(), Refuse> {
    let it = world.require(Item::key(req.item), Refuse::NoItem)?;
    world.insert(Line::new().id(req.id).total(it.price * req.qty + 50));
    Ok(())
}
```

**After.** The helper is called by name, as it was in the original:

```rust
/// The original's pricing rule, as it was: pure, every input an argument.
#[opaque]
pub fn line_total(price: i64, qty: i64) -> i64 {
    price * qty + 50
}

// redesigned: the helper is called by name; its inputs are protected as reads
#[deed]
pub fn add_line(world: &World<Shop>, req: AddLine) -> Result<(), Refuse> {
    let it = world.require(Item::key(req.item), Refuse::NoItem)?;
    world.insert(Line::new().id(req.id).total(line_total(it.price, req.qty)));
    Ok(())
}
```

- **Protection:** shared lock on `Item` and validation → **the same.** Every argument counts as
  read, so `it.price` is protected exactly as before.
- **Contention:** does not change: `add_line <-> reprice: Item#row` and `reprice <-> reprice: Item
  row, Item#row` before and after.
- **What it buys:** the rule lives in one place, and a change of its body does not change the
  design.
- **Class A.** Asserted by `e10_an_opaque_helper_keeps_the_protection`.
- **Trap 1: keep it pure.** No clock, configuration, randomness or I/O inside: the commit re-checks
  the inputs, not the result
  ([the porting guide's `#[opaque]` section](PORTING-AND-GAP-REPORT.md#pure-helpers-opaque-accepted-stale-copies-worldsnapshot-and-ssi-deedisolation--serializable)
  has the timeline).
- **Trap 2: a credit resting on the arithmetic is lost.** A bound such as `used <= share` needs the
  plain expression in the deed; through an opaque call it usually costs a stronger lock.

### 4.11 A file write: decide in the object store, or at the version read

A deed that replaces a file in an object store has two shapes, both in the porting guide with
compiled sources:

- **Decide in the object store** ([MULTI-STORE-AND-OUTBOX.md — Versioned replace](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects),
  `retouch`): the replace is the whole decision; a conflict is an error of the request, at once.
- **Decide in the database, replace at the version read**
  ([MULTI-STORE-AND-OUTBOX.md — Replacing an object](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects),
  `approve_invoice` / `trim`): a conflict is the effect's rejection ending, after the commit.

**The class depends on what the original did,** and the porting guide's
[Decide in DB vs. decide in outside store](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes)
note (with [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects))
lists the differences:

| The original | Redesign to | Class |
|---|---|---|
| replaced the file as the whole command, failing on a conflict | decide in the object store | A |
| decided in the database and replaced the file in the same handler | either shape | **C**: the conflict now surfaces after the commit ([Decide in DB vs. decide in outside store](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes)), or the database write moves into the outside store ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects)) |

### 4.12 An exact cap becomes a soft cap: class C, always asked

**Before.** An exact count of the coupon's orders, the coupon held to the commit:

```rust
// as ported: an exact count of the coupon's orders, the coupon held to the commit
#[deed]
pub fn redeem(world: &World<Desk>, req: Redeem) -> Result<(), Refuse> {
    let c = world.lock(Coupon::key(req.coupon)).ok_or(Refuse::NoCoupon)?;
    let uses = world.get(Order::filter(|o| o.coupon == req.coupon)).len();
    world.ensure(uses < c.cap, Refuse::Spent)?;
    world.insert(Order::new().id(req.id).coupon(req.coupon));
    Ok(())
}
```

**After, only on the product owner's word.** A stale count:

```rust
// redesigned, only on the product owner's word: a stale count, a few uses past the cap
#[deed]
pub fn redeem(world: &World<Desk>, req: Redeem) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    let uses = world.snapshot(Order::filter(|o| o.coupon == req.coupon), "soft cap: a few uses past the cap are accepted").len();
    world.ensure(uses < c.cap, Refuse::Spent)?;
    world.insert(Order::new().id(req.id).coupon(req.coupon));
    Ok(())
}
```

- **Protection:** record `Coupon` and group `Order` → none, and `miq check` lists the anomaly:

  ```text
  accepted anomalies:
    redeem: reads Order (stale): "soft cap: a few uses past the cap are accepted"  --> tests/features/tests/designing.rs:1365:13
  ```
- **Contention:** `redeem <-> redeem: Coupon row, Order(coupon)`, `redeem <-> set_cap: Coupon row`
  and `SAME Coupon row: redeem` → `redeem <-> redeem: Order(coupon)` alone: a redemption no longer
  queues on the coupon's row, nor behind a cap change.

- **Why it is class C:**
  - **T1:** two buyers redeem coupon 7, whose cap is 10; each counts 9 uses.
  - **T2:** both insert an order. Coupon 7 has 11 uses.
  - The port would have refused the second with `Spent`; the redesign answers `Ok`. A twin test
    cannot pass here, because the behaviour changed by design.
- **Asserted by** `e12_a_soft_cap_holds_nothing`.
- **Never** on money, caps or stock without the owner's written decision; gate CI with
  `--deny-anomalies` on the kinds that must stay exact
  ([ONBOARDING §4](ONBOARDING.md#4-write-this-not-that)). Where the cap is hot
  and must stay exact, [4.7](#47-one-hot-counter-becomes-a-pool-of-parts) is the class B answer.

### 4.13 A call inside the handler becomes an effect: class C

**Before.** The original called the gateway inside the handler, and the 1:1 port kept the call
there, beside `app.run`:

```rust,ignore
// ignore: the handler and the gateway client are yours; only the `app.run` line is Mithaq's
async fn book_paid_room_handler(req: BookPaidRoom) -> Result<(), Error> {
    gateway.charge(req.payment, req.price).await?;   // the charge, before the commit
    app.run(book_room, BookRoom::from(&req)).await??; // the booking commits after it
    Ok(())
}
```

**After.** The charge is an effect: recorded in the same commit as the booking, sent by the relay
after it. Quoted from
[`tests/features/src/pay_for_booking_send.rs`](../tests/features/src/pay_for_booking_send.rs):

```rust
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

- **It is safer:** a booking that rolls back leaves nothing to send, and a crash after the charge
  no longer leaves a charge with no booking.
- **It is still class C, because the client sees a different order of events:**
  - **Before:** a declined card answers the request with an error, and no booking exists.
  - **After:** the request answers `Ok`, the booking exists, and a declined card later runs the
    rejection ending (`cancel_unpaid_booking`), which cancels it.
- **The product decides** what the client is told between the commit and the gateway's answer, and
  what to do on silence (the effect's first word,
  [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md#the-four-answers-to-silence)).
- The model and every case are in [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md) and
  [the porting guide's recipes](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes).

### What the checker credits

For each pattern, the reason the checker accepts it, in plain words, and the protection it ends at.
Recognise a lock-free shape from this table; do not guess.

| Pattern | Why the checker accepts it | Ends at | Source |
|---|---|---|---|
| a delta, `+=` / `-=`, decided on nothing | two deltas commute, and nothing was decided on the old value | none | [4.1](#41-read-then-set-becomes-a-delta), [ONBOARDING §3](ONBOARDING.md#designing-for-no-lock-at-all-monotonicity) |
| a bound declared as `#[check]` | the store tests it at every commit, so a writer need not read it | no validation for the writer; a lock remains if another deed decides on the field | [4.2](#42-a-bound-read-before-every-write-becomes-a-check) |
| `insert_or_skip` on a `#[unique]` or key | the store's unique index decides, atomically | none | [4.3](#43-check-none-exists-then-insert-becomes-unique-and-insert_or_skip), [4.9](#49-get-branch-insert-becomes-insert_or_skip-and-update) |
| a record found by key, per item of a request list, in a kind no deed updates or deletes | a found record stays at its key with the value read (found-lookup) | none | [4.4](#44-edited-reference-data-becomes-insert-only-versions) |
| a record found by key in a kind no deed writes at all | nothing can change what was read | none | [4.5](#45-split-a-record-into-its-unchanging-and-changing-parts) |
| "none found" where the other deeds only delete | a delete cannot make "none found" false | a lock that stops inserts and lets deletes through | [GLOSSARY, delete-sparing lock](GLOSSARY.md#protection) |
| a take from `hooks::Pool` | each part is an atomic bounded increment, its bound a `#[check]` | none on the counter | [4.7](#47-one-hot-counter-becomes-a-pool-of-parts) |
| a selection pinned by `==` to request values on `#[group]` fields | only that group's writers can change it | group | [4.8](#48-a-whole-kind-lock-becomes-a-group-or-owner-lock) |
| children of an `#[owner]` | the parent's key stands for every child | owner | [ONBOARDING §3](ONBOARDING.md#the-lock-ladder) |
| a replace sent at the version read, to a `version_match` store | the store refuses it if the record changed, and the rejection ending undoes the decision (`stepLandsOnlyAtItsVersion`) | kept at landing | [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects) |
| `world.snapshot(query, reason)` | the read is declared stale and listed | none on that kind; an accepted anomaly | [4.12](#412-an-exact-cap-becomes-a-soft-cap-class-c-always-asked) |
| a write in another store through `world.send` | the step commits with the decision; the relay sends it after | the effect's plan | [4.13](#413-a-call-inside-the-handler-becomes-an-effect-class-c) |

### What the planner already optimizes

Before rewriting a deed by hand, note six optimizations and diagnostics `mithaq-planner` already runs for you:

- **Expression uniques (`#[unique(by = f(field))]`):** backing a unique constraint with an `#[opaque]` normalizer lets the planner lock selections pinned on `f(r.field) == f(req.field)` (`crates/mithaq-planner/src/export/protect/`) and credit `insert_or_skip` structurally.
- **`NULLS DISTINCT` trap (`Fault::Schema`):** on `Option<T>` unique columns, Postgres defaults to `NULLS DISTINCT` (`indnullsnotdistinct = false`, matching nullable `whereHeld` constraints). Declaring a non-nullable unique over an `Option<T>` column requires `NULLS NOT DISTINCT` in Postgres; `Store::connect` checks `pg_catalog` and fails at boot if they disagree (`crates/mithaq-pg/src/schema.rs`).
- **Join pins (`byJoin`):** child records grouped through an immutable foreign key to an immutable field on a parent record lock the parent group via `GranularitySpec::byJoin` without escalating to `WholeKind`.
- **Difference-fragment monotonicity:** commuting deltas (`+=` / `-=`) and linear bounds (`#[check]`, `recordBounds`, `groupFolds`) are proved algebraically by Lean's difference solver (`infeasible_iff_not_feasible`), sparing safe writers from read locks.
- **`as: value` scans (`ScanAs::Value`):** when a scan's decision depends only on a single pinned scalar value rather than full set membership, the exporter emits `ScanEntry { as_: ScanAs::Value, when }` (`value_reads.rs`), narrowing commit-time validation.
- **Built-in lints & path-multiplier profiler (`checks.rs`, `report.rs`):** the analyzer detects three path-multiplying anti-patterns (`lint: branched only to copy`, `lint: hand-written upsert`, `lint: hand-written replace`) and reports the top per-site **largest multipliers** (`xM.N (at)`), pinpointing which branch explodes paths before you hit the 128-path warning.

---

## 5. Hard rules for agents

1. **Never change a refusal code, an answer, or what the client sees.** *Example:* replacing a
   refusal `AlreadyFollowing` with `insert_or_skip`, which answers `Ok`, is class C, however
   lighter the protection.
2. **Never introduce an accepted anomaly or change an effect's answer to silence without asking.**
   An accepted anomaly is a `world.snapshot` read (in this API, the one way to accept a gap); an
   answer to silence is an effect's first word (`keep_asking`, `give_up_after`, `cancel_first`,
   `nothing_to_undo`). Each trades correctness for speed or availability; that trade is the
   product owner's.
3. **Never use `#[opaque]` to hide a read.** An opaque helper takes values as arguments; it never
   reads the store, the clock or the configuration. *Example:* a `fee(amount)` that reads a rate
   from a file makes the commit's re-check trust a value the function no longer gives.
4. **Never weaken a protection by hand.** If the checker refuses, the design changes, never the
   check: no deleted `#[check]`, no lock dropped from a deed another deed relies on, no edited
   expectation to make a refusal pass.
5. **One deed per change, with its twin test in the same commit.** The commit message gives the
   row of [the report](#step-7-the-report): protection before and after, class, twin-test result.

---

## 6. What this relies on that is still missing

| Missing | What it costs today | What would close it |
|---|---|---|
| **Generated twin tests.** They are written by hand. | the generator and the comparison are yours to write; a case they do not generate is not compared | the history harness ([ROADMAP-0.3, Pillar 6](ROADMAP-0.3.md#pillar-6-the-running-system-matches-the-proof-the-history-harness)) would generate states and requests from the catalog, and add concurrency evidence: the committed requests replayed one at a time must give the same answers |
| **Measured waits in the ranking.** `miq contention` says who can wait, not how often. | rank by coarseness, then by what it predicts and the traffic you know | the workload profile of [ROADMAP-0.3, Pillar 7](ROADMAP-0.3.md#pillar-7-observability-and-verified-concurrency-pgo): measured waits per key, weighting the plan |
| **A protection summary in `miq check`.** It prints verdicts, whole-kind locks and anomalies, not each deed's protection. | read `miq show` (locks) and `miq inspect` (`protections:`) per deed | one line per deed in `miq check` |
| **Found-lookup outside a request list.** One by-key read copied into a write, from a kind other deeds only insert into, holds nothing and is refused `M0402` (`place_one`, [4.4](#44-edited-reference-data-becomes-insert-only-versions)). | keep such a deed as ported | the checker's route for a single lookup; the test fails when it lands |
