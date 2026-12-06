# `mithaq`

**`mithaq`** is the Rust authoring crate for declaring data models, invariants, and transactional
**deeds** (commands) whose concurrency and failure behaviour are statically verified by the Lean 4
checker (`mithaq-check`) and run on a keeper (`mithaq-pg` for Postgres, `mithaq-sqlite` for SQLite).

## Quickstart

```rust
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Bank;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]
pub struct Cents(pub i64);

#[kind(in = Bank, stored_as = "accounts", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    #[key]
    pub id: AccountId,
    pub balance: Cents,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoAccount,
    Insufficient,
}

#[derive(Request)]
pub struct Withdraw {
    pub account: AccountId,
    pub amount: Cents,
}

#[deed]
pub fn withdraw(world: &World<Bank>, req: Withdraw) -> Result<Cents, Refuse> {
    let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
    world.ensure(acct.balance >= req.amount, Refuse::Insufficient)?;
    world.update(acct, |a| a.balance -= req.amount);
    Ok(acct.balance - req.amount)
}

app! {
    pub Bank {
        kinds: [Account],
        deeds: [withdraw],
    }
}
```

## Core Concepts

- **`#[store]` & `app!`**: Declare the store and assemble its kinds and deeds into one checked
  catalog and deployment.
- **`#[kind]`**: Plain Rust struct per stored table with `#[key]`, `#[unique]`,
  `#[unique(by = fn(f))]`, `#[reference(to = K, enforced)]`, `#[owner]`, `#[group]`,
  `#[check(expr, refuses = E::V)]`, and `ids = fresh | natural | store | counter(K::f)`.
- **`#[derive(Stored)]`, `Instant`, `#[derive(Finite)]`**: Typed domain newtypes
  (`#[stored(fresh | ordered | arithmetic)]`), timestamps (`Instant`), and small finite enums.
- **`#[derive(Request)]`, `#[derive(Answer)]`, `#[derive(Item)]`, `#[derive(Rejection)]`**:
  Plain Rust request/response boundaries, including nested structs, fixed arrays, enums with data,
  and `Vec<T>` request lists.
- **`#[deed]` & `#[deed_fn]`**: Plain Rust functions over `&World<Store>` supporting standard
  comparisons, `!`, `&&`/`||`, `if`, `match`/`if let`/`let .. else`, and compile-time typestate
  helpers, while rejecting `.unwrap()`/`.expect()` at compile time.
- **The handles & 5 verbs**: `Query`, `Rec`, `Sel`, `Group`/`Whole`/`Held` with `get`, `require`,
  `ensure`, `lock`/`lock_shared`/`hold`, `insert`/`insert_or_skip`/`insert_or_same`/`put`/
  `insert_each`/`put_each`, `update` (`+=`/`-=` vs `.set`), `delete`, and `snapshot`.
- **`#[opaque]`**: Pure Rust logic (hashing, normalization, pricing) held by the checker as read.
- **Effects in another store**: an outside store is declared on its type
  (`#[store(keeper = gateway, once_per_key, readable)] pub struct Payments;`); an effect is declared
  once with `impl hooks::Effect` (`type Step`, `type Mark`, and a `plan` such as
  `e.keep_asking(lease).done_by(confirm_payment)`), and a deed sends it with
  `world.send(PayForBooking, step, mark)`. An invalid plan is a compile error. See
  [ONBOARDING.md §11](../../docs/ONBOARDING.md#11-effects-in-another-store).
- **`mithaq::hooks`**: Escape hatches for high-contention sharded pools (`hooks::Pool`) and typed
  state machines (`hooks::state_machine`). `hooks::OutboxEntry` is deprecated for `hooks::Effect`.

## Thread-Local Trace State

Static tracing keeps its active state in thread-local storage: one trace runs per thread, and
traced handles (`Val<T>`, `Rec<K>`, `Sel<K>`, `Group<K>`) are `!Send` and never leave a deed.
Callers pass and receive plain Rust structs (`Withdraw`, `Cents`, `Refuse`).

## MSRV

- **MSRV:** Rust 1.82 (`rust-version = "1.82"`).
