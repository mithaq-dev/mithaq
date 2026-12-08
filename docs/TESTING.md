# Testing

Mithaq is a prover with a compiler in front of it and a database behind it. Each part can be wrong
in its own way, so each has its own kind of test.

| Part | How it could be wrong | What guards it |
|---|---|---|
| the checker's rules | it accepts a design that can break its guarantee | the soundness proofs in the checker's Lean source (private during the alpha), re-checked by the checker's gate before every release. Not a test: a proof |
| the checker's reports and command line | a wrong refusal text, a codec that drops a field | `mithaq-test` (187 executable checks) |
| the text codecs | Rust prints what Lean reads differently | generated from one grammar; a byte-for-byte round trip of every exported file |
| the exporter and planner | the design sent to the checker is not the code that runs | conformance suites with exact expectations, negative controls, differential tests |
| the runtime and the keepers' adapters (Postgres, SQLite) | the store does not keep the contract the proof assumes | behaviour tests against a plain-SQL reference; two-connection race tests; racing threads on one SQLite file |
| the keeper model | a store's name leaks into the planner, or a keeper is credited with more than it declares | `the_planner_names_no_store` and `a_weak_keeper_gets_only_what_it_declares` in `mithaq-planner` |

## The two gates

```sh
scripts/get-mithaq-check.sh    # the checker, which most gates need
cargo test --workspace         # the Rust gate
miq test                       # Rust → text IR → Lean, end to end
```

`miq` is this repository's command line: `cargo run -q -p mithaq-cli --` in a checkout, or `miq`
after `cargo install --path crates/mithaq-cli`.

