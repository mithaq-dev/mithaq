# Assumptions

A design that passes `mithaq-check` is proved correct **given** the assumptions on this page, and
nothing else.

- **Each one is a named hypothesis** of a theorem in the proof library.
- **The checker's answer lists the names a particular design rests on**
  (`"assumptions": [...]`), so a reviewer reads a short list, not this whole page.

*Example.* A design with one deed that locks a wallet, reads its balance and debits it reports, among
others:

- `valid`: the store's locks really exclude each other;
- `ReadsAfterLocks`: the store takes the lock before it reads the balance.

If the adapter read first and locked afterwards, the proof would not apply, and the report says so
by name.

How to read a row:

- **Name**: the identifier in the checker's answer and in the Lean statement.
- **Class**: `c` is the store's contract (what a lock and a constraint must do); `d` is a named
  assumption on the runtime, the environment or the store; `b` is not an assumption any more: the
  check proves it from the design, and the row stays so the name can be looked up.
- **Reported**: on every passing design, only when the design uses the feature that needs it, or never.
- **Lean constant**: where the hypothesis is stated. Open that definition for the exact meaning; the
  sentence here is a summary.

The checker's gate fails if a name in the checker's list is missing from this page
(`mithaq-test`: "every assumption named in docs/ASSUMPTIONS.md").

## The store's contract

The store's contract is the definition `valid` in `Mithaq.Kernel.World` (file
`Kernel/World/History/Valid.lean` in the proof library): a history of moves is valid when every move is allowed
where it is made and its writes take the state to the next one. In the model's words:

- a request's messages are sent in order, each after the one before it committed, and within the
  request's deadline;
- a request reads after its locks are taken, and at one instant per arena;
- a keeper takes a message only when no lock held by another request blocks it, and a held lock
  blocks **every** writer of its granule;
- a message that is taken applies all of its writes, and a message that is refused applies none.

The Lean sentences below call the clauses of this contract K1 to K5.

**Advisory locks.** An *advisory* lock stops only the requests that ask for it.

- A store that binds some locks this way keeps the weaker `validCoop` (`History/Coop.lean`), which
  is `valid` with that one change.
- The theorem `validCoop_is_valid` recovers `valid` when every writer into such a lock's granule
  asks a conflicting lock.

| Name | Reported | Statement | Lean constant |
|---|---|---|---|
| `valid` | every pass | The store keeps the keeper contract K1-K5, every lock stopping every writer of its granule. | `Mithaq.Kernel.World.valid` |
| `validCoop` | when the design uses the feature | A store binding some locks as advisory keeps K1, K2, K4, K5, and each advisory lock stops every message asking a conflicting lock. | `Mithaq.Kernel.World.validCoop` |

## The runtime, the environment and the store

These are met by the runtime (`mithaq-runtime`), by the adapter of each store (`mithaq-pg` for
Postgres) or by the deployment.

`tests/races/` exercises three scenarios Postgres must get right (a group lock against an insert,
two validations of one record) with two connections in a forced order; it is not yet one test per
assumption.

