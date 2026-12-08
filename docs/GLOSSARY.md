# Glossary

Mithaq uses the standard words of the concurrency-control literature wherever one exists, and four
words of its own: **deed**, **arena**, **keeper**, **fold**. No word is tied to one technology: a
*record* is a row in Postgres and an object in an object store.

Each entry gives the meaning, an example, and the nearest familiar term.

## The four words of its own

**deed** (also **command** in user-facing walkthroughs): a command of the application, written as one Rust function (`#[deed]`) that reads, tests preconditions and writes. *Example:* `book_room`. *Nearest term:* a transaction's body; a deed differs in being traced, so the tool knows everything it can read or write.

**arena**: a consistency boundary: a set of record kinds kept by one store, inside which a commit is
atomic. *Example:* all the tables of one Postgres database; an object store is another arena.
*Nearest term:* a database; an arena is the unit, a deployment may have several.

**keeper**: whatever keeps an arena and takes its commits. *Example:* Postgres, through `mithaq-pg`;
SQLite, through `mithaq-sqlite`.
*Nearest term:* a resource manager.

**fold**: a value computed over a selection of records. *Example:* the sum of the `used` counts of a
coupon's parts. *Nearest term:* an aggregate.

## Modelling

**kind**: a type of stored record with a key and fields. *Example:* `Booking`. *Nearest term:* a
table.

**record**: one stored value of a kind. *Nearest term:* a row.

**granule**: the unit a lock covers. A kind declares its granularities: one record by key, a
**group** (all records sharing the values of chosen fields, present or future), or the whole kind.

- *Example:* the group of bookings with `room = 10, day = 3`; locking it also stops an insert of a
  new booking for that room and day.
- *Nearest term:* a lock's resource; a group does the job of a predicate lock on an equality.

**reference**: a field holding the key of a record of another kind. *Nearest term:* a foreign key.

**design**: the whole application as the checker sees it: kinds, arenas, deeds, other actors, and
what each store offers. One design is one `.miq` item.

**other actor** (in the IR, `others`): something that writes to the arenas and is not a request
running a deed: a relay delivering owed work, a scheduled job, or an unported legacy handler that
was declared. The checker considers their writes too.

**offer**: what a store can do: which lock forms, which constraints, at what relative cost. The
planner picks protections only from the offer, and no store is named anywhere else.

- *Example:* Postgres offers key locks, group locks, whole-kind locks and unique keys; SQLite
  offers the same lock forms, each met by its one write lock, and no version checks.

**deployment**: the mapping from kinds to stores, with each store's offer and its declared unique
keys.

## A request's life

**request**: one execution of a deed with its inputs.

**read**: fetching records, by key or by selection. **Scan**: a read by selection (a condition
rather than a key).

**precondition**: a test the decision depends on. *Example:* "the wallet's balance is at least the
price". The guarantee is that it still holds at commit.

**commit** / **landing**: **commit** is the atomic step in which a request's writes take effect in an arena (one Postgres transaction). **Landing** is a live public API term (`Landing`, `LandingFn`, `LandingFn::replay()`, `ConditionalLanding`, `land_<hash>`, `stepLandsOnlyAtItsVersion`) naming the compiled atomic execution of a commit or an outside-store step at its target store.

**answer**, **rejection**: what the request returns: the deed's answer, or one of its declared
rejections. *Example:* `Taken`, when the room is already booked.

## Protection

**protection**: what keeps a precondition true from the read to the commit. Three families:

- **pessimistic**: a **lock** taken before reading.
  - **Shared** locks admit each other and exclude exclusive ones.
  - An **intent** lock is the mark a writer of one record takes on the enclosing group or kind, so
    that a lock on the whole group conflicts with it.
  - An **advisory** lock stops only requests that ask for it, and is sound only when every writer
    of its granule does.
- **optimistic**: a **validation** at commit: re-read what the decision depended on and refuse or
  retry if it changed. A **read-set validation** re-checks a scan.
- **structural**: no lock and no validation, because no writer can break the precondition.
  *Example:* a unique key enforced by the store; an increment against a bound that only moves away.

**dependent lock**: a lock whose granule is named by a value read earlier in the same request.
*Example:* TPC-C `payment` finds a customer by last name, then locks that customer.

**delete-sparing lock**: a lock on a group taken so that it stops what could bring a record into
the group (an insert, a set of a field the group is named by) and lets a delete through.

- **Who asks for it:** the design does not ask for it; the checker derives it for a lock whose
  every read is only asked "none found" (`sel.is_empty()`), where some deed only deletes records
  of the kind and holds no lock of that grouping.
- **What a deleter owes:** a deed that only deletes then owes the lock nothing.
- *Example:* `hold_code` holds the articles of code `c` and asks that there is none; `put_article`
  (an insert of code `c`) waits for the lock, `drop_article` (a delete) does not ask it, and "none
  found" stays true either way.
- *Nearest term:* a gap lock, which stops inserts into a range and not deletes.
- **What it rests on:** a pass that uses it names the assumption `FiniteStore`.

**FiniteStore**: the named assumption that the store holds finitely many records of a kind.

- **Why it is said:** the model's state is a map over every possible key, so it must be said; every
  database meets it.
- **When it is reported:** only where a "none found" check is kept against deletes
  ([ASSUMPTIONS.md](ASSUMPTIONS.md) shows the history it rules out).

**strategy**: one proved way of keeping a precondition, combining the above. The checker's refusal
names the closest strategy that almost applied.

**plan**: the protections the planner derived for one deed, and the statements that realize them.

## The checker

**check**: the function `check : Design → Except Refusal Unit`. A **pass** is `ok`.