Two more commands complete the list: `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
(the rustdoc must build without a warning) and `miq bench` (the benchmark, `bench/run.sh`).

**Requirements:** Rust 1.82 or later and the checker. The database tests and the benchmark also need
PostgreSQL's `initdb`, `pg_ctl` and `psql` on `PATH`; tests that need Postgres skip themselves when
it is absent.

**The checker's gate** runs on the checker's source, which is private during the alpha, before
every checker release. It has six steps and fails on the first that fails:

1. static bans (`sorry`, `admit`, `axiom`, `native_decide`, `import Lean`, `import Mathlib`);
2. the generated codecs against the grammar;
3. the build;
4. Lean's independent `leanchecker` over every module of the proof library;
5. the axiom audit;
6. the executable tests `mithaq-test`.

**`cargo test --workspace`** needs no database for most tests.

- **The tests that run SQL** start a private Postgres cluster under `target/` using `initdb` and
  `pg_ctl` from `PATH`, on a unix socket, and stop it afterwards.
- **Where `initdb` is not on `PATH`,** those tests print `skipped` and pass without running, so the
  gate works on a machine with no Postgres.

## The conformance runner: `miq test`

A *suite* is a crate with a catalog of deeds and an `expect.json`. The runner exports the suite,
hands the files to `mithaq-check`, and compares the answers with the expectation exactly.

```sh
miq test                    # every suite
miq test mithaq-classics    # one suite
miq test --bless venue-desk # rewrite expect.json from the current answers
miq check venue-desk        # export one package to target/miq/venue-desk, then check it
miq export venue-desk --out some/dir
miq check some/dir          # an exported directory, or one FILE.miq
miq inspect target/miq/venue-desk --deed book_room   # one deed of whole.miq, written out
miq scrub path/to/gap-report/
```

The suites are `mithaq-classics` (`tests/bench`), `venue-desk` (`bench/mithaq-app`) and
`mithaq-features` (`tests/features`): feature cases, the smallest deeds that need one feature of
the checker each, with their run on Postgres in the crate's own tests.

For each suite, `test` checks four things:

1. **The whole application passes.** `whole.miq` holds all deeds together: the one check. A deed
   passes where no refusal of the design is placed at it (`miq check` prints that verdict per deed).
2. **Every control is judged as recorded.**
   - `controls.miq` holds the whole design once per protection of each deed, that one protection
     taken from that deed and every other deed as it is.
   - The expectation records, per control, whether it must be refused and with which
     `(rule, lack)` pairs.
   - A control that passes where it was refused before means a protection stopped mattering,
     which is either a new proof or a hole.
3. **The text survives a round trip.** `mithaq-check text-ir` prints each file back byte for byte.
4. **No design or control is ill formed.** A `WellFormedness` refusal (`M0100`) is an export
   defect, never an expected verdict: it fails the run whatever `expect.json` says, and is not
   written by `--bless`.

*Example of a control.* The courseware deed `enroll` scans a course's enrollments to check capacity
and takes a lock on the course's group.

- **The control with its locks removed must be refused** under the rule family `Isolation` with
  the lack `notByKey`: a scan that is not by key, with nothing stopping a second enrollment from
  appearing.
- **In the whole design it is also refused `writerNotLocked`:** the other deeds' locks on what it
  writes are no longer honoured.
- **If it were accepted,** the lock would be decoration.

The expectation is a file in the suite (`expect.json`), so a change in any verdict, assumption or
refusal shows up in review as a diff.

### Suites

| Suite | Path | Deeds | Whole apps | Controls |
|---|---|---|---|---|
| classical benchmarks: SmallBank, courseware, TPC-C | `tests/bench` | 15 | 3 | 39 (28 refused, 11 pass) |
| venue desk: wallets, rooms, bookings, coupons | `bench/mithaq-app` | 7 | 1 | 20 (13 refused, 7 pass) |
| feature cases: one checker feature each | `tests/features` | 38 | 12 | 95 (61 refused, 34 pass) |

Fifty-two controls pass, and that is recorded, not hidden: in each, the removed protection was
redundant because another one already covers the read.

*Example:* `book_room`

- passes "without its validation";
- passes "without its shared lock", because either one alone keeps the room it read;
- is refused "without its shared lock and its validation".

An export also writes two files beside the design:

| File | What it maps | So that |
|---|---|---|
| `names.txt` | the numbers of the text (`deed 0`, `k2`, field `.1`) back to the Rust names, for each whole design | a refusal "at deed 2, precondition 6" can be read without counting |
| `spans.json` | each read, lock, precondition and write to its line of the Rust source (`crates/mithaq-planner/src/spans.rs`) | `miq check` shows that line |

Two test files cover them:

- `crates/mithaq-cli/tests/miq.rs` checks the lines of the venue desk's `book_room` and
  `cancel_booking`;
- `crates/mithaq-cli/tests/diagnostics.rs` holds the deeds made to fail (a write no path reaches, a deed no path of
  which commits, a deed another deed's new write breaks).

## Feature families, and how far each is covered

The features of the checker fall into ten families. The table says what exercises each one today.

**"IR level"** means the feature is exercised by designs written directly in the text IR and by
the Lean proofs, but no Rust deed in a suite uses it yet. Such a row is a known hole in the
Rust-side tests, not in the proof.

| # | Family | Example | Covered by |
|---|---|---|---|
| 01 | locks and granules | a shared lock on a course's group while enrolling | classics (`enroll`, `deregister`, `cancel_course`, `payment`, `delivery`), venue desk, controls |
| 01 | a lock on the owner's record keeping the owner's records of a kind (`regionLocked`) | `add_note` holds owner 1 and asks that no note of owner 1 has the title | `tests/features/tests/parent_lock_children.rs` (export, controls, live Postgres `pg_locks` and forced-order races) and four `decide` trials in the checker's source (`ParentLockChildren`) |
| 02 | field-scoped locks | a lock on `Wallet.balance` that leaves `Wallet.label` writable | IR level |
| 03 | dependent locks | TPC-C `payment` locks the customer it found by last name | classics (`payment`, `delivery`) |
| 04 | optimistic validation | a scan re-checked at commit | classics (12 read-set validations), controls "without its validation" |
| 05 | idempotence and retries | a request key; a retry gets the first answer | IR level; theorem `check_ok_gives_retries` |
| 06 | effects in another store, and their relay | a charge at a payment gateway with its compensation; a file put through staging | covered: the export (`tests/features/tests/pay_for_booking.rs`, golden file), the relay on Postgres, the object-store adapter, startup refusals, compile-fail plans. See [below](#effects-in-another-store-family-06) |
| 07 | declared bounds and group folds | the sum of a coupon's parts stays under its cap | IR level; `mithaq-ir` round trip of `recordBounds`, `groupFolds`, `setOneOf` |
| 08 | unique inserts and store constraints | one wallet per user | classics (`#[unique(customer_id)]`), venue desk (a wallet keyed by its user) |
| 09 | command line and incremental check | one deed edited, only that edit re-checked | `mithaq-test` (36 CLI and 11 incremental checks) |
| 10 | declarations and well-formedness | a write to a field its kind does not declare | compile-fail tests in `crates/mithaq/tests/ui`, planner unit tests, `mithaq-test` |

