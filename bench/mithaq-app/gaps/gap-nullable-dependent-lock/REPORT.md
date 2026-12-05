---
gap_id: gap-nullable-dependent-lock
title: A write keyed by a nullable reference field cannot take its lock
layer: exporter (most likely; the checker's WellFormedness rule may also need a guarded form)
severity: medium (a restructure of another deed passes; no restructure exists for the deed itself)
mithaq_version: 0.1.0-alpha.1
pairs:
  - WellFormedness / unguardedRead [detail "read 0 field 1"]   (item: precondition 0)
  - WellFormedness / unguardedRead [detail "read 0 field 1"]   (item: dependent 0)
  - Isolation / readsFact [detail "read 0"]                    (the other deed, collateral)
race_verdict: R2
source_mechanism: the row lock that `UPDATE .. SET n = n - 1 WHERE id = $1` takes itself (the key comes from the DELETE .. RETURNING row's nullable column)
workaround: declare the other deed's condition as a constraint (`ConstraintDef`, `#[enforces]`) so it stops reading `n`; the writer then needs no lock. Costs: the condition is checked at the landing, not in `decide`; the refusal code is bound to one constraint.
---

## 1. What the application needs

A booking may hold a coupon (`bookings.coupon_id` is nullable). Cancelling the booking deletes it and
gives the coupon use back: `UPDATE coupons SET used = used - 1 WHERE id = <the booking's coupon_id>`.
Another command, `set_coupon_cap`, reads `used` and refuses a cap below it. In the reproduction:
`delete_part` removes a part and lowers the count of its parent (the part's `parent_id` is nullable and
declared `#[reference(to = Parent)]`); `set_cap` reads `count` and refuses a cap under it. Concretely:
part P1 belongs to parent 7 (cap 1, count 1); `delete_part(P1)` must lower parent 7's count to 0
while `set_cap(7, 0)` runs beside it.

## 2. The race in the original

Original: `bench/ref-sql/src/lib.rs`, `cancel_booking` and `set_coupon_cap`, mode `ForUpdate`.

```
T1  A (cancel_booking b1)   DELETE FROM bookings WHERE id = b1 RETURNING user_id, paid, coupon_id  -> coupon 7
T2  B (set_coupon_cap 7 0)  SELECT used FROM coupons WHERE id = 7 FOR UPDATE                       -> used = 1, row 7 locked
T3  A                       UPDATE coupons SET used = used - 1 WHERE id = 7                        -> waits for B's row lock
T4  B                       cap 0 < used 1 -> BelowUsed, ROLLBACK                                   -> lock released
T5  A                       the UPDATE proceeds: used = 0; COMMIT
Outcome: B refused on a value A was about to lower. No invariant breaks: A only lowers `used`, so
`used <= cap` and `used = the number of bookings holding the coupon` stay true.
```

What in the original prevents T2 or T4? The row lock of A's own `UPDATE` (R2). In mode `Naive` there is
no lock and the same interleaving gives the same harmless outcome.

## 3. Minimal reproduction

`repro.rs` (3 kinds at most, 2 deeds; the file is kept to the shape the guide's step 5 leads to: the
other deed's write is made keyed by reading the parent under the guard). Export with
`cargo run -q -p venue-desk --example gap_repro -- --out target/venue-desk-gap`. `repro.mithaq` is the
`whole.mithaq` of that export.

## 4. The exact output

`expected.json` is the unedited answer of `mithaq-check batch --all < repro.mithaq`. In short, via
`mithaq-conf check target/venue-desk-gap`:

```
REFUSED  delete_part
           WellFormedness / unguardedRead [detail "read 0 field 1"] at {"idx":0,"tag":"deed"} {"idx":0,"tag":"precondition"} (closest strategy: none)
           WellFormedness / unguardedRead [detail "read 0 field 1"] at {"idx":0,"tag":"deed"} {"detail":"0","name":"dependent","tag":"other"} (closest strategy: none)
REFUSED  set_cap
           Isolation / readsFact [detail "read 0"] at {"idx":0,"tag":"deed"} {"idx":0,"tag":"case"} (closest strategy: readsNoFact)
```

`mithaq-check text-ir --deed 0` of the whole design shows the cause: the exporter adds a re-check
`require r0.1 == in1 else c8` for the key it guessed (`in1`), and `dependent: [field(1, 0, 1)]`, but
field 1 (`parent_id`) is nullable and the re-check has no `?r0.1` guard:

```
 reads: [ read k0 key in0 ; read k1 key in1 ]
 preconditions: [ require r0.1 == in1 else c8 ]
 dependent: [ field(1, 0, 1) ]
 cases: [ when: all [found r0, any [all [not(?r0.1)], all [not(found r1)]]] writes: [ delete k0[in0] ]
          when: all [?r0.1, found r0, found r1] writes: [ delete k0[in0] ; set k1[r0.1].2 -= 1 ] ]
```

(`set_cap` is refused here only because `delete_part`, an actor of its design, writes `count` with no
lock; once `delete_part` can take its lock the second refusal goes with it. In the venue app the
same `set_coupon_cap` passed alone and was refused only in the whole design, with
`LockingDiscipline / writerNotLocked [detail "4"] ... dependentLock "4.0"`.)

## 5. Attempt log

| # | idiom (guide step 5) | change | result | why not the answer |
|---|---|---|---|---|
| 1 | writerNotLocked 1: make the write keyed | `Coupon::at(&id).set_with(..)` with `id` from `if let Some(id) = booking.coupon_id().get()` | whole: `writerNotLocked [4] dependentLock 4.0` | keyed, but takes no lock |
| 2 | "Looks missing": a hold on a row you do not decide on | `world.lock(Coupon::by_key(&id))` before the write | `unguardedRead [read 0 field 5]` | the lock is a dependent lock through a nullable field |
| 3 | readNotLocked 4: read the record, key the second read by its field | `world.read(Coupon::by_key(&id))` inside the guard | same `unguardedRead` | same |
| 4 | the same inside `world.precondition(P, ..)` | read and guard inside one precondition | same | the unguarded term is the exporter's own re-check |
| 5 | the same, refusing a missing coupon | `.ok_or(NoCoupon)?` | same, precondition 1 | a guard in the deed is not copied into the exporter's re-check |
| 6 | last resort: coarser lock | `world.lock(Coupon::whole())`, then `.exclusive()` | each passes; whole still `writerNotLocked dependentLock 4.0` | a whole-kind lock does not count as the dependent lock |
| 7 | key made non-null | `Coupon::by_key(b.coupon_id().unwrap_or(0))` under the guard | same `unguardedRead` | the check is on the source field, not the key's form |
| 8 | InvariantPreservation: guard as a declared constraint | `ConstraintDef` `used <= cap`, `#[enforces]` on `BelowUsed`; `set_coupon_cap` stops reading `used` | passes, whole too | works, but changes the other deed's shape (see the workaround) |

## 6. Which layer, and why

`exporter`, cheapest first. The design shows the exporter's own re-check of the guessed key
(`require r0.1 == in1`) comparing a possibly-null field with no guard. The same guess for a non-null
field (the wallet, `field(2, 0, 3)` in the app) is accepted. If the checker is right to want a guard,
the exporter should print `require any [not(?r0.1), r0.1 == in1]` (the case guard `?r0.1` already exists
in `cases`). If the checker cannot take that form, the next layer is the checker's WellFormedness rule.

## 7. The feature case to add

- Positive: `repro.rs` exports, and `mithaq-conf check` prints `0 refused`; the deed's design carries a
  guarded re-check for its nullable key.
- Negative (one change): remove `if let Some(id) = ..` guard so the coupon is written for a booking
  with none (key `r0.1` null): refused.
- Postgres race: `delete_part` of a part that has a parent, against `set_cap(parent, 0)`, four
  workers, twelve rounds; the count never exceeds the cap and the count equals the parts holding the
  parent.

## 8. Status: closed for `delete_part`

The exporter now prints the guarded re-check, `require any [not(?r0.1), r0.1 == in1] else c8`, and
keys the guarded write by the carried input (`set k1[in1].2 -= 1`); the checker accepts that form
(`pinsWhereHeld` in `lean/Mithaq/Check/Locking/Rules.lean`, proved in `lean/Mithaq/Sound/Locking.lean`).
Sections 1 to 7 are kept as written.

With this report's two deeds, `mithaq-conf check` now prints `ok delete_part`, and still refuses
`set_cap` and `whole` with `Isolation / readsFact [detail "read 0"]`. Section 4's note that this
refusal "goes with" the first one was wrong: the same two deeds with a non-null `parent_id` get the
same refusal. No deed here raises `count`, so the exporter gives `set_cap` no lock, and the checker
has no credit for a read whose only writer lowers the value. That is a separate shape, not this gap.

The feature case of section 7 is `tests/features/src/nullable_lock.rs`: the same two deeds plus
`add_part`, which raises the count as `book_room` does in the application. It prints `4 ok, 0
refused`. The control without the guard is `tests/features/tests/nullable_lock_unguarded.rs`; the
Postgres races are `tests/races/tests/nullable_lock.rs`.
