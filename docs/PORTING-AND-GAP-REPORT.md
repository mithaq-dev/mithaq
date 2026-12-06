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
- drop this block into the adopting repo's `AGENTS.md` (or `CLAUDE.md`);
- generate a gitignored `.mithaq-private-words` file from your schema's names, once.

```markdown
## Mithaq
- Before writing or porting deeds, read Mithaq's `docs/ONBOARDING.md` (especially §7 "Write this, not that").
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
to 6 is the same for every keeper; only the crate you add, the export line and the tests of step 7
differ.

| keeper | add the crate | the store is declared | the export line uses | opened with | use it for |
|---|---|---|---|---|---|
| **Postgres** | `mithaq-pg` | `#[store(keeper = postgres)]` (the default) | `use mithaq_pg::PostgresStore as _;` and `School::deployment()` | `School::connect(pool)` | concurrent production workloads |
| **SQLite** | `mithaq-sqlite` | `#[store(keeper = sqlite)]` | `use mithaq_sqlite::SqliteStore as _;` and `School::deployment_sqlite()` | `School::sqlite("school.db")`, `School::sqlite_in_memory()` | embedded and single-node applications |
| **in memory** | `mithaq-runtime` | any store | — (tests only; check against the keeper you deploy on) | `School::in_memory()` | unit tests in microseconds |
| **your own adapter** | your crate | `#[store(keeper = my_store)]` | your extension trait's deployment | your constructor | any other store (object storage, a key-value store, …): see [Your own adapter](#your-own-adapter) |

The checker judges the same deeds against **each keeper's own offer**: the locks, validations and
constraints it declares.

- A deed can pass on one keeper and be refused on a weaker one.
- [ONBOARDING.md](ONBOARDING.md#10-keepers-offers-and-a-new-store-adapter) compares the keepers
  that ship.

```toml
# Cargo.toml of the port. <mithaq> is the path from this file's directory to the Mithaq checkout
# (or to your vendored copy of it): `../mithaq` for a crate beside a checkout named `mithaq`. A crate
# inside the checkout must also be listed in the checkout's `[workspace] members`, or Cargo stops with
# "current package believes it's in a workspace when it's not".
[dependencies]
mithaq = { path = "<mithaq>/crates/mithaq" }                  # authoring: #[store], #[kind], #[deed], World
mithaq-runtime = { path = "<mithaq>/crates/mithaq-runtime" }  # in-memory runner: Store::in_memory, Seed
mithaq-cli = { path = "<mithaq>/crates/mithaq-cli" }          # export_main
# your keeper, one of:
mithaq-pg = { path = "<mithaq>/crates/mithaq-pg" }            # Postgres: Store::connect, Pool, PgApp
# mithaq-sqlite = { path = "<mithaq>/crates/mithaq-sqlite" }  # SQLite: Store::sqlite, SqliteApp

[dev-dependencies]                     # tokio: for every async test (in memory too); tokio-postgres: Postgres only, step 7
tokio = { version = "1", features = ["full"] }
tokio-postgres = "0.7"

[[bin]]
name = "my-app-export"                 # always `<package>-export`: `miq check` and `miq export` run it
path = "src/bin/export.rs"

# Optimize the dependencies of a debug build (your own crate stays unoptimized, so it still
# compiles fast). `miq check` runs the export binary in a debug build: this makes the export about
# 3 times faster, with the same output. In a workspace, put it in the workspace's root `Cargo.toml`
# (profiles are read only there).
[profile.dev.package."*"]
opt-level = 2
```

These lines work for a crate on its own and for a member of a Cargo workspace.
- A workspace member is also added to the workspace's `members`.
- Where the workspace lists crates under `[workspace.dependencies]`, `mithaq = { workspace = true }`
  is the shorter form of the same line.

```rust
// src/bin/export.rs, for Postgres
use mithaq_pg::PostgresStore as _;

fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&my_app::School::catalog(), &my_app::School::deployment())
}
```

```rust
// src/bin/export.rs, for SQLite
use mithaq_sqlite::SqliteStore as _;

fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&my_app::School::catalog(), &my_app::School::deployment_sqlite())
}
```

```rust
// src/lib.rs
use mithaq::prelude::*;

/// The application's store, and the keeper that keeps it.
#[store(keeper = postgres)]            // or `sqlite`, or your adapter's name
pub struct School;
```

The examples in this guide use Postgres where a keeper must be named; the deeds themselves are the
same on every keeper.

`#[store(..)]` and `app! { pub School { kinds: [..], deeds: [..] } }` (step 3) derive two things
from the `#[kind]` definitions:

- `School::catalog()`;
- the keeper's deployment (`School::deployment()` on Postgres, `School::deployment_sqlite()` on
  SQLite).

There is no separate list of tables, unique keys or foreign keys to keep in sync.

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

A deed is a plain Rust function that takes `(world: &World<Store>, req: Req)` and returns
`Result<Ans, Refuse>`:

```rust
#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoStudent,
    NoCourse,
    Full,
}

#[derive(Request)]
pub struct Enroll {
    pub student: StudentId,
    pub course: CourseId,
    pub id: EnrollmentId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Enrolled {
    pub enrolled: bool,
}

#[deed]
pub fn enroll(world: &World<School>, req: Enroll) -> Result<Enrolled, Refuse> {
    let student = world.require(Student::key(req.student), Refuse::NoStudent)?;
    let course = world.require(Course::key(req.course), Refuse::NoCourse)?;
    let mine = world.get(Enrollment::filter(|e| e.student_id == req.student && e.course_id == req.course));
    if course.enrolled < course.capacity && mine.is_empty() {
        world.insert(
            Enrollment::new()
                .id(req.id)
                .student_id(student.id)
                .course_id(course.id),
        );
        world.update(course, |c| c.enrolled += 1);
        Ok(rec!(Enrolled { enrolled: true }))
    } else {
        Ok(rec!(Enrolled { enrolled: false }))
    }
}

app! {
    pub School {
        kinds: [Student, Course, Enrollment],
        deeds: [enroll],
    }
}
```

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

A deed is traced once per path, and every `if let Some(r) = world.get(..) { .. } else { .. }` splits
each path in two.
- N of them in a row give 2^N paths, and the export's time and memory grow with them. Four upserts
  beside a few other branches take minutes and gigabytes.
- The export warns when a deed is traced into more than 128 paths.

Write an upsert as one path:

```rust
// before: 2 paths per upsert, 2^N for N of them
if let Some(t) = world.get(Total::key(req.day)) {
    world.update(t, |t| t.count += 1);
} else {
    world.insert(Total::new().day(req.day).count(1));
}

// after: 1 path
world.insert_or_skip(Total::new().day(req.day).count(0));
world.update(Total::key(req.day), |t| t.count += 1);
```

Where an operator picks a value, don't branch: write `total.max(0)`, not
`if total < 0 { 0 } else { total }`.

#### The 4 handles and 5 verbs

**The handles.**

- **A `Query<K, _>`** describes records and reads nothing: `K::key(k)`, `K::by_<unique>(v)`,
  `K::group(v)`, `K::filter(|r| ..)`, `K::all()`. Before it runs, a query takes `.order_by(K::f)`,
  `.desc()`, `.limit(n)` and `.first()`.
- **A `Rec<K>`** is one record read, with its fields as plain members (`room.price`).
- **The other four** hold several records:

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

`world.hold(K::key(k))` gives a **`Held<K>`**: the key held exclusively without reading the record.
Its only use is `held.owned::<Child>()`.

**Three things trip people up:**

| trap | rule | example |
|---|---|---|
| `.first` | no argument on a `Query` and an `OwnedSel`; a field on a `Sel` and a `Group` | `K::filter(..).order_by(K::rank).first()` is a query for one record; `sel.first(K::rank)` picks from records already read |
| `.all` | on a `Sel` or `OwnedSel` it is a **test**; on a `Group` or `Whole` it gives **every record**, and the test is `.all_match` | `sel.all(\|r\| r.paid)` vs `group.all_match(\|r\| r.paid)` |
| looping | a selection is written as a whole: `for r in sel` does not compile | `world.update(sel, \|r\| ..)`, `world.delete(sel)`, `world.insert_each(sel, \|r\| ..)` |