### Effects in another store (family 06)

Each test file, what it guards, and how it fails when broken. The Postgres ones are skipped with a
note where `initdb` is not on `PATH`; the checker ones where `mithaq-check` is not built.

| File | What it shows |
|---|---|
| `tests/features/tests/pay_for_booking.rs` | the export is the golden file `tests/features/golden/pay_for_booking.miq`, and the effect API (`pay_for_booking_send.rs`) exports it byte for byte; without its undo or any ending it is refused (`M0700`) |
| `tests/features/tests/pay_for_booking_relay.rs` | the relay on Postgres with the `Gate` wrapper over `Fake<Payments, Gateway>` (`silences` counter, `hang_once` mid-send crash via `pending()`, `in_flight`/`overlaps` mutual-exclusion check): happy path, decline, 3× silence then landed (4 sends, 1 charge), dead relay, 2 relays over 40 rows (40 charges), 1-day stuck row, rollback leaves 0 sends, own thread |
| `crates/mithaq-runtime/src/relay.rs` (unit tests) | the relay's decisions per answer and plan; with the gateway fake, no ending on silence: a charge lost at 55 s asked about at its 60 s deadline (made: kept; not made: `PastDeadline`, released), and `cancel_first`'s cancel sent on silence, the ending on its answer, a late create refused |
| `crates/mithaq-pg/tests/outside_stores.rs` | both outside stores declared without stand-ins; startup refuses a store with no adapter and an adapter short of a property; a deed reads an outside record by key, never a listing; the design passes the checker |
| `crates/mithaq-cli/tests/effect_forms.rs` | an effect with no mark exports; a sub-second bound and a bound not longer than the `keep_asking` lease each leave the deed out (`M0008`) with the plan's message |
| `tests/features/tests/outside_check.rs` | a `#[check]` on a kind of an outside store: through the relay on Postgres, a failing check is the step's rejection (the gateway not called) and the rejection ending runs; a deed deciding in the store is refused with the code; a check reading other records leaves its writers out (`M0010`) |
| `tests/features/tests/give_up_read_relay.rs` | the relay at a `give_up_after` deadline on Postgres, at a store `honours_deadline, readable` but not `once_per_key`: it reads the record by key instead of sending again (made: the completion runs; not made: the rejection ending runs; the read silent: no ending, read again a row hold later; one send each); and refuses to start where the store's adapter offers neither `once_per_key` nor `readable` |
| `tests/features/tests/effect_recipes.rs` | the porting guide's recipes no other test holds: a payment link `give_up_after(60 s)` and its adapter passing the deadline, a `cancel_first` order, an approval replacing its PDF at the version read (`keptAtLanding`), all passing; an ending that sends the next effect (`Sagas / opensAndEnds`) refused |
| `crates/mithaq-cli/tests/outside_version_match.rs` | `version_match` credits one shape: with it, the checker passes `shrink` (deciding in the object store, replacing the record it read) and still refuses `confirm`, `trim`, `drop_big`; without it, all four are refused |
| `crates/mithaq-cli/tests/outside_versioned_step.rs` | a replace step carrying the version of a snapshot read, sent by a deed deciding in the database under `ifVersion`, passes (`keptAtLanding`); a plain read, another key, a copied size, a version not read, no rejection ending, no version clause are each refused (`readNotLocked` at the outbox) |
| `crates/mithaq-objects/tests/versioned_step_pg.rs` | that step on Postgres and `InMemory`: it lands once and `swapped` runs; raced by another writer, the store refuses it (`VersionMismatch`) and `swap_refused` runs |
| `crates/mithaq/tests/ui/effect_*.rs` | five invalid plans fail to compile, each with a plain message |
| `crates/mithaq-objects/tests/adapter.rs` | the adapter alone on memory and a local directory, objects counted: a staged put, its resend, `ObjectExists`, a crash between copy and removal, `StagedMissing`, an idempotent delete, a blind replace, a replace at its version (conflict refused, resend lands once), a listing, silence after a timeout, the error table |
| `crates/mithaq-objects/tests/replace_pg.rs` | replaces on Postgres: blind through the relay after silence, versioned by a deed deciding in the store, the race refused `VersionMismatch`; the design passes the checker |
| `crates/mithaq-objects/tests/relay_pg.rs` | files through the relay on Postgres, on memory and a local directory: a staged put, its resend after silence, a written-once refusal, a confirmed direct upload, a delete asked again; the design passes the checker |