**rule family**: one of the eight groups of rules: well-formedness, invariant preservation, locking
discipline, isolation, declaration conformance, idempotence, sagas, constraint enforcement.

**obligation**: what one rule family establishes about a passing design; the eight together imply
the guarantee.

**refusal**: the checker's "no". It names the rule family, the place (a deed, a case, a write), and
the **lack**: the missing thing. *Example:* `Isolation` / `notByKey` on read 2.

**control**: a design with one protection deliberately removed, which must be refused.

**guarantee**: what a passing design keeps on every valid history:

- each committed decision is the one its deed would make on the state at its commit, so the commit
  order is a serial order (serializability), up to declared tolerances;
- every declared constraint holds;
- retries are answered once;
- sagas end.

**tolerance** (`world.snapshot`, in the IR `anomaly`): a declared, visible exception: a named read that
may be stale.

**assumption**: a named hypothesis of the soundness theorems about the runtime or the store. A pass
lists the ones it used. See [ASSUMPTIONS.md](ASSUMPTIONS.md).

**store contract** (`valid`): the assumption about the store itself: locks exclude, a commit is all
or nothing, a request reads after its locks.

**history**: a sequence of events (reads, lock grants, commits, time passing) with the states
between them. The theorems quantify over every valid history.

## Beyond one commit

**request key**: a caller-chosen key that makes a request idempotent: a retry with the same key
gets the stored first answer.

**saga**: a deed whose effect spans several commits or stores. Each step is **owed work** recorded
with the first commit and delivered by a **relay**; a step that cannot complete is undone by its
**compensation**. *Nearest term:* the transactional outbox pattern.

**outside store**: a store a deed never commits in, but asks to make writes: declared on a type
with what it promises (`#[store(keeper = gateway, once_per_key, readable)] pub struct Payments;`).
*Example:* a `PaymentGateway`; an object store. *Nearest term:* a third-party API; unlike a plain
API client, its promises are declared and checked at startup.

**adapter** (of an outside store): the code that makes the writes of one outside store and reads it
back (`impl OutsideStore`), given to the application at startup (`.with(adapter)`). *Example:*
`mithaq_objects::Objects<Media>`. *Nearest term:* a client wrapper; it must also say what it
offers, and map each result to an answer.

**effect**: a write this application asks an outside store to make, declared once by type
(`impl Effect for PayForBooking`) and sent from a deed with `world.send`. *Example:* charge payment
7 at the gateway. *Nearest term:* a saga step; an effect is one step with its endings.

**step**: the write an effect sends, of a kind kept in the outside store. *Example:*
`Charge::insert(Charge::new().id(p).amount(500))`. *Nearest term:* an outbox message.

**mark**: a record here, written in the same commit as the decision, that says an effect is in
flight while some of its fields are empty. *Example:* a `Payment` whose `settled_at` is empty.
*Nearest term:* a "pending" status row; the mark is that row, made part of the proof.

**relay**: the loop that sends owed steps after their commit, records each answer, and runs the
deeds that end each effect (`app.relay().spawn()`, `mithaq-pg`). *Example:* it charges payment 7,
sees "charged", and runs `confirm_payment`. *Nearest term:* an outbox poller.

**answer to silence**: what an effect does when its store gives no answer (a timeout, a lost
response): `keep_asking`, `give_up_after`, `cancel_first` or `nothing_to_undo`, the first word of
its plan. *Example:* a charge under an idempotency key keeps asking. *Nearest term:* a retry
policy; it also says how the relay learns the answer before an ending (a resend, an ask at the
deadline, a cancel): silence itself is never taken as an answer.

**kept at landing**: a value a deed sends in a step that the receiving store checks again where
the step lands, so it is not asked to be kept to the deed's commit. *Example:* `trim` reads `File/k`
as a snapshot at v1 and sends a replace naming v1 (`ifVersion`); the store lands it only while
`File/k` is at v1, else the effect's rejection ending runs. *Nearest term:* optimistic concurrency
with an `If-Match` header; unlike a validation at commit, a conflict undoes the effect after the
commit instead of refusing the deed.

**staging**: where an object's bytes wait before the effect that stores them commits:
`staging/<blob id>` in the object store, copied into place by the relay. *Example:* an upload of
5 bytes is staged, the deed commits with the blob id, the relay copies it to `File/<key>`.
*Nearest term:* an upload to a temporary key; here the commit carries only its id.

**constraint**: a declared invariant over records (`#[check(..)]`, `#[unique]`, an enforced
`#[reference]`). **Structural constraint**: one
the store enforces itself, such as a unique key.

**bound**, **pool**: a declared limit on a field or on a fold. A pool splits one capped counter
into parts so that concurrent takers do not all contend on one record.

## Running

**Planned**, **Locking**, **Serializable**, **Unprotected**: the four ways `mithaq-pg` can run a
deed. `Planned` uses the derived plan and is what the checker judged; the others are baselines.

**claim** / **lease**: in the IR and `mithaq-ir` (`Claim`), a lock declaration; in the outbox relay, claiming an owed `mithaq_outbox` row via `FOR UPDATE SKIP LOCKED` for a bounded **lease** duration (`Relay::holding`, or `keep_asking(lease)` retry interval).

**re-check** (commit-time validation): re-reading guarded rows/predicates inside the compiled landing (`land_<hash>`) and raising `recheck:...` to retry from Trip 1 if any depended-on value changed.

## Older words you may meet in the source

Some comments and internal Rust names predate this vocabulary. They mean the same things:

| Older word | Means |
|---|---|
| claim (in lock plans / `mithaq-ir`) | lock |
| premise | precondition |
| re-test (re-check in runtime SQL) | validation |
| way | strategy |
| gap (as a declared exception) | tolerance |