| Name | Reported | Statement | Lean constant |
|---|---|---|---|
| `runsTheData` | every pass | The runtime runs exactly the design: its keepers and clock, one deed instance per request, and only the design's messages from other actors. | `Mithaq.Meaning.runsTheData` |
| `keepersAsDesigned` | every pass | The stores are the design's arenas, each keeper running the design's clauses. | `Mithaq.Meaning.runsTheData` |
| `clockAsDesigned` | every pass | The clock is the design's time kind. | `Mithaq.Meaning.runsTheData` |
| `runsItsDeed` | every pass | Every request runs an instance of the deed its permission names, presenting nothing. | `Mithaq.Meaning.runsItsDeed` |
| `othersRunTheirBodies` | every pass | Every other actor sends only a body the design declares, each on an input of its own. | `Mithaq.Meaning.runsTheData` |
| `keyFromTheKeyField` | when the design uses the feature | A request's key is its call's value at its deed's key field, and none where the deed declares none. | `Mithaq.Meaning.keyedAsDeclared` |
| `permissionFieldFilled` | when the design uses the feature | The runtime fills the reserved permission input field with the request's permission. | `Mithaq.Meaning.keyedAsDeclared` |
| `answersStoredByCallerAndKey` | when the design uses the feature | A request's answer is stored under its caller and its key. | `Mithaq.Meaning.keyedAsDeclared` |
| `fingerprintExact` | when the design uses the feature | On two keyed calls of one caller the fingerprint is equal exactly where they compare alike. | `Mithaq.Meaning.fingerprintExact` |
| `tracedPathsOnly` | every pass | Every request runs a path the exported IR describes; an untraced path is outside the guarantee. | (documented; the scope of `Mithaq.Meaning.runsTheData`) |
| `startsWell` | every pass | The store starts well formed, keeping every state constraint, with sane time and every guarded kind empty. | `Mithaq.Kernel.Contract.Checklist.startsWell` |
| `lockedCommitsInTime` | every pass | A deciding message of a request leaning on its locks lands before the request's deadline. | `Mithaq.Kernel.Contract.Checklist.lockedCommitsInTime` |
| `lockedRunsActLate` | every pass | No run acting for a request leaning on its locks lands inside that request's read windows. | `Mithaq.Kernel.Contract.Checklist.lockedRunsActLate` |
| `ReadsAtOneInstant` | when the design uses the feature | A request whose deed sends nothing reads each arena at one instant of the history, after its locks and by its deadline: one REPEATABLE READ READ ONLY snapshot, or reads re-checked, each read's whole predicate, and on a conflict retried in one snapshot. | `Mithaq.Kernel.Contract.Checklist.readsAtOneInstant` |
| `timePasses` | every pass | On an endless history the clock passes every instant. | `Mithaq.Kernel.Contract.timePasses` |
| `startsTied` | when the design uses the feature | Every declared tie holds at the start, and every timed tie from the start instant on. | `Mithaq.Kernel.Contract.Checklist.startsTied` |
| `freshIds` | when the design uses the feature | Ids of a kind a materializer guards are never reused. | `Mithaq.Kernel.Contract.Checklist.assumedLeft` |
| `FiniteStore` | when the design uses the feature | Every state of the store holds finitely many records of each kind over which a precondition asks that a selection found none and is kept against writers that only take records away. | `Mithaq.Kernel.Contract.Checklist.finiteStore` |
| `sagaHelpersTimely` | when the design uses the feature | An ending of an open saga instance enabled throughout a stretch longer than its bound lands in it. | `Mithaq.Kernel.Contract.sagaHelpersTimely` |
| `sagaEndingRequested` | when the design uses the feature | While a saga instance whose name declares endings is open, a request for a branch ending it is enabled, is accepted and writes the instance's record. | `Mithaq.Sound.sagaEndingRequested` |
| `sagaStepLands` | when the design uses the feature | While an instance of a saga that ends when its step lands is open, the relay's landing of a step for its record is enabled: the relay holds the step, or a later opener's run (a sweep) has sent a new one for the same key; that the later run lists every record whose step failed is part of this assumption, not checked. | `Mithaq.Sound.sagaStepLands` |
| `stepLandsOnlyAtItsVersion` | when the design uses the feature | A step conditioned on the version of a record a deed read as a snapshot lands only while that record still stands at that version (the store refuses it otherwise, the object gone included, and a version is never reused), and on that refusal the relay runs the saga's rejection ending: the step's version is never stale where it lands. Example: `trim_snapshot` reads `File/k` at v1 and sends a replace at v1; another writer replaces the file (v2) before the relay sends; the store refuses the replace, and `swap_refused` records it. | (documented; the store side of `Mithaq.Check.outboxVersionKeptAt`) |
| `relayRunsOnlyOwed` | when the design uses the feature | A relay body runs only a step a committed opener sent: each record of its saga's kind it writes at a key follows an opener's commit whose outbox sent that saga's step at that key (outbox rows are written only inside their opener's own commit, and the relay runs only those rows, each by its own op and key). | `Mithaq.Sound.relayRunsOnlyOwed` |
| `ExemptDeletesOnlyRefused` | when the design uses the feature | A record of a tombed kind that an exempt deleter deletes is one every reader that could rely on it refuses: in every history, an exempt body's committed delete never lands, inside an accepted request's read window, on the record that request read by key and kept by its tombstone (the deleter deletes only keys an attach refused as invalid; one deterministic validity test serves every attach; keys are created once). | `Mithaq.Sound.ExemptDeletesOnlyRefused` |
| `providerAnswersOnceInBound` | when the design uses the feature | A provider a saga calls answers within the saga's bound and makes at most one effect per instance. What the runtime provides around it: silence (its own send timeout, a lost answer) is recorded, never taken as an answer; the relay asks again (a resend under the same key; from a `give_up_after` deadline a resend or a read by key; under `cancel_first` a cancel by the key), and runs an ending at a bound only once the store answered (only `nothing_to_undo()` ends on silence, where no ending depends on the answer). A provider silent past the bound makes the ending late, never wrong: the bound is what this assumption gives. | (documented; under `Mithaq.Sound.sagaEndingRequested`) |
| `presentValuesPresent` | when the design uses the feature | A value the check calls present is present when the runtime writes it. | (documented; the runtime side of `Mithaq.Check.presentVal`) |
| `bodyHeldInputsAsDeclared` | when the design uses the feature | A body's declared held inputs are held by its source deed's preconditions. | (documented; `Mithaq.IR.Body.holds`, read by `Mithaq.Check.bodyPresent`) |
| `noWriterOutsideTheDesign` | when the design uses the feature | Every writer of the stores is a request or a declared other actor. | `Mithaq.Sound.noWriterOutsideTheDesign` |
| `FreshIdsUnheld` | when the design uses the feature | A fresh id, minted or caller-supplied, is locked by no client but its inserter where it is created. | `Mithaq.Sound.FreshIdsUnheld` |
| `GroupOfValuedAtLanding` | when the design uses the feature | A groupOf or groupOfTarget lock, an other actor's or a deed's writer lock (filled on its call's reserved input, refilled at each landing; a retry is a new request), is valued from the stored record at its landing (for groupOfTarget, the record at the target update write's key on the deciding branch), its set fields taking their set values and its other grouping fields the stored ones, in the one sorted lock pass before the writes; an absent record gives no lock; a record moved between the read and the lock makes the landing retry. | `Mithaq.Sound.GroupOfValuedAtLanding` |
| `SelectedValuedAtLanding` | when the design uses the feature | A selected lock of an other actor's body or a deed is valued at its landing: the landing evaluates its write's scan on the stored records, takes each selected key in the one sorted lock pass before the writes, and the write deletes or sets only those captured keys. | `Mithaq.Sound.SelectedValuedAtLanding` |
| `WhereGroupsValuedAtLanding` | when the design uses the feature | A groupOfWhere lock of an other actor's body or a deed is valued at its landing: the landing evaluates its write's scan on the stored records, computes each selected row's group under the lock's grouping from fixed fields in its sorted lock pass before the writes, and takes each group on the names the holders' group locks use. | `Mithaq.Sound.WhereGroupsValuedAtLanding` |
| `PageLocksFromRead` | when the design uses the feature | A perRow lock of a deed is valued from its earlier locked read in the same transaction: the store acquires the call-named lock keeping that read, executes the read, takes one lock per returned row in sorted order on its granule values, holds those locks before running correlated inline reads or writes over the page, and for any perRow upsert whose target record is already present its grouping fields match the ifAbsent record's. | `Mithaq.Sound.PageLocksFromRead` |
| `JoinLocksFromRead` | when the design uses the feature | A byJoin granularity groups child records by their immutable parent record's immutable target field: a reader taking a perRow byJoin lock fills its join list from the earlier locked read and locks every parent group in the page; every peer writer touching a child record whose parent belongs to a locked group holds a conflicting byJoin lock on that parent group at landing (via values after a same-body parent insert, groupOf, or groupOfWhere). | `Mithaq.Sound.JoinLocksFromRead` |
| `SelectedIdsFresh` | when the design uses the feature | A key of a selected kind some write deletes is created at most once, never where a record is present at the start, and no request inserts or upserts a key it read; other keys of the kind may be created by anyone. Met per kind by its declared id source: generated (a fresh id minted per insert) or callerSupplied (each id given to one insert in the whole history, other actors included, for example a UUID v7 the handler mints per insert), or counter (each id embeds the counter field's value from before the inserting message raises it); never for a derived kind. | `Mithaq.Sound.SelectedIdsFresh` |
| `ReadsAfterLocks` | when the design uses the feature | A request's reads come after its last lock landed: the store takes the locks before the reads; or it reads earlier and, under the landing's locks, re-checks each read's whole predicate and every value its answer, preconditions and writes used, aborting or retrying on any difference. | `Mithaq.Kernel.World.readInTimeCoop` |
| `HeldToLanding` | when the design uses the feature | A request whose deed's write rests on its own exclusive group or per-item lock (ownLockDeed) holds every one of its locks from its read at that lock's keeper until it sends its writing messages, with no other request acting for it (actsFor) during that window: the store takes the locks before the reads, keeps them to transaction end without sharing them with another session (actsFor is strictly post-commit hand-over), and aborts on lock timeout. | `Mithaq.Sound.HeldToLanding` |
| `foldReadsDeclaredFields` | when the design uses the feature | A fold declaring the fields it reads depends on no other field of a row: the runtime hands it only those fields, or the fold reads no other. | (documented; the scope of `Mithaq.Meaning.runsTheData`: `Mithaq.Meaning.foldView`) |
| `lockWaitsEndByDeadline` | when the design uses the feature | A store binding a lock to every writer ends a writer's wait at it by the request's deadline. | (documented; a store binding a lock `everyWriter` by a whole-kind lock) |
| `declaredInvariantsHeldAtStart` | when the design uses the feature | The store starts with every declared record bound and group fold held. | `Mithaq.Sound.recordBoundsHeld` |
| `ProposalCarriedToCommit` | when the design uses the feature | A read marked proposal produces candidate identities and fixed fields at decision time that are carried unchanged to the deciding arena, where the declared preconditionValidation re-tests every guard over those candidates against live commit-time state. | `Mithaq.Meaning.proposalPlaces` |
| `ArenaPredicatesHeldAtStart` | when the design uses the feature | The store starts with every used declared arena predicate held. | `Mithaq.Sound.arenaPredicatesHold` |
| `SmtCheckedPredicatesValid` | when the design uses the feature | Every used smt-checked arena predicate's external solver certificate is valid for the design's writes to its kinds. | `Mithaq.Sound.SmtCertificatesValid` |
| `StoreAssumedPredicatesEnforced` | when the design uses the feature | Every used store-assumed arena predicate is enforced at commit time by its named store mechanism on its arena. | `Mithaq.Sound.StoreEnforcesPredicates` |
| `SettledWithinDeadline` | when the design uses the feature | Every non-blocked post-lock message settles at or before its request's declared deadline. | `Mithaq.Kernel.World.History.Twin.SettledWithinDeadline` |
| `ActsForAfterDecided` | when the design uses the feature | actsFor never fires on lock-acquisition messages, and any relay acting for a request sends only after the parent request has settled a post-lock message and at or after the parent's firstRead. | `Mithaq.Kernel.World.History.Twin.ActsForAfterDecided` |
| `LocksPassBefore` | when the design uses the feature | Lock-acquisition before constraints are state-independent on lockBody. | `Mithaq.Kernel.World.History.Twin.LocksPassBefore` |
| `ReadsAtFirstRead` | when the design uses the feature | Every arena read of a request observes the snapshot at firstRead. | `Mithaq.Sound.ReadsAtFirstRead` |
| `NoActsForWhileHeld` | when the design uses the feature | No relay acting for a request sends a message while that request still holds any lock. | `Mithaq.Sound.NoActsForWhileHeld` |
| `CoopWritersAsk` | never: superseded | Every writer into an advisory lock's granule asks a conflicting lock (superseded by formsFit). | `Mithaq.Sound.CoopWritersAsk` |

### `FiniteStore`, by example

- `hold_code` asks that no article has the code `c` and holds no lock.
- `drop_article` deletes an article.

A delete cannot make "none found" false, so the checker passes the pair with no lock. The proof
needs one fact about the store that every real store has and the model does not: a kind holds
finitely many records.

The model's state is a map from every possible key to a record or nothing, so a state with
infinitely many articles of code `c` is a state of the model. A selection of infinitely many
records has no list of rows, and the model answers it with the empty list:

- T1: the store holds infinitely many articles with code `c`. `hold_code` selects them, gets the
  empty list and decides "none found".
- T2: a `delete_where` removes all of them but one.
- T3: at `hold_code`'s commit the selection has one row. "None found" is false, with no arrival.

`FiniteStore` rules T1 out:

- the store holds finitely many articles, so an empty answer means no article has the code, and
  removing records keeps it so;
- a database holds finitely many rows; an object store, finitely many objects.

The assumption is reported only by a design that has such a precondition (`Meaning.finiteKind`),
and only for the kinds those preconditions read.

The same assumption stands where `hold_code` holds the delete-sparing lock
([GLOSSARY.md](GLOSSARY.md)). In a design that also has `put_article` (an insert), `hold_code`
locks the articles of code `c`, and that lock stops inserts and lets deletes through:

- T1: `hold_code` takes its lock on code `c`, selects the articles of code `c` and finds none.
- T2: `put_article` asks its lock on code `c` to insert an article of that code, and waits for
  `hold_code`.
- T3: `drop_article` deletes an article. It asks no lock on code `c` and is not held back.
  Whatever it deletes, no article of code `c` appears.
- T4: `hold_code` commits. There is still no article of code `c`; `put_article` goes on after it.

The lock stops T2 and lets T3 through.

- **Why T3 is safe:** that T3 cannot break "none found" is proved as above, so it needs the finite
  store in the same way: on the infinite state of the first history, the `delete_where` there
  would pass this lock too.
- **When it is not reported:** where every deed that deletes articles holds a lock on the code's
  group, the lock is an ordinary one and the design does not report `FiniteStore`.

## Outside stores and the relay

An effect's step is sent to an outside store (a `PaymentGateway`, an object store) after the deed
commits ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)). Two parties must keep
promises the proof relies on: the outside store's adapter, and the relay.