On an `OwnedSel` of an `#[owner]` kind, `.for_each(|r| world.delete(r))` and the bulk
`world.delete(..)` / `world.update(..)` work directly: the selection carries its owner (its `Pinned`
provenance). Even so, prefer the one-call forms (see [Known gaps](#known-gaps-02-alpha)).

This is the same table as in [ONBOARDING.md](ONBOARDING.md#the-handles).

**The 5 verbs on `&World<Store>`:**

| verb | call | what it does |
|---|---|---|
| **Read** | `world.get(query)` | runs a `Query`: `Option<Rec<K>>` for `One`, `Sel<K>` for `Many` / `Grouped` / `All` |
| **Check** | `world.require(query_one, err)?` | fetches one record, or refuses with `err` |
| | `world.ensure(cond, err)?` | refuses with `err` unless `cond` holds |
| **Lock** | `world.lock(target)` | an **exclusive** lock. `K::key(k)` → `Option<Rec<K>>`; `K::group(v)` → `Group<K>`; `K::all()` → `Whole<K>` |
| | `world.lock_shared(target)` | a **shared** lock, with the same targets and results |
| | `world.hold(K::key(k))` | holds an owner key exclusively without reading it (`Held<K>`), so `held.owned::<Child>()` can read and write its children |
| **Write** | `world.insert(rec)` | inserts one record. Also `insert_or_skip`, `insert_or_same`, and `put` (an upsert) |
| | `world.insert_each(src, \|x\| rec)` | one insert per item of a `List<T>` or `Sel<K>`; `put_each` upserts per item |
| | `world.insert_each_joined(src, \|x\| J::key(x.f), \|x, j\| rec)` | the same, each record also built from the record of `J` the item names by key (a join); see [below](#request-lists-for-line-in-reqlines-groupreplace_with-and-top-n-writes) |
| | `world.update(target, \|r\| ..)` | updates a `Rec<K>`, `Sel<K>`, `K::key(k)`, `K::filter(..)` or `.order_by(..).limit(n)` |
| | `world.delete(target)` | deletes the same kinds of target |
| **Snapshot** | `world.snapshot(query, "reason")` | reads **without locking or validating**: a declared, accepted stale read, audited by `miq check --deny-anomalies` |

Each `require` and `ensure` adds a named precondition at the call's line.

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

**1. Every read sees the state from before the deed's writes.**

- `world.get`, `world.require` and a deed's selections read the stored state as it was when the
  deed started.
- The deed's own inserts, updates and deletes are applied together at the commit, and no later
  read of the same deed sees them.
- The in-memory runner and every keeper behave the same.

So keep a running total of what the deed writes in a local value, and don't read back records it
just inserted:

```rust
let mut added: Val<i64> = lit(0);
for line in req.lines {
    world.insert(Entry::new().id(line.id).bin(req.bin).size(line.size));
    added += line.size;
}
// `world.get(Entry::group(req.bin)).sum(Entry::size)` here would not count the new entries
world.update(Bin::key(req.bin), |b| b.used += added);
```

**Use such a total as a delta** (`+=` / `-=` in `world.update`), as above.
- **Don't store it as a value** after the loop (`world.insert(Receipt::new()..total(added))` or
  `.set(added)`). It isn't exported as a fold yet: the design repeats the write once per item, with
  that item's term, while the code writes the sum once. See [Known gaps](#known-gaps-02-alpha).
- **Instead insert zero, then add the delta:** `world.insert(Receipt::new().bin(req.bin).total(0));`
  then `world.update(Receipt::key(req.bin), |r| r.total += added);`.

**2. An optional value is one `Val<Option<T>>`, not a Rust `Option<Val<T>>`.**

| you need | write |
|---|---|
| one optional value out of two branches | `v.some()` (or `Val::some(v)`) in one branch and a bare `None` in the other: `if let Some(n) = memo.note { n.some() } else { None }` |
| a typed empty value | `None`, or `Val::<Option<T>>::none()`. A bare `Val::none()` can't infer its type |
| a `Val<T>` with a default, without branching | `opt.unwrap_or(d)` or `opt.unwrap_or_else(\|\| d)`. The closure runs either way, so it must not write |
| a condition for `world.ensure` | `opt.is_some()` / `opt.is_none()` |

**3. Prefer the one-call form of a loop.**

| instead of | write | because |
|---|---|---|
| `sel.for_each(\|r\| world.delete(r))` | `world.delete(sel)` | one write, a scan the group's lock covers. The loop is one delete per record, and the checker doesn't credit the group's lock to it (`M0301`, see [Known gaps](#known-gaps-02-alpha)) |
| a loop that copies a field of each item's record into an insert | `world.insert_each_joined(items, \|it\| Part::key(it.part), \|it, p\| Line::new()..cents(p.cents))` | it reads better |

The loop
`for item in req.items { let p = world.require(Part::key(item.part), ..)?; world.insert(..p.cents..); }`
is checked the same way, with a one-field key or a composite one (`PartVersion::key(item.part, item.ver)`).
It refuses a missing record instead of faulting.

#### Pure helpers (`#[opaque]`), accepted stale copies (`world.snapshot`), and SSI (`#[deed(isolation = serializable)]`)

**`#[opaque]`: pure Rust the tracer does not look inside** (pricing rules, hashing, case-folding,
parsing). Port a helper of the original application this way instead of rewriting it as deed code.

```rust
#[opaque] pub fn cents(price: i64) -> i64 { price * 100 }
```

- **What the tracer records:** the call by name with its arguments, `cents(venue.price)`. It never
  enters the body, so changing the body does not change the design.
- **At run time,** the runtime calls the function on the values the request actually has.
- **Every argument counts as read.** The checker protects `venue.price` exactly as if the deed
  used it directly: whatever the function computes, its inputs are protected.
- **A tuple-returning helper** such as `#[opaque] pub fn split(total: i64) -> (i64, i64)` gives
  `(Val<i64>, Val<i64>)`, and in concrete runs it is evaluated once.
- **With `#[unique(by = fold_code(code))]`,** selections pinned by
  `fold_code(c.code) == fold_code(req.code)` are locked by the folded value.
- **What it costs:** the checker cannot reason about the result. A credit that rests on the
  arithmetic itself (a bound such as `used <= share`, a running total) needs the plain expression
  in the deed. Through an opaque call that credit is lost, which usually means a stronger lock,
  not a refusal.

**It must be pure:** the same arguments give the same result, at any time, in any process. No
clock, randomness, environment or configuration, global or static state, file, database or network
access. The reason is concrete: the store cannot run Rust, so a commit-time re-check of a
condition with an opaque call compares the call's **inputs**, not its result, and trusts that equal
inputs give an equal result.

1. `fee(amount)` reads a fee rate from a configuration file. A deed decides `amount + fee(amount)
   <= balance` with the rate at 2 %.
2. An operator changes the file to 5 %.
3. At commit, the re-check finds `amount` and `balance` unchanged and lets the decision stand,
   although `fee(amount)` would now give a different answer. The decision rests on a value the
   function no longer gives, and nothing reports it.

The fix is to make the varying value an argument the trace sees: `fee(amount, req.rate)`, or a
rate read from a record (`world.require(Rate::key(..))`), which the checker then protects. The
same goes for time: pass `req.at`, never read the clock inside.

**Changing the body later:** free while the result is only used to decide or is computed fresh.
When a result is **stored** (written into a field, or behind `#[unique(by = f(..))]`), records
written by the old body keep the old result. Recompute them in a migration when you deploy the new
body: otherwise, for example, a new `fold_code` that also strips spaces makes `"AB 1"` and a stored
`"ab 1"` fold differently, and a duplicate slips past the unique index.

**`world.snapshot(query, "reason")`: an accepted stale read.** Use it when the product deliberately
accepts one of two things:
- a stale value copied into a written field, e.g. an order keeping the plan price it saw;
- a soft cap compared over a selection, e.g.
  `world.snapshot(Payment::filter(..), "soft cap").len() < coupon.max_uses`.

```rust
let plan = world
    .snapshot(Plan::key(req.plan), "an order keeps the terms it saw")
    .ok_or(Refuse::NoPlan)?;
world.insert(Order::new().id(req.order).amount(plan.price).title(plan.title));
```

- **What it changes:** the deed takes no lock and sends no commit validation for the snapshot's kind
  (`Plan`, `Payment`).
- **What stays checked:** every other read and lock of the deed, including `coupon.max_uses` in the
  soft-cap comparison.
- **Auditing:** `miq check` lists every accepted anomaly. `--deny-anomalies Wallet,Coupon` fails if
  any listed kind is read stale.

**`#[deed(isolation = serializable)]`: per-deed SSI (Postgres).** The deed runs under Postgres
`SERIALIZABLE`, retrying on `40001`. (SQLite runs every request alone under `BEGIN IMMEDIATE`, so it
needs no such escape hatch.) Use it when no key or group lock can protect the command's shape (rungs 4–5).
- **Every writer must opt in too.** Postgres SSI only tracks conflicts between `SERIALIZABLE`
  transactions, so every writer of every kind a `serializable` deed reads must also be marked
  `#[deed(isolation = serializable)]`.
- **Otherwise the export refuses** with `unsafe isolation mix in catalog`.

**Escape hatches in `mithaq::hooks`:**

| hook | for |
|---|---|
| `hooks::Pool::parts` (`take`, `give_back`, `set_total_cap`) | a heavily contended counter with a hard cap; see [below](#three-ways-to-cap-uses) |
| `hooks::Effect` with `world.send` | a write in another store (a charge, a file), recorded with the commit and sent by the relay; see [the recipes below](#effects-in-another-store-recipes) (`hooks::OutboxEntry` is deprecated) |
| `hooks::message` | messages to other systems, sent with the commit |
| `hooks::state_machine` | typed state machines |

#### Effects in another store: recipes

The original handler often calls another store in the middle of its transaction, or right after
it: it charges a card, puts a file, deletes an object. Neither survives a crash or a timeout:

1. **T1:** the handler inserts the booking and commits.
2. **T2:** it calls the payment gateway; the gateway charges the card; the process dies before it
   records the charge.
3. **T3:** the booking stands with no record of its payment, and nothing will retry or undo it.

In Mithaq that call becomes an **effect**: a write in another store, recorded in the same commit
as the decision, and sent after it by the **relay**. A request that rolls back leaves nothing to
send. [ONBOARDING.md §11](ONBOARDING.md#11-effects-in-another-store) explains the model and why
it is safe; this section is the how-to, one recipe per case.

**Terms used below** (each also in [GLOSSARY.md](GLOSSARY.md)):

| Term | What it is | Example |
|---|---|---|
| **outside store** | a store a deed never commits in, declared on a type with what it promises | `#[store(keeper = gateway, once_per_key, readable)] pub struct Payments;` |
| **step** | the write an effect sends, of a kind kept in the outside store | `Charge::insert(..)` |
| **mark** | a record here, written with the decision, that says the effect is in flight | a `Payment` whose `settled_at` is empty |
| **plan** | the effect's declaration: its answer to silence, then the deeds that end it | `e.keep_asking(30 s).done_by(confirm_payment)` |
| **silence** | the store gave no answer (a timeout, a lost response): the step may or may not be made | a charge whose response was lost |
| **ending deed** | an ordinary deed that closes the effect: completes it, undoes it, or flags it | `confirm_payment`, `cancel_unpaid_booking` |
| **adapter** | your code that talks to the store (`impl OutsideStore`), given at startup | a gateway client wrapped in `impl OutsideStore` |
| **relay** | the loop that sends owed steps and runs ending deeds (`mithaq_pg::relay`, Postgres only) | `app.relay().spawn()` |

Every Rust snippet below is quoted from a file that compiles and runs in `cargo test --workspace`;
each recipe names it. Snippets marked `ignore` show code that is yours (an HTTP handler, a
provider's client), and say so on their first line.

##### Which recipe

| You are porting | Recipe | Plan or form |
|---|---|---|
| a charge under an idempotency key | [1](#recipe-1-charge-a-payment-for-a-booking) | `keep_asking(lease)`, `done_by`, `undone_on_rejection_by` |
| a payment link or hold that expires | [2](#recipe-2-a-payment-that-must-not-land-after-a-deadline) | `give_up_after(d)` |
| a create that a cancel by the same key can beat | [3](#recipe-3-a-cancel-that-wins-over-a-late-create) | `cancel_first()` |
| a user's avatar: upload, replace, remove | [4](#recipe-4-a-users-avatar-upload-replace-remove) | staging, `world.snapshot`, `File::put`, `retouch` |
| a decision here that also replaces a file there | [5](#recipe-5-an-invoice-approval-and-its-stamped-pdf) | `world.snapshot` + a replace at the version read |
| deleting files after their records go | [6](#recipe-6-deleting-files-when-their-records-go) | `nothing_to_undo()`, `done_within` |
| a provider's callback (webhook) | [7](#recipe-7-webhooks) | an ending deed run by your handler |
| several steps, each undone if a later one fails | [8](#recipe-8-sagas-of-several-steps) | not supported as a chain; see the recipe |
| a constraint on a record kept in the other store | [9](#recipe-9-checks-on-a-kind-kept-in-another-store) | `#[check]` on the outside kind, `world.ensure` |
| timeouts, retries, deadlines | [10](#recipe-10-timeouts-and-deadlines) | `Relay::holding`, `OutsideStore::answers_within` |
| a provider Mithaq has no adapter for | [11](#recipe-11-writing-an-adapter-for-your-own-service) | `impl OutsideStore` |

##### Recipe 1: charge a payment for a booking

**Use it when** the provider takes an idempotency key: a second request with the same key does
nothing new. Most payment gateways do.

Source: `tests/features/src/pay_for_booking_send.rs` (the design), run on Postgres by
`tests/features/tests/pay_for_booking_relay.rs`.

1. **Declare the gateway and the kind kept there.** The key of `Charge` is the idempotency key you
   send the gateway.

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

2. **Keep the in-flight record (the mark).** The original's `payments` row with a nullable
   `settled_at` is one: the effect is open while `settled_at` and `flagged_at` are empty.

3. **Declare the effect once.**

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

   - `keep_asking(30 s)`: after silence, send again 30 s later, under the same key; never undo on
     silence. It compiles only for a store declared `once_per_key`.
   - `done_by(confirm_payment)`: run when the gateway answers "charged".
   - `undone_on_rejection_by(cancel_unpaid_booking)`: run when the gateway definitely declines.
   - `stuck_after(1 day, flag_stuck)`: run if the effect is still open after a day, for a person.

4. **Replace the call with `world.send`.** The step and the mark commit with the booking, or not
   at all.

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

5. **Write the ending deeds** as ordinary deeds, each refusing once the payment is no longer open
   (an ending can be requested twice: by the relay and by a webhook). Implement `FromEnded` on
   their request so the relay can build it and run the deed itself:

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

6. **Wire the adapter and the relay at startup.** The application refuses to start without an
   adapter for `Payments`, or with one whose offer gives less than `once_per_key, readable`. From
   `pay_for_booking_relay.rs` (`gate` is the gateway fake wrapped as an adapter):

   ```rust
   let app = Records::connect(Pool::new(&url, Duration::ZERO)).with(gate).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
   ```

   ```rust
   let r = relay(&app).every(Duration::from_millis(20));
   let stop = r.stopper();
   let thread = r.spawn();
   // ..
   stop.stop();
   thread.join().expect("the relay's thread stops").expect("the relay starts");
   ```

   `relay(&app)` is `app.relay()`. `spawn()` runs the relay on a thread of its own (a deed's run
   is not `Send`), and its result is `Err` where the relay refuses to start
   ([recipe 10](#recipe-10-timeouts-and-deadlines)).

**`miq check tests/features`** (the same design, exported as `pay_for_booking`) prints:

```text
ok       book_paid_room
ok       confirm_payment
ok       cancel_unpaid_booking
ok       flag_stuck
```

**The failure it survives:** a lost answer.

1. **T1:** `book_paid_room` commits the booking, the `Payment` mark and the owed charge.
2. **T2:** relay A sends the charge. The gateway charges the card; the response is lost (silence).
3. **T3:** 30 s later, relay A (or relay B, if A died: its claim on the row expired) sends the
   same charge under the same key. The gateway answers "charged" without charging again.
4. **T4:** the relay runs `confirm_payment`. One charge, one confirmation.

Tested: silence three times, then "charged", is four sends and one charge; two relays over 40 rows
make 40 charges (`pay_for_booking_relay.rs`, scenarios 3 to 5).

**Limits:**

- The relay runs on Postgres only (`mithaq-pg`); see [the gaps](#gaps-what-does-not-fit-yet).
- An adapter must answer `Silence`, never `Rejected`, when it does not know: a wrong `Rejected`
  runs `cancel_unpaid_booking` for a card that was charged.

##### Recipe 2: a payment that must not land after a deadline

**Use it when** a step is worthless after some time, and the provider can be told so: a payment
link that expires, a seat hold of 60 s. After the deadline the step is known not made, so the seat
can be released safely.

Source: `tests/features/tests/effect_recipes.rs` (`PayByLink`, `reserve_seat`,
`close_reservation`, `LinkGateway`).

1. **Declare the store `honours_deadline`, and how it can still tell what it did:
   `once_per_key` or `readable`.** `honours_deadline` promises that the service itself makes no
   first commit from the deadline a request names. From the deadline the relay asks once more
   whether the step was made: a resend under the same key (`once_per_key`), or a read of the record
   by key (`readable`). A store with `honours_deadline` alone is a compile error ("`Links` can
   neither be asked again nor read", `crates/mithaq/tests/ui/effect_give_up_after_honours_deadline_alone.rs`),
   and the relay refuses to start where the adapter's offer gives neither.

   ```rust
   #[store(keeper = gateway, once_per_key, honours_deadline)]
   pub struct Links;
   ```

2. **Plan with `give_up_after(d)`.**

   ```rust
   pub struct PayByLink;
   impl Effect for PayByLink {
       type Step = LinkCharge;
       type Mark = Reservation;
       fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
           e.give_up_after(Duration::from_secs(60)) // the service makes no first charge from 60 s on
               .open_while_absent(Reservation::paid_at)
               .open_while_absent(Reservation::released_at)
               .done_within(Duration::from_secs(120), close_reservation) // on landing, or at 120 s
               .undone_on_rejection_by(release_seat) // the service declined
       }
   }
   ```

   - The relay sends the step until the deadline. On silence it records it and waits for the
     deadline; from the deadline it asks once more under the same key. The service answers
     `Landed` where it made the step (before the deadline), and `PastDeadline` where it never
     will. **No ending runs on silence**: a row still unanswered at a bound is asked again, and
     ends on the answer.
   - **One completion ends it both ways.** On "charged" (at once, or found at the deadline), the
     relay runs `close_reservation` with the outcome `Landed`. On `PastDeadline` it runs the undo,
     `release_seat`; with no undo, `close_reservation` at 120 s with the outcome `Rejected`. The
     request carries which:

     ```rust
     impl FromEnded for Close {
         fn from_ended(e: &Ended) -> Option<Self> {
             Some(Close { order: e.key::<OrderId>()?, paid: e.outcome == EndedAs::Landed, at: e.at() })
         }
     }
     ```

     `close_reservation` sets `paid_at` where `req.paid`, else releases the seat.
   - **Put that completion's bound at least the deadline plus the relay's row hold** (120 s here,
     against 60 s + 30 s): the store is asked from the deadline, and its answer must fit before
     the bound. The relay refuses to start otherwise ("bounds done_within `close_reservation` at
     80 s, under the deadline of `give_up_after` at 60 s plus the relay's row hold of 30 s").
   - **There is no undo at a bound.** An undo runs only on the store's rejection
     (`undone_on_rejection_by`); `.undone_within(..)` was removed in fx/14, since the checker
     never accepted its deed (`M0700`, `Sagas / endingKind`).

3. **Pass the deadline to the service** in the adapter. Every landing of a `give_up_after` effect
   names it (`Landing::deadline()`: the row's commit time plus `d`, in µs of the runtime's clock):

   ```rust
   async fn land(&self, write: Landing, now: i64) -> Answer {
       let (Landing::Insert { .. }, Some(key), Some(Value::Int(amount))) = (&write, write.key_text(), write.get("amount")) else {
           return Answer::Rejected("not a charge".into());
       };
       match self.service.charge(&key, *amount, write.deadline(), now) {
           Ok(()) => Answer::Landed,
           Err("expired") => Answer::Rejected("PastDeadline: the link expired".into()),
           Err(_) => Answer::Silence,
       }
   }
   ```

   With a real provider, set the request's expiry no later than the deadline, minus the drift you
   allow between the two clocks.

**`miq check`** of that catalog prints `ok` for `reserve_seat`, `close_reservation` and
`release_seat`.

**The failures it survives:** an answer lost just before the deadline, either way.

1. **T1 (0 s):** `reserve_seat` holds the seat and commits the owed charge.
2. **T2 (55 s):** the relay sends the charge with deadline 60 s. The service receives it; the
   response is lost. The relay records silence.
3. **T3a (56 s):** the service charges the card. **T3b (61 s, a slower service):** the service
   tries to commit the charge; the request named its deadline, so it refuses.
4. **T4 (60 s):** the deadline. The relay asks once more, under the same key:
   - after T3a, the service answers `Landed`: `close_reservation` runs with `paid = true`, the
     seat kept, charged once;
   - before T3b, the service answers `PastDeadline` (a first commit from the deadline):
     `release_seat` runs, the seat released, charged 0 times.

Before fx/14 the relay sent nothing after the deadline and ran `close_reservation` at 120 s on
silence: after T3a, the card was charged and the seat released.

Tested (`crates/mithaq-runtime/src/relay.rs`, with the gateway fake):
`a_charge_made_before_the_deadline_is_found_and_kept`,
`a_charge_not_made_by_the_deadline_is_never_made_and_the_seat_released`,
`no_ending_runs_on_silence_after_a_deadline`; and
`the_link_adapter_passes_the_deadline_to_the_service` (`effect_recipes.rs`).

**Limits:**

- **An adapter that only checks the deadline itself is not enough.** At T3b the service, not the
  adapter, decides.
- **A service silent after the deadline delays the ending.** The relay asks again each row hold
  (30 s) until it answers; the ending comes late, never on silence. A `stuck_after` still runs at
  its bound. If the service cannot take an expiry, do not offer `honours_deadline`; use
  recipe 1.
- `mithaq-objects` does not offer `honours_deadline`.

##### Recipe 3: a cancel that wins over a late create

**Use it when** the provider lets a cancel by the request's key refuse a create that arrives later
(a "void" by key before the "create"). The store is declared `cancel_wins`.

Source: `tests/features/tests/effect_recipes.rs` (`PlaceOrder`, `place_order`).

```rust
pub struct PlaceOrder;
impl Effect for PlaceOrder {
    type Step = ProviderOrder;
    type Mark = Order;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.cancel_first()
            .open_while_absent(Order::placed_at)
            .open_while_absent(Order::refused_at)
            .done_within(Duration::from_secs(3600), order_placed)
            .undone_on_rejection_by(order_refused)
    }
}
```

- The plan compiles only for a store declared `cancel_wins`, and the design passes the checker
  (`place_order`, `order_placed`, `order_refused` print `ok`).
- **The relay sends the create once; on silence it sends a cancel by the key** (on its next pass,
  again a row hold later after the cancel's own silence). The endings run on the cancel's answer,
  never on silence: the cancel stood, so the order is not placed and never will be
  (`order_refused`, outcome `Rejected("Cancelled: ..")`); the cancel was refused, so the create
  landed first (`order_placed`, outcome `Landed`).
- **The adapter receives the cancel as `Landing::Cancel { kind, key }`.** It answers `Landed` where
  the cancel stands (again to a repeated cancel), `Rejected` only where the create was made first,
  `Silence` otherwise.
- **Put the completion's bound at least twice the relay's row hold** (the create's send, then the
  cancel's); the relay refuses to start otherwise.
- An ending deed cannot send the cancel as a second effect: a deed that ends one effect and sends
  another is refused (`M0700`, `Sagas / opensAndEnds`; `void_order` in `effect_recipes.rs`). The
  relay's cancel needs none.

**The failure it survives:**

1. **T1 (10 s):** `place_order` commits; the relay sends the create; the answer is lost (the
   provider holds the create).
2. **T2 (11 s):** the next pass sends a cancel by the order's key. It lands first: `order_refused`
   runs.
3. **T3 (40 s):** the late create reaches the provider, which refuses it: the cancel won.

Tested (`crates/mithaq-runtime/src/relay.rs`, with the gateway fake, which offers `cancel_wins`):
`cancel_first_sends_the_cancel_and_ends_on_its_answer`, `a_cancel_refused_means_the_create_landed`.

##### Recipe 4: a user's avatar: upload, replace, remove

**Use it when** files live in an object store and their records here. `mithaq-objects` is the
adapter: a record of kind `File` at key `k` is the object `File/<k>`, so a key is one path segment.

**4a. A direct upload, confirmed.** Source: `crates/mithaq-objects/tests/relay_pg.rs`.

1. The handler signs an upload URL: `objects.upload_url("File", key, expires_in)` (feature
   `cloud`). The client puts the bytes there itself.
2. The client calls "confirm"; a deed reads the object and records it:

   ```rust
   #[deed]
   pub fn confirm_upload(world: &World<Shop>, req: ConfirmUpload) -> Result<(), Refuse> {
       let f = world.snapshot(File::key(req.key), "an object is written once, and only this application removes it").ok_or(Refuse::NotUploaded)?;
       world.insert(Upload::new().key(req.key).size(f.size));
       Ok(())
   }
   ```

   - **It reads with `world.snapshot`,** stating why a stale read is acceptable. No lock or
     validation protects a read of another store while this deed commits here; a plain
     `world.require` is refused (`readElsewhere`) where some deed deletes `File`.
   - **It writes the request's key,** not the key read back (a copied key is refused, `readsFact`).

- **A server upload goes through staging** instead: the handler stages the bytes
  (`objects.stage(bytes)`, which returns a blob id) and runs a deed that sends
  `File::insert(File::new().key(req.key).staged(req.blob).size(req.size))` (`attach_file`); the
  relay copies the blob to `File/<k>` only if nothing is there.

**4b. Replacing it, blind.** Source: `crates/mithaq-objects/tests/replace_pg.rs`
(`change_avatar`). The new avatar overwrites whatever is there:

```rust
world.send(SetAvatar, File::put(File::new().key(req.key).staged(req.blob).size(req.size)), Change::insert(Change::new().id(req.id).file(req.key)));
```

- `File::put(..)` is sent as a replace with no version (`Landing::Replace { version: None, .. }`).
- A resend after silence lands once: the staged blob is gone after the first landing.

**4c. Replacing it only where it is unchanged, decided in the object store.** Source:
`replace_pg.rs` (`retouch`). The deed decides in the object store itself (`World<Media>`), reads
the file by key and updates it:

```rust
#[deed]
pub fn retouch(world: &World<Media>, req: Retouch) -> Result<(), Refuse> {
    let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
    world.ensure(f.size > 0, Refuse::Empty)?;
    world.update(f, |f| f.staged.set(req.blob));
    Ok(())
}
```

- The store must be declared `version_match`, and the adapter built with
  `Objects::version_match()` (`Objects::in_memory()` has it).
- The runtime sends the replace at the version it read, so it lands only where the object still
  stands as read; the checker credits that as the deed's read-set validation.
- It runs with `app.run(retouch, ..)`, like any deed the application's `app!` lists, once the
  application is started `.with(..)` the store's adapter; without one the call is
  `Fault::Outside`, naming the store.

The failure 4c survives:

1. **T1:** `retouch` reads `File/u1` at version v1 and decides to replace it.
2. **T2:** another writer replaces `File/u1`; it is now v2.
3. **T3:** `retouch`'s replace names v1. The store refuses it (`VersionMismatch`), and the request
   fails with nothing landed. Without the condition, T3 would silently discard T2's avatar.

**4d. Removing the old file:** see [recipe 6](#recipe-6-deleting-files-when-their-records-go).

**Limits:**

- A deed deciding in the object store may replace only the one record it read; deleting what it
  read (no conditional delete), reading two records, or writing another is refused.
- `retouch` refuses at once; a replace sent as a step (recipe 5) is undone after the commit.
- **Sweep what is never confirmed:** `objects.sweep_staged(age, now)` removes staged blobs (keep
  `age` longer than the effect's `stuck_after`), and `objects.older_than("File", age, now)` lists
  uploads to delete if you hold no record of them (keep `age` longer than the URL's expiry plus
  the confirmation window).

##### Recipe 5: an invoice approval and its stamped PDF

**Use it when** a deed decides in the database (the invoice is open, the approver may approve it)
and must also replace a file in the object store, but only if that file has not changed since the
deed read it.

Source: `tests/features/tests/effect_recipes.rs` (`approve_invoice`, `StampPdf`,
`stamp_refused`); the same shape runs on Postgres in `crates/mithaq-objects/tests/versioned_step_pg.rs`
(`trim`).

1. **The PDF is a kind of a `version_match` store, with a `version` field** (the store's ETag):

   ```rust
   #[store(keeper = objects, once_per_key, written_once, readable, version_match)]
   pub struct Documents;
   ```

   ```rust
   #[kind(in = Documents, ids = natural)]
   pub struct Pdf {
       #[key]
       pub id: InvoiceId,
       pub staged: BlobId,
       pub size: i64,
       pub version: String,
   }
   ```

2. **The deed snapshots the PDF and sends the replace at the version read:**

   ```rust
   #[deed]
   pub fn approve_invoice(world: &World<Records>, req: ApproveInvoice) -> Result<(), Refuse> {
       let invoice = world.require(Invoice::key(req.invoice), Refuse::NoInvoice)?;
       world.ensure(!invoice.approved, Refuse::NotOpen)?;
       let pdf = world.snapshot(Pdf::key(req.invoice), "the stamped copy lands only at the version read").ok_or(Refuse::NoPdf)?;
       world.update(invoice, |i| i.approved.set(true));
       world.send(
           StampPdf,
           Pdf::put(Pdf::new().id(req.invoice).staged(req.stamped).size(req.size).version(pdf.version)),
           Stamp::insert(Stamp::new().id(req.invoice)),
       );
       Ok(())
   }
   ```

3. **The effect has a rejection ending, which undoes the approval:**

   ```rust
   e.keep_asking(Duration::from_secs(30))
       .open_while_absent(Stamp::stamped_at)
       .open_while_absent(Stamp::refused_at)
       .done_by(pdf_stamped)
       .undone_on_rejection_by(stamp_refused) // the PDF changed since it was read
   ```

   `stamp_refused` sets `approved` back to `false` and closes the mark.

**`miq check`** prints (the read is the snapshot, numbered 1; the step is outbox entry 0):

```text
ok       approve_invoice
           kept at landing: outbox 0, the replace at the version read 1 found: the store refuses it if that record changed since the snapshot, and the effect's rejection ending undoes it (stepLandsOnlyAtItsVersion)
```

- **Kept at landing:** the version the deed read is checked again where the step lands, so it
  need not be held until the deed commits. The pass rests on the named assumption
  `stepLandsOnlyAtItsVersion` ([ASSUMPTIONS.md](ASSUMPTIONS.md#outside-stores-and-the-relay)).
- The exporter writes the condition as `ifVersion: r0.3 key .0` ([MITHAQ-IR.md](MITHAQ-IR.md#a-step-conditioned-on-a-version-ifversion)).

**The failure it survives:** the PDF is edited between the approval and the replace.

1. **T1:** `approve_invoice` reads `Pdf/42` at v1 (a snapshot), approves the invoice, and commits
   the mark and the owed replace.
2. **T2:** an accountant uploads a corrected PDF; `Pdf/42` is now v2.
3. **T3:** the relay sends the stamped copy naming v1. The store refuses it (`VersionMismatch`).
4. **T4:** the relay runs `stamp_refused`: the approval is undone, and the corrected PDF stands.
   Without the condition, T3 would overwrite the correction with a stamped copy of the old one.

**Why a plain read is refused.** With `world.require(Pdf::key(..))` instead of `world.snapshot`,
the checker refuses the deed (`M0401`, `readNotLocked` at the precondition and at the outbox entry;
`trim_read` in `crates/mithaq-cli/tests/outside_versioned_step.rs`). A plain read says "this value
holds until I commit", which nothing in another store can keep. A snapshot says "this value may be
stale", and the version condition is what makes the stale value harmless.

**The shape must be exact.** Each of these is refused (`outside_versioned_step.rs`):

- the step replaces another key than the one read (`trim_other`);
- the step copies another value read from the PDF, such as its `size` (`trim_size`);
- the version sent is not the one read (`trim_blind`);
- the effect has no rejection ending, or the store does not declare `version_match`.

**Decide here or decide in the store** (recipe 4c):

| | Decide in the database, replace at the version read (this recipe) | Decide in the object store (`retouch`, 4c) |
|---|---|---|
| what it writes | database rows and the object | the one object only |
| a conflict is | the rejection ending, after the commit: between T1 and T4 the invoice reads as approved | an error of the request, at once: nothing lands |
| a crash after the decision | the relay sends the replace again under the same key | the request fails; the client retries |
| it runs with | `app.run(..)` and the relay | `app.run(retouch, ..)` |

Choose this recipe where the deed also writes the database and an undo by the rejection ending is
acceptable; decide in the store where the replace is the whole decision.

##### Recipe 6: deleting files when their records go

**Use it when** a file must go once its record is deleted, and nothing here needs to be undone if
the delete is slow.

Source: `crates/mithaq-cli/tests/effect_forms.rs` (`RemoveFile`, `detach`); asked again on
Postgres in `crates/mithaq-objects/tests/relay_pg.rs` (`detach`).

```rust
/// Removes a file once its record is gone: nothing marks it, a sweep ends it within an hour.
pub struct RemoveFile;
impl Effect for RemoveFile {
    type Step = File;
    type Mark = NoMark;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.nothing_to_undo().done_within(Duration::from_secs(3600), sweep_files)
    }
}
```

```rust
#[deed]
pub fn detach(world: &World<Records>, req: Detach) -> Result<(), Refuse> {
    let a = world.require(Attachment::key(req.key), Refuse::NoAttachment)?;
    world.delete(a);
    world.send(RemoveFile, File::delete_if_present(req.key), NoMark);
    Ok(())
}
```

- `nothing_to_undo()`: whatever the store answers, nothing here is undone. An undo after it does
  not compile (`crates/mithaq/tests/ui/effect_undo_after_nothing_to_undo.rs`).
- `type Mark = NoMark`, sent with `NoMark`: no in-flight record.
- `done_within(1 h, sweep_files)`: the bounded ending; the effect is over within an hour.
- A delete is idempotent: an object already gone is `Landed`.
- Where you want the delete asked again until it lands, use `keep_asking` with a mark, as
  `relay_pg.rs`'s `RemoveFile` does with `Removal`.

**The failure it survives:**

1. **T1:** `detach` deletes the attachment and commits the owed delete.
2. **T2:** the relay sends the delete; the object store times out (silence).
3. **T3:** no record points at the file any more, so the stale object harms no request; the sweep
   ends the effect at its bound.

Had the deed deleted the object first and then failed to commit, the record would point at a
missing file. The order (commit, then delete) makes the failure harmless.

##### Recipe 7: webhooks

**Use it when** the provider calls you back when a step settles. The handler is yours; it runs the
same ending deed as the relay. Pattern and timeline: [ONBOARDING.md §11, "The webhook
pattern"](ONBOARDING.md#the-webhook-pattern).

```rust,ignore
// ignore: the HTTP framework and the event's parsing are yours; only the `app.run` line is Mithaq's
async fn on_payment_settled(event: GatewayEvent) -> Result<(), Error> {
    let req = ConfirmPayment { payment: PaymentId(event.idempotency_key), at: event.settled_at };
    app.run(confirm_payment, req).await?; // Ok(Err(Refuse::NotOpen)) when already settled
    Ok(())
}
```

- **The ending deed must refuse once the effect is closed** (`world.ensure(.. settled_at.is_none()
  ..)` in `confirm_payment`, recipe 1). Webhooks arrive more than once, and the relay may see the
  same landing.
- **Answer the provider with success on `NotOpen`:** the event was already applied.
- **An ending deed whose request has no `FromEnded`** is never run by the relay;
  `relay.left_to_app()` lists it, and your webhook (or a poll) must run it. Until then the row
  waits for its next bound.

The failure it survives, with two actors:

1. **T1:** the relay sends the charge; the gateway charges and answers "charged".
2. **T2:** the relay runs `confirm_payment`: `settled_at` is set.
3. **T3:** the gateway's webhook for the same charge arrives; the handler runs `confirm_payment`,
   which is refused `NotOpen`. `settled_at` keeps its T2 value.

##### Recipe 8: sagas of several steps

A **saga** here means a sequence of steps in other stores where a failure of a later step undoes
the earlier ones (charge the card, then reserve the stock; if the stock fails, refund the card).

**What 0.2 supports:**

- **One step per effect, with its own undo here.** Recipe 1's `cancel_unpaid_booking` is a
  compensation: it undoes this application's side (the booking) when the gateway declines.
- **One effect per deed.** A deed sends at most one effect.
- **Several independent effects from several deeds,** each with its own mark kind and endings.

**What it does not support:**

- **A chain of effects through ending deeds.** An ending deed that sends the next effect (a refund
  after a failed reservation, a cancel after a silent create) is refused: `M0700`,
  `Sagas / opensAndEnds` (`void_order` in `tests/features/tests/effect_recipes.rs`).
- **A compensation that is itself a step in the other store** (a refund sent by the undo).

**What to do now:**

- **Keep the chain in your workflow engine,** and let each Mithaq deed send one effect with its own
  endings. The engine starts the next deed after the previous effect's ending ran.
- **Or end with a person:** an ending that cannot be automated flags the record (`stuck_after`,
  `flag_stuck`) for an operator.
- Report the case ([the gap report](#the-gap-report)); compensation chains are a known gap.

##### Recipe 9: checks on a kind kept in another store

**Use it when** the original enforces a rule on the record it sends (an amount above zero).

Source: `tests/features/tests/outside_check.rs`.

```rust
/// The step, with a check its own keeper keeps.
#[kind(in = Payments, ids = natural)]
#[check(amount > 0, refuses = Refuse::BadAmount)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
    pub amount: i64,
}
```

- **The keeper of `Payments` keeps it,** not the database. The runtime tests the check on the
  record about to land, just before it calls the adapter.
- **Through the relay,** a failed check is the step's `Rejected("BadAmount")`: the gateway is not
  called, and the effect's rejection ending runs.
- **For a deed deciding in the gateway itself** (`World<Payments>`, `charge_directly`), the deed
  is refused with `BadAmount`, and nothing lands.

The timeline, with price 100 and discount 100:

1. **T1:** `book_paid_room` commits the booking, the payment and the owed charge of 0.
2. **T2:** the relay takes the row and tests `amount > 0`. It fails: the step is
   `Rejected("BadAmount")`. The gateway is not called.
3. **T3:** the relay runs `cancel_unpaid_booking`. The booking existed between T1 and T3.

**For a refusal before the commit,** check in the deed too:
`world.ensure(req.price > req.discount, Refuse::BadAmount)?`. Then the booking is never made.

**Only a check on the record's own fields is kept.** A check that reads other records (another
kind, a selection) cannot be tested by the keeper when it writes the record: `miq check` leaves
every deed writing the kind out with `M0010`, "the keeper of `Payments` cannot check
`charge_paid_for` when the record is written" (`a_check_reading_other_records_is_not_kept`).
Move that rule into the deed with `world.ensure`.

##### Recipe 10: timeouts and deadlines

Every time bound nests inside the one above it, so that when a bound's ending runs, every send of
its row has been answered or taken as silence:

| Level | Set by | Default | Rule | Who refuses, and how |
|---|---|---|---|---|
| adapter bound | `OutsideStore::answers_within`; for `mithaq-objects`, `Objects::answering_within(d)` | none; 10 s for `mithaq-objects` | shorter than the send timeout | the relay, at start |
| send timeout | the relay: the hold minus 5 s (`Relay::send_timeout()`) | 25 s | a send not answered by then is silence | the relay cuts every send at it |
| row hold | `Relay::holding(d)` | 30 s | more than 5 s | the relay, at start |
| effect bound (`done_within`, `give_up_after`, `stuck_after`) | the plan | | `>= hold + lease` under `keep_asking(lease)`, else `> hold`; and `> lease` | `miq check` (`M0008`) for `> lease`; the relay, at start, for the rest |
| `done_within` after `give_up_after(d)` / `cancel_first()` | the plan | | `>= d + hold` / `>= 2 hold` (the store is asked from the deadline / after the step's own send) | the relay, at start |

**Configure them** where you build the adapter and start the relay. From
`crates/mithaq-objects/tests/adapter.rs` and `tests/features/tests/pay_for_booking_relay.rs`:

```rust
let o = Objects::<Media>::new(Arc::new(slow)).answering_within(Duration::from_millis(50));
```

```rust
let r = relay(&app).holding(Duration::from_secs(6));
assert_eq!(r.send_timeout(), Duration::from_secs(1));
```

**What each refusal means:**

| Message (quoted) | Means | Fix |
|---|---|---|
| "the relay holds rows for 5s, not more than its 5 s margin: no time is left for a send" | the hold leaves no send timeout | `holding(d)` above 5 s |
| "the adapter `..` of `Media` may answer after 25s, which is not shorter than the relay's send timeout of 25s" | the adapter may answer after the relay gave up on it | a shorter `answering_within`, or a longer `holding` |
| "the effect `PayForBooking` bounds stuck_after `flag_stuck` at 86400 s, under the relay's row hold of 86400 s plus its lease of 30 s" | a bound comes before a send and its retry are answered | a longer bound, or a shorter hold |
| `M0008`: "`.done_within(20s)` is not longer than the lease of `.keep_asking(30s)`" | no retry fits before the bound | a longer bound |
| "the effect `PayByLink` bounds done_within `close_reservation` at 80 s, under the deadline of `give_up_after` at 60 s plus the relay's row hold of 30 s" | the answer to the ask at the deadline could come after the bound | a longer bound, or a shorter hold |
| `M0008`: "`.done_within(..)` takes whole seconds (the design stores seconds), not 1.5s" | a bound below a second | whole seconds |

`miq check` reports an `M0008` deed as left out ("no path that commits"); `miq show <deed>` prints
the message. The relay's messages come from `Relay::check`, which `run`, `spawn` and `step` call
first: `spawn().join()` returns them as `Err`. Sources: `crates/mithaq-cli/tests/effect_forms.rs`,
`tests/features/tests/pay_for_booking_relay.rs` (scenario 9),
`crates/mithaq-runtime/src/outside.rs` (its unit test).

**The failure the nesting prevents:** a bound that races a send.

1. **T1 (55 s):** the relay claims the row until 85 s and sends the step.
2. **T2 (60 s):** `done_within(60 s)` comes. Another relay cannot claim the row: its claim runs to
   85 s.
3. **T3 (62 s):** the store answers "done"; the relay records it and releases the row.
4. **T4 (next pass):** the row is landed, so the completion runs with the outcome `Landed`.

##### Recipe 11: writing an adapter for your own service

An adapter is a type that implements `OutsideStore` for one declared store. Compiled examples:
`LinkGateway` (`tests/features/tests/effect_recipes.rs`), the fakes of
`crates/mithaq-runtime/src/fakes.rs`, and `Objects` (`crates/mithaq-objects/src/lib.rs`).

**The trait** (`mithaq_runtime::outside`):

| Item | You write | Default |
|---|---|---|
| `type Arena` | the store type declared with `#[store]` | |
| `fn offer(&self) -> Offer` | the properties the service really has: `mithaq_planner::promised(mithaq::Promises { .. })` | |
| `async fn land(&self, write: Landing, now: i64) -> Answer` | make one write, map the result | |
| `async fn records(&self, now: i64) -> Result<Memory, String>` | every record, for a deed's selection over the store; `Err` = no answer | an empty store |
| `async fn read(&self, kind, key, now) -> Result<Option<Fields>, String>` | one record by key, for a deed's read by key | a search of `records` |
| `fn answers_within(&self) -> Option<Duration>` | the longest `land` takes, where you bound it | `None`: the relay's send timeout cuts it |

- `records` and `read` return futures that need not be `Send` (a deed's run is not either);
  `land`'s must be `Send`.
- A failed listing or read is `Err`: the request fails and may be run again. It is never an empty
  store.

**`Landing`, the write to make:**

| Variant | Sent for | Fields |
|---|---|---|
| `Insert` | `K::insert(..)` | `kind`, `key`, `values`, `deadline` |
| `Delete` | `K::delete_if_present(k)` | `kind`, `key`, `deadline` |
| `Replace` | `K::put(..)` sent as a step; a deed deciding in the store that updates what it read | `kind`, `key`, `values`, `version`, `deadline` |
| `Cancel` | a `cancel_first()` step after its silence (only to a store offering `cancel_wins`) | `kind`, `key` |

- `write.get("amount")`, `write.key_text()` and `write.deadline()` read it.
- `version: Some(v)`: replace only while the stored record is at `v`; else whatever is there.
- `deadline: Some(t)`: only for an effect planned `give_up_after`; see the promise below.

**`Answer`, what you return:**

| Answer | Only when | The relay then |
|---|---|---|
| `Landed` | the write is made, now or earlier under the same key | runs the completion |
| `Rejected(why)` | the service definitely did not act | runs the undo, if the plan has one |
| `Silence` | anything else: a timeout, a 5xx, an unclassified error | asks again (`keep_asking`), from the deadline (`give_up_after`), or sends a cancel (`cancel_first`); never ends on it. Only after `nothing_to_undo()` it waits for a bound |

**When unsure, answer `Silence`.** A wrong `Rejected` undoes a booking whose card was charged; a
wrong `Silence` costs one more send, which `once_per_key` absorbs.

**Each promise, and what it obliges the adapter to do:**

| Promise | The adapter must | Example |
|---|---|---|
| `once_per_key` | send the landing's key as the service's idempotency key, and answer `Landed` to a resend of a write already made (after its deadline too) | a charge keyed by the payment id |
| `readable` | implement `read` (and `records` if deeds select over the store); after a `give_up_after` deadline at a store not `once_per_key`, the relay reads the record by key instead of asking again | an object store's `HEAD` |
| `written_once` | answer `Rejected` to an insert over another record at the key | `ObjectExists` |
| `honours_deadline` | pass `write.deadline()` to the service, which refuses a first commit from it; answer `Rejected("PastDeadline: ..")` then | recipe 2's `LinkGateway` |
| `cancel_wins` | make `Landing::Cancel` a cancel by the key: answer `Landed` where it stands (the service then refuses a later create with the key), `Rejected` only where the create was made first | recipe 3; the gateway fake |
| `version_match` | make a `Replace` with `version: Some(v)` conditional on `v`, and answer `Rejected("VersionMismatch: ..")` on a conflict | `PutMode::Update` in `mithaq-objects` |

**How startup checks it:** `Shop::connect(pool).with(adapter)` refuses to start where a kind's store
has no adapter, or where the adapter's offer lacks a property the store declares
(`crates/mithaq-pg/tests/outside_stores.rs`):

```text
the kind `File` is kept in the outside store `Media`, and no adapter keeps it: start the application `.with(..)` an adapter whose `Arena` is `Media`
```

Startup cannot check that the service keeps the promises; your tests must. Lose answers and decline
on purpose, as `pay_for_booking_relay.rs` does by wrapping the gateway fake.

##### Gaps: what does not fit yet

| Gap | Symptom | What to do now |
|---|---|---|
| **SQLite has no outbox** | `mithaq-sqlite`'s offer declares no owed work across stores ([its README](../crates/mithaq-sqlite/README.md)), and it has no relay | run an application that sends effects on Postgres (`mithaq-pg`) |
| **`MemoryApp` and SQLite call no outside adapter** | in-memory unit tests of a deed that sends a step do not reach your adapter | test the deed's decision in memory; test the effect with the relay on Postgres (`pay_for_booking_relay.rs`) |
| **A check reading other records on an outside kind** | `M0010`, the deeds writing the kind left out | check it in the deed with `world.ensure` (recipe 9) |
| **No undo at a bound** | `.undone_within(..)` does not exist (removed in fx/14: the checker refused its deed, `Sagas / endingKind`) | one completion ending both ways, plus `undone_on_rejection_by` (recipe 2) |
| **A store silent after a deadline or a cancel delays the ending** | the relay asks again each row hold; the ending runs late, on the answer | `stuck_after(..)` hands it to a person |
| **Chains of effects** | `M0700`, `Sagas / opensAndEnds` at an ending that sends | one effect per deed; chain them in your workflow (recipe 8) |
| **`M0700`'s help text names the general fix** | for `endingKind` and `opensAndEnds` it suggests declaring the effect, which is already declared | read the `rule:` line; this table names the fix |
| **Several records replaced atomically in an object store** | a deed deciding in the store that writes two records is refused | one record per deed; or keep the pair in the database |
| **S3 is not run against a real server in the test suite** | the `s3` test is gated on environment variables | run it yourself ([TESTING.md](TESTING.md#effects-in-another-store-family-06)) before relying on S3 |
| **Bounds are whole seconds** | `M0008` | whole seconds |
| **The outbox keeps keys as JSON text** | `mark_key` holds `[["id",{"Text":"…"}]]` | fine for the relay; query it as text |

#### Three ways to cap uses

A cap ("a coupon is used at most `max_uses` times") is ported one of three ways. Choose by how hot
the counter is, and by whether a small overshoot is acceptable.

| pattern | what it costs | when |
|---|---|---|
| **hard cap, group lock** | each redemption of a coupon waits for the one before it | a few uses per second per coupon |
| **soft cap, `world.snapshot`** | no lock on the uses; concurrent takers may overshoot by a few | the product owner accepts overshoot |
| **sharded hard cap, `hooks::Pool`** | the cap is split over `N` parts; a take waits only when every part with room is busy | many uses per second per coupon, no overshoot |

**Measured** on Postgres, with 64 buyers on one promotion, durable
([bench/README.md](../bench/README.md), scenario `hot-cap`), each version keeping the cap exactly:

| version | uses handed out per second |
|---|---:|
| hand-written `SELECT … FOR UPDATE` on the one row | 125 |
| the same cap as a one-record deed | 650 |
| `hooks::Pool` over 16 parts | 4,868 |

**The first two are ordinary deeds.** A hard cap counts the uses under the coupon's group lock,
which is derived from the pinned selection. A soft cap reads the same count without it:

```rust
let uses = world.get(Order::filter(|o| o.coupon_id == Some(coupon.id) && o.paid)).len();
world.ensure(uses < coupon.max_uses, Refuse::Exhausted)?;                // hard: locked
let uses = world.snapshot(Order::filter(|o| o.coupon_id == Some(coupon.id) && o.paid), "soft cap").len();
world.ensure(uses < coupon.max_uses, Refuse::Exhausted)?;                // soft: stale, audited
```

**The sharded cap** keeps one part record per share of the cap, with the bound declared on the
kind.

- The keeper picks a part that has room (`FOR UPDATE SKIP LOCKED` on Postgres), so concurrent
  takers spread over the parts.
- The complete catalog is `tests/sharded_pool/mod.rs` in `crates/mithaq-cli`:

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

#[kind(in = Desk, stored_as = "coupon_uses", ids = natural)]
pub struct CouponUse { #[key] pub id: CouponUseId, #[group] pub coupon_id: CouponId, pub part: i64 }

#[deed]
pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    // one use from a part with room; the redemption records the part picked; none: `Exhausted`
    world.write(pool.take(Part::part, Refuse::Exhausted, |part| {
        CouponUse::new().id(req.id).coupon_id(coupon.id).part(part)
    }));
    Ok(())
}

#[deed]
pub fn refund(world: &World<Desk>, req: Refund) -> Result<(), Refuse> {
    let r = world.require(CouponUse::key(req.id), Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, r.coupon_id);
    world.write(pool.give_back(Part::key(r.coupon_id, r.part)));      // used - 1 on that part
    world.delete(r);
    Ok(())
}

#[deed]
pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    // part i gets (cap + i) / 4: shares 1, 1, 1, 2 for a cap of 5; a part past its new share
    // refuses the whole change with `BelowUsed` (the kind's `#[check]`)
    world.write(pool.set_total_cap(req.cap, 4, |i, share| {
        Part::new().coupon_id(coupon.id).part(i).used(0).share(share)
    }));
    Ok(())
}
```

- **`take`'s closure** receives the picked part's field as a value and must store it in the taken
  record (here `CouponUse::part`), so `give_back` can find the part again.
- **In the IR,** a take is `used += 1` on one part of the pool, plus the insert of the taken record.
  A deed holding the pool's group (`world.lock(Part::group(c))`) is honoured through the take's
  `groupOfTarget` lock.
- **A lock that differs per part** (a holder locking one part by its key) can't be named in the IR.
  The store takes it, and `spans.json` lists it as an unnamed lock.

**Done when** the crate compiles with the new deed listed in `app!`.

---

### 4. Export and check

```sh
miq check my-app --all    # export, then check all deeds as one design, every refusal listed
```

This runs your `my-app-export` binary, then checks the result. The export writes these files to
`target/miq/my-app`:

| file | holds |
|---|---|
| `whole.miq` | every deed of the catalog as **one** design: the thing that is checked |
| `names.txt` | the deeds' names, to turn checker places into lines |
| `spans.json` | the source lines, to draw refusals on your Rust |
| `controls.miq` | only with `--controls` (and from `miq export`): the whole design once per protection of each deed, with that one protection removed |

The controls take most of an export's time, and a normal check reads none of them, so they are
written only when asked for. `miq export my-app --out DIR` only exports; `miq check DIR` and
`miq check FILE.miq` only check.

**How the verdict is printed.** The checker answers `whole.miq` with every refusal it finds
(`checkAll`), each placed at a deed (`at deed 3`). `miq check` turns that into one line per deed:

```text
ok       open_wallet
REFUSED  cancel_booking
error[M0301]: `cancel_booking` changes a `Coupon` while `set_coupon_cap` decides on it
   ...
ok       set_coupon_cap
REFUSED  whole
deeds: 2 ok, 1 refused
```

A deed is `REFUSED` when a refusal is placed at it; the whole design is refused when any deed is.

#### Useful `miq` commands and flags

**While you iterate:**

| command | what it does |
|---|---|
| `miq check my-app` | export and check: one `ok` / `REFUSED` line per deed, then the design's, with the first refusal of each refused deed drawn on your source (`--> src/lib.rs:LINE:COL`) |
| `miq check my-app --compact` | one line per refusal, every one, e.g. ``M0301  src/pay.rs:64  refund  ..; writer holds: no lock on `Wallet` ``. The first look at a catalog with many refused deeds |
| `miq check my-app --only-refused` | the same check without the `ok` lines |
| `miq check my-app --deed refund,pay` | only these deeds, every refusal drawn in full. The whole design is still checked, so what other deeds do to them counts |
| `miq check my-app --incremental` | answers from a cache (`.miq-cache` beside the file) when a design is unchanged, or one deed changed |

**To understand a refusal:**

| command | what it does |
|---|---|
| `miq explain [CODE]` | lists every diagnostic code, or prints one code's full page (`miq explain M0301`) |
| `miq show my-app <deed> [<deed>..]` | a deed's traced paths: locks, questions and writes. Several deeds (`a b` or `a,b`) export once; `miq show target/miq/my-app <deed>` reads the last export with no new export |
| `miq inspect target/miq/my-app --deed <name>` | one deed's exported IR, with shared definitions expanded |
| `miq repro CODE` or `miq repro my-app <deed>` | a deterministic `Conn::pause` race test that reproduces the timeline (Postgres) |
| `miq check my-app --raw` | the checker's own one-line refusal, e.g. `Isolation / readNotLocked (read 0) at deed 0 (..)`. For scripts and grouping |

**To close and to gate:**

| command | what it does |
|---|---|
| `miq check my-app --all --controls` | every refusal, plus every control (counted apart from the deeds) |
| `miq check my-app --json` | a machine-readable verdict per design, including every assumption a pass rests on |
| `miq check my-app --write-verdicts FILE` | saves this run's verdicts as a baseline |
| `miq check my-app --since FILE` | compares with the baseline: newly refused designs, and the newly conflicting writes |
| `miq check my-app --deny-anomalies K1,K2` | fails if any deed reads `K1` or `K2` stale (`world.snapshot`) |

**A deed that can't be exported** is drawn at its source line, and the rest of the catalog is still
exported and checked. Two codes mean this:
- `M0007`: a write no path reaches;
- `M0008`: no path commits.

**After the per-deed lines,** `miq check` prints what a reviewer should not miss. None of these lines
fails the run by itself:

| line | it says | what to do |
|---|---|---|
| `accepted anomalies:` | every `world.snapshot`, with its reason and line | review each reason; gate with `--deny-anomalies` |
| `unnamed locks (omitted from IR): N across M deeds` | the store takes locks the design couldn't name, so the proof doesn't count them (`spans.json`, `unnamed_locks`, says why) | make the lock nameable, usually by locking a group and reading through it |
| `whole-kind exclusive locks: deed (Kind), ..` | each deed that holds a whole kind | justify each, or narrow it (see [Last resorts](#last-resorts-record-the-reason-in-your-attempt-log)) |
| `warning: deed .. traced N paths (more than 128)` | at export: the deed branches too much | see [Keep the paths few](#keep-the-paths-few-sequential-upserts) |
| `hint: re-run with --compact ..` | 5 or more refused deeds were drawn in full | use `--compact`, `--only-refused` or `--deed` |

**Notes under a refusal:**

| note | on | says |
|---|---|---|
| `= writer holds:` | `M0301`, `M0302` | what the writer holds on the kind, and what the lock it skips is on |
| `= nested read:` | `M0404`, `M0405` | whether the nested read is inside a write or a precondition |
| `= tip:` | any | a one-line rewrite, where the shape is known |

[ONBOARDING.md](ONBOARDING.md#9-the-command-line-and-reading-a-diagnostic) walks through one
refusal line by line.

**Reading a `--raw` refusal about a lock:**

```text
REFUSED  whole
           LockingDiscipline / writerNotLocked (kind 4 (Coupon)) at deed 3 (cancel_booking), lock 0 of deed 4 (set_coupon_cap); closest strategy: none
```

- **The place** (`cancel_booking`) is the writer to fix.
- **The item** (`lock 0 of deed 4 (set_coupon_cap)`) is the lock it must honour.
  `miq inspect target/miq/my-app --deed set_coupon_cap` shows that lock in `pessimistic=[..]`.

**Done when** the new deed's line says `ok` **and** `whole` still passes.

When all deeds are in, run `miq check my-app --controls --all` and review the controls:
- **a refused control** shows the derived protection does real work;
- **a control that passes** means another protection already covers the same reads.

#### The close-out command

One command checks a finished port, exporting once:

```sh
miq check my-app --all --controls --deny-anomalies Wallet,Coupon
```

It exports the catalog with its controls, checks `whole.miq` (listing every refusal) and
`controls.miq`, and lists every accepted anomaly.
- **It exits 1** if a deed is refused, a deed was left out of the export, or a deed reads stale a
  kind named in `--deny-anomalies`. A control never fails the run.
- **In `--deny-anomalies`,** name the kinds no deed may read stale: money, caps, stock.

**The port is closed when** this exits 0, its last lines read `deeds: N ok, 0 refused` and
`controls: .. broken variants refused, .. ok`, and every control that passes has been reviewed.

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

`miq inspect PKG --deed NAME` shows the declarations in the design's order.

#### Other refusals

| refusal | in plain words | fix |
|---|---|---|
| `LockingDiscipline / referenceNotStable` | a followed reference field can be repointed, or its target deleted | declare `#[reference(to = Target)]`, and don't change that field in deeds that follow it |
| `LockingDiscipline / cycleInWaits` | two deeds can wait on each other, locking in opposite orders | read and lock kinds in one global order, parent before child |
| `WellFormedness / unguardedRead` (`M0101`) | a nullable field, or the `min`/`max` of a possibly empty selection, is used without a guard | **nullable:** `if let Some(id) = booking.coupon_id { .. }`, and read or lock the target inside. **`min`/`max`:** check `if !sel.is_empty()` first, or use `sel.first(K::f)` / `sel.last(K::f)`, which return `Option` |
| `WellFormedness / idsUndeclared`, `counterNotKept` | an inserted kind lacks `ids = ..`, or a `counter(K::f)` isn't raised | add `ids = fresh \| natural \| store \| counter(K::f)` on `#[kind]`; for `counter(K::f)`, raise `K::f` in the same deed as the insert |
| `InvariantPreservation / …` (`M0200`) | a write can break a declared bound | guard with `world.ensure(wallet.balance >= amount, Refuse::Insufficient)?`, declare `#[check(expr, refuses = E::V)]`, or use `hooks::Pool` for a hot capped counter |
| `Sagas / …` (`M0700`) | an effect in another store has no mark, ending or undo | declare it with `impl Effect` and send it with `world.send` ([ONBOARDING.md §11](ONBOARDING.md#11-effects-in-another-store)). One lack needs another fix: `opensAndEnds` at an ending deed that sends another effect ([recipe 8](#recipe-8-sagas-of-several-steps)) |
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

**1. Children locked through their owner (`#[owner]` + `world.hold` / `world.lock`).**

- **When:** every command on child records (`Note`) goes through the parent (`Holder`).
- **How:** mark the parent's foreign key `#[owner] #[reference(to = Holder, enforced)]`.
- **What you get:** the type system then makes sure a `Note` can only be read or written through a
  held `Holder`:

```rust
#[kind(in = App, stored_as = "notes", ids = fresh)]
pub struct Note {
    #[key]
    pub id: NoteId,
    #[owner]
    #[reference(to = Holder, enforced)]
    pub holder: HolderId,
    pub title: String,
}

#[deed]
pub fn add_note(world: &World<App>, req: AddNote) -> Result<(), Refuse> {
    let holder = world.hold(Holder::key(req.holder));
    let notes = holder.owned::<Note>();
    let same = notes.filter(|n| n.title == req.title);
    world.ensure(same.is_empty(), Refuse::Taken)?;
    notes.insert(Note::new().id(req.note).title(req.title));
    Ok(())
}
```

- **The planner** declares the parent's region (`regionDecl`) and drops the child row locks.
- **The keeper** holds the parent key. On Postgres that is `pg_advisory_xact_lock` plus a row lock,
  with child updates and deletes scoped by `WHERE id = .. AND holder = ..`; on SQLite the one
  write lock already covers it.

**2. Named group locks (`#[group]` + `world.lock(K::group(v))`).**

- **When:** records are grouped by a key with no parent table of its own, or to lock a child group
  without locking the parent row.
- **How:**
  1. mark the grouping field `#[group]`;
  2. lock `let g = world.lock(Label::group(req.owner));`;
  3. query, insert, update and delete through `g`.

**3. One-record bounds (`#[check(..)]`):**

```rust
#[kind(in = Venue, stored_as = "coupons", ids = natural)]
#[check(used <= cap, refuses = Refuse::BelowUsed)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}
```

A deed that updates `cap` (`world.update(Coupon::key(req.coupon), |c| c.cap.set(req.cap))`) needs no
read lock: `used <= cap` is checked at commit, on every keeper, and the deed returns
`Err(Refuse::BelowUsed)` if it would break.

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

Test in memory first, on every port; then on the keeper you deploy on.

#### Fast unit tests in memory (`mithaq-runtime`, every keeper)

```rust
use mithaq_runtime::{InMemoryStore as _, Seed};

let app = School::in_memory().with(
    Seed::new()
        .put(Student { id: StudentId(1), name: "Tariq".into() })
        .put(Course { id: CourseId(10), code: "CS101".into(), capacity: 1, enrolled: 0 }),
);

let ans = app
    .run(enroll, Enroll { student: StudentId(1), course: CourseId(10), id: EnrollmentId("e1".into()) })
    .await
    .expect("no store fault")
    .expect("committed");
assert_eq!(ans, Enrolled { enrolled: true });
```

Callers pass plain Rust structs and get back `Result<Result<Ans, Refuse>, Fault>`, with no wrapper
types or conversions.

#### On Postgres (`mithaq-pg`)

```rust
use mithaq_pg::{Pool, PostgresStore as _};

let pool = Pool::new(&url, std::time::Duration::ZERO);
let app = School::connect(pool).await?;    // checks tables, #[unique] & enforced #[reference] FKs!
let out: Result<Enrolled, Refuse> = app
    .run(enroll, Enroll { student: StudentId(1), course: CourseId(10), id: EnrollmentId("e1".into()) })
    .await?;
```

**At startup, `School::connect(pool)`** reads Postgres's `pg_catalog` and fails fast:

| it checks | and fails with |
|---|---|
| every declared table, unique index and enforced foreign key exists and is valid | `Fault::Schema` |
| no table has a column every insert must give (`NOT NULL`, no default, not identity or generated) that the kind declares no field for; such a column would fail the first insert with `23502` | `Fault::Schema` |
| the isolation guard for `serializable` deeds | `Fault::Isolation` |

It also records Postgres column casts for `String` and `Option<String>` fields over non-text columns
(`date`, `jsonb`, `numeric`, `inet`, `citext`, enums, …).

- Inserts, updates, upserts and comparisons then cast cleanly, with no `CAST_COLUMNS` setup.
- Tests built with `School::for_test` call `mithaq_pg::record_column_casts_pool(&dep, &pool)`.

**A private test cluster:**

| call | does |
|---|---|
| `let pg = mithaq_pg::pg::Pg::start(root, port, durable);` | boots a private Postgres instance. Returns `Pg`, not a `Result`. A relative `root` (`Path::new("target/pg-test")`) is resolved against the current directory |
| `pg.fresh_db("name", schema_sql);` | creates the database with your schema and `mithaq_pg::pg::RUNTIME_TABLES`. Returns `()`; connect with `pg.url("name")` |
| drop the `Pg` | stops the cluster, even if the test panics. `pg.stop()` can be called more than once, and `Pg::start` first stops a server an earlier run left on the same directory |

**Compare strategies:** `School::for_test(pool, Strategy::Planned)` (or `Locking`, `Serializable`,
`Unprotected`) runs the same deeds with the proved plan or without protection.

**Force a race in a test (`Conn::pause`):** `miq repro M0401` (or `miq repro my-app <deed>`) prints a
`Conn::pause` template to adapt.
- **It holds request A** between its decision and its commit, while request B commits.
- **It checks** that `Strategy::Planned` prevents the race and that `Strategy::Unprotected`
  reproduces it.

#### On SQLite (`mithaq-sqlite`)

```rust
use mithaq_sqlite::SqliteStore as _;

let app = School::sqlite("school.db")?;    // creates the tables, their unique indexes and foreign keys
let out: Result<Enrolled, Refuse> = app
    .run(enroll, Enroll { student: StudentId(1), course: CourseId(10), id: EnrollmentId("e1".into()) })
    .await?;
```

- **Open:** `School::sqlite(path)` for a file, `School::sqlite_in_memory()` for a throwaway database.
  It creates every missing table, unique index and foreign key (`PRAGMA foreign_keys = ON`).
- **How a request commits:** inside one `BEGIN IMMEDIATE` transaction. The database's single write
  lock is held from the deed's first read to its commit, so every lock the design claims is held,
  and more: one writer at a time.
- **Refusals** are the deed's own, typed as on Postgres. A `UNIQUE` or `FOREIGN KEY` violation the
  deed declares no refusal for is a `Fault::Runtime` naming the constraint.
- **What it doesn't offer:** owed work across stores (an outbox), parent-version and version
  compare-and-set, schema evolutions. The planner never plans them for SQLite.
- **Race test:** run the same requests from several threads on one database file and check every
  invariant after. `crates/mithaq-sqlite/tests/desk.rs` does this with 16 threads.

#### Your own adapter

This is a keeper: a store deeds commit in. For a store an effect writes to (a payment gateway, an
object store), see [recipe 11](#recipe-11-writing-an-adapter-for-your-own-service).

Any store with transactions can be a keeper: another database, a key-value store, object storage
with conditional writes. The planner, the exporter and the checker know no store's name. All they
know of a store is what its keeper declares. An adapter is done when it:

1. **declares a `Keeper`** with an `Offer` that lists only what the store really does: which
   `Need`s it realizes (exclusion by key, conditional landing, uniqueness, holding inputs), the
   constraints it enforces, and the mechanisms it runs. The planner never plans anything else;
2. **is named** with `#[store(keeper = my_store)]`, with an extension trait (like `PostgresStore` or
   `SqliteStore`) giving every store its deployment and constructor;
3. **runs a request:** takes at least the planned locks, reads, decides, re-checks what must be
   re-checked, and writes all or nothing;
4. **meets the store contract** of [ASSUMPTIONS.md](ASSUMPTIONS.md). **It must take at least every
   lock the design claims:** more is slower and sound; fewer voids the proof;
5. **sets up or checks its schema at startup;**
6. **is proved by tests:** a small catalog passes `mithaq-check` on *its* offer, its broken
   controls are refused, and racing requests keep every invariant.

- [ONBOARDING.md](ONBOARDING.md#10-keepers-offers-and-a-new-store-adapter) is the full recipe,
  with what each declaration gives the design and the tests Postgres passes.
- `mithaq-sqlite` is the short adapter to read first.
- Open an issue with the offer you intend to declare before writing the runner.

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
| a version, price or template looked up per item of a request list | "one lock per item" | make the kind insert-only: a new version is a new record, and nothing updates or deletes an old one. `world.require(SpecVersion::key(item.spec, item.ver), ..)?` per item then holds no lock ([ONBOARDING.md](ONBOARDING.md#insert-only-lookups-per-item)) |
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
| a **chain of effects**: an ending deed that sends the next effect (a refund after a failed reservation) | a deed either opens one effect or ends one, never both: `M0700`, `Sagas / opensAndEnds`; the other effect gaps are [listed with the recipes](#gaps-what-does-not-fit-yet) | one effect per deed, chained by your workflow ([recipe 8](#recipe-8-sagas-of-several-steps)) | `checker` |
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

**A gap is not a soundness issue.** A safe deed Mithaq refuses is a gap: report it here. An unsafe
deed Mithaq passes (two requests that together break what each deed checks, on a design `miq check`
passed) is a soundness issue: report it at once, before any feature request.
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

Every gap report, filed through
[`.github/ISSUE_TEMPLATE/gap-report.yml`](../.github/ISSUE_TEMPLATE/gap-report.yml), gets one of
four labels:

| label | meaning | action |
|---|---|---|
| `P0: soundness` | the checker passed a broken design, or the exporter emitted a write that doesn't match the Rust code | fix at once; add a regression test and a control |
| `P1: blocked` | a legitimate command has no acceptable workaround on the five-rung ladder | fix in the next 0.2 patch |
| `P2: 0.3-pillar` | a safe deed works with a known 0.2 workaround (a coarser lock or an idiom), and belongs to a [0.3 pillar](ROADMAP-0.3.md#3-the-03-plan): auto-coarsening, canonical lowering, path scaling | add no one-off rule; link the workaround and count how often it comes up, to set 0.3's priorities |
| `P3: dx-docs` | an unclear diagnostic, an idiom missing from [ONBOARDING.md](ONBOARDING.md), or a small API nit | batch periodically |