**Run them:**

```sh
cargo test -p mithaq-features --test pay_for_booking --test pay_for_booking_relay --test outside_check --test effect_recipes --test give_up_read_relay
cargo test -p mithaq-objects
cargo test -p mithaq-pg --test outside_stores
cargo test -p mithaq-cli --test effect_forms --test outside_version_match --test outside_versioned_step
```

**The S3-compatible test** runs only with the feature `s3` and four environment variables.

- **Without them** it prints a skip line and passes.
- **With them** it runs the adapter's checks against the bucket, and a direct upload through a
  signed URL (`curl -T`).
- **Give it a bucket for tests:** it empties `File/` and `staging/` first, and needs conditional
  put by ETag.

```sh
MITHAQ_S3_ENDPOINT=http://127.0.0.1:9000 MITHAQ_S3_BUCKET=mithaq-test \
MITHAQ_S3_ACCESS_KEY_ID=... MITHAQ_S3_SECRET_ACCESS_KEY=... MITHAQ_S3_REGION=us-east-1 \
  cargo test -p mithaq-objects --features s3 --test adapter
```

`MITHAQ_S3_REGION` is optional (`us-east-1` by default). It has not been run against a real server
in this repository; `an_upload_url_names_the_object_and_its_expiry` (same feature) needs no server.

### Adding a feature case, red first

1. Write the smallest deed that needs the feature in a suite crate (or a new one: a catalog, a
   `src/bin/export.rs` calling `mithaq_cli::export_main`, and an entry in the runner's suite list).
2. Run `miq test <suite>`. It fails: the new deed has no expectation. Read the answer.
3. If the answer is what the feature should give, bless it and commit the `expect.json` diff with
   the code. If not, the failing run is the bug report.
4. Check that the generated controls include one that removes the new feature's protection and that
   it is refused. A feature whose removal changes nothing is not tested.

## Behaviour and race tests

**Behaviour** (`bench/ref-sql/tests`, `bench/mithaq-app/tests`): the same scenario runs against the
plain-SQL reference in its three modes and against the Mithaq port, and every answer and final
table is compared.

**Redesign case studies & PRNG twin tests** ([`tests/features/tests/designing.rs`](../tests/features/tests/designing.rs)):
11 ported-vs-redesigned module pairs (`e1`–`e10`, `e12`) proving protection reductions match
[DESIGNING-FOR-MITHAQ.md](DESIGNING-FOR-MITHAQ.md) while deterministic PRNG twin tests (`Gen(u64)`
over 200 states × 6 requests: `top_up_twin`, `set_cap_twin`, `follow_twin`, `add_note_twin`,
`count_twin`) verify identical sequential answers and final states.

**`.miq` byte-parity harness** ([`crates/mithaq-cli/src/parity.rs`](../crates/mithaq-cli/src/parity.rs)):
`compare_miq_parity` exports a baseline and candidate `Catalog` inside isolated
`Catalog::with_registry` scopes with fresh batch numbering and diffs `whole.miq` and
`controls.miq` byte for byte (`format_line_diff`).

**Differential** ([`tests/bench/tests/differential.rs`](../tests/bench/tests/differential.rs)):

- **What it guards:** the adapter compiles each shape of commit once into a reusable PL/pgSQL
  function and binds later requests to it.
- **The check:** for every request of SmallBank and Courseware, the bound compiled call is checked
  against the commit the runtime computes directly for that request; a cached function that would
  do anything else fails the test.

**`Gate` fault-injection recipe for outside-store relays** ([`tests/features/tests/pay_for_booking_relay.rs`](../tests/features/tests/pay_for_booking_relay.rs)):
wrap `Fake<Payments, Gateway>` in a `Gate` struct carrying `silences: AtomicU32` (injects
`Answer::Silence`), `hang_once: AtomicBool` (parks mid-send with `std::future::pending::<()>()` to
simulate a dead relay), and an `in_flight: Mutex<BTreeSet<String>>` / `overlaps` counter proving no
two relays send the same row concurrently.

**Forced-order races** (`tests/races`): two connections are driven into the exact interleaving that
breaks naive SQL.

1. The first request is held just before its commit.
2. The second runs to its end.
3. The first is released.

Three scenarios, each run twice:

- two bookings of one room and day;
- two uses of a coupon's last slot;
- two payments from a wallet that covers one.

| Strategy | What must happen |
|---|---|
| `Planned` | the held request must get the business refusal (`Taken`, `CouponSpent`, `Insufficient`) and the invariant query must count zero |
| `Unprotected` | both requests are answered `Ok` and the same query counts one violation, which shows the test can fail |

The order is forced by `mithaq_runtime::fast::pause_before_landing` (enabled via `features = ["test-hooks"]` in `[dev-dependencies]`; compiled out of default production builds), never hoped for with `sleep`,
so the test is deterministic and takes about half a second.

`tests/races/tests/nullable_lock.rs` does the same for the feature case `nullable_lock`
(`tests/features`): `delete_part` lowers the count of its part's parent, reached through a nullable
reference, beside `set_cap`.

- **Each forced pair runs** for a part that names a parent and for a part that names none, and for
  each of the three deeds that delete a part (`delete_part`, and `cancel_part` and `release_part`,
  which have a precondition).
- **Then** four workers run twelve rounds.
- **One order is forced a second way,** by `Conn::pause` of `mithaq-pg` alone (requires `features = ["test-hooks"]` on `mithaq-pg` in `[dev-dependencies]`): the recipe the
  porting guide gives a project outside this repository.

**The SQLite keeper** (`crates/mithaq-sqlite/tests/desk.rs`): a desk of coupons, rooms, wallets,
members and notes.

- It passes `mithaq-check` on SQLite's own offer (asserted line by line, so it cannot silently
  gain a mechanism SQLite does not run).