### What an outside store's adapter promises

These are not separate names in a checker's answer. Each is part of a reported assumption, named
in the last column, and is met by the adapter's author.

| Promise | What it means | Example of breaking it | How it is checked | Part of |
|---|---|---|---|---|
| **`once_per_key` is honest** | a second write with the same key does nothing new | a gateway that charges twice when the relay asks again after a lost answer | startup refuses an adapter whose `offer` lacks it; the store's own idempotency is the adapter author's to test | `providerAnswersOnceInBound` |
| **The answer mapping** | `Landed` only when the write is made (now, or before under the same key); `Rejected` only when it definitely is not; anything else `Silence` | a timeout reported as `Rejected`: the booking is undone while the card was charged | the adapter's own tests (`mithaq-objects`: `each_error_maps_to_its_answer`) | `providerAnswersOnceInBound`, `sagaStepLands` |
| **`written_once`** | a write over an existing key is refused, never overwritten | an object store that replaces `File/42` with another upload | startup checks the offer; `mithaq-objects` tests a put over another object (`ObjectExists`) on each backend | `keepersAsDesigned` |
| **`version_match`** | a replace naming a version lands only while that version is current, and is refused otherwise (the object gone included) | a replace that ignores `If-Match`: `retouch` reads `File/u1` at v1, another writer replaces it (v2), and `retouch`'s replace still lands, discarding v2 | startup checks the offer; `mithaq-objects` tests the conflict on memory and the refusal to replace by version on a local directory (`a_replace_naming_its_version_lands_only_while_it_holds`), and end to end on Postgres (`tests/replace_pg.rs`, scenario 3) | `keepersAsDesigned`: the read-set validation the design credits a deed deciding in the store that replaces the one record it read (`crates/mithaq-cli/tests/outside_version_match.rs`); `stepLandsOnlyAtItsVersion`: a step sent from a deed deciding elsewhere, replacing the record it read as a snapshot at the version read (`crates/mithaq-cli/tests/outside_versioned_step.rs`) |
| **`honours_deadline`** | a write whose landing names a deadline (`Landing::deadline()`, sent for an effect planned `give_up_after(d)`: the row's `opened_at + d`) is never made for the first time from that instant on, by the service itself; a resend of a write made before still answers `Landed` | an adapter that drops the deadline: the relay sends a charge at 55 s and its answer is lost, the ending releases the booking at 60 s, and the gateway commits the charge at 61 s | startup checks the offer; the relay names the deadline on every landing of such an effect, and from the deadline asks once more under the same key (or reads the record by key at a store not `once_per_key`; `give_up_after` needs one of the two, at compile time and in `Relay::check`), ending on that answer (`mithaq_runtime::relay`: `a_charge_made_before_the_deadline_is_found_and_kept`, `a_charge_not_made_by_the_deadline_is_never_made_and_the_seat_released`, `no_ending_runs_on_silence_after_a_deadline`); the adapter must pass the deadline to the service (a request expiry), and one that cannot must not offer the property | `providerAnswersOnceInBound`: the ask from the deadline is answered for good (`PastDeadline` stays true) |
| **`cancel_wins`** | a cancel by the key (`Landing::Cancel`, sent for an effect planned `cancel_first()` after the step's silence) answers `Landed` where it stands, and the service then refuses a later create with the key; `Rejected` only where the create was made first; a repeated cancel answers the same | an adapter answering `Landed` to a cancel the service ignores: the relay runs the undo, and the late create still lands | startup checks the offer; the gateway fake keeps it (`mithaq_runtime::relay`: `cancel_first_sends_the_cancel_and_ends_on_its_answer`, `a_cancel_refused_means_the_create_landed`) | `providerAnswersOnceInBound`: the cancel's answer is the step's |
| **An answer within the claim's lease** | no longer assumed: the relay cuts every `land` at its send timeout (`Relay::holding` minus 5 s, 25 s by default) and takes it as silence, so a send ends while its row is held; an adapter's own bound (`OutsideStore::answers_within`) must be shorter | a send hanging for minutes: another relay takes the row and sends again | enforced by the relay; it refuses to start where an adapter declares a bound not under the send timeout (`mithaq-objects`: `answering_within`, 10 s by default); `pay_for_booking_relay.rs`, scenario 8 | `providerAnswersOnceInBound` |

### How the relay meets the relay rows

The relay is `mithaq_pg::relay`. Its [module comment](../crates/mithaq-pg/src/relay.rs) maps each
row below to the code that meets it; in short:

| Assumption | How the relay meets it | Tested by (`tests/features/tests/pay_for_booking_relay.rs`) |
|---|---|---|
| `relayRunsOnlyOwed` | it sends only rows of `mithaq_outbox`, and a row is written only inside its opener's commit | a request that rolls back leaves no row, and nothing is sent |
| `sagaStepLands` | an owed row is claimed again until answered: after silence (the lease later), or after a dead relay's claim expired | silence three times, then landed: four sends, one charge; a relay dies mid-send, another finishes |
| `providerAnswersOnceInBound` (the relay's half) | a resend is the same step under the same key, only after silence or an expired claim; silence is never an answer: an ending at a bound waits for the store's answer under `keep_asking`, `give_up_after` and `cancel_first` | two relays over 40 rows: 40 charges; `mithaq_runtime::relay`'s unit tests for the endings |
| `sagaEndingRequested`, `sagaHelpersTimely` | on each answer it runs the ending the plan names; on each pass, an ending whose bound came, at most one pass interval late | a day without an answer runs `flag_stuck` and sends no more |
| `ActsForAfterDecided`, `NoActsForWhileHeld` | it reads only committed rows, so it acts after its opener's commit released every lock | (by construction: the opener's transaction is over) |

An ending the relay cannot build a request for (no `FromEnded`) is the application's to request:
`relay.left_to_app()` lists them, and `sagaEndingRequested` then rests on the application.

## Proved by the check

Kept for lookup only. A passing design does not rest on these: the named lemma derives each from the
check itself.

| Name | Reported | Statement | Lean constant |
|---|---|---|---|
| `othersObeyTheChanges` | never: the check proves it | Every other actor's message obeys the design's declared changes: given by the check. | `Mithaq.Sound.othersObey_of_check` |
| `othersPreserveTheMaterializers` | never: the check proves it | Every other actor's write to a guarded kind keeps the guarded field and what the guard preserves: given by the check. | `Mithaq.Sound.othersPreserve_of_check` |
| `sagaEndingsEnabled` | never: the check proves it | While a saga instance is open, an ending of it is enabled: the check gives an ending branch and that its message ends the instance; the request is sagaEndingRequested. | `Mithaq.Sound.sagaEndingsEnabled_of_check` |
| `sagaMarksStay` | never: the check proves it | Only an opener of a saga instance makes its record open again: given by the check. | `Mithaq.Sound.sagaMarksStay_of_check` |
| `formsFit` | never: the check proves it | The store binds as advisory only locks that advisoryOk passes: given by the check, for the forms each arena declares. | `Mithaq.Sound.formsFit_of_check` |
| `formsFitOwn` | never: the check proves it | Every lockersOnly non-intent lock a deed takes is advisoryOk on that deed itself, with i0 = i when holderUniqueAnchored: given by checkFrom, for the forms each arena declares. | `Mithaq.Sound.formsFitOwn_of_lockingFrom` |
