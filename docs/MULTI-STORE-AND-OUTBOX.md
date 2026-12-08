# Multi-Store Effects and the Outbox Relay

A deed commits atomically inside one deciding store (its *arena*, named in `world: &World<Records>`). Real applications also have to act on stores outside that database: charge a card at a payment gateway, upload or replace a file in an object store, or delete a blob later. Those writes cannot join the database transaction.

Mithaq solves this with a typed **outbox effect** model. Inside the deciding commit, the deed records both an in-flight mark in your database and an owed step in `mithaq_outbox`. After the transaction commits, a **relay** claims the row, delivers the step through the outside store's adapter, and runs the ending deed you named based on what the outside store actually answered—never on a guess. A transaction that rolls back leaves no outbox row and sends nothing.

This guide explains the model, the silence semantics, the relay, webhooks, custom adapters, and `mithaq-objects`. For the porting recipe index (`PayByLink`, `PlaceOrder`, multi-step workflows), see [the effects recipes in the porting guide](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes). For the exact assumptions each adapter and the relay must uphold, see [ASSUMPTIONS.md](ASSUMPTIONS.md#outside-stores-and-the-relay).

## The idea, in one timeline

`book_paid_room` books a room and owes a charge at the gateway:

1. **T1:** `book_paid_room` commits, in one database transaction, the `Booking`, a `Payment` record whose `settled_at` is empty, and a row saying "charge payment 7 at the gateway".
2. **T2:** the relay claims that row and sends the charge, keyed by the payment's id.
3. **T3:** the gateway answers "charged". The relay runs the deed `confirm_payment`, which sets `settled_at`. The effect is over.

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

## The four answers to silence

**Silence** is the hard case: the relay sent the step and got no answer (a timeout, a lost response). The charge may or may not have happened. Every plan starts by saying what to do then, and there is no default.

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

**Silence is never an answer.** Under `keep_asking`, `give_up_after` and `cancel_first`, no ending runs on a row whose step is unanswered: at a bound the relay asks the store first (the next resend; the ask at the deadline; the cancel) and the ending runs on what it says, late if the store stays silent (`stuck_after` still runs at its bound, for a person). Only `nothing_to_undo()` ends on silence, where nothing depends on the answer. An undo runs only on a definite rejection (`undone_on_rejection_by`): there is no undo at a bound. Asking again at a store not declared `once_per_key` does not compile (`crates/mithaq/tests/ui/effect_keep_asking_not_once_per_key.stderr`):

```text
error[E0277]: `Mail` is not declared to act at most once per key, so asking it again could act twice
   = note: if the store deduplicates by key, declare it: `#[store(.., once_per_key)]`; otherwise choose `.give_up_after(..)` or `.cancel_first()`
```

## Scenario 1: pay for a booking

Quoted from `tests/features/src/pay_for_booking_send.rs`, which compiles, passes the checker, and runs on Postgres with the relay (`tests/features/tests/pay_for_booking_relay.rs`).

1. **Declare the outside store and the kind kept there.** The properties are what the gateway really does: a second charge with the same key does nothing new, and a charge can be read back.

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

2. **Declare the effect once.** `Step` is what is sent, `Mark` is the in-flight record here, and `plan` is a chain: the answer to silence first, then the endings.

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

3. **Send it from a deed** with `world.send(effect, step, mark)`. The step and the mark commit with the booking, or not at all.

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

4. **Write the ending deeds** as ordinary deeds. A request that implements `FromEnded` can be built by the relay from what it knows (the mark's key, the time), so the relay runs that deed itself.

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

- **No in-flight record:** `type Mark = NoMark`, sent with `NoMark` (`crates/mithaq-cli/tests/effect_forms.rs`).
- **The older API,** `hooks::OutboxEntry` and `world.outbox`, is deprecated. `pay_for_booking` written with it exports byte for byte the same design (`tests/features/tests/pay_for_booking.rs`).

## A check on a kind kept in another store

A `#[check]` belongs to the store that holds its kind, and is kept by that store's keeper. For a kind kept in an outside store, the runtime tests the check on the record about to land, just before it calls the adapter. It is never tested in the deciding database's commit.

```rust
#[kind(in = Payments, ids = natural)]
#[check(amount > 0, refuses = Refuse::BadAmount)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
    pub amount: i64,
}
```

`book_paid_room` sends `Charge { amount: price - discount }`. With a price of 100 and a discount of 100:

1. **T1:** `book_paid_room` commits the booking, the payment and the owed charge of 0.
2. **T2:** the relay takes the row and tests `amount > 0` on the charge. It fails, so the step is `Rejected("BadAmount")`. The gateway is not called.
3. **T3:** the relay runs the effect's rejection ending, `cancel_unpaid_booking`.

A deed that decides in the outside store itself (`World<Payments>`) is refused with the check's code instead, and nothing lands: there, the write is the decision.

**The trade-off.** A check of a sent step fires after the decision has committed: the booking existed between T1 and T3. A refusal you want before the commit belongs in the deed: `world.ensure(req.price > req.discount, Refuse::BadAmount)?`.

**Only a check on the record's own fields is kept.** The keeper tests a check on the record it is writing, with nothing else to read. A check that reads other records (another kind, a selection) is not kept: `miq check` leaves every deed writing the kind out with `M0010`, "the keeper of `Payments` cannot check it when the record is written". Check it in the deed instead.

Tested in `tests/features/tests/outside_check.rs`.

## Running the relay

The relay runs in the application's process, on a thread of its own (or inside a Tokio `LocalSet`; while `PgApp::run` is `Send`, `Relay::run` currently boxes `!Send` step futures). Quoted from `tests/features/tests/pay_for_booking_relay.rs`:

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

**Timeouts and deadlines nest.** Whenever a bound's ending runs, the answer of every send of its row is already recorded. Each level sits inside the one above:

| Level | Set by | Rule | Checked |
|---|---|---|---|
| send timeout `s` | the relay: the hold minus 5 s (25 s by default) | an adapter may only declare a shorter bound of its own (`answers_within`) | the relay cuts every send at `s` as silence; it refuses to start where an adapter declares `>= s` |
| row hold `H` | `.holding(d)` (30 s) | `s < H` | the relay refuses to start where `H` is 5 s or less |
| effect bound `B` (`done_within`, `give_up_after`, `stuck_after`) | the effect's plan | `B >= H + lease` under `keep_asking(lease)`, else `B > H`; a `done_within` after `give_up_after(d)` `B >= d + H`, after `cancel_first()` `B >= 2H` | `miq check` refuses `B <= lease` (both in the plan); the relay refuses the rest as it starts, naming both values |

The 5 s margin is a fixed time, not a fraction of the hold: it covers recording the answer and the drift between two relays' clocks, and neither grows with the hold. The sends of one pass share their rows' claim, so a send is not started when less time is left than the adapter's own bound.

A bound's ending never races a send of its row. With `.nothing_to_undo().done_within(60 s, sweep)`:

1. **T1 (55 s):** the relay claims the row until 85 s and sends the step.
2. **T2 (60 s):** the bound comes. Another relay cannot claim the row: its claim runs to 85 s.
3. **T3 (62 s):** the store answers "done"; the relay records it and releases the row.
4. **T4 (next pass):** the row is landed, so `sweep` runs with the outcome `Landed`, not `AtBound`.

The ending can run up to `s` after its bound (here at 62 s, not 60 s), never while the send is in flight. That holds because the claim is the only way to the row, and a send always ends inside it.

**What the relay guarantees,** each tested in `pay_for_booking_relay.rs`:

- **No send without a commit.** A row is written only by its opener's commit. A request that rolls back sends nothing.
- **Asked again under the same key.** Under `keep_asking`, silence three times then "charged" is four sends and one charge.
- **No ending on silence.** Under `give_up_after`, a charge whose answer was lost at 55 s is asked about at the 60 s deadline: made at 56 s, it answers `Landed` and the booking is kept; not made, `PastDeadline`, and the seat is released. Under `cancel_first`, the silence sends a cancel by the key, and the ending waits for its answer (`crates/mithaq-runtime/src/relay.rs`, its tests).
- **One relay at a time per row.** Rows are claimed with `FOR UPDATE SKIP LOCKED` and a lease. Two relays over 40 rows make 40 charges. A relay that dies mid-send leaves its row to another once the lease passes.
- **Bounds run.** A charge with no answer for a day gets `flag_stuck`, and is not sent again.

How each of these meets a row of [ASSUMPTIONS.md](ASSUMPTIONS.md#outside-stores-and-the-relay) is written in the module comment of [`mithaq-pg`'s relay](../crates/mithaq-pg/src/relay.rs).

## The webhook pattern

Many gateways also call you back (a webhook) when a charge settles. The handler is yours; it runs the same ending deed as the relay:

```rust,ignore
// ignore: the HTTP framework and the event's parsing are yours; only the last line is Mithaq's
async fn on_payment_settled(event: GatewayEvent) -> Result<(), Error> {
    let req = ConfirmPayment { payment: PaymentId(event.idempotency_key), at: event.settled_at };
    app.run(confirm_payment, req).await?; // Ok(Err(Refuse::NotOpen)) when already settled
    Ok(())
}
```

**Why `confirm_payment` must `ensure` the payment is still open.** Webhooks are delivered more than once, and the relay may see the same charge land:

1. **T1:** the relay sends the charge; the gateway charges it and answers "charged".
2. **T2:** the relay runs `confirm_payment`: `settled_at` is set.
3. **T3:** the gateway's webhook for the same charge arrives; the handler runs `confirm_payment`.
4. **T4:** the gateway retries the webhook (it got no 200 in time); the handler runs it again.

Without the `ensure`, T3 and T4 each settle the payment again and move `settled_at`. With it, they are refused `NotOpen`, and the handler can answer the gateway with success all the same.

A deed whose request does not implement `FromEnded` is listed by `relay.left_to_app()`: the relay never runs it, so a webhook (or a poll) must. Until it does, the row waits for its next bound.

## Writing an adapter for your own payment gateway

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

   **`honours_deadline` is kept by the service, not the adapter.** For an effect planned `give_up_after(d)`, the relay names the deadline on every landing it sends (`Landing::deadline()`: the row's `opened_at + d`, in µs of the runtime's clock); from the deadline on it sends the same landing once more (or reads the record by key, at a store not `once_per_key`) to learn whether the step was made, and the service must make nothing new. An adapter offering `honours_deadline` must pass it to the service, so that the service itself refuses to act after it: a payment gateway's request expiry, say, set no later than the deadline (allow for drift between the two clocks). Checking the deadline only in the adapter is not enough: a request received at 55 s whose answer is lost may still be committed by the service at 61 s, after the relay's ask at 60 s was answered `PastDeadline` and the booking released. An adapter that cannot pass a deadline to its service must not offer `honours_deadline`. Answer a refusal for the deadline `Rejected("PastDeadline: ..")`, and a resend of a write made before the deadline `Landed`.

2. **Implement `OutsideStore`.** `offer` states the properties; `land` makes one write and maps the gateway's result to an `Answer`.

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

   A store offering `cancel_wins` also receives `Landing::Cancel { kind, key }`: answer `Landed` where the cancel stands (and refuse a later create with the key), `Rejected` only where the create was made first.

   **When unsure, answer `Silence`.** A wrong `Rejected` undoes a booking whose card was charged (the timeline above). A wrong `Silence` costs one more send, which `once_per_key` absorbs.

3. **Override `read`** where the store reads one record cheaply. The default searches `records`, the whole listing.

4. **Give it at startup.** The application refuses to start without it, or when its offer gives less than the store declares (`crates/mithaq-pg/tests/outside_stores.rs`):

   ```rust,ignore
   // ignore: `pool`, `gateway` and `objects` are built by your startup code
   let app = Shop::connect(pool).with(gateway).with(objects).await?;
   ```

   ```text
   the kind `File` is kept in the outside store `Media`, and no adapter keeps it: start the application `.with(..)` an adapter whose `Arena` is `Media`
   ```

5. **Test it with failures on purpose.** `mithaq_runtime::fakes` has a gateway and an object store that lose answers and decline by seed; `pay_for_booking_relay.rs` shows how to wrap one.

## The object-store adapter: `mithaq-objects`

`mithaq-objects` keeps an outside store on any backend of the `object_store` crate: memory, a local directory, an S3-compatible store, and GCS or Azure per that crate. A record of kind `File` at key `k` is the object `File/<k>`, so a key must be one path segment (no `/`).

**A server upload goes through staging**, so a commit never carries the bytes, only a blob id:

1. The handler puts the bytes at `staging/<blob id>` with `objects.stage(bytes)` and gets the id.
2. The deed sends the step with that id: `File::insert(File::new().key(k).staged(blob).size(n))`.
3. The relay sends it: the adapter copies the blob to `File/<k>` only if nothing is there, then removes the staged copy.

**A crash at any point leaves at most an orphaned staged blob:**

| Crash or answer | What is left | What happens next |
|---|---|---|
| before step 2 commits, or the deed refused | a staged blob | swept |
| between the copy and the removal | the object, and the staged blob | the resend finds the object with the same bytes: `Landed` |
| the copy made, its answer lost | the object | the resend finds it: `Landed`, one object |
| another object already at the key | both | `Rejected("ObjectExists")`, the undo runs, the blob is swept |

`objects.sweep_staged(age, now)` removes staged blobs under `mithaq_objects::STAGING` (`staging/`) and completion receipts under `mithaq_objects::LANDED` (`landed/`) older than `age`. **Keep `age` longer than the effect's `stuck_after`:** a blob swept before its step lands makes the step `StagedMissing`. For S3/cloud IAM policies, grant `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject`, and `s3:ListBucket` on both `<STAGING>/*` (`staging/*`) and `<LANDED>/*` (`landed/*`) alongside your record kind prefixes (`File/*`).

**A direct upload** (the client puts the bytes itself): `objects.upload_url(kind, key, expires_in)` (feature `cloud`) signs a URL for `PUT File/<k>`. A deed then confirms it. Quoted from `crates/mithaq-objects/tests/relay_pg.rs`:

```rust
#[deed]
pub fn confirm_upload(world: &World<Shop>, req: ConfirmUpload) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "an object is written once, and only this application removes it").ok_or(Refuse::NotUploaded)?;
    world.insert(Upload::new().key(req.key).size(f.size));
    Ok(())
}
```

- **It reads with `world.snapshot`.** No lock or validation protects a read of another store while the deed commits here. Where some deed deletes `File`, a plain `require` is refused (`readElsewhere`).
- **The key comes from the request,** not from the record read back (a copied key is refused, `readsFact`).
- **Sweep the uploads never confirmed.** `objects.older_than("File", age, now)` lists the keys older than `age`; send a delete for each one you hold no record of.
- **Keep that `age` longer than the URL's expiry plus the time a confirmation may take,** or a slow client's upload is removed under it.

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

**Replacing an object.** A replace writes new bytes at a key that may already hold an object. It has three forms.

1. **Blind replace**, sent as a step: the object is overwritten, whatever is there. Quoted from `crates/mithaq-objects/tests/replace_pg.rs`:

   ```rust
   world.send(SetAvatar, File::put(File::new().key(req.key).staged(req.blob).size(req.size)), Change::insert(Change::new().id(req.id).file(req.key)));
   ```

   The relay sends it after the commit; the adapter overwrites `File/<k>` with the staged blob. A resend after silence lands once: the staged blob is gone after the first landing, and an object at the key is `Landed`.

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

   The runtime sends the replace with the version it read (`version_match`), so it lands only where the object still stands as read:

   - T1 `retouch` reads `File/u1` at version v1 and decides to replace it;
   - T2 another writer replaces `File/u1`, now v2;
   - T3 `retouch`'s replace names v1: the store refuses it (`VersionMismatch`), and the request fails with nothing landed. Without the condition, T3 would silently discard T2's object.

   The checker credits this as the deed's read-set validation, **in this shape only**: the deed reads one record by key and, on every path that writes, only sets fields of that record. A deed deciding there that deletes what it read (no conditional delete), reads two records, or writes another is refused. The deed runs with `app.run(retouch, ..)`, as any deed the application's `app!` lists does, once the application is started `.with(..)` the store's adapter; without one the call is `Fault::Outside`, naming the store.

3. **Versioned replace sent from a deed deciding in the database**, at the version of a snapshot read. Example: `approve_invoice` decides in the database (the invoice is open, the approver may approve it) and replaces the invoice's PDF in the object store with the approved copy, at the version it read. Quoted from `crates/mithaq-objects/tests/versioned_step_pg.rs`, where the deed is `trim`:

   ```rust
   let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
   world.ensure(f.size > 0, Refuse::Empty)?;
   world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(req.size).version(f.version)), Swap::insert(Swap::new().key(req.key)));
   ```

   with `ReplaceFile` planned `keep_asking(..).done_by(swapped).undone_on_rejection_by(swap_refused)`. The relay sends the replace after the deed's commit, naming the version read:

   - T1 the deed reads `File/k` at v1 (a snapshot), decides, and commits its mark `Swap/k`;
   - T2 another writer replaces `File/k`, now v2;
   - T3 the relay sends the replace naming v1: the store refuses it (`VersionMismatch`), and the effect's rejection ending `swap_refused` runs. The deed's decision is undone, never applied to v2. Had nothing changed, the replace lands once and `swapped` runs.

   The exporter conditions the step on that version (`ifVersion: r0.3 key .0`, [MITHAQ-IR.md](MITHAQ-IR.md)), and the checker keeps the copied version where the step lands. `miq check` says so under the deed (`kept at landing: ..`), and the pass rests on the named assumption `stepLandsOnlyAtItsVersion` ([ASSUMPTIONS.md](ASSUMPTIONS.md)). It credits exactly this shape:

   - the read is a snapshot (`world.snapshot`, its staleness declared), never a plain `world.require`/`world.get`: with a plain read the deed is refused as before (`readNotLocked` at the precondition and at the outbox entry);
   - the step replaces the record read (same kind, same key), carrying its `version` field as read;
   - the store declares `version_match`, and the effect has a rejection ending (`undone_on_rejection_by`);
   - every other value of the step reads only what the deed keeps (a copied `f.size` is refused).

   **When to decide in the store instead** (`retouch`, form 2): when the decision must hold at the replace itself, not be undone after it. Form 3 commits the deed first and may undo it later: between T1 and T3, other deeds see the mark (`Swap/k` open) and the decision as made. Use it where the deed also writes the database (the approval, the mark) and an undo by the rejection ending is an acceptable outcome; decide in the store where the replace is the whole decision. The relay refuses to send a replace naming its field `version` without a version (a fault, never a blind overwrite).

**Reads.** A deed's read by key is one `HEAD` of `File/<k>`. A selection over the store lists every object: its cost grows with everything the store holds, so read by key.

**Which backend gives what** (from the crate's docs; only memory and the local directory run in this repository's default tests):

| Backend | conditional create (`written_once`, `once_per_key`) | `version_match` | signed upload URL |
|---|---|---|---|
| memory | yes | yes | no |
| local directory | yes | no | no |
| S3-compatible | with conditional put by ETag configured (`S3ConditionalPut::ETagMatch`) | with `ETagMatch` | yes |
| GCS, Azure (per `object_store`'s docs; not tested here) | yes | yes | yes |

The S3-compatible test is gated on environment variables ([TESTING.md](TESTING.md#effects-in-another-store-family-06)); it has not been run against a real server in this repository.

**How backend errors become answers:**

| Backend result | Answer |
|---|---|
| done; `NotFound` on a delete | `Landed` |
| `AlreadyExists` on an insert | `Landed` with the same bytes, else `Rejected("ObjectExists")` |
| `Precondition` or `NotFound` on a replace naming a version (the object moved, or is gone) | `Rejected("VersionMismatch")`, unless the object holds the staged bytes (a resend): `Landed` |
| `PermissionDenied`, `Unauthenticated`, `InvalidPath`, `NotSupported`, .. | `Rejected` |
| `Generic` (a network or server error), a timeout (10 s by default), anything else | `Silence` |

`Generic` counts as silence because it also covers an HTTP refusal the backend does not classify. That is the safe side: the step is sent again, and the conditional create lands it at most once.

## Limits

| Limit | Example | Today |
|---|---|---|
| **Postgres only.** The outbox table, `Observer`, and the relay exist in `mithaq-pg` alone | an application on `mithaq-sqlite` that sends a charge, stores `Value::List`, or uses partial/expr uniques | run effects on Postgres; SQLite's offer lists no outbox, `Observer`, `Value::List`, or partial/expr uniques ([KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md#concrete-limits-of-shipped-keepers)) |
| **`mithaq-objects` single-column key** | composite keys on `File` (`key_text` uses `key.first()`) | use a single-column text key (`<kind>/<key>`); `Objects::same()` streams chunk-by-chunk in O(1) memory, and Postgres deciding arenas support custom `arena = "..."` names |
| **The outbox keeps keys as JSON text** | `mark_key` holds `[["id",{"Text":"…"}]]` | fine for the relay; a native key layout is on the [roadmap](ROADMAP-0.3.md#pillar-5-more-stores-and-a-keeper-ecosystem) |
| **Bounds are whole seconds** | `.done_within(Duration::from_millis(1500), ..)` | `miq check` leaves the deed out as `M0008` ("no path that commits"); only `miq show <deed>` prints why: "`.done_within(..)` takes whole seconds (the design stores seconds), not 1.5s" |
| **`version_match` protects two shapes** | a deed deciding in the database that reads a `File` with a plain `world.require` and sends a replace naming its version: refused (`readNotLocked`) | decide in the object store and replace the one record read (`retouch`); or read it with `world.snapshot` and send the replace at the version read (form 3, `trim`) |
| **A selection lists the whole store** | `world.get(File::filter(..))` over an object store | read by key |
| **An undo runs only on a rejection** | there is no `.undone_within(..)` (removed: the checker never accepted its deed, `Sagas / endingKind`) | one completion that tells the outcomes apart (`EndedAs::Landed` vs `Rejected`), plus `undone_on_rejection_by` (`PayByLink` in `tests/features/tests/effect_recipes.rs`) |
| **A silent store delays the ending** | a gateway down from the deadline on: the relay asks again each row hold, and `close_reservation` runs late, on the answer | `stuck_after(..)` hands it to a person |
| **One effect per deed, no chains** | an ending deed that sends a refund: `M0700`, `Sagas / opensAndEnds` | keep the chain in your workflow engine (one effect per deed); see [PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes) |