- Its controls without protection are refused.
- 16 threads racing on one database file leave every invariant intact.

**The benchmark's promotion** (`bench/mithaq-app/tests/promo.rs`): the two catalogs of the
`hot-cap` scenario (a cap on one record, and the same cap split over a `hooks::Pool`):

- pass `mithaq-check` whole;
- have their controls without protection refused;
- each keeps its cap exactly in memory.

**Barrier races** (`bench/mithaq-app/tests/races.rs`): five races of the venue desk.

- **How:** four workers released together by a barrier, twelve rounds each, with the invariant
  queries of `bench/ref-sql` after every round.
- **Caveat:** these are not deterministic; they are the port's own evidence, kept as its author
  wrote them.

Store assumptions are the adapter's to meet, once, for every application. An application's own
tests are then single-request business logic; it does not need a concurrency test per pair of
handlers.

`tests/features/tests/writer_locks.rs` covers the cases `one_marked`, `unique_name`, `whole_lock`,
`count_own_writes`, `copied_value`, `name_per_owner` and `insert_from_selection` the same way with
`Conn::pause` alone (behind `features = ["test-hooks"]`, compiled out of default production builds), using the **dual `Conn::pause` pattern**:
- **`Conn::pause = Some((0, KEY))` (before statement 0):** freezes Connection A after reading and
  deciding, before its commit takes locks, while Connection B commits—asserting `Planned` refuses/prevents
  the race and `Unprotected` reproduces it.
- **`Conn::pause = Some((usize::MAX, KEY))` (after the last statement, locks held):** freezes
  Connection A inside its commit while holding its locks, and inspects `pg_locks` (`WHERE NOT
  granted`) to assert peer writers actually block—and unrelated keys do not:

| Case | Its `usize::MAX` wait order |
|---|---|
| `whole_lock` | holds the raise inside its commit, its lock on every guest taken, and asserts that `move_guest` is seen waiting in `pg_locks` before the raise is let go |
| `count_own_writes` | does the same for `add_seat` under a `take_lines` of its course, and shows a seat of another course does not wait |
| `name_per_owner` | the same for `delete_label` under an `add_label` of its owner |
| `insert_from_selection` | the same for `set_count` under an `open_schedule` of its schedule |

