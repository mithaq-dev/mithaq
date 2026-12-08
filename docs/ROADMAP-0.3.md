# Roadmap to 0.3: why 0.2 refuses what it refuses, and how that ends

Mithaq 0.2 is sound, and it is stricter than it needs to be. A correct deed can be refused because
of how it is spelled, and clearing the refusal can mean learning an idiom.

This document:

- says exactly why that happens;
- lists every such limit with a reproduction;
- describes the seven changes that make up 0.3.

The aim of 0.3 in one sentence: **a correct deed passes on the first try, in whatever reasonable
spelling it was written, at the narrowest lock that is proved and never a narrower one; and
narrowing it further becomes an optimization, not a blocker.**

New here? Read [ONBOARDING.md](ONBOARDING.md) first; this document assumes its sections 1 and 3.

---

## 1. Where the limits come from

Four architectural facts produce every limit of 0.2. None is a bug in the proof.

### 1.1 The checker is decidable and uses no solver

`mithaq-check` is one total Lean 4 function over explicit rules, each proved sound once. There is
no SMT solver in it and none in the trusted base.

| That choice gives | And implies |
|---|---|
| a verdict in milliseconds, the same every run | a design is accepted only where a **proved rule** applies |
| no solver timeout, no flaky run, no solver to trust | a correct pattern with no rule is **refused**, unless it is rewritten or coarsened into one that has a rule |
| refusals that name a rule, a read and a write | the set of accepted patterns grows one proved rule at a time |

*Example.* "A write may copy the key of a record the deed found" is true for every store, since a
key does not change. No rule says it, so this is refused `M0402` once another deed writes any
field of `Coupon`:

```rust
let coupon = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
world.insert(Order::new().id(req.order).coupon_id(Some(coupon.id)).paid(true));
```

