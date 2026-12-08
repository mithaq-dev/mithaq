# Porting an application to Mithaq 0.2, and reporting what does not fit

You are porting an existing application's commands to Mithaq.

- Each command becomes a **deed**: one plain Rust function,
  `#[deed] pub fn cmd(world: &World<Store>, req: Req) -> Result<Ans, Refuse>`.
- A tool exports your deeds to a **design**: a `.miq` text file whose first line is `mithaq-ir 1.0`.
- `mithaq-check` either passes the design or **refuses** it, and draws the unprotected line on your
  Rust source.

**The port is done when all four hold:**

1. Every command of the source application is a deed, or is listed as quarantined (rung 5 of the
   [ladder](#while-a-gap-is-open-the-five-rung-ladder)).
2. `miq check <package>` prints `deeds: N ok, 0 refused`: every deed passes in `whole.miq`.
3. On the same inputs and stored state, every answer and refusal of the port equals the original's.
4. A friction report exists: every place this guide or the rustdoc was wrong, missing or slow to use.

**You need:**

| what | why |
|---|---|
| Rust 1.82 or later | the port itself |
| the checker `mithaq-check` | a prebuilt binary: `scripts/get-mithaq-check.sh` ([docs/CHECKER.md](CHECKER.md)) |
| your keeper's own tools | only for step 7's tests: for Postgres, `initdb`, `pg_ctl` and `psql` on `PATH`; SQLite needs nothing (it is linked in) |

Get the checker once: `scripts/get-mithaq-check.sh` ([CHECKER.md](CHECKER.md)).

**`miq`** is this repository's command line. In a checkout it is `cargo run -q -p mithaq-cli --`, so
`miq check my-app` means `cargo run -q -p mithaq-cli -- check my-app`. To install it once as `miq`,
run `cargo install --path crates/mithaq-cli`. `miq --help` lists its commands.

**Where this guide and the `mithaq` crate's rustdoc disagree, the rustdoc is right.** Note the
disagreement in your friction report and go on.

**Other guides:**
- New to Mithaq? [ONBOARDING.md](ONBOARDING.md) gives the mental model, the lock ladder and the
  idioms to know before the first deed. This guide is the step-by-step loop and the reference.
- Why 0.2 refuses some correct shapes, and what 0.3 changes: [ROADMAP-0.3.md](ROADMAP-0.3.md).
- **Phase 2, once the port passes:** redesign it deed by deed for lighter protection, with the same
  behaviour proved by a twin test: [DESIGNING-FOR-MITHAQ.md](DESIGNING-FOR-MITHAQ.md). This guide
  stays phase 1: map the original one to one.

---

## Team & coding-agent setup (copy into adopting repos)

If your team, or your coding agents, are porting a private repository to Mithaq:
- drop this block into the adopting repo's agent instructions file (for example `CLAUDE.md`);
- generate a gitignored `.mithaq-private-words` file from your schema's names, once.

```markdown
## Mithaq
- Before writing or porting deeds, read Mithaq's `docs/ONBOARDING.md` (especially §4 "Write this, not that").
- Keep `[profile.dev.package."*"] opt-level = 2` in `Cargo.toml` for fast exports.
- Iterate with `miq check <pkg> --compact` and `--deed <name>`; verify before closing with
  `miq check <pkg> --all --controls --deny-anomalies <CRITICAL_KINDS>`.
- If a refusal persists after `miq explain M0xxx` and `docs/PORTING-AND-GAP-REPORT.md`:
  1. Never weaken a business invariant or add an unapproved `world.snapshot` silently.
  2. Walk the five-rung ladder to unblock the port and mark the site `// TODO(gap-<slug>): ...`.
  3. Reduce the gap to a <=60-line neutral reproducer (`docs/neutral-vocabulary.txt`, zero
     company/product identifiers), run `miq scrub gap-<slug>/` (with `.mithaq-private-words`),
     and open an issue using Mithaq's **Gap Report** template (`gh issue create`), or save
     `gap-<slug>/` for review.
- After the port passes (phase 2), redesign one deed at a time with Mithaq's
  `docs/DESIGNING-FOR-MITHAQ.md`: one deed and its twin test per commit; never change an answer or
  a refusal code; a change of behaviour (class C) is the product owner's decision.
```

---

## The loop

Work one command at a time, in this order. Finish a command before you start the next.

| step | you do | done when |
|---|---|---|
| [1](#1-set-up-the-crate-once) | set up the crate (once) | `cargo build -p my-app` succeeds |
| [2](#2-model-each-table-as-a-kind-and-each-domain-scalar-as-derivestored) | model tables and domain values | the kinds compile |
| [3](#3-port-one-command-as-a-deed) | port one command as a deed | the crate compiles with the deed listed in `app!` |
| [4](#4-export-and-check) | export and check | the deed's line says `ok` and `whole` still passes |
| [5](#5-fix-a-refusal) | fix a refusal | the refusal is gone, or you have a timeline for it |
| [6](#6-before-calling-anything-a-gap-is-the-race-real-in-the-original) | decide whether the race is real in the original | you have one verdict: R1, R2 or R3 |
| [7](#7-run-it-and-compare-with-the-original) | run it and compare with the original | same answers and refusals; invariants hold under load |

### 1. Set up the crate (once)

First pick the **keeper**: whatever keeps the store and takes its commits. Everything in steps 2
to 6 is the same for every keeper; only the crate (`mithaq-pg`, `mithaq-sqlite`, `mithaq-runtime`,
or your custom adapter), the deployment call (`School::deployment()`, `School::deployment_sqlite()`),
and step 7's runner (`connect`, `sqlite`, `in_memory`) differ. The checker judges the same deeds
against **each keeper's own offer**—see [KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md#the-keepers-that-ship)
for the full feature comparison.

For the `Cargo.toml` and `src/bin/export.rs` template, follow [ONBOARDING.md §1](ONBOARDING.md#1-your-first-deed-in-10-minutes),
with three porting notes:

- **Workspace vs. external crate:** a port inside the Mithaq checkout must be in `[workspace] members`;
  a port beside it uses `path = "../mithaq/crates/..."` (or `workspace = true` inside a workspace).
- **Debug export speed:** put `[profile.dev.package."*"] opt-level = 2` in your workspace root
  `Cargo.toml` so `miq check` runs `mithaq-planner` optimized (~3× faster exports).
- **SQLite export:** swap `PostgresStore` / `School::deployment()` for
  `use mithaq_sqlite::SqliteStore as _;` and `School::deployment_sqlite()` (and declare
  `#[store(keeper = sqlite)] pub struct School;`).

`#[store(..)]` and `app! { pub School { kinds: [..], deeds: [..] } }` derive both `School::catalog()`
and the keeper's deployment—no separate table/unique/FK list to keep in sync.

**Done when** `cargo build -p my-app` succeeds.

---

### 2. Model each table as a `#[kind]` and each domain scalar as `#[derive(Stored)]`

#### Domain scalar types (`#[derive(Stored)]`, `Instant`, `#[derive(Finite)]`)

**Built-in stored types** (the column types are Postgres's; each keeper maps them to its own):

| Rust type | Postgres column |
|---|---|
| `i64` | `int8` |
| `String` | `text` |
| `bool` | `boolean` |
| `Instant` | `timestamptz`, UTC microseconds (`Instant::from_micros`, `Instant::from_secs`, `Instant::now()`) |
| `Option<T>` | a nullable column |

Wrap identifiers and quantities in one-field tuple newtypes with `#[derive(Stored)]`:

```rust
#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct StudentId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]                       // required on the #[key] type of any `ids = fresh` kind
pub struct EnrollmentId(pub String);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]                  // implies `ordered`; enables +, -, +=, -=, min, max on Val<Cents>
pub struct Cents(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(ordered)]                     // enables <, <=, >, >=, min, max, order_by without + / -
pub struct Rank(pub i64);

#[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {                      // stored as snake_case text ("open" / "closed"); matched in one question
    Open,
    Closed,
}
```

**What each marker enables:**

| marker | enables | notes |
|---|---|---|
| `#[stored(fresh)]` | an identifier the caller mints new for every insert and never reuses | on Postgres it binds as `uuid` (`Ty::Key`, `$1::uuid`): declare the column `uuid` and pass canonical UUID strings. For a `text` id that is not a UUID, leave it out and use `ids = natural` |
| `#[stored(ordered)]` | `<`, `<=`, `>`, `>=`, `min`, `max`, `.order_by(..)` | no `+` or `-` |
| `#[stored(arithmetic)]` | everything `ordered` gives, plus `+`, `-`, `+=`, `-=` | for `i64` newtypes; works inside `world.update` and on local `Val<T>` totals |
| `Instant` | built-in `Stored` and `Ordered` | works in `Request`, `Answer` and `#[kind]` |

#### Record kinds (`#[kind]`)

One `#[kind]` per table (or collection). A field's name is its column's name, and
`stored_as = "table_name"` names the table the keeper stores the kind in:

```rust
#[kind(in = School, stored_as = "courses", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
#[check(enrolled <= capacity, refuses = Refuse::Full)]
pub struct Course {
    #[key]
    pub id: CourseId,
    #[unique]                          // single-column unique index -> generates Course::by_code(code)
    pub code: String,
    pub capacity: i64,
    pub enrolled: i64,
}

#[kind(in = School, stored_as = "enrollments", ids = fresh)]
#[unique(student_id, course_id)]       // composite unique index -> generates Enrollment::by_student_id_and_course_id(s, c)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    #[key]
    pub id: EnrollmentId,
    #[reference(to = Student, enforced)]
    pub student_id: StudentId,
    #[reference(to = Course, enforced)]
    pub course_id: CourseId,
}
```

**On the `#[kind(..)]` line:**

| attribute | meaning |
|---|---|
| `in = Store` | the `#[store]` this table belongs to |
| `stored_as = "table"` | the table name. At startup the keeper checks it (Postgres: `Store::connect`) or creates it (SQLite) |

**`ids`: where a new record's key comes from.** `ids` is optional on a kind no deed inserts.

| value | the key | example |
|---|---|---|
| `ids = fresh` | the caller mints a brand-new key for every insert. Needs a single `#[key]` whose type has `#[stored(fresh)]`, and adds the assumption `FreshIdsUnheld` | an enrollment id |
| `ids = natural` | a natural, composite or external key that **may be reused** after a delete | a wallet keyed by `UserId` |
| `ids = store` | the store generates it | a sequence |
| `ids = counter(Kind::field)` | drawn from a stored counter the same deed raises | a per-shop order number |

**Never mark a natural key `ids = fresh`.** It adds `FreshIdsUnheld` to the design, and callers that
reuse a key after a delete would break that assumption.

**On fields:**

| attribute | meaning | generates |
|---|---|---|
| `#[key]` | primary key: one field, or several for a composite key | `K::key(k)`, or `K::key(k1, k2)` |
| `#[unique]` | single-column unique constraint | `K::by_<field>(v)`; on an `Option<T>` field it takes `T`, not `Option<T>` |
| `#[reference(to = K)]` | the field names a record of kind `K` | |
| `#[reference(to = K, enforced)]` | a foreign key the store enforces at commit. On Postgres add `, deferred` for `DEFERRABLE INITIALLY DEFERRED`; `Store::connect` verifies it. SQLite creates it with `PRAGMA foreign_keys = ON` | |
| `#[reference(to = K, may_be_gone)]` | accepts that the record it names may not exist when stored | |
| `#[owner]` | the child's owner key, which never changes. Child writes go through the owner's group (`held.owned::<Child>()`), so locking the parent protects all its children | |
| `#[group]` | a grouping key, so deeds can lock or query one group by name | `K::group(v)`, e.g. `world.lock(K::group(v))` |

**On the struct:**

| attribute | meaning | generates |
|---|---|---|
| `#[unique(f1, f2)]` | composite unique constraint | `K::by_<f1>_and_<f2>(v1, v2)` |
| `#[unique(by = fn(f))]` | unique over an `#[opaque]` function of a field, e.g. `#[unique(by = fold_code(code))]` | locks selections pinned on `fold_code(r.code) == fold_code(req.code)` |
| `#[check(expr, refuses = E::V)]` | a bound on one record, checked at commit for every writer. A write that breaks it returns `Err(E::V)`; no read lock is needed | |

**What `#[kind]` generates for each kind `K`:**

| item | type | use |
|---|---|---|
| `K::key(k)` | `Query<K, One>` | by primary key. Composite: `K::key(a, b)`, or `K::key_tuple((a, b))` when you hold a tuple |
| `K::by_<unique>(..)` | `Query<K, One>` | by a unique index |
| `K::group(v)` | `Query<K, Grouped>` | one group (`#[group]` fields only) |
| `K::filter(\|r\| ..)` | `Query<K, Many>` | a selection |
| `K::all()` | `Query<K, All>` | the whole kind |
| `K::new().field1(v1).field2(v2)` | a record builder | type-checked inserts and upserts |
| `K::<field>` | a field token | `.sum(K::f)`, `.order_by(K::f)`, `.first(K::f)`, `.first_by(K::f)`, `.last(K::f)` |

**The `.first` rule:**
- On a fetched `Sel<K>` or a `Group<K>`, name the field: `.first(K::f)`.
- On a `Query` or an `OwnedSel`, `.first()` takes no argument and uses the order of a prior
  `.order_by(K::f)`.

---

### 3. Port one command as a `#[deed]`

A deed is a plain Rust function `#[deed] pub fn cmd(world: &World<Store>, req: Req) -> Result<Ans, Refuse>`
listed in `app! { pub School { kinds: [..], deeds: [..] } }` (see
[ONBOARDING.md §1](ONBOARDING.md#1-your-first-deed-in-10-minutes) for a complete example, and
[§2](ONBOARDING.md#2-the-authoring-surface) for all attributes).

#### What to carry over, and what to leave behind

| carry over | leave behind |
|---|---|
| every read the decision uses | every lock and `FOR UPDATE` |
| every condition | the isolation level |
| every write | precondition enums |
| every refusal code | retry loops |

The protection is derived from what your deed reads and writes.

#### `#[derive(Request)]`, `#[derive(Answer)]`, `#[derive(Item)]`, `#[derive(Rejection)]`

| derive | for | accepts |
|---|---|---|
| `Request` | the command's input | scalars, `Stored` newtypes, `Instant`, `Finite` enums, `Option<T>`, `Option<Option<T>>`, nested `Request` structs and `Option<Nested>`, fixed arrays `[T; N]`, enums with data, and lists `Vec<T>` |
| `Item` | one element of a request list | the same field types as `Request` |
| `Answer` | the reply | plain structs, built in a deed with `rec!(Enrolled { enrolled: true })` |
| `Rejection` | the refusal enum | variants without fields |

- **A list `Vec<T>`** holds `#[derive(Item)]` structs, or any stored scalar or `Stored` newtype
  (`Vec<AccountId>`). Inside a deed it is a `List<T>`, with `.len()`, `.is_empty()` and `.iter()`.
- **A deed may also answer** `()`, a plain `Finite` variant (`Ok(Status::Open)`), or any single
  `Val<T>`. `Ok(())` works as is.

#### `#[deed]` and `#[deed_fn]` — rewritten constructs and ergonomics

Inside `#[deed]` and `#[deed_fn]`, ordinary Rust syntax is traced, and source spans are kept for
diagnostics:

| you write | it works on | notes |
|---|---|---|
| `==`, `!=`, `<`, `<=`, `>`, `>=` | traced values | gives a `Cond`; no `.get()` needed. On options, `a == b`, `opt == Some(v)` and `opt == None` are null-guarded, so no `M0101` |
| `!cond`, `!flag` | `Cond`, `Val<bool>` | |
| `a && b`, `a \|\| b` | `Cond`, `Val<bool>` | short-circuit |
| `if` / `else if` / `else` | `Cond`, `Val<bool>` | also as a value with different arm types, e.g. `if flag { acct.limit } else { 0 }`. A diverging arm such as `return Err(..)` stays bare |
| `match`, `if let`, `let .. else` | `Val<Option<T>>`, `Option<Rec<K>>`, `Val<FiniteEnum>`, request enums with data, tuples | e.g. `if let (Some(a), Some(b)) = (req.a, req.b)` |
| bare `None` and `Some(..)` in setters | builders, `Assign::set`, `rec!` | `.note(None)`, `.coupon_id(opt_val)`, `.note(Some("hi"))`, `r.note.set(None)`, `rec!(Order { note: None, .. })`, with no turbofish. Plain Rust `vec.push(None)` and `opt.or(None)` are left untouched |
| `ok_or`, `ok_or_else`, `and_then` | `Val<Option<T>>` | |
| `.unwrap_or(0)` | `Option<Val<T>>` | `world.get(Wallet::key(id)).map(\|w\| w.balance).unwrap_or(0)` |

More examples of an `if` or `match` used as a value:
- `if flag { acct.name } else { "anon" }`
- `match req.role { RoleCase::Member { level, .. } => level, RoleCase::Guest => 0 }`
- `if flag { acct.note } else { None }`

**`.unwrap()` and `.expect(..)` do not compile inside a deed.** A traced panic would break the
exploration of paths. Branch instead, with `if let`, `match`, `ok_or(..)?` or `world.require(..)?`.

**Literals, accumulators and one-variant tests, without a `match`:**

| you need | write |
|---|---|
| a numeric accumulator | `let mut sum = Val::zero();` (for `Val<i64>` and `#[stored(arithmetic)]` types like `Val<Cents>`) |
| a traced literal | `Val::from(0i64)`, `Val::from(false)`, `Val::from(Cents(0))`, `Val::from(Status::Active)`, or `x.into()` / `lit(x)`, e.g. `let s: Val<String> = "anon".into();` |
| a test for one variant of a request enum | `req.role.is_member()`: each variant gets an `is_<variant>()`. E.g. `world.ensure(req.role.is_member(), Refuse::Denied)?` |
| a test for one variant of a `Finite` enum | `acct.status.is(Status::Active)`, or `acct.status.is_active()` through the trait `StatusIs` the derive declares beside the enum (`use path::StatusIs;` elsewhere) |

**Writing `#[deed_fn]` helpers:**
- **Take `impl IntoVal<T>`, not `Val<T>`,** for parameters callers pass literals to. Then
  `helper(world, 0, "default")` compiles without `Val::from(..)`.
- **Return traced values as `Val<T>`** (or `Result<Val<T>, E>`), not a plain `T`.
- **Name the symbolic types.** A helper is not rewritten like a deed is:
  - a parameter taking a `#[derive(Request)]` (or `Item`) is written `Sym<Req>`, which is the same
    type as `ReqSym`;
  - a helper answering one returns `Result<Sym<Ans>, Refuse>` (`AnsSym`).

  Example: `#[deed_fn] fn price(world: &World<Shop>, req: Sym<PlaceOrder>) -> Result<Sym<Placed>, Refuse>`.

Use **`#[deed_fn]`** to share logic, or compile-time typestate proofs, between deeds of a store.
Example: `Funded` in [bench/mithaq-app/src/lib.rs](../bench/mithaq-app/src/lib.rs):

```rust
pub struct Funded {
    wallet: Rec<Wallet>,
    amount: Val<Cents>,
}

#[deed_fn]
pub fn funded(world: &World<Venue>, user: Val<UserId>, amount: Val<Cents>) -> Result<Funded, Refuse> {
    let wallet = world.require(Wallet::key(user), Refuse::NoWallet)?;
    world.ensure(wallet.balance >= amount, Refuse::Insufficient)?;
    Ok(Funded { wallet, amount })
}

impl Funded {
    #[deed_fn]
    pub fn charge(self, world: &World<Venue>) {
        world.update(self.wallet, |w| w.balance -= self.amount);
    }
}
```

#### Keep the paths few: sequential upserts

Every `if let Some(r) = world.get(..) { .. } else { .. }` splits each traced path in two (`2^N`
paths for `N` upserts; the export warns above 128). Write an upsert in one path with
`world.insert_or_skip(Total::new().day(req.day).count(0)); world.update(Total::key(req.day), |t| t.count += 1);`,
and pick values branch-free (`total.max(0)`, `opt.unwrap_or(d)`). See
[ONBOARDING.md §4](ONBOARDING.md#4-write-this-not-that) and
[DESIGNING-FOR-MITHAQ.md §4.9](DESIGNING-FOR-MITHAQ.md#49-get-branch-insert-becomes-insert_or_skip-and-update).

#### The 4 handles and 5 verbs

`Query<K, _>` describes records without reading (`K::key(k)`, `K::by_<unique>(v)`, `K::group(v)`,
`K::filter(|r| ..)`, `K::all()`). `Rec<K>` is a single read record; `world.hold(K::key(k))` yields
`Held<K>` (exclusive key lock without reading, for `held.owned::<Child>()`). For the full method
matrices over `Sel<K>`, `OwnedSel<K>`, `Group<K>`, `Whole<K>`, and the five `&World<Store>` verbs
(**read**, **check**, **lock**, **write**, **snapshot**), see
[ONBOARDING.md §2](ONBOARDING.md#the-handles) and [the five verbs](ONBOARDING.md#the-five-verbs).

**Three things trip people up:**

| trap | rule | example |
|---|---|---|
| `.first` | no argument on a `Query` and an `OwnedSel`; a field on a `Sel` and a `Group` | `K::filter(..).order_by(K::rank).first()` is a query for one record; `sel.first(K::rank)` picks from records already read |
| `.all` | on a `Sel` or `OwnedSel` it is a **test**; on a `Group` or `Whole` it gives **every record**, and the test is `.all_match` | `sel.all(\|r\| r.paid)` vs `group.all_match(\|r\| r.paid)` |
| looping | a selection is written as a whole: `for r in sel` does not compile | `world.update(sel, \|r\| ..)`, `world.delete(sel)`, `world.insert_each(sel, \|r\| ..)` |

On an `OwnedSel` of an `#[owner]` kind, `.for_each(|r| world.delete(r))` and bulk
`world.delete(..)` / `world.update(..)` carry the owner provenance, though one-call forms remain
preferred ([Known gaps](#known-gaps-02-alpha)). Each `require` and `ensure` adds a named
precondition at the call's line.

**Inside `world.update`, `+=` and `.set` differ:**

| you write | what is stored | use for |
|---|---|---|
| `r.balance += req.amount` (or `-=`) | `balance = balance + amount`, a delta | counters and balances: concurrent deltas commute |
| `r.balance.set(req.balance)` | the field overwritten | values that replace the old one |

Outside `world.update`, local `Val<T>` totals also take `sum += amount` and `sum -= amount` when
`T: Arithmetic`.

#### Request lists (`for line in req.lines`), `group.replace_with`, and top-N writes

**Loop over a request list.** Declare `#[derive(Item)] pub struct Line { .. }` and
`pub lines: Vec<Line>` on the request, then loop:

```rust
for line in req.lines {
    world.delete(Notice::filter(|n| n.id == line.notice && n.mark == line.mark));
}
```

Inside the loop:
- **write** freely: `insert`, `put`, `update`, and `delete` with its condition in the filter;
- **check** a record per item only in one of the two shapes below;
- **don't** `world.get(..)` and branch per item.

`world.insert_each(req.lines, |line| ..)` and `world.put_each(req.lines, |line| ..)` are the
one-call forms.

##### Check a record per item, by the item's key

```rust
for item in req.items {
    let u = world.require(Upload::key(item.upload), Refuse::NoUpload)?;
    world.ensure(u.ready, Refuse::NotReady)?;
    world.insert(Entry::new().id(item.entry).upload(item.upload));
}
```

- **Exported as** `require every(list(..), [], follow Upload[item.upload] ..)`, under one shared lock
  per item: `lock Upload perItem(list, [upload]) shared`.
- **The store** holds each listed upload's `Upload#row` shared until the commit; every writer of an
  upload takes it exclusively.
- **A presence-only `require`** is written `all [?s0.key]`.
- **No lock where the kind is only ever inserted.**
  - If no deed updates a field the loop reads and no deed deletes the kind (e.g. a table of
    versions, `SpecVersion::key(item.spec, item.ver)`), the record stays at its key as read, and
    the design holds no lock on it, whether the key is one field or several.
  - A deed that updates the copied field, or deletes the kind, brings the per-item shared lock
    back.
  - Both designs pass.

##### Check a record per item, by a call value and an item part

Lock the call value's group (a `#[group]` field) and read through it. The key `(attempt, item.pos)`
is not a per-item lock; the group is.

```rust
let items = world.lock(AttemptItem::group(req.attempt));
for ans in req.answers {
    world.ensure(items.any(|i| i.pos == ans.pos && i.points > 0), Refuse::NoItem)?;
    world.insert(AttemptAnswer::new().id(ans.id).attempt(req.attempt).pos(ans.pos).answer(ans.answer));
}
```

- **Exported as** `every(list(..), [], found (scan AttemptItem where all [s0.attempt == in, s0.pos == s1.pos, ..]))`,
  under the group's exclusive lock. The item's writers take the group as writers do (`shared intent`).
- **Written instead as** `world.require(AttemptItem::key(req.attempt, ans.pos), ..)`, the deed passes
  through the commit-time re-check of each item, with no lock credited. `miq check` counts the
  store's lock under `unnamed locks (omitted from IR)`.

##### Copy a joined record into one insert per record (`world.insert_each_joined`)

```rust
let items = world.lock_shared(TemplateItem::group(req.template));
world.insert_each_joined(items.all(), |it| Question::key(it.question_id), |it, q| {
    RunItem::new().id(it.id).run(req.run).question_id(it.question_id).answer_ver(q.answer_ver)
});
```

- **Each template item names its question by key.** Declare the field `#[reference(to = Question)]`:
  a question missing at request time is a fault.
- **Exported as** `each(source(r0), [join((scan Question), {.-1 = s0.question_id})], _, [insert RunItem {.., .answer_ver = s0.answer_ver}])`,
  under the group lock and, after it, one shared lock per row (`lock Question perRow(0, [s0.question_id]) shared`).
- **The store** holds each joined question's `Question#row` shared and re-checks the copied value;
  `update_question` waits for it.
- **The source must be a `Sel`** (`items.all()`, `group.all()`). Over a request's `Vec`, write the
  per-item loop instead; it is checked as a lookup per item:
  `for it in req.items { let q = world.require(Question::key(it.question_id), ..)?; world.insert(..) }`.

##### Replace a whole group from a request list (`group.replace_with`)

```rust
let shelf = world.hold(Shelf::key(req.shelf));
let listings = shelf.owned::<Listing>();
listings.replace_with(req.items, |x| Listing::new().id(x.id).item(x.item).place(x.place));
```

It deletes the group's old records and inserts the new list in one step, under the owner's or the
group's lock.

##### Ordered top-N reads and writes (`.order_by(..).limit(n)`)

```rust
let first = world.require(
    Job::filter(|j| j.queue == req.queue && !j.done).order_by(Job::rank).first(),
    Refuse::NoJob,
)?;
world.update(
    Job::filter(|j| j.queue == req.queue && !j.done).order_by(Job::rank).limit(2),
    |j| j.done.set(true),
);
world.delete(
    Job::filter(|j| j.queue == req.queue && !j.done).order_by(Job::rank).limit(3),
);
```

Add `.desc()` after `.order_by(K::f)` for descending order.

#### What a read sees, optional values, and loops that have a one-call form

1. **Every read sees the pre-commit state** (both `InMemoryStore` and keepers): track local sums in
   `let mut added: Val<i64> = lit(0);` and apply them as a delta (`world.update(Bin::key(req.bin), |b| b.used += added)`).
   **Never store a loop accumulator directly** via `.insert(..total(added))` or `.set(added)`—it
   exports one write per item instead of one sum (gap `L2`, [ROADMAP-0.3.md](ROADMAP-0.3.md#2-the-limits-of-02-one-by-one));
   insert `0` then apply `+= added`, or fold a selection with `.sum(K::f)`.
2. **Optional values** are `Val<Option<T>>`: see [ONBOARDING.md §2](ONBOARDING.md#optional-values-and-pre-commit-read-semantics)
   for `.some()`, bare `None`, `Val::<Option<T>>::none()`, `.unwrap_or`, and `.is_some()`/`.is_none()`.
3. **One-call loops:** write `world.delete(sel)` instead of `sel.for_each(|r| world.delete(r))`
   (refused `M0301`), and `world.insert_each_joined(items, |it| Part::key(it.part), ..)` over a
   `Sel`/`Group`. Over a request `Vec`, loop with `world.require(Part::key(item.part), ..)?` (refuses
   missing records instead of faulting).

#### Pure helpers (`#[opaque]`), accepted stale copies (`world.snapshot`), and SSI (`#[deed(isolation = serializable)]`)

- **`#[opaque]`:** marks pure Rust helpers (pricing, hashing, parsing). Every argument counts as
  read and protected; a tuple return yields `(Val<A>, Val<B>)`; with `#[unique(by = fold_code(code))]`,
  selections pinned by `fold_code(c.code) == fold_code(req.code)` lock the folded value. Arithmetic
  credits (`used <= share`) do not cross an opaque boundary. **Must be pure** (no clock, env/config,
  randomness, or I/O):
  1. `fee(amount)` reads a 2% rate from a config file.
  2. An operator changes the file to 5%.
  3. At commit, Postgres re-checks `amount` and `balance` (unchanged!) and lets the stale 2% decision stand.
  Pass varying inputs (`req.rate`, `req.at`, or a read `Rate` record) as explicit arguments; when
  migrating a stored opaque output or `#[unique(by = ..)]` function body, backfill existing rows.
- **`world.snapshot(query, "reason")`:** accepts a stale read (for copied snapshot fields or soft caps)
  without locking/validating that kind while keeping other reads checked; audited by `--deny-anomalies`.
  (Watch: copying an `Option<T>` snapshot field or putting a snapshot field in `Answer` triggers full
  commit validation of that read; see [ONBOARDING.md](ONBOARDING.md#subtle-semantics-callouts).)
- **`#[deed(isolation = serializable)]`:** per-deed Postgres SSI (`40001` retry). Every writer of
  every kind read by a `serializable` deed must also be tagged `serializable`, or export refuses with
  `unsafe isolation mix in catalog`. (SQLite runs under `BEGIN IMMEDIATE` and needs no SSI tag.)

**Escape hatches in `mithaq::hooks`:** `hooks::Pool::parts` ([three ways to cap uses](#three-ways-to-cap-uses)),
`hooks::Effect` + `world.send` ([below](#effects-in-another-store-recipes); `OutboxEntry` deprecated),
`hooks::message`, and `hooks::state_machine`.

#### Effects in another store: recipes

The original handler often calls an external service in the middle of its transaction (charging a
card, putting a file, deleting an object). Neither survives a crash between the DB commit and the
external call. In Mithaq that call becomes an **effect**: a typed step recorded in `mithaq_outbox`
alongside an in-flight **mark** inside the deciding commit, delivered post-commit by the Postgres
relay. Full model, silence semantics (`keep_asking`, `give_up_after`, `cancel_first`,
`nothing_to_undo`), relay nesting rules, webhooks, `mithaq-objects`, custom `OutsideStore` adapters,
and effect limits live in **[MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)** (and
[ASSUMPTIONS.md](ASSUMPTIONS.md#outside-stores-and-the-relay)).

**Quick recipe index (each backed by a compiling test in this repository):**

| You are porting | Plan / Form | Where to read & copy |
|---|---|---|
| Charge under an idempotency key | `keep_asking(lease).done_by(..).undone_on_rejection_by(..)` | [MULTI-STORE-AND-OUTBOX.md — Scenario 1](MULTI-STORE-AND-OUTBOX.md#scenario-1-pay-for-a-booking) · `pay_for_booking_send.rs` |
| Expiring payment link / seat hold | `give_up_after(d)` + single `done_within` checking `EndedAs::Landed` | [MULTI-STORE-AND-OUTBOX.md — Silence](MULTI-STORE-AND-OUTBOX.md#the-four-answers-to-silence) · `effect_recipes.rs` (`PayByLink`) |
| Cancel that beats a late create | `cancel_first()` (`Landing::Cancel`) | [MULTI-STORE-AND-OUTBOX.md — Silence](MULTI-STORE-AND-OUTBOX.md#the-four-answers-to-silence) · `effect_recipes.rs` (`PlaceOrder`) |
| Avatar upload, blind replace, or store-decided replace | `Objects::stage`, `File::put`, or `World<Media>` `version_match` (`retouch`) | [MULTI-STORE-AND-OUTBOX.md — `mithaq-objects`](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects) · `relay_pg.rs`, `replace_pg.rs` |
| DB approval + versioned object replace | `world.snapshot` + `File::put(..version(pdf.version))` (`ifVersion`) | [MULTI-STORE-AND-OUTBOX.md — Replacing an object](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects) · `versioned_step_pg.rs` |
| Deleting files after records go | `nothing_to_undo().done_within(..)` + `NoMark` | [MULTI-STORE-AND-OUTBOX.md — `mithaq-objects`](MULTI-STORE-AND-OUTBOX.md#the-object-store-adapter-mithaq-objects) · `effect_forms.rs` |
| Provider webhooks | Ending deed checking `open_while_absent` + `FromEnded` / `left_to_app()` | [MULTI-STORE-AND-OUTBOX.md — Webhooks](MULTI-STORE-AND-OUTBOX.md#the-webhook-pattern) |
| Multi-step sagas | One effect per deed; chain via workflow engine (`opensAndEnds` refuses chaining inside endings) | [MULTI-STORE-AND-OUTBOX.md — Limits](MULTI-STORE-AND-OUTBOX.md#limits) · `effect_recipes.rs` |
| `#[check]` on outside kinds | Runtime checks record-local `#[check]` pre-dispatch (`M0010` if cross-record) | [MULTI-STORE-AND-OUTBOX.md — Outside checks](MULTI-STORE-AND-OUTBOX.md#a-check-on-a-kind-kept-in-another-store) · `outside_check.rs` |
| Timeouts, deadlines & relay bounds | `send_timeout = holding - 5 s`, `answers_within < send_timeout`, whole-second `M0008` bounds | [MULTI-STORE-AND-OUTBOX.md — Running the relay](MULTI-STORE-AND-OUTBOX.md#running-the-relay) |
| Custom external service adapter | `impl OutsideStore` (`Landed`, `Rejected`, `Silence`, honest `Promises`) | [MULTI-STORE-AND-OUTBOX.md — Custom adapters](MULTI-STORE-AND-OUTBOX.md#writing-an-adapter-for-your-own-payment-gateway) · `outside_stores.rs` |

**Porting notes to watch when migrating external calls:**
- **No undo at a bound:** `.undone_within(..)` does not exist (`Sagas / endingKind`); use one
  `done_within` completion inspecting `e.outcome == EndedAs::Landed` alongside
  `undone_on_rejection_by` (see `PayByLink` in `tests/features/tests/effect_recipes.rs`).
- **Decide in DB vs. decide in outside store:** deciding in the DB (`approve_invoice`) commits the
  DB decision immediately and compensates via `undone_on_rejection_by` if the versioned step later
  hits `VersionMismatch`; deciding in the outside store (`retouch` on `World<Media>`) fails the
  request immediately on conflict with zero DB mark.
- **No effect chains inside ending deeds:** a deed that ends one effect and calls `world.send` for
  another is refused `M0700` (`Sagas / opensAndEnds`). Orchestrate multi-step sagas in your
  workflow engine or flag for an operator via `stuck_after`. See
  [MULTI-STORE-AND-OUTBOX.md#limits](MULTI-STORE-AND-OUTBOX.md#limits) for all 0.2 effect gaps.

#### Three ways to cap uses

Choose between a group-locked exact count, a `world.snapshot` soft cap (if small overshoot is
product-approved), or `hooks::Pool::parts` + `#[check(used <= share)]` for hot counters (using
`FOR UPDATE SKIP LOCKED` on Postgres; 125 -> 650 -> 4,868 takes/s at 16 parts). Full code and
metrics live in [ONBOARDING.md §3](ONBOARDING.md#three-ways-to-cap-a-counter),
[DESIGNING-FOR-MITHAQ.md §4.7](DESIGNING-FOR-MITHAQ.md#47-one-hot-counter-becomes-a-pool-of-parts),
and [`crates/mithaq-cli/tests/sharded_pool/mod.rs`](../crates/mithaq-cli/tests/sharded_pool/mod.rs).
In the IR, a pool take emits `used += 1` with `groupOfTarget` on the pool's group; per-part key
locks differ by picked part and appear as unnamed locks in `spans.json`.

**Done when** the crate compiles with the new deed listed in `app!`.

---

### 4. Export and check

```sh
miq check my-app --all    # export, then check all deeds as one design, every refusal listed
```

Exports go to `target/miq/my-app` (`whole.miq`, `names.txt`, `spans.json`, plus `controls.miq` when
`--controls` is passed). A deed is `REFUSED` when a refusal is placed at it; the whole design is
refused when any deed is. See [ONBOARDING.md §5](ONBOARDING.md#the-miq-loop) for the full CLI
workflow (`--compact`, `--only-refused`, `--deed`, `--incremental`, `miq show`, `miq explain`,
`miq inspect`, `miq repro`, `--write-verdicts` / `--since`, `--json`).

- **Export errors:** `M0007` (write no path reaches) and `M0008` (no path commits) leave the
  broken deed out of the export while checking the rest of the catalog.
- **Footer notices (non-fatal unless gated):** `accepted anomalies:`, `unnamed locks (omitted from IR):`
  (details in `spans.json`), `whole-kind exclusive locks:`, and `warning: deed .. traced N paths (more than 128)`.
- **Reading a `--raw` lock refusal:**

  ```text
  REFUSED  whole
             LockingDiscipline / writerNotLocked (kind 4 (Coupon)) at deed 3 (cancel_booking), lock 0 of deed 4 (set_coupon_cap); closest strategy: none
  ```

  Fix the writer (`cancel_booking`) to honour `lock 0 of deed 4 (set_coupon_cap)` (shown under
  `pessimistic=[..]` in `miq inspect target/miq/my-app --deed set_coupon_cap`).

#### The close-out command

```sh
miq check my-app --all --controls --deny-anomalies Wallet,Coupon
```

Exits `0` only when `deeds: N ok, 0 refused`, no deed was omitted (`M0007`/`M0008`/`M0010`), and no
listed critical kind (money, caps, stock) is read via `world.snapshot`. Review every control that
passes to verify another protection already covers the same read.

---

### 5. Fix a refusal

A refusal is one of three things, from most to least likely:

1. **A shape problem:** the deed is written in a shape the exporter can't protect, and another
   shape works.
2. **A real race** in the original application, which nobody noticed.
3. **A gap:** Mithaq can't express something legitimate.

Find the refusal below and try the fixes in order, logging each try in your attempt log.
`miq explain <CODE>` prints the same fixes, with a timeline.

#### `Isolation / readNotLocked`, `readsFact` (`M0401`, `M0402`)

**A read the decision uses can change before the commit.** Try, in order:

1. **Read by key:** `world.get(Wallet::key(req.wallet))`, or
   `world.require(Wallet::key(req.wallet), Refuse::NoWallet)?`.
2. **Put the condition in `world.ensure(cond, Refuse::..)?`,** so it is validated at commit.
3. **Pin a selection with `==` to request values,** e.g.
   `Booking::filter(|b| b.room_id == req.room && b.day == req.day)`. The group lock is derived for you.
4. **If the key comes from another record,** read that record first, key the second read by its
   field, and declare `#[reference(to = Kind)]`.
5. **If only an aggregate is used** (`len`, `sum`, `max`, `is_empty`), use only the aggregate.
6. **If the write copies the key of a record read by that key** (`.coupon_id(Some(coupon.id))`),
   copy the request's value instead (`Some(req.coupon)`). It is the same key, and the deed then uses
   no value of an unheld record.

#### `Isolation / readsFact` inside `for line in req.lines`; `LockingDiscipline / keyReadsAFact`

**The deed reads or locks one record per item of a request list.** Try, in order:

1. **Push the condition into the write's filter:**
   `for line in req.lines { world.delete(Notice::filter(|n| n.id == line.notice && n.mark == line.mark)); }`.
2. **For an insert or upsert per item,** use `world.insert_each(req.lines, ..)` or
   `world.put_each(req.lines, ..)`.
3. **If the decision needs stored aggregates,** read once before the loop with one `==`-pinned
   filter, then loop only to write.

#### `Isolation / notByKey`

**The selection is pinned to no key or group.** Try, in order:

1. **Pin the filter with `==`** to request values or to fields of a record already read. Ranges
   don't pin a group.
2. **For a group named by a field value,** mark the field `#[group]` and lock
   `world.lock(K::group(v))`.
3. **For children owned by a parent record,** mark the parent field
   `#[owner] #[reference(to = Parent)]` and lock the parent (`world.hold` / `world.lock`).

#### `Isolation / inlineKind`, `readNotLocal` (`M0404`, `M0405`)

**A query nested inside a condition or a write reads another kind.** The note `= nested read:` says
which.

| where | fix |
|---|---|
| in a condition | hoist the read: bind `let x = world.get(..);` before the condition, then use `x` |
| per item of a list or selection | check the record by the item's key before the write (`for item in req.items { let k = world.require(K::key(item.id), ..)?; .. }`), or copy from it with `world.insert_each_joined` |
| a per-item lookup by anything but the key | lock the group first and read through it |

#### `Isolation / recordsArrive`, `recordsLeave`

**Records may appear in, or vanish from, the set you counted.** Try, in order:

1. **Pin and lock the group,** as for `notByKey`.
2. **For "none exists yet",** declare `#[unique]` / `#[unique(f1, f2)]` on the kind, and use
   `world.insert_or_skip(..)`.
3. **If the kind is never deleted,** make sure no deed deletes it.

#### `LockingDiscipline / writerNotLocked`, `peerWriterUnlocked` (`M0301`, `M0302`)

**Another deed writes into what this deed locked, without taking the lock.** Fix the writer, at the
refusal's place (`-->`). Try, in order:

1. **Read or lock the record before the write:** `world.get(K::key(..))`, `world.lock(K::key(..))`
   or `world.hold(K::key(..))`. A bare `world.update(K::key(..), ..)` holds no lock on a nullable or
   indirect key.
2. **Pin a bulk write's filter to the group,** or lock `world.lock(K::group(v))`.
3. **If the writer touches only fields the reader never uses,** read fewer fields in the reader.
4. **For an insert,** declare `ids = fresh | natural | store | counter(K::f)` on the kind.
5. **If the reader holds the lock only to check a one-record bound** (`used <= cap`), declare
   `#[check(used <= cap, refuses = Refuse::BelowUsed)]` on the kind and stop reading the field.

#### `DeclarationConformance / notNamed` at `reference n`

**The deed stores a key in a `#[reference]` field without finding the record it names.** Use one:

| situation | fix |
|---|---|
| the record must exist | read it: `world.require(Target::key(k), Refuse::NoTarget)?` |
| the store enforces a foreign key | mark the field `#[reference(to = Target, enforced)]`; the keeper checks or creates it at startup |
| a dangling reference is allowed | mark it `#[reference(to = Target, may_be_gone)]` |

#### `DeclarationConformance / …` (`M0500`)

**A deed doesn't keep one of the design's declarations.** The headline names it, e.g.
``declaration `written 3` (a field declared written)`` or
``declaration `reference 9` (a reference to another kind)``.

| declaration | fix |
|---|---|
| `written N` | write one of the declared values on every branch, or drop the declaration |
| `reference N` | write a key of the declared target there |
| `payloadField N` | answer one of the declared values |

`miq inspect target/miq/PKG --deed NAME` (or `miq inspect DIR --deed NAME`) shows the declarations in the design's order.

#### Other refusals

| refusal | in plain words | fix |
|---|---|---|
| `LockingDiscipline / referenceNotStable` | a followed reference field can be repointed, or its target deleted | declare `#[reference(to = Target)]`, and don't change that field in deeds that follow it |
| `LockingDiscipline / cycleInWaits` | two deeds can wait on each other, locking in opposite orders | read and lock kinds in one global order, parent before child |
| `WellFormedness / unguardedRead` (`M0101`) | a nullable field, or the `min`/`max` of a possibly empty selection, is used without a guard | **nullable:** `if let Some(id) = booking.coupon_id { .. }`, and read or lock the target inside. **`min`/`max`:** check `if !sel.is_empty()` first, or use `sel.first(K::f)` / `sel.last(K::f)`, which return `Option` |
| `WellFormedness / idsUndeclared`, `counterNotKept` | an inserted kind lacks `ids = ..`, or a `counter(K::f)` isn't raised | add `ids = fresh \| natural \| store \| counter(K::f)` on `#[kind]`; for `counter(K::f)`, raise `K::f` in the same deed as the insert |
| `InvariantPreservation / …` (`M0200`) | a write can break a declared bound | guard with `world.ensure(wallet.balance >= amount, Refuse::Insufficient)?`, declare `#[check(expr, refuses = E::V)]`, or use `hooks::Pool` for a hot capped counter |
| `Sagas / …` (`M0700`) | an effect in another store has no mark, ending or undo | declare it with `impl Effect` and send it with `world.send` ([MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md)). One lack needs another fix: `opensAndEnds` at an ending deed that sends another effect ([effect recipes](#effects-in-another-store-recipes)) |
| `Idempotence / …` | a retried call could decide differently | key the deed by a request id, and don't read fields excluded from the idempotence comparison |

#### Last resorts (record the reason in your attempt log)

- **A coarser lock, one rung at a time:**
  1. **One group:** `world.lock(Kind::group(v))`. A deed may hold one group exclusively and write
     into another group of the same kind, with no whole-kind lock.
     - Example: `world.lock(RunItem::group(req.new_run))` beside
       `world.delete(RunItem::filter(|r| r.run_id == req.prev_run))`; the delete is the writer's
       intent lock on the old group.
  2. **The whole kind, shared:** `world.lock_shared(Kind::all())`, for a kind written rarely. Every
     writer of `Kind` then takes the whole kind too.
  3. **The whole kind, exclusive:** `world.lock(Kind::all())`. Every writer of `Kind` takes a shared
     intent lock at commit.

  `miq check` names every deed holding a whole kind on its `whole-kind exclusive locks:` line.
- **Split the deed in two:** only if the original also commits in two transactions.
- **An explicit stale read:** `world.snapshot(query, "reason")`, only with the product owner's
  decision quoted.
- **Per-deed SSI (Postgres):** `#[deed(isolation = serializable)]`, which runs under Postgres
  `SERIALIZABLE` with retries when no key or group lock applies.

#### Key idioms

1. **Owner/region locking (`#[owner]` + `world.hold` / `world.lock`):** mark the child's parent FK
   `#[owner] #[reference(to = Holder, enforced)]` and read/write children only via `holder.owned::<Note>()`.
   The planner emits `regionDecl` and drops child row locks; Postgres acquires `pg_advisory_xact_lock`
   + row lock on `Holder` and scopes child writes by `WHERE id = .. AND holder = ..` (see `parent_lock_children.rs`).
2. **Named group locks (`#[group]` + `world.lock(K::group(v))`):** for records grouped without a
   parent table, or to lock a child group without locking the parent row.
3. **One-record bounds (`#[check(used <= cap, refuses = Refuse::BelowUsed)]`):** writers updating
   `cap` need no read lock—the store enforces the invariant at commit and returns `Err(Refuse::BelowUsed)`
   (see [DESIGNING-FOR-MITHAQ.md §4.2](DESIGNING-FOR-MITHAQ.md#42-a-bound-read-before-every-write-becomes-a-check)).

---

### 6. Before calling anything a gap: is the race real in the original?

Write the refusal as a timeline with two actors, using the **original** application's code:

```text
Refusal: Isolation / readNotLocked, deed book_room, precondition "room is free"

T1  A (book_room R, D)   SELECT count(*) FROM bookings WHERE room = R AND day = D   -> 0
T2  B (book_room R, D)   SELECT count(*) …                                          -> 0
T3  A                    INSERT booking; COMMIT
T4  B                    INSERT booking; COMMIT
Outcome: two bookings for one room and day.

What in the ORIGINAL prevents T2 or T4?   (lock / constraint / isolation level / nothing)
```

Pick exactly one verdict:

| verdict | what you found | what to do |
|---|---|---|
| **R1: real race** | nothing prevents it | not a gap. Fix the port with an idiom of step 5, and list it under "legacy races found" |
| **R2: prevented by mechanism M** | a `FOR UPDATE`, a unique index, an exclusion constraint, `SERIALIZABLE` | look M up in [Looks missing, is supported](#looks-missing-is-supported) and use its form. Only if M has no form is this a gap, and M goes in the report by name |
| **R3: real and accepted** | the product knowingly lives with it | use `world.snapshot(query, "owner's decision")`. Not a gap |

If you can't write the timeline, the refusal isn't understood yet: go back to step 4.

---

### 7. Run it, and compare with the original

Test single-request business logic in memory first (`Store::in_memory().with(Seed::new().put(..))`,
returning `Result<Result<Ans, Refuse>, Fault>`—see [ONBOARDING.md §1](ONBOARDING.md#1-your-first-deed-in-10-minutes)),
then verify on your deployment keeper:

#### On Postgres (`mithaq-pg`)

`School::connect(Pool::connect(&url)?).await?` validates `pg_catalog` at startup (`Fault::Schema`
on missing tables, invalid/mismatched `#[unique]`/`NULLS [NOT] DISTINCT`, missing/unvalidated enforced
FKs, or unmapped `NOT NULL` columns without default/identity/generated; `Fault::Isolation` on invalid
`serializable` mixes) and auto-records casts for non-text columns (`date`, `jsonb`, `numeric`, `inet`,
`citext`, enums—call `mithaq_pg::record_column_casts_pool(&dep, &pool)` in `School::for_test` tests).

- **Private test cluster:** `let pg = mithaq_pg::pg::Pg::start(root, port, durable);` + `pg.fresh_db("name", schema_sql)`
  (includes `mithaq_pg::pg::RUNTIME_TABLES`; connects at `pg.url("name")`; auto-stops on drop).
- **Compare strategies & force races:** `School::for_test(pool, Strategy::Planned | Unprotected)` +
  `miq repro CODE | PKG DEED` (`Conn::pause` holds request A between decision and commit while B runs; requires `mithaq-pg = { ..., features = ["test-hooks"] }` in `[dev-dependencies]`, compiled out of default production builds).

#### On SQLite (`mithaq-sqlite`)

`School::sqlite(path)` / `School::sqlite_in_memory()` creates missing tables, indexes, and FKs
(`PRAGMA foreign_keys = ON`) and commits each request inside one WAL `BEGIN IMMEDIATE` write lock
(no outbox, CAS, or schema evolutions). Verify concurrency with multi-thread races on one DB file
(`crates/mithaq-sqlite/tests/desk.rs` runs 16 threads). See [KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md).

#### Your own adapter

For a store deeds commit in (a keeper other than Postgres or SQLite), follow the seven-step
adapter guide in [KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md#proposing-a-new-adapter)
(`Offer` declaration, `#[store(keeper = ..)]`, optional `StoreView`, request runner meeting
[ASSUMPTIONS.md](ASSUMPTIONS.md), startup schema check, and race/control tests). Read `mithaq-sqlite`
first as the minimal template, and open an issue with your intended `Offer` before writing the
runner. For an outside store written via `world.send`, see
[MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md#writing-an-adapter-for-your-own-payment-gateway).

**Done when,** for every command, the same inputs on the same stored state give the same answer or
refusal as the original, and the original's invariants hold after a concurrent run.

---

## Looks missing, is supported

| you want | you might think | it's already there |
|---|---|---|
| `SELECT … FOR UPDATE` on a row you decide on | "I must write the lock" | nothing to write: derived from `world.require` / `world.get` |
| to hold a row you don't decide on | "no way to lock without reading" | `world.hold(User::key(req.user))` (exclusive, no read), or `world.lock(User::key(req.user))` / `world.lock_shared(..)` |
| "at most one open order per user" | "needs a table lock" | `#[unique]` / `#[unique(user_id)]` on the kind, plus `world.insert_or_skip(..)` |
| a case-insensitive unique lookup | "a unique index can't use an expression" | `#[opaque] pub fn fold_code(s: String) -> String` plus `#[unique(by = fold_code(code))]` |
| check, then insert, on a set | "phantoms can't be prevented" | pin `K::filter(\|r\| r.room_id == req.room && r.day == req.day)` with `==`; the group lock is derived |
| a hard-capped counter under heavy load | "the hot row will serialize everything" | `hooks::Pool::parts(..)` with `.take`, `.give_back`, `.set_total_cap` ([three ways to cap uses](#three-ways-to-cap-uses)) |
| a one-record bound (`used <= cap`) without reader locks | "must lock every updater" | `#[check(used <= cap, refuses = Refuse::BelowUsed)]` on the kind |
| `col = col + n` | "read-modify-write needs a lock" | `world.update(rec, \|r\| r.balance += req.amount)` |
| upsert; insert if absent | "two statements and a race" | `world.put(..)`, `world.insert_or_skip(..)`, `world.insert_or_same(..)` |
| delete or update many rows by a condition | "no bulk writes" | `world.delete(K::filter(..))`, `world.update(K::filter(..), ..)`, `world.delete(sel)`, `world.update(sel, ..)`, `world.insert_each(sel, ..)` |
| pop, update or delete the top N ordered rows | "no `ORDER BY .. LIMIT`" | `K::filter(..).order_by(K::rank).first()` / `.limit(n)` with `world.require`, `world.update`, `world.delete` |
| lock a parent to protect all its children | "needs a custom lock manager" | `#[owner] #[reference(to = Parent, enforced)]` on the child, plus `world.hold(Parent::key(id)).owned::<Child>()` |
| replace a group's items from a request list | "must diff by hand" | `group.replace_with(req.items, \|x\| K::new()..)` |
| delete listed records only where a field still matches | "a read and an `if` per item" | `for line in req.lines { world.delete(Notice::filter(\|n\| n.id == line.notice && n.mark == line.mark)); }` |
| copy a value as read, accepting later edits to its source | "the read must be locked" | `world.snapshot(Plan::key(req.plan), "reason")` |
| timestamps | "must store a raw `i64`" | `mithaq::Instant` (`Stored`, `Ordered`, `Request`, `Answer`) |
| call a payment provider or object store | "can't be transactional" | `impl Effect` + `world.send` (a mark, its endings, an undo), delivered by the relay ([recipes](#effects-in-another-store-recipes)) |
| a consistent read-only report | "needs `SERIALIZABLE`" | a deed that writes nothing reads one snapshot |
| arbitrary pure logic (hashing, dates, text) | "the tracer can't follow it" | `#[opaque]` functions |
| typed state transitions | "re-checked in every command" | `hooks::state_machine` on the kind |
| a command that needs full `SERIALIZABLE` | "no SSI escape hatch" | `#[deed(isolation = serializable)]` on the command and every writer of the kinds it reads |
| nullable columns | "three-valued logic isn't modelled" | `Option<T>` fields, matched with `if let Some(v) = r.opt` |
| a composite natural primary key, inserted in a `for` loop | "keys must be one synthetic column" | several `#[key]` fields (`K::key(a, b)`), plus `for item in req.items { world.insert(..); }`; each item's key is locked per item |
| a rare bulk admin update over a kind other deeds lock by key or group | "it must lock every key or group it touches" | `let rows = world.lock(K::all()).filter(..); rows.for_each(\|r\| world.update(r, ..));`. Finer holders take the whole kind's shared intent lock first, so hot traffic stays concurrent while the bulk deed runs alone |
| a version, price or template looked up per item of a request list | "one lock per item" | make the kind insert-only: a new version is a new record, and nothing updates or deletes an old one. `world.require(SpecVersion::key(item.spec, item.ver), ..)?` per item then holds no lock ([ONBOARDING.md §3](ONBOARDING.md#designing-for-no-lock-at-all-monotonicity)) |
| write into one group while deciding on another group of the same kind | "needs the whole kind" | hold `world.lock(K::group(new))` exclusively beside `world.delete(K::filter(\|r\| r.g == old))`; the delete takes the writer's intent lock on the old group |

---

## Known gaps (0.2 alpha)

These shapes have no construct today. Meeting one is a finding, not a failure of the port.
[ROADMAP-0.3.md](ROADMAP-0.3.md) says why each exists, and which change in 0.3 removes it.

| shape | why it doesn't fit | what to do now | layer |
|---|---|---|---|
| a lock over a **range** ("all bookings overlapping 10:00–12:00") | a group is equality on field values; there is no range group | a coarser group, e.g. `(room, day)` ([ladder](#while-a-gap-is-open-the-five-rung-ladder), rung 1) | `ir-grammar` |
| a **group-level total bound** (`groupFolds`) declared from Rust | the IR and checker have `groupFolds`, but the Rust macro doesn't emit them yet; `#[check]` emits only one-record bounds | the ladder | `exporter` |
| a decision that walks a **tree or graph** of unknown depth | values and predicates are finite trees | the ladder | `ir-grammar` |
| a numeric precondition with **products** of stored fields, or more than 30 terms | outside the linear fragment the checker decides | the ladder | `checker` |
| an arbitrary query relying on `SERIALIZABLE` **predicate locking** alone | no checker strategy models general predicate locks | `#[deed(isolation = serializable)]` | `kernel-model` |
| a **second hop** inside `world.insert_each_joined` (a record named by a field of the joined record) | joins bind records, not rows of a kept read, so the second kind gets no per-row lock; the deed keeps only the commit-time re-check | pass the value in the request, where the re-check isn't enough | `checker` |
| a **loop of deletes** over a locked group (`g.all().for_each(\|r\| world.delete(r))`) | each delete is its own write, and the group's lock is credited only to the one-call delete; the loop is refused `M0301`, and `miq check` says so under the refusal | `world.delete(g.all())` | `checker` |
| the fresh-id credit for `insert_or_skip` or `insert_or_same` | the credit that skips another deed's key lock applies only to a plain `world.insert`; the conditional forms take the key lock | accept the key lock | `checker` |
| a **running total stored after a loop** (`acc += line.size`, then `.total(acc)` or `.set(acc)`) | the total isn't exported as a fold: the design holds one write per item, so the verdict is about a different write | insert zero and add the total as a delta (`r.total += acc`), or fold a selection (`sel.sum(K::f)`) | `exporter` |
| a **total of stored values read per item**, added as a delta (`acc += sv.target`, then `s.total += acc`) | the lookup is nested in a write, once per record written: `M0404` | the ladder | `checker` |
| a **chain of effects**: an ending deed that sends the next effect (a refund after a failed reservation) | a deed either opens one effect or ends one, never both: `M0700`, `Sagas / opensAndEnds`; the other effect gaps are [listed under limits](MULTI-STORE-AND-OUTBOX.md#limits) | one effect per deed, chained by your workflow ([effect recipes](#effects-in-another-store-recipes)) | `checker` |
| the **key of a record read by that key, copied into a write** (`.coupon_id(Some(coupon.id))`) beside a deed that writes the kind | the planner holds nothing for a key that can't change, and the checker has no rule for a write using a value of an unheld record: `M0402` | copy the request's value: `Some(req.coupon)` | `checker` |
| a **shared whole-kind lock that stays shared beside writers** (`world.lock_shared(K::all())`) | where the catalog has a writer of `K`, the design claims the whole kind exclusively, for the holder and for each writer | accept the exclusive claim | `checker` |

---

## While a gap is open: the five-rung ladder

A gap doesn't pause the port. Walk the ladder in order, stop at the first rung that keeps the
product's invariants honest, and mark the code `// TODO(gap-<slug>): …`.

| rung | fallback | trust and cost | example |
|---|---|---|---|
| **1. A sound coarser lock** | replace the refused narrow lock with the next coarser one the checker proves | fully proved, no new assumption; one path serializes more | a lock on `(room, start..end)` is refused, so lock `(room, day)` |
| **2. A store-enforced predicate, or SSI** | a constraint the store enforces itself, or `#[deed(isolation = serializable)]` on Postgres | listed in the design's assumptions; add a two-connection race test on the keeper showing it fires | Postgres's `EXCLUDE USING gist` keeps bookings from overlapping |
| **3. An explicit `world.snapshot`** | accept a bounded stale read, signed off by the owner. **Not** for money, caps or unique bookings | audited by `miq check --deny-anomalies` | a dashboard counter that may lag briefly |
| **4. A supported shape** | rewrite the one handler into a pattern already proved, with the owner's approval | fully proved | a stored counter record instead of counting a range |
| **5. Quarantine, declared** | leave only the blocked handler on the old code path, and declare every kind and field it writes as another actor | the ported deeds stay sound while the old handler runs beside them | `legacy_bulk_import` stays unported; its writes to `Enrollment.status` are declared |

**Rung 5 without the declaration is unsound:**
- T1: the unported handler updates `Booking.status` without taking any lock of the design.
- T2: the ported deed `confirm` passes only because the checker was never told about that write.
- T3: in production both run together, and the invariant breaks.

**While a gap is open:**
- every read, write and unported writer stays in the design;
- a safety invariant (money, caps, double booking) is relaxed only with the owner's sign-off;
- the other handlers keep moving.

---

## The gap report

**A gap is not a soundness issue.** A safe deed Mithaq refuses is a gap: report it publicly here. An unsafe
deed Mithaq passes (two requests that together break what each deed checks, on a design `miq check`
passed) is a soundness issue: report it privately via **GitHub Private Vulnerability Reporting**
([`SECURITY.md`](../SECURITY.md)), never in a public issue, before any feature request.
[ROADMAP-0.3.md, Pillar 6](ROADMAP-0.3.md#pillar-6-the-running-system-matches-the-proof-the-history-harness)
describes the harness that will find and classify those.

**File one only when all of these hold:**
- every applicable fix of step 5 was tried and logged;
- step 6's verdict is R2, with the mechanism named;
- the mechanism isn't in [Looks missing, is supported](#looks-missing-is-supported), or it is and its
  listed form still refuses on a minimal design;
- the reproduction compiles and passes `miq scrub`.

**One directory per gap, `gap-<slug>/`:**

| file | contents |
|---|---|
| `REPORT.md` | front matter, then seven short sections (below) |
| `repro.rs` | one self-contained file: `use mithaq::prelude::*;`, at most 3 kinds and 2 deeds, 30 to 60 lines, only identifiers from `docs/neutral-vocabulary.txt`, and no string copied from the source project |
| `repro.miq` | its export, so a maintainer can run the checker without building anything |
| `expected.json` | the unedited output of `mithaq-check batch --all < repro.miq` (or `expected.stderr` for a compile error) |

**`REPORT.md`'s front matter:** `gap_id`, `title`, `layer`, `severity`, the Mithaq version, the
exact `(rule, lack)` pairs, `race_verdict: R2`, `source_mechanism`, and the workaround with its
cost.

**Its seven sections:**
1. what the application needs, with one concrete instance;
2. the race in the original, as a timeline;
3. the minimal reproduction;
4. the exact output;
5. the attempt log;
6. which layer, and why;
7. the feature case you propose: one passing deed, one negative case, one race test on the keeper.

```sh
miq scrub gap-range-lock-overlap/
```

**What the scrub refuses:**
- an identifier whose words aren't in the neutral vocabulary (`miq scrub --words` prints the allowed
  words);
- any token from a local `.mithaq-private-words` file. Generate it once from the source project's
  table, column and type names, and never commit it;
- a URL, an e-mail address, an absolute path, or non-ASCII text.

---

## How a maintainer closes a report

1. **Triage.** Run the scrub and the reproduction. If the output differs from `expected.*`, or the
   verdict isn't R2 with a named mechanism, the report goes back.
2. **Choose the layer, cheapest first.** Stop at the first yes:
   1. a form exists and the porter missed it: a docs fix, adding the row above;
   2. the exporter doesn't recognize a shape the checker accepts;
   3. the authoring crate lacks a form for something the IR has;
   4. the store enforces it natively: one named assumption and one race test on that keeper;
   5. the design is sound but refused: a checker credit, with its proof;
   6. only then the grammar or the kernel model.
3. **Write the case first, failing:** the reproduction as a passing deed with its exact expectation,
   one break with a single change and its exact refusal, and a race test if a store assumption is
   involved.
4. **Implement and prove.** A checker or kernel change passes the checker's own gate, with its soundness
   proof.
5. **Close the loop.** The table above gains a row, so the next porter finds the form unaided.

### Triage labels (keeping 0.2 focused while feeding 0.3)

Report **security vulnerabilities and P0 soundness bypasses** privately through **GitHub Private Vulnerability Reporting** ([`SECURITY.md`](../SECURITY.md)), never in a public issue; maintainers triage confirmed soundness reports as `P0: soundness` and fix them at once with regression and control tests.

Non-security gaps, false refusals, usability bugs, and feature requests go through a public issue via
[`.github/ISSUE_TEMPLATE/gap-report.yml`](../.github/ISSUE_TEMPLATE/gap-report.yml) and receive one of
three public triage labels:

| label | meaning | action |
|---|---|---|
| `P1: blocked` | a legitimate command has no acceptable workaround on the five-rung ladder | fix in the next 0.2 patch |
| `P2: 0.3-pillar` | a safe deed works with a known 0.2 workaround (a coarser lock or an idiom), and belongs to a [0.3 pillar](ROADMAP-0.3.md#3-the-03-plan): auto-coarsening, canonical lowering, path scaling | add no one-off rule; link the workaround and count how often it comes up, to set 0.3's priorities |
| `P3: dx-docs` | an unclear diagnostic, an idiom missing from [ONBOARDING.md](ONBOARDING.md), or a small API nit | batch periodically |