`tests/features/tests/parent_lock_children.rs` does the same for the case `parent_lock_children`
(the owner's record locked first, the region declared by the planner).

- **Held before its commit:** `add_note` of "b" held before its commit while `replace_note` of "a"
  to "b" commits leaves one "b" under `Planned` and two under `Unprotected`.
- **Held inside its commit:** `add_note` makes `replace_note` and `delete_note` of the same holder
  wait (seen in `pg_locks`) and not one of another holder, and orders two `add_note` of a holder
  with no record.
- **Its checker tests:**
  - assert the export declares the region and takes no lock on a note;
  - refuse the export with a writer's holder lock taken away or made shared;
  - show that a writer outside the holder's lock (none, shared, or moving a note) makes the
    planner declare no region.

Two forced orders keep their rule under **both** strategies, and the test says why instead of
pretending a difference.

- **`list_compare_delete`:** notices 1 (mark 5) and 2 (mark 7) are listed, the round is held
  before its commit while notice 2 is marked 9, and the round deletes notice 1 only; the comparison
  is the delete's own condition, which the store evaluates on the row at the commit.
- **The tolerated copies of `copied_value`** (`hold_price`, `hold_by_name`): the order keeps the
  price it read (1000 while the venue now costs 12), which is what its deed declares.
- **`hold_locked`,** the same copy in a deed that holds a customer: the order keeps the price it
  read, and two requests of one customer count their orders one after the other (2, not 1), held
  before the commit and held after the last statement with the lock taken.

### The lock matrix

`tests/features/tests/lock_matrix.rs` guards the planner's writer locks, the ones nobody writes
and a regression drops silently.

- **The matrix.**
  - Four deeds hold the kind `Article` at four levels (every article; one owner's, through
    `#[group]`; one by key; the articles with one code, a selection pinned by `==`).
  - Four deeds write it in four forms (an insert, a set by key, a delete by key, a
    `delete_where`).
  - Each of the 16 pairs is a whole design of two deeds, each deed judged by the refusals placed
    at it.

  *Example of a cell:* `hold_group` beside `drop_article` passes because the deed that deletes
  takes the owner's group in its commit; if the planner stopped giving it that lock, the cell
  would be refused with `writerNotLocked` and the failure would name the pair.

  | holder \ writer | `put_article` (insert) | `set_article` (set by key) | `drop_article` (delete by key) | `clear_article` (`delete_where`) |
  |---|---|---|---|---|
  | `hold_whole` | passes | passes | passes | passes |
  | `hold_group` | passes | passes | passes | passes |
  | `hold_key` | passes | passes | passes | passes |
  | `hold_code` | passes | passes | passes | passes |

  - **All 16 pass** (`OPEN`, the list of cells recorded with their exact refusal, is empty).
  - **The last two pass with no lock:** `hold_code` beside `drop_article` and beside
    `clear_article`. A delete cannot make "none found" false, which the checker credits under the
    named assumption `FiniteStore` (`docs/ASSUMPTIONS.md`).
  - **The table cannot drift:** a cell that stops passing fails the test until it is recorded in
    `OPEN`.

- **The eight deeds in one design** pass too, every deed and the design
  (`the_eight_deeds_together`).
  - With the insert present `hold_code` takes its lock on the code's group; the checker takes it
    as a delete-sparing lock (`docs/GLOSSARY.md`), so `put_article` waits for it and the two deeds
    that only delete owe it nothing.
  - The test also asserts that the pass names `FiniteStore`.
  - The designs are written to `target/lock-matrix/<holder>-<writer>` (and
    `target/lock-matrix/lock_matrix`) for `miq check`.

### Unified lock plan tests

These suites guard the unified lock plan (`crates/mithaq-planner/src/lockplan/`) end to end:

- **Store/IR parity & allowlists** (`crates/mithaq-pg/tests/lockplan_shadow.rs`):
  - verifies that every Postgres landing matches its planned lock set;
  - checks `wf_check` (`0` violations) and `mithaq-check` acceptance on all 16 whole designs;
  - fails if any lock is omitted from the IR for an undocumented reason.
- **Live Postgres `pg_locks` contracts** (`crates/mithaq-pg/tests/lock_contract.rs`): starts
  isolated Postgres clusters and inspects `pg_locks` to verify:
  - advisory key conflicts;
  - null-part sentinels;
  - region-owner locks while absent;
  - `whole_shared` blocking writers;
  - `WholeShared` on row holds.
- **Sharded hard cap** (`crates/mithaq-pg/tests/pool_cap.rs`, catalog `crates/mithaq-cli/tests/sharded_pool/mod.rs`):
  `hooks::Pool` take, give-back and cap changes in memory and on a live Postgres (started through
  a relative root). With a cap of 5 over 4 parts:
  - 24 concurrent takes land exactly 5;
  - a refund frees a use;
  - a cap under the uses taken is refused `BelowUsed`.
- **Automatic Postgres column casts** (`crates/mithaq-pg/tests/pg_casts.rs`): verifies that
  `Store::connect` detects `date` / `jsonb` columns from `pg_catalog`, and round-trips these with
  zero manual `CAST_COLUMNS`:
  - inserts;
  - `world.put` upserts;
  - `NULL` updates;
  - key reads;
  - predicates.
- **15-cell `Holder × Writer × KeyShape` matrix** (`crates/mithaq-cli/tests/lock_grid.rs`): tests
  - per-item intent locks;
  - unique-lookup branch-mixed writes;
  - composite natural primary keys (`BinOp.pair`);
  - `groupOfWhere`;
  - `wholeKind` exclusive/shared holders;
  - top-down `coarseCredit` for bulk `K::all()` writers beside every finer holder shape;
  - distinct-record read+write (`hasSharedWriter`);
  - `.first()`-carried dependent child group locks;
  - lock-free mixed-record `world.snapshot` soft caps (verified with `--deny-anomalies`);
  - write-only `world.lock(K::group(v))` without idle warnings;
  - a `hooks::Pool` take beside group holders of its parts and of its taken records (Cell 12);
  - group values computed from a read parent (`next_ver(d.ver)`, `d.ver + 1`; Cell 13);
  - `insert_each_joined` / `for_each` child-group writer locks + lock-free `world.snapshot` counts
    & `.any(..)` inside loops (Cell 14);
  - `for`-loop by-key lookups on one-part and composite keys (`perItem(.., [0])` and
    `perItem(.., [0, 1])`; Cell 15).

  It asserts `0 M0100`, `0 wf_check` violations, `0` undocumented omitted locks, and refused
  negative controls.
- **Two spellings, one verdict** (`crates/mithaq-cli/tests/api_equivalence.rs`): eight pairs of
  equivalent spellings, each exported in twin catalogs that differ in that one deed, must get the
  same answer from `mithaq-check` deed by deed and control by control (`0 M0100`, `0` undocumented
  omitted locks). The pairs:
  1. `world.delete(sel)` and `sel.for_each(|r| world.delete(r))`;
  2. `world.insert_each` and a loop of inserts;
  3. a group lock with and without a read;
  4. a per-item lookup by a one-part and a composite key (compared, and copied into a write);
  5. a `world.snapshot` decided on, written and asked per item;
  6. the first two beside a whole-kind holder;
  7. a per-item lookup on a kind the other deeds only insert (no lock, by either key);
  8. an exclusive group beside a delete of another group of the same kind.

  **A pair that cannot agree yet is a `KNOWN LIMIT` at its test,** asserted as it is today (one:
  the loop of deletes, `M0301`), so lifting the limit fails the test until it is tightened.

  **To add a pair:** two modules with the deed under one name, one `verdict(..)` each,
  `assert_eq!`.

## Gates before a push

Verification runs locally through the `pre-push` hook (`.githooks/pre-push`, enabled with
`git config core.hooksPath .githooks`) runs the gates for what a push changes:

| a push changes | the hook runs |
|---|---|
| `crates/`, `bench/`, `tests/`, `spec/`, `Cargo.*`, `.githooks/` | `cargo test --workspace`, `cargo doc` with warnings denied, `miq test` |
| only `.md` files | nothing |
| a tag | every gate |

Where the checker's Lean source is present, the hook also runs its gate (the full one for the
proof library or a tag). `git push --no-verify` skips the hook.