A solver would find that fact by search. Mithaq will not add a solver
([section 4](#4-what-will-not-change)); 0.3 instead makes sure a refusal like this never reaches
the author.

### 1.2 The seam between the planner and the checker

The protection is chosen in Rust and judged in Lean. The planner works from its own model of what
is safe and proposes the **finest** protection it believes sufficient. The checker judges that
proposal against its rules. Where the two disagree, the author gets the disagreement:

- **T1** the planner sees that `coupon.id` cannot change and plans no lock on `Coupon`
  (`locked: false` in the exported design);
- **T2** the checker finds a write that uses a value read from a record nothing holds, and has no
  rule to excuse it;
- **T3** the author reads `error[M0402]` about a deed that is safe.

A second form of the same seam: the planner chooses a lock the store can take and the IR cannot
name. The store takes it, the design omits it, and the proof does not count it:

```rust
for ans in req.answers {
    world.require(AttemptItem::key(req.attempt, ans.pos), Refuse::NoItem)?;   // call value + item value
    world.insert(AttemptAnswer::new().id(ans.id).attempt(req.attempt).pos(ans.pos));
}
```

```text
unnamed locks (omitted from IR): 1 across 1 deed (see spans.json `unnamed_locks`)
    "why": "an item of a list (answers[*].pos) outside a perItem lock"
```

This deed passes, on commit-time re-checks alone. It would not pass if a decision needed the lock.

In both forms the planner had a sound, coarser choice available (hold the coupon's key; lock the
attempt's group) and did not fall back to it. **0.2 has no fallback: a guess outside the proved
rules is a hard refusal.**

### 1.3 One meaning, several spellings

Rust lets the same intent be written several ways, and today each way can reach the planner, the
exporter and the checker in a different shape. Each shape then needs its own handling in all
three.

| Intent | Spelling A | Spelling B | What differs today |
|---|---|---|---|
| delete a selection | `world.delete(sel)` | `sel.for_each(\|r\| world.delete(r))` | A exports `where scan .. delete`, B exports `each(source(r0), .., [delete ..])`; the group's lock is credited to A only |
| a key | one `#[key]` field | several `#[key]` fields | separate lock forms (`perItem(L, [0])`, `perItem(L, [0, 1])`) and separate key pins (`s0.key == s1.0`, `s0.key == (s1.0 pair s1.1)`), each with its own rule |
| insert one record per source item, joined | `insert_each_joined` over a `Sel` | the same over a request `Vec` | a join in the IR against a per-item lookup |
| a total over items | a fold of a selection, `sel.sum(K::f)` | a local `acc += ..` in a `for` loop | a fold in the IR against a write repeated per item |

Every row multiplies work: a rule in the planner, a case in the exporter, a rule and a proof in
Lean, a test for each. And every row is a place where a newcomer's first spelling can be the one
without a rule.

### 1.4 Every branch on a read is a new path

The tracer splits a deed into paths eagerly: each `if let Some(r) = world.get(..)` yields two
complete paths. N independent branches in sequence are 2^N paths, although the writes they guard
do not interact.

```rust
if let Some(t) = world.get(Total::key(req.a)) { world.update(t, |t| t.count += 1) } else { world.insert(..) }
if let Some(t) = world.get(Total::key(req.b)) { world.update(t, |t| t.count += 1) } else { world.insert(..) }
if let Some(t) = world.get(Total::key(req.c)) { world.update(t, |t| t.count += 1) } else { world.insert(..) }
if let Some(t) = world.get(Total::key(req.d)) { world.update(t, |t| t.count += 1) } else { world.insert(..) }
```

`miq show` prints `path 1 of 16` for this deed.

- **The cost is not limited to upserts, and it is in this repository:** TPC-C's `delivery`
  ([tests/bench/src/tpcc.rs](../tests/bench/src/tpcc.rs)) visits ten districts, each behind one
  `if let Some(oldest) = ..`.
- **It traces 1,024 paths** and its export prints the warning, although the ten branches write
  disjoint records.
- **The export warns above 128 paths,** and its time and memory grow with the count.

---

## 2. The limits of 0.2, one by one

Each row was reproduced on this repository. "Pillar" refers to [section 3](#3-the-03-plan).

| # | Limit | The spelling that meets it | What 0.2 does, and why | Today | Pillar |
|---|---|---|---|---|---|
| L1 | a loop of deletes over a locked group | `g.all().for_each(\|r\| world.delete(r))` | `M0301`: the loop is one write per record, and the group's lock is credited only to the one-call write (1.3) | `world.delete(g.all())` | 2 |
| L2 | a running total stored after a loop | `acc += line.size` in `for line in req.lines`, then `world.insert(Receipt::new()..total(acc))` | **passes, about a different write**: the design holds `each(list, [insert Receipt {total = 0 + s0.size}])`, one insert per item, while the code runs one insert of the sum (1.3) | insert zero, then `r.total += acc`; or fold a selection | 2 |
| L3 | a total of stored values added as a delta | `acc += sv.target` per item, then `s.total += acc` | `M0404`: a lookup nested in a write, once per record written (1.2) | keep the value per item, fold a selection where needed | 1, 2 |
| L4 | a key from a call value and an item value | `K::key(req.attempt, ans.pos)` per item | passes on re-checks; the store's lock is unnamed in the IR and uncounted (1.2) | `world.lock(K::group(req.attempt))` and read through it | 1, 2 |
| L5 | a key read back, copied into a write | `.coupon_id(Some(coupon.id))` | `M0402` beside any writer of the kind: the planner holds nothing, no rule excuses the copy (1.1, 1.2) | copy `req.coupon` | 1 |
| L6 | sequential branches on reads | N × `if let Some(..) = world.get(..) {..} else {..}`; a loop of N optional steps (TPC-C `delivery`: 1,024 paths) | 2^N paths; a warning above 128 (1.4) | for upserts, `insert_or_skip` then `update`; for other independent branches, none | 3 |
| L7 | a fine plan with no proved rule, in general | a second hop inside `insert_each_joined`; a lock over a range | a hard refusal (`M0301`, `M0401` to `M0404`); the author coarsens by hand (1.2) | [the five-rung ladder](PORTING-AND-GAP-REPORT.md#while-a-gap-is-open-the-five-rung-ladder) | 1 |
| L8 | a shared whole-kind lock beside writers | `world.lock_shared(K::all())` with a writer of `K` in the catalog | the design claims the whole kind exclusively for the holder and for each writer | use it for kinds written rarely | 1 |
| L9 | a new keeper is more work than it should be | a store other than Postgres or SQLite | the keeper model is general (an offer alone decides the plan) and two keepers ship, but the tests that prove an adapter are written against Postgres, and a store that offers little gets refusals where a coarser plan would do | write the adapter and its tests by hand, with `mithaq-sqlite` as the model | 1, 5 |
| L10 | effects across stores | a payment provider, an object store | **shipped (0.2.0-alpha.3).** `impl Effect` declares an effect with a typed plan, `world.send` sends it, outside stores are declared by type and kept by adapters given at startup, and a relay on Postgres delivers each step ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)) | `impl Effect` + `world.send`; `mithaq-objects` for an object store | 5 |

**L2 deserves its own warning,** because it is the one row where 0.2 is not merely strict.

- The checker is sound about the design it is given; here the exporter gives it a design that is
  not the code.
- Until 0.3, do not store a loop's running total: see
  [the onboarding guide](ONBOARDING.md#4-write-this-not-that).

Limits that 0.3 does **not** remove, because they need new meaning in the IR or the model rather
than a better seam, stay listed in
[the porting guide's known gaps](PORTING-AND-GAP-REPORT.md#known-gaps-02-alpha):

- a lock over a range;
- a walk of unknown depth;
- a numeric precondition outside the linear fragment.

Pillar 1 makes them pass at a coarser lock where one exists; it does not make them fine-grained.

---

## 3. The 0.3 plan

Seven pillars. The first two remove the refine-and-retry cycle; the third removes the path
explosion; the fourth keeps the cycle from returning; the fifth widens the store side; the sixth
checks that the running system does what the proof assumes; the seventh lets measured traffic
choose among the plans the checker proves.

### Pillar 1: the planner coarsens soundly, by itself

**The change.** The planner gets a fallback ladder, the same one an author climbs by hand today:

```text
no lock (monotone)  →  validation  →  record / per item  →  group  →  whole kind
```

When the finest plan cannot be named in the IR, or the checker has no rule for it, the planner
replaces that one protection with the next rung, re-checks, and repeats. It exports the first plan
that passes and says what it did.

**Before and after.**

| | 0.2 | 0.3 |
|---|---|---|
| L5, `.coupon_id(Some(coupon.id))` | `error[M0402]`, deed refused | passes, holding the coupon's key |
| L4, `K::key(req.attempt, ans.pos)` per item | passes on re-checks, `unnamed locks: 1` | passes, holding the attempt's group, named in the IR |
| L7, a second hop in a join | refused | passes at the group, or the whole kind, of the second kind |

Instead of an error, the author reads a **performance note** (the wording is illustrative):

```text
ok       answer_attempt
note: `answer_attempt` holds the group AttemptItem(attempt), coarser than it asked for
  --> src/lib.rs:512
   = why:    the key (req.attempt, ans.pos) mixes a call value and an item value; no per-item lock names it
   = cost:   every writer of this attempt's items waits for this deed
   = narrow: nothing to do in 0.2 shapes; a finer rule is tracked as an optimization
```

A design with notes passes. A team that wants no silent cost adds a CI gate on notes, as
`--deny-anomalies` gates stale reads today.

**Why this is sound.** Three invariants, each checkable:

1. **Coarsening only strengthens.**
   - A rung replaces a granule by one that contains it, or a mode by one that excludes more.
   - The ladder never removes a lock, never downgrades a mode and never introduces a
     `world.snapshot`.
   - Accepting a stale read stays the author's decision, always.
2. **Lean judges the plan that ships.**
   - The planner's fallback is a search for a plan, not a proof.
   - The plan that is exported, checked and executed is one plan, and it passed `mithaq-check`.
   - A bug in the ladder can cost performance or produce a refusal; it cannot produce an unsound
     pass.
3. **The top rung always has a rule.**
   - An exclusive whole-kind lock held by the reader, with every writer of the kind marking the
     whole kind first, is a proved pattern today.
   - So for any deed whose only problem is granularity, the ladder ends in a pass.
   - Lock order stays top down, so coarsening introduces no wait cycle (`M0305`).

**What still refuses.** A real race the deed's own logic creates, a write that can break a
declared bound (`M0200`), an unguarded nullable (`M0101`), and anything the IR cannot express at
any granularity. Those are the refusals worth reading.

**What it changes for the project.**

| | A missing Lean rule |
|---|---|
| Today | blocks a user |
| After Pillar 1 | costs a user some concurrency on one deed, visibly |

New Lean rules become **optional optimizations**, chosen by measured contention. This is how
database query planners have always worked: correct first with the plan available, faster as
better plans are added.

### Pillar 2: early canonical lowering

**The change.** One pass in Rust, after tracing and **before** lock planning and export, rewrites
equivalent spellings into one small canonical core. The planner, the exporter and the checker then
see one shape per meaning.

| Surface spelling | Canonical form | Removes |
|---|---|---|
| `sel.for_each(\|r\| world.delete(r))`; a `for_each` update that sets the same fields on every record | the selection write, `where scan .. delete` / `where scan .. set` | L1 |
| a single-field key and a composite key | one packed tuple key everywhere: one lock form, one key pin, one rule | the doubled rules of 1.3 |
| `insert_each_joined` over a `Sel` and over a request `Vec` | one `each` with one join form | the two join shapes |
| `acc += term` inside `for item in req.items`, with `acc` used after the loop | a `listFold` value bound **outside** the loop's `each`, used by one write | L2, L3 |
| `if let Some(r) = world.get(k) { update } else { insert }` | the upsert of Pillar 3 | part of L6 |

*Example, L2.* Today's export, then the canonical one (the second line is schematic):

```text
each(list(lines), [], _, [ insert Receipt[in0] {.total = (0 + s0.size)} abort ])      -- 0.2: one insert per item
insert Receipt[in0] {.total = listFold(list(lines), s0.size, sum)} abort              -- 0.3: one insert of the fold
```

The IR already has `listFold`; the lowering is what is missing.

**The rule that keeps it honest.** A lowering is semantics preserving or it is not allowed.

- **The test that says so already exists in kind:**
  [api_equivalence.rs](../crates/mithaq-cli/tests/api_equivalence.rs) exports twin catalogs that
  differ in one spelling and requires the same verdict, deed by deed and control by control.
- **Each lowering adds its pair.**
- **0.3 is done on this pillar** when no pair is marked as a known limit.

Because lowering runs in the untrusted Rust kit, it joins the exporter under the same caveat: it
is tested, not proved. Its tests therefore compare behaviour as well as verdicts, running both
spellings in memory and on Postgres on the same inputs.

### Pillar 3: branching that scales, and a flat upsert

**The change, in two parts.**

- **Merge instead of split.** A branch whose two arms write disjoint records, and whose condition
  nothing later depends on, becomes a *conditional write* inside one path (the IR's `when`-guarded
  writes and `cases`), not two paths.
  - Independent branches then add, not multiply: N sequential upserts trace N conditional writes
    in one path.
- **A flat upsert.** "Insert this record, or apply this update to the one there" becomes a single
  authoring call that lowers to `insert_or_skip` followed by `update`, the form that already
  passes in one path today.
  - The exact name is to be settled; the behaviour is that pair.

*Example.* The four-upsert deed of 1.4 traces 16 paths in 0.2. With either part of this pillar it
traces 1.

Path merging is confined to the tracer and the exporter. The checker already judges guarded writes
and cases, so the aim is for this pillar to need no new rule.

### Pillar 4: one rule for where a change belongs

Without a rule, every limit invites a new special case in the trusted base. From 0.3, a
contributor answers these questions in order and stops at the first yes:

| # | Question | Then the change belongs in | It needs |
|---|---|---|---|
| 1 | Does a spelling mean exactly what an accepted spelling means? | **Rust lowering** (Pillar 2). No Lean change | a twin pair in `api_equivalence`, verdicts and behaviour equal |
| 2 | Is the plan sound, and only finer than any proved rule? | **Rust auto-coarsening** (Pillar 1). It ships a pass now | a note, and a test that the coarser plan is the one exported |
| 3 | Does the store enforce it natively? | **the adapter**: an offer entry and one named assumption | a forced-order test with two connections showing the mechanism fires |
| 4 | Is the coarse plan measurably costly on a real workload? | **a new Lean rule**, as an optimization | the rule stated on the canonical core, its soundness proof, a positive trial, a one-change negative, and the measurement that justified it |
| 5 | Is it a new meaning (a range granule, a new kind of fold)? | **the grammar and the kernel model** | a design note first; then all of the above |

Two consequences are deliberate. A Lean rule is never written for a *surface spelling*, only for a
canonical shape, so the rule count follows meanings and not syntax. And question 4 comes after
questions 1 to 3, so the trusted base grows only when something cheaper could not do the job.

### Pillar 5: more stores, and a keeper ecosystem

The keeper model is already general:

- no store's name appears in the planner, the exporter or the checker;
- a keeper's `Offer` alone decides what its arena is planned with;
- `#[store(keeper = ..)]` takes any keeper's name;
- two database keepers with different offers ship: `mithaq-pg` for concurrent workloads and
  `mithaq-sqlite` for embedded, single-writer ones
  ([KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md#the-keepers-that-ship) compares them).

What remains for 0.3 is what makes the next keeper cheap to write and safe to trust:

- **A conformance kit any adapter can run.** The tests that show an adapter keeps the store
  contract are written against Postgres:
  - [forced-order races](../tests/races/src/lib.rs);
  - [the lock contract](../crates/mithaq-pg/tests/lock_contract.rs);
  - [store and IR parity](../crates/mithaq-pg/tests/lockplan_shadow.rs);
  - [the lock grid](../crates/mithaq-cli/tests/lock_grid.rs).

  0.3 restates them against the adapter's own interface, so a new keeper runs the same suite and a
  failure names the assumption it breaks.
- **Coarsening meets weak offers.** With Pillar 1, a store that offers less still runs every
  deed, at the granularity it has.
  - A store with one writer at a time needs nothing finer than its one lock.
  - A store with optimistic transactions and no blocking locks offers validations, and a deed
    that needs exclusion is refused with the offer named as the cause, not with a rule's name.
- **More keepers.** Candidates, to show what an offer has to express and not as a commitment:
  - MySQL with InnoDB (row and gap locks: the key and group forms);
  - FoundationDB and TiKV (optimistic transactions with conflict ranges: read-set validation, no
    blocking locks).

  For SQLite, the mechanisms it does not offer yet (parent versions, owed work across stores) are
  optional additions, each entering through its offer.
- **Several arenas, plainly: done (unreleased).**
  - **What landed:** an outside store is declared on its type
    (`#[store(keeper = gateway, once_per_key, readable)] pub struct Payments;`), its adapter is
    given at startup (`.with(adapter)`), an effect is `impl Effect` + `world.send`, and a relay
    on Postgres sends each step. `crates/mithaq-pg/tests/outside_stores.rs` declares a database,
    a payment gateway and an object store with no stand-in.
  - **What remains:**

    | Item | Example of what it would change |
    |---|---|
    | the conformance kit for keepers (the first bullet) also covers outside adapters | a new gateway adapter runs one suite: a resend after silence acts once, a timeout is `Silence`, never `Rejected` |
    | an outbox on SQLite | an application on `mithaq-sqlite` can send a charge; today only `mithaq-pg` has the outbox and the relay |
    | a native outbox key layout | `mithaq_outbox.key` and `mark_key` hold JSON text such as `[["id",{"Text":"…"}]]`; typed columns would let an operator query them directly |
    | an async `OutsideStore::records` (**done**, unreleased) | a selection over an object store no longer lists it on a thread of its own, blocking its caller; the listing is async like `land` and `read`, and a failed listing is an error |

#### Chains of effects, and compensations in other stores

**The workflow it is about.** Many backends run several steps in other stores, where a later
step depends on an earlier one and a failure late must undo what happened early. A shop: charge
the card at a payment gateway, then reserve stock at a warehouse service, then email a receipt;
if the stock cannot be reserved, refund the card.

**What 0.2 accepts.** Each step is its own effect, started by its own deed, with its own mark and
endings:

- **One effect per deed.** A deed (each branch of it) sends at most one effect; a second is
  refused: `M0700`, `Sagas / twoSagas`.
- **An ending only ends.** An ending deed (`done_by`, `done_within`, `undone_on_rejection_by`)
  settles its effect's mark and may write this application's records; it may not start another
  effect: `M0700`, `Sagas / opensAndEnds` (the checker's `sagaBranchRefusals`, `Check/Sagas.lean`;
  the refused recipe `void_order` in `tests/features/tests/effect_recipes.rs`).
- **An undo is on this side only.** A compensation undoes this application's records (release
  the seat, mark the order refused). A compensation that is itself a step in another store, such
  as a refund sent to the gateway, is refused (`endingKind`: an ending sends no compensatable
  message).

**What that means for the shop, today.**

1. `place_order` reserves the order in the database and sends the charge (effect 1).
2. The charge lands; its ending `confirm_payment` sets `Order.paid = true`. It cannot send the
   stock request itself.
3. Something outside Mithaq (a job, a queue consumer, the webhook handler, a workflow engine)
   notices "paid and not yet reserved" and calls a second deed, `reserve_stock`, which sends the
   stock request (effect 2).
4. The warehouse refuses. The ending of effect 2 marks the order "stock failed". It cannot send
   the refund.
5. Your code again notices "stock failed, not yet refunded" and calls a third deed,
   `refund_order`, which sends the refund (effect 3).

Each step is checked, and each effect is sent safely after its commit. What is left to your code:

- **the sequencing:** nothing in Mithaq starts step 2 after step 1's ending; a forgotten trigger
  leaves orders paid and never reserved, and no check reports it;
- **the policy across steps:** "a failed reservation refunds the card" lives in your job, not in a
  declaration the checker can see; that every failure path ends somewhere is not checked;
- **the bookkeeping:** the "paid, not yet reserved" and "failed, not yet refunded" states are
  fields you add and query yourself.

**Why the checker refuses chains today.** Its model of effects (`Kernel/Contract/Sagas.lean`)
proves one effect at a time: each effect, once sent, reaches one of its endings within its
bound. A chain asks two things that model cannot state:

- **That the chain ends.** An ending that starts another effect can start one whose ending starts
  the first again; the model has no bound on the length of a chain.
- **What a failure late does to the steps before it.** "If the stock fails, refund the card" is a
  rule about the whole chain; the model has no place to declare it, so it cannot check that every
  failure path reaches an ending.

**What 0.3 would add.**

- **A declared chain:** the effects of one workflow in order, each step's success starting the
  next, with a bounded length:

  ```rust
  // a sketch of the shape, not an API yet
  impl Workflow for Checkout {
      fn plan(w: Unplanned<Self>) -> impl Planned<Self> {
          w.step(Charge)                      // effect 1
           .then(ReserveStock)                // started by effect 1's success
           .then(SendReceipt)
           .on_failure_of(ReserveStock, undo(Charge, by = Refund)) // a refund at the gateway
      }
  }
  ```

- **Compensations in other stores:** an undo that is itself a step (a refund, a cancel), with its
  own answer to silence, sent by the relay like any effect.
- **The relay runs the chain:** the next step is written in the same commit as the previous
  step's ending, so a crash between steps loses nothing and no outside trigger is needed.
- **The checker proves the chain:** it has a bounded length, every failure path reaches an ending
  (completed, or every earlier step undone), and each step keeps the guarantees a single effect has
  today. This extends the kernel's model of effects and its proof; it is not a rule on top of it.

**Done when** the shop above is one declared workflow that `miq check` accepts; removing the
refund from its failure path is refused, naming the failure path left without an ending; and a
relay test kills the process between every pair of steps and finds each order completed or fully
undone.

#### Declaring what a deed does on an in-flight record

**The case.** An effect's mark says a step is in flight: `Payment` with `settled_at` still empty
while the charge is sent. Another deed may read that record meanwhile, such as a refund asked for
while the charge is in flight. What it should do then is a product decision: **refuse**, **wait**
for at most a bound, or **proceed**.

**Today.** The deed handles it in its own code, and nothing checks that it does:

```rust
world.ensure(p.settled_at.is_some() || p.flagged_at.is_some(), Refuse::StillInFlight)?;
```

A deed that forgets the in-flight case still passes `miq check`.

**What is built.** The checker side is complete: the exported design states a policy per
precondition (`MarkRule`, `Unmarked`), the checker enforces it, and the planner exports it
(`emit_mark_rules`) and requires one, with no default, for every precondition reading a kind that
can carry a mark (`marks` in `checks.rs`). **What is missing** is the kit side: no kind is
registered as able to carry a mark (`CatalogBuilder::marked` is never called), and no attribute or
call declares a policy. So the requirement never fires.

**What 0.3 adds.**

- Every effect's `Mark` kind is registered as able to carry a mark, automatically.
- Each precondition that reads one declares refuse, wait (with a bound) or proceed, in a
  Rust-native form at the read (for example an option of `world.require`), not in an attribute
  away from it.

**Done when** a deed reading an in-flight `Payment` without a declared policy is refused by
`miq check`, naming the precondition and the kind, and each of the three policies passes and runs
as declared in a relay test.

#### Accepted staleness beyond a read

`world.snapshot(query, reason)` accepts a stale read, and everything decided or copied from it. Two
narrower cases have no form yet, and wait for a port that needs them:

- **an answer field** read from another store and allowed to lag (a balance shown that may be
  stale); today the deed must read it where it commits;
- **staleness against some writers only:** a read that may be stale against writes of kind `X`
  but stays protected against writes of kind `Y`; a snapshot is stale against every writer.

Either would be an option of `world.snapshot`, never a separate attribute.

[KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md#proposing-a-new-adapter) has the steps for proposing a keeper
today.

### Pillar 6: the running system matches the proof (the history harness)

**The gap it closes.** A pass rests on three links, and only one of them is proved:

| Link | What it does | Status |
|---|---|---|
| 1. code → design | the tracer runs each deed with a recording `World`; the exporter writes the design | tested |
| 2. design → verdict | `mithaq-check` judges the design | proved in Lean |
| 3. design → what runs | the runtime, the relay and each adapter carry the design out | tested |

Every soundness hole found while building effects in another store was in link 1 or 3, never
in the checker. Each made a design pass on a protection that did not exist:

- `version_match` was credited as a re-check at commit that no runtime path made;
- `give_up_after` never sent its deadline, so no store could honour it;
- an undo could run before that deadline, while the store could still make the step;
- equal timeouts let a second relay take a row whose send was still in flight;
- a replace of a record read without a version could land blind;
- an ending at a bound ran on silence after `give_up_after` and `keep_asking`: a charge made, its
  answer lost, and the seat released (fixed: the relay asks the store before it ends);
- `cancel_first` was credited while the relay never sent a cancel (fixed: it sends one).

Proving links 1 and 3 would need a formal model of the deed subset, the `World` API, Postgres and
every outside service. Pillar 6 checks them instead, the way Amazon keeps Cedar's production Rust
faithful to its Lean model: by testing the real system against what the proof promises,
continuously. No formal model of Rust is needed, because the tracer does not analyse Rust: it
runs it.

**What it is.** A harness that runs an application's real deeds on the real runtime against real
Postgres, under many concurrent orderings and injected faults, records what happened, and checks
it against what `mithaq-check` promised.

1. **Generate.** From the catalog (deeds, request types, kinds), a small starting state with few
   keys (so requests collide) and a batch of requests. Everything comes from a seed, so any run
   replays exactly.
2. **Schedule.** The batch runs concurrently on `PgApp`. The interleaving is chosen through the
   pause points the runtime already has (`mithaq_runtime::fast::pause_before_landing`, and a landing held
   after one of its statements via `Conn::pause` / `mithaq_pg::conn::paused`, enabled by `features = ["test-hooks"]` and compiled out of default production builds), never by
   `sleep`: every ordering of colliding pairs, then random larger schedules.
3. **Inject faults (effects).** Fake services answer with silence, slowness, duplicates or a crash;
   two relays run at once and one is killed mid-send; the clock jumps past deadlines.
4. **Record.** Per request: its answer and its commit position. Per effect: every send, adapter
   call and ending.
5. **Check.** The committed requests replayed one at a time in commit order on a fresh store must
   give the same answers and final state, within the tolerances the design declares
   (`world.snapshot`, accepted gaps, marks). Effects must keep: at most one charge per key; one
   ending per effect; no ending while a send is in flight; no send from its deadline on; no
   version-conditioned step landing on a changed record.
6. **Shrink and keep.** A failure is reduced to the fewest requests and steps, printed as a
   timeline, and saved as a regression test.

What a failure looks like (the `version_match` hole above, had it been run):

```
miq stress media-desk: FAILED after 312 schedules (seed 0x5eed42)
smallest failing run, 2 requests:
  1. A: retouch(k1) reads File k1 at version v1
  2. B: retouch(k1) reads File k1 at version v1
  3. A commits: replace k1 (sent with no version)
  4. B commits: replace k1 (sent with no version), overwriting A
serial replay: B is refused (VersionMismatch); concurrent run: both answered Ok
whose bug: the runtime (a protection the design claims was not performed)
saved: tests/stress/regressions/retouch_0x5eed42.rs
```

**Whose bug it is.** The harness records each link apart, so it names where a failure comes from:

| What it sees | Whose bug | Where it goes |
|---|---|---|
| the deed did what its design did not say | Mithaq (tracer or exporter) | a soundness issue on the Mithaq repository |
| a protection the design claims was not performed | Mithaq (runtime) | a soundness issue |
| a shipped adapter broke its promise | Mithaq (adapter) | a soundness issue |
| the application's own adapter broke a promise it declared | the application | the report names the promise and its row in [ASSUMPTIONS.md](ASSUMPTIONS.md) |
| something outside Mithaq wrote the same tables | the deployment | the report names the assumption broken |
| a difference inside a declared tolerance | nobody | not reported |

A soundness issue is not a gap. A gap is a safe deed Mithaq refuses (it costs expressiveness and
goes in the [gap report](PORTING-AND-GAP-REPORT.md)); a soundness issue is an unsafe one it
passed (it costs correctness and comes before any feature). `miq report` bundles the reproducer
(the exported design, the seed and schedule, the timeline, the kit and checker versions) and
leaves the application's source out, as gap reports already do (`miq scrub`). Neither
`miq stress` nor `miq report` exists yet: step 5 below builds them.

**The harness must be able to fail.** It counts as evidence only if it fails on the `Unprotected`
strategy and on each of the seven holes above re-introduced, and passes the code as it is.

**Steps.**

| Step | What | Done when |
|---|---|---|
| 1 | Define the check: refused requests, declared tolerances, marks and in-flight effects, the effect rules; a design note, then a prototype on one design | it fails on `Unprotected` and on each re-introduced hole, and passes clean code |
| 2 | Generator, scheduler (pause points), recorder, seeds | a run of the classics corpus replays exactly from its seed |
| 3 | Serial-replay check, shrinking, regression files | classics, venue-desk and features run clean under a fixed budget per design |
| 4 | Effects: fault-injecting fakes, several relays, clock control, the effect rules | every effect test design runs clean; each re-introduced effect hole fails |
| 5 | `miq stress` and `miq report` for applications; the "whose bug" classification; "Reporting a soundness bug" in the porting guide | an application outside this repository runs it on its own deeds and adapters |

Step 1 comes first: everything depends on what counts as a failure, and a mistake there makes the
harness either blind or noisy. Steps 2 and 4 can then run in parallel. Step 5 also serves as the
conformance kit of Pillar 5 for outside adapters: a payment-gateway adapter that declares
`once_per_key` is run against it.

**Runs.** A short budget on every push; long runs nightly. Each failure found becomes a
permanent regression test.

**What it does not do.** It does not prove links 1 and 3; it finds where they break, with a
reproducer. It does not test the checker (link 2 is proved). It does not replace an
application's business tests: a deed that charges the wrong amount, serially, is not a race.

### Pillar 7: observability and verified concurrency PGO

**The gap it closes.** The planner picks each deed's protection from the design alone. It knows
that `book_room` and `set_coupon_cap` can wait on each other (`miq contention` prints the pair),
but not that `book_room` runs 2,000 times a minute and `set_coupon_cap` twice a day. So it cannot
tell when a lock-free reader that sometimes retries beats a locking one that never does, and the
author ranks redesigns by what they know of the traffic
([DESIGNING-FOR-MITHAQ, step 1](DESIGNING-FOR-MITHAQ.md#step-1-measure)).

PGO (profile-guided optimization) is what compilers do with the same problem: run the program,
record where it spends its time, compile again using the record. Here the record is a workload
profile, and what is "compiled again" is the choice of protection per deed. The word *verified*
is the difference: every plan chosen from a profile is proved by `mithaq-check` before it ships,
exactly as a plan chosen without one.

**What exists in 0.2.** One `Outcome` per request (`mithaq_runtime::observe`): the deed, its
decision, each lock with its wait, round trips, statements, attempts and retries, the landing,
the time, and the `#[logged]` request fields; an application attaches its observer with
`Shop::connect(pool).observed_by(o)` ([ONBOARDING §5](ONBOARDING.md#observing-requests-in-production)).
`miq contention` prints the predicted waits, and `RelayObserver` (`on_step`, `on_error`, `on_lost_lease`)
plus `Stepped.lost_leases` report relay pass results, errors, and lost leases in 0.2.x; nothing
keeps a traffic profile yet.

**Stage 1: observability.**

- **Structured per-event relay stream:** extending `RelayObserver` (which already reports
  `on_step`, `on_error`, and `on_lost_lease` with `Stepped { claimed, sent, ran, ended, lost_leases, faults }`)
  with per-send, per-silence, per-retry, per-ending, and deadline-reached events—so an effect stuck
  behind a silent gateway shows up as a stream of `silence` events on one key rather than only
  per-pass fault summaries.
- **A `ProfileRecorder` observer** writes a `WorkloadProfile` file over a window the operator
  chooses (the busy hour, not the day): per deed its arrival rate, its refusals by code, its
  retries and why, its lock waits by key (count, total, high percentiles), and a sample of its
  hottest key values. Keys are recorded as the landing names them, the names `miq contention`
  prints, so a measured wait can be matched to a predicted pair.
- **Optional `otel` and `prometheus` features** export the same as metrics:
  `mithaq_calls_total{deed,decided}`, `mithaq_lock_wait_seconds{deed,key}` (a histogram),
  `mithaq_retries_total{deed,why}`, `mithaq_refusals_total{deed,code}`. Off by default: the core
  depends on neither.

*Done when:* a run of the venue desk's benchmark writes a profile whose per-deed counts equal the
requests sent; every relay event of the effect test designs is reported once; the observer's cost
with the recorder on is measured and printed by the benchmark.

**Stage 2: traffic-weighted planning.**

- **A cost per protection.** Each keeper's offer gives store defaults: what a key lock, a row lock,
  a validation retry, a whole-kind lock costs on that store. A cost is never a correctness input:
  it only orders candidates the checker will judge.
- **Weighted by arrival rate.** A deed's cost is its protection's cost times its measured rate,
  plus what it makes others wait. Example: a profile with `view_room` (a reader) at 5,000 a
  minute and `rename_room` (a writer) at 3 a minute gives the reader validation (no lock; it
  retries in the rare minute a rename lands) and the writer the lock, the opposite of what a plan
  that weighs both alike may pick.

*Done when:* given a profile, the planner prints the cost of each deed's chosen protection and of
the alternatives it rejected, and on the benchmark's profile it picks a plan at least as fast as
today's in every scenario.

**Stage 3: verified PGO.**

- **Search.** The planner searches the finite space of protections per deed (none, validation,
  record, per item, group, owner, whole kind; Pillar 1's ladder) for the cheapest plan under the
  measured profile. A search may use a solver (weighted MaxSAT, pseudo-boolean optimization):
  only on the planner side, never in the checker.
- **Prove.** Every candidate the search returns is exported and judged by `mithaq-check`. A
  candidate it refuses is dropped and the next is tried; the plan in production is always one the
  checker passed. An optimality certificate checkable in Lean is a later option, not a
  requirement: the plan is sound whether or not it is optimal.
- **Offline only.** Re-planning happens at build time, from a saved profile. The running system
  never switches plans by itself.
- **A rolling deploy is checked as one design.** During a deploy, old instances run plan A and new
  ones plan B against the same tables. Either both plans are judged together, each deed under
  both of its protections in one design, or the change is rolled out expand-then-contract: first
  a plan that takes the union of A's and B's protections, then B once no instance runs A.
- **Re-plan only past thresholds,** measured at peak, with hysteresis so a plan does not flip back
  and forth. Starting values to calibrate: a retry rate above 5 to 10 % of a deed's requests, a
  lock wait above 20 to 30 % of its request time, or a predicted gain of 15 to 20 %.

*Done when:* a profile recorded on the benchmark's flash-sale scenario, fed back, yields a plan
the checker passes, the rolling-deploy check passes from the current plan to it, and the
scenario's throughput improves by the predicted amount within the measured noise.

**Why it is safe.** The planner is untrusted: whatever it picks, from whatever profile, the
checker validates before it ships, and the checker reads the design, never the profile. A wrong
or adversarial profile can make the plan slower; it cannot make it unsound. The one new
correctness question is the deploy, which is why two plans side by side are checked as a design
of their own.

### Order of work, and what "done" means

| Order | Pillar | 0.3 is done on it when |
|---|---|---|
| 1 | Pillar 2, lowering of L1 and L2 | no twin pair in `api_equivalence` is marked a known limit; a stored running total exports as one write of a fold |
| 2 | Pillar 1, auto-coarsening | no refusal remains whose only fix is "take a coarser lock"; `unnamed locks` is zero on every suite; every coarsening prints a note |
| 3 | Pillar 3, paths | N sequential upserts trace one path; no suite deed exceeds the path warning |
| 4 | Pillar 4, the rule | it is the review checklist for every change to the proof library |
| 5 | Pillar 5, keepers | both shipped keepers pass one conformance kit written against no store (open); a deployment of two arenas is declared without stand-ins (**done**: `crates/mithaq-pg/tests/outside_stores.rs`); a chain of effects with a compensation in another store is one declared workflow the checker accepts (open, [chains](#chains-of-effects-and-compensations-in-other-stores)) |
| 6 | Pillar 6, the history harness | the seven holes, re-introduced one at a time, each fail; the classics, venue-desk and features corpora and the effect designs run clean under the fixed budget per design |
| 7 | Pillar 7, observability and verified PGO | the done-when of each of its three stages; stage 1 can start at any time, stages 2 and 3 after Pillar 1's ladder |

L2 comes first because it is the one limit that touches trust in a verdict.

---

## 4. What will not change

These hold in 0.3 and after. A proposal that needs one of them changed is out of scope.

- **No solver in the trusted base.** The checker stays a total, decidable Lean function. An
  invariant certified by an external solver remains what it is today: an opt-in declaration,
  reported by name in the assumptions of every pass that uses it, never trusted silently.
- **No `sorry`, no custom axiom.** Every constant of the proof library rests only on `propext`,
  `Quot.sound` and `Classical.choice`. The gate audits this on every run, bans `sorry`, `admit`,
  `axiom` and `native_decide`, and re-checks every module with an independent checker.
- **One check, proved as it runs.** The executable check is the function the theorems are about.
  There is no second, hand-written copy of a rule.
- **The store takes at least the locks the design claims.** No runtime shortcut may hold less than
  what was proved. More is allowed, and costs only speed. Auto-coarsening changes which plan is
  proved; it never lets an unproved plan run.
- **No store is named outside its adapter.** The planner, the exporter and the checker never
  mention a store; every capability enters through a keeper's `Offer`. A test scans the planner's
  source for store names and fails on one, so the rule cannot erode by convenience.
- **Nothing is weakened silently.** A stale read is a `world.snapshot` with a reason, written by
  the author. A coarser lock is a note. A dropped protection does not exist.
- **A pass says what it assumed.** Every verdict lists the named assumptions it rests on
  ([ASSUMPTIONS.md](ASSUMPTIONS.md)), and a new store mechanism enters as a new named assumption
  with a test, never as an unstated one.
- **The code that is checked is the code that runs.** No separate model, in 0.3 or later.
