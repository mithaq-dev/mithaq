//! Procedural macros for **Mithaq 0.2**.
//!
//! All author-facing macros are re-exported from `mithaq` and `mithaq::prelude`:
//!
//! | Macro | Role |
//! |---|---|
//! | [`macro@store`] | Declares the application's store (`#[store(keeper = postgres)]`) |
//! | [`macro@kind`] | Declares a stored record kind on a plain Rust struct |
//! | [`macro@deed`] | Declares a transactional deed on a plain Rust function |
//! | [`macro@deed_fn`] | Declares a helper function or method callable from `#[deed]` |
//! | [`macro@opaque`] | Wraps a pure Rust function whose body is opaque to the checker |
//! | [`app!`] | Assembles a store's schema, catalog, and constraints |
//! | [`Stored`] | Derives `Stored` (plus `Ordered`, `Arithmetic`, `FreshId`) on a newtype |
//! | [`Request`] | Derives `Request` on a plain struct or enum with data |
//! | [`Item`] | Derives `Item` for elements of a `Vec<I>` request list |
//! | [`Answer`] | Derives `Answer` (plus `A::new()` typestate builder) on a plain struct |
//! | [`Finite`] | Derives `Finite` + `Stored` on a unit-variant enum stored as text |
//! | [`Rejection`] | Derives `Rejection` on a deed's refusal enum |
//!
//! Advanced hooks (`#[message]`, `#[state_machine]`, `#[state_of]`, `#[derive(Payload)]`) are
//! re-exported under `mithaq::hooks`.

#![warn(missing_docs)]

use proc_macro::TokenStream;

mod deed;
mod derives;
mod machine;
mod records;
mod schema;
mod sites;
mod util;

/// Declares an application store (consistency boundary / arena) on a unit struct.
///
/// # Arguments
///
/// - `keeper = postgres` (default), `memory` or `sqlite`: the database. Any other keeper
///   (`keeper = gateway`) makes it an **outside store**, the store an effect writes to, whose
///   adapter is given at startup (`Shop::connect(pool).with(adapter)`).
/// - `arena = "Name"` (optional): the arena's name. It defaults to `"Records"` for the database
///   and to the type's name for an outside store.
/// - On an outside store, what it promises (the design relies on each; its adapter's offer must
///   give each, or the application refuses to start):
///   - `once_per_key`: a second request with the same key does nothing new;
///   - `readable`: its records can be read back;
///   - `written_once`: key-addressed, a write over an existing key is refused;
///   - `honours_deadline`: no first commit after the deadline a request names;
///   - `cancel_wins`: a cancel by the key refuses a later create;
///   - `version_match`: a write may name the version it read, and lands only while that version
///     is the stored one (`If-Match`).
///     The design credits it in two shapes: a deed deciding in the store that replaces the one
///     record it read, sent at the version read (its read-set validation); and a step replacing a
///     record a deed read as a snapshot, at the version read (kept where the step lands).
///
///   Three of them allow an effect's answer to silence (`mithaq::hooks::Effect`): `once_per_key`
///   allows `e.keep_asking(..)`, `honours_deadline` with `once_per_key` or `readable` (the store
///   can still tell after the deadline what it did) allows `e.give_up_after(..)`, and `cancel_wins`
///   allows `e.cancel_first()`; elsewhere each is a compile error.
///
/// Pair `#[store]` with `#[kind(in = MyStore, ..)]`, `#[deed]`, and [`app!`].
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[store(keeper = postgres)]
/// pub struct Venue;
///
/// // the arena `Payments`
/// #[store(keeper = gateway, once_per_key, readable)]
/// pub struct Payments;
/// ```
#[proc_macro_attribute]
pub fn store(attr: TokenStream, item: TokenStream) -> TokenStream {
    schema::store(attr, item)
}

/// Declares a stored record kind on a **plain Rust struct**.
///
/// The struct itself stays completely plain (usable directly in fixtures, tests, and domain
/// code). `#[kind]` generates:
///
/// - `K::key(..)` — primary-key `Query` (single or tuple for composite keys)
/// - `K::by_<unique>(..)` — lookup query for each `#[unique]` field, struct `#[unique(a, b)]`, or
///   `#[unique(by = fn(f))]`
/// - `K::all()` — query over every record of `K` (use with `world.lock(K::all())` or
///   `world.lock_shared(K::all())` for a whole-kind lock)
/// - `K::group(v)` — query over one `#[group]` partition (use with `world.lock(K::group(v))` to
///   hold the whole group even when narrowed by `.filter(..)`)
/// - `K::filter(|r| ..)` — filtered selection query (via `Filter`)
/// - `K::new()` — compile-time typestate record builder (all required fields must be set;
///   `Option<T>` fields default to `None`; `#[owner]` fields are filled automatically by
///   `group.insert(..)`)
/// - `K::<field>` — typed field tokens (`Field<K, T>`) for `.order_by(K::f)` and `.sum(K::f)`
/// - `K::SCHEMA` / `KindSpec` — table name, uniques, foreign-key references, and `#[check(..)]`
///   constraints collected automatically by [`app!`]
///
/// # Attribute arguments
///
/// - `in = Store` (required): the `#[store]` type that holds this kind.
/// - `stored_as = "table_name"` (optional; defaults to `snake_case` of struct name): backing table.
/// - `ids = fresh | natural | store | counter(CounterKind::field)` (optional; required for any
///   kind inserted by a deed):
///   - `fresh`: callers mint a fresh id per insert and never reuse deleted ids; requires a single
///     `#[key]` field whose type is `#[stored(fresh)]` (enforced at compile time).
///   - `natural`: natural, composite, or caller-derived key that may reappear after delete.
///   - `store`: generated by the store (sequence / identity).
///   - `counter(Kind::field)`: drawn from a counter field incremented in the same deed.
///
/// # Struct attributes (above `#[kind]` or below it)
///
/// - `#[unique(a, b)]`: composite unique key; generates `K::by_a_and_b(a, b)`.
/// - `#[unique(by = normalize(email))]`: expression unique backed by an `#[opaque]` function;
///   generates `K::by_email(email)`.
/// - `#[unique(a, when = cond)]`: partial unique index.
/// - `#[index(a, b)]`: adapter index hint (ignored by the proof checker).
/// - `#[check(expr, refuses = Refuse::Variant)]`: record-level invariant checked at commit
///   (e.g. `#[check(used <= cap, refuses = Refuse::BelowUsed)]`), automatically wired into
///   [`app!`].
///
/// # Field attributes
///
/// - `#[key]`: primary key column (mark multiple fields for a composite key).
/// - `#[unique]`: single-column unique key; generates `K::by_<field>(v)`.
/// - `#[reference(to = Target)]`, `#[reference(to = Target, enforced)]`,
///   `#[reference(to = Target, enforced, deferred)]`, or `#[reference(to = Target, may_be_gone)]`:
///   declares a foreign-key reference. The field type must match `Target`'s key type (enforced at
///   compile time). `enforced` tells both the checker and Postgres startup schema verification
///   that the database enforces the FK constraint.
/// - `#[owner]`: marks the owning parent reference; owned kinds cannot be written directly (compile
///   error naming the owner) and must be written through `owner.owned::<Child>()` after holding
///   the owner with `world.hold(Owner::key(..))` or `world.lock(Owner::key(..))`.
/// - `#[group]`: marks a grouping column for `K::group(v)` explicit group locking.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[kind(in = Venue, stored_as = "coupons")]
/// #[check(used <= cap, refuses = Refuse::BelowUsed)]
/// #[derive(Debug, Clone, PartialEq, Eq)]
/// pub struct Coupon {
///     #[key]
///     pub id: CouponId,
///     pub cap: i64,
///     pub used: i64,
///     pub amount_off: Cents,
/// }
///
/// #[kind(in = Venue, stored_as = "bookings", ids = fresh)]
/// #[derive(Debug, Clone, PartialEq, Eq)]
/// pub struct Booking {
///     #[key]
///     pub id: BookingId,
///     #[reference(to = Room, enforced)]
///     pub room_id: RoomId,
///     pub day: i64,
///     #[reference(to = Wallet, enforced)]
///     pub user_id: UserId,
///     pub paid: Cents,
///     #[reference(to = Coupon, enforced)]
///     pub coupon_id: Option<CouponId>,
/// }
/// ```
#[proc_macro_attribute]
pub fn kind(attr: TokenStream, item: TokenStream) -> TokenStream {
    schema::kind(attr, item)
}

/// Declares a transactional **deed** on a plain Rust function.
///
/// Signature:
/// `pub fn my_deed(world: &World<MyStore>, req: MyRequest) -> Result<MyAnswer, MyRejection>`
///
/// Outside the function, `MyRequest` and `MyAnswer` are plain Rust types. Inside the body, `req`
/// has type `Sym<MyRequest>` (each stored field is a `Val<T>`) and `Ok(..)` expects `Sym<MyAnswer>`
/// (construct with `rec!(MyAnswer { .. })`, `MyAnswer::new()...build()`, or `Ok(())`). The
/// function's name also becomes a unit struct value passed to `app! { .. deeds: [my_deed] }` and
/// `app.run(my_deed, MyRequest { .. }).await?`.
///
/// # Attribute arguments
///
/// - `isolation = planned` (default) or `isolation = serializable`: runs this deed under Postgres
///   `SERIALIZABLE` (SSI). Note: `Store::connect` and `Catalog::check_isolation` refuse mixing a
///   `serializable` deed with any `planned` deed that writes a kind it reads.
/// - `trace = cover` (default) or `trace = paths`: controls symbolic trace exploration mode.
///
/// # The six constructs rewritten inside `#[deed]` (and `#[deed_fn]`)
///
/// Every other Rust construct is untouched, and every rewritten call preserves the original span:
///
/// 1. Comparisons `==`, `!=`, `<`, `<=`, `>`, `>=` → `mithaq::ops::{eq, ne, lt, le, gt, ge}`
///    (`bool` on plain values, lazy `Cond` on `Val<T>`).
/// 2. Negation `!c` → `mithaq::ops::not(c)`.
/// 3. Logical `&&` / `||` → `mithaq::ops::{and, or}` (lazy `Cond` tree on `Cond`, normal
///    short-circuit on `bool`).
/// 4. `if c`, `else if c`, and `match` arm guards → `mithaq::ops::decide(c)` (asked once at that
///    line).
/// 5. `match e`, `if let P = e`, `let P = e else { .. }` → `mithaq::ops::Scrutinee` (asks once
///    for `Val<Option<T>>`, `Val<Finite>`, or request enums; passes plain values through).
///    `match &x` is left as written.
/// 6. `.unwrap()` / `.expect(..)` → **compile error** (refuse explicitly with
///    `world.require(.., Refuse::..)?` or `.ok_or(Refuse::..)?`).
///
/// In addition, `world.ensure(cond, rej)?` and `world.require(query, rej)?` become site-keyed
/// decisions (no precondition enum needed) whose reads and questions are attributed to that exact
/// source line.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[deed]
/// pub fn book_room(world: &World<Venue>, req: BookRoom) -> Result<Booked, Refuse> {
///     let room = world.require(Room::key(req.room), Refuse::NoRoom)?;
///     world.ensure(room.open, Refuse::RoomClosed)?;
///     let same_day = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
///     world.ensure(same_day.is_empty(), Refuse::Taken)?;
///     let wallet = world.require(Wallet::key(req.user), Refuse::NoWallet)?;
///     world.ensure(wallet.balance >= room.price, Refuse::Insufficient)?;
///     world.update(wallet, |w| w.balance -= room.price);
///     world.insert(
///         Booking::new()
///             .id(req.booking)
///             .room_id(req.room)
///             .day(req.day)
///             .user_id(req.user)
///             .paid(room.price),
///     );
///     Ok(rec!(Booked { paid: room.price }))
/// }
/// ```
#[proc_macro_attribute]
pub fn deed(attr: TokenStream, item: TokenStream) -> TokenStream {
    deed::deed(attr, item)
}

/// Declares a helper function or method callable from any `#[deed]` in the same store.
///
/// Performs the same rewrites as [`macro@deed`], retypes `world: &World<MyStore>` to a
/// generic `&World<D>` for any deed `D` in `MyStore`, widens concrete `Val<T>` and `Cond`
/// parameters to `impl IntoVal<T>` (so callers can pass either `Val<T>` / `Cond` or plain
/// literals like `"alltime"`, `0`, `false`, `Status::Active`, `Cents(5)`), coerces plain return
/// values for `-> Val<T>`, `-> Cond`, `-> Sym<T>`, and `-> Result<Sym<A>, E>` /
/// `-> Result<Val<T>, E>` (so `return false;`, `Ok(Status::Active)`, and `Ok(None)` work directly),
/// and automatically discovers write sites when called.
///
/// # Passing requests, items, and returning answers
///
/// Unlike `#[deed]`, a `#[deed_fn]` can accept any mix of plain Rust values (`bool`, `usize`,
/// `&str`, typestate guards) and traced Mithaq values. To accept a `#[derive(Request)]` or
/// `#[derive(Item)]` value or return a `#[derive(Answer)]` directly from a deed, spell the
/// symbolic twin with `Sym<T>` (in `mithaq::prelude::*`, equal to `MyReqSym` /
/// `MyItemSym` / `MyAnsSym`):
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[deed_fn]
/// pub fn process_order(
///     world: &World<Venue>,
///     req: Sym<PlaceOrder>,
///     line: Sym<OrderLine>,
/// ) -> Result<Sym<Placed>, Refuse> {
///     let item = world.require(Item::key(line.item_id), Refuse::NoItem)?;
///     world.ensure(item.stock >= line.qty, Refuse::OutOfStock)?;
///     world.update(item, |i| i.stock -= line.qty);
///     Ok(rec!(Placed { total: item.price * line.qty }))
/// }
///
/// #[deed_fn]
/// pub fn can_transition(cur: Val<Status>, next: Status, recoverable: Cond) -> Cond {
///     if cur == Status::Closed {
///         return false;
///     }
///     if recoverable { true } else { cur != next }
/// }
/// ```
///
/// Also ideal for linear/typestate helpers (such as a `Funded` proof token checked once and
/// consumed once by `.charge(world)`):
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// pub struct Funded {
///     wallet: Rec<Wallet>,
///     amount: Val<Cents>,
/// }
///
/// #[deed_fn]
/// pub fn funded(world: &World<Venue>, user: Val<UserId>, amount: Val<Cents>) -> Result<Funded, Refuse> {
///     let wallet = world.require(Wallet::key(user), Refuse::NoWallet)?;
///     world.ensure(wallet.balance >= amount, Refuse::Insufficient)?;
///     Ok(Funded { wallet, amount })
/// }
///
/// impl Funded {
///     #[deed_fn]
///     pub fn charge(self, world: &World<Venue>) {
///         world.update(self.wallet, |w| w.balance -= self.amount);
///     }
/// }
/// ```
#[proc_macro_attribute]
pub fn deed_fn(attr: TokenStream, item: TokenStream) -> TokenStream {
    deed::deed_fn(attr, item)
}

/// Wraps a pure Rust function whose body is opaque to the static checker.
///
/// Write the function with plain Rust parameter and return types (`fn fold_code(s: &str) -> String`).
/// Inside a deed, calling `fold_code(req.code)` accepts `Val<String>` / `&str` / `String` and
/// returns `Val<String>`. While tracing, Mithaq records the call symbolically without inspecting
/// the body; at request time it runs the plain Rust function on the concrete values.
///
/// An `#[opaque]` function can also back an expression unique index:
/// `#[unique(by = fold_code(code))]`.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[opaque]
/// pub fn normalize_handle(s: &str) -> String {
///     s.trim().to_ascii_lowercase()
/// }
/// ```
#[proc_macro_attribute]
pub fn opaque(attr: TokenStream, item: TokenStream) -> TokenStream {
    deed::opaque(attr, item)
}

/// Assembles a store's complete application specification (`AppSpec`): schema, catalog,
/// constraints, and isolation validation.
///
/// Generates `Store::schema()`, `Store::catalog()`, and `Store::validate_isolation()` on the
/// store type, enabling `Store::in_memory()` (from `mithaq-runtime`) and `Store::connect(pool)`
/// / `Store::deployment()` (from `mithaq-pg`).
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// app! {
///     pub Venue {
///         kinds: [User, Wallet, Room, Coupon, Booking],
///         deeds: [open_wallet, top_up_wallet, book_room, cancel_booking],
///     }
/// }
/// ```
#[proc_macro]
pub fn app(input: TokenStream) -> TokenStream {
    schema::app(input)
}

/// Derives `Stored` (plus `Request`, `Answer`, `HasSym`, and equality/ordering operators) for a
/// single-field domain newtype wrapping `i64`, `String`, `Instant`, or `uuid::Uuid` (with
/// `mithaq`'s `uuid` feature).
///
/// A plain `String` newtype defaults to `Ty::Text` (regular text column). Mark it `#[stored(key)]`
/// (or `#[stored(uuid)]` / `#[stored(fresh)]`) when it maps to a PostgreSQL `uuid` key column.
///
/// # Optional `#[stored(..)]` flags
///
/// - `#[stored(fresh)]`: marks an id type whose callers mint a fresh, never-reused id per insert
///   (required for `#[kind(.., ids = fresh)]`; implies `Ty::Key` on `String` newtypes).
/// - `#[stored(key)]` / `#[stored(uuid)]`: marks a `String` newtype as a PostgreSQL `uuid` key
///   (`Ty::Key`) without implying `FreshId`.
/// - `#[stored(ordered)]`: implements `Ordered`, enabling `<`, `<=`, `>`, `>=`, `.min()`, `.max()`
///   (for `i64` or `Instant` newtypes).
/// - `#[stored(arithmetic)]`: implies `ordered` and implements `Arithmetic`, enabling `+`, `-`,
///   `*`, `/`, unary `-`, `+=`, and `-=` (for `i64` newtypes).
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
/// pub struct UserId(pub i64);
///
/// #[derive(Stored, Clone, Debug, PartialEq, Eq)]
/// #[stored(fresh)]
/// pub struct BookingId(pub String);
///
/// #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
/// #[stored(arithmetic)]
/// pub struct Cents(pub i64);
/// ```
#[proc_macro_derive(Stored, attributes(stored))]
pub fn derive_stored(item: TokenStream) -> TokenStream {
    deed::stored(item)
}

/// Derives `Request` and `HasSym` for a plain deed request struct or enum with data.
///
/// Supported field types include:
/// - Stored scalars (`i64`, `bool`, `String`, `Instant`, `Option<T>`, `#[derive(Stored)]`
///   newtypes, `#[derive(Finite)]` enums)
/// - Nested `#[derive(Request)]` structs
/// - Fixed-size arrays `[T; N]`
/// - Enums with data (matched inside `#[deed]` with ordinary `match req.choice { .. }`)
/// - Request lists `Vec<I>` where `I: Item` (`#[derive(Item)]`)
///
/// A field marked `#[logged]` is told to the service's observer (`Outcome::logged`, by name, in
/// order); an unmarked field never is.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[derive(Request)]
/// pub struct BookRoom {
///     #[logged]
///     pub booking: BookingId,
///     pub room: RoomId,
///     pub day: i64,
///     pub user: UserId,
///     pub coupon: Option<CouponId>,
/// }
/// ```
#[proc_macro_derive(Request, attributes(logged))]
pub fn derive_request(item: TokenStream) -> TokenStream {
    deed::request(item, false)
}

/// Derives `Item` (and `Request`) for an element struct or enum with data inside a request
/// `Vec<I>` list.
///
/// Inside a deed, a `Vec<Line>` field appears as `List<Line>`, which can be iterated with
/// `for line in req.lines { .. }` or passed directly to `world.insert_each`, `world.put_each`,
/// or `group.replace_with`.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[derive(Item)]
/// pub struct OrderLine {
///     pub item_id: ItemId,
///     pub qty: i64,
/// }
///
/// #[derive(Request)]
/// pub struct PlaceOrder {
///     pub lines: Vec<OrderLine>,
/// }
/// ```
#[proc_macro_derive(Item)]
pub fn derive_item(item: TokenStream) -> TokenStream {
    deed::request(item, true)
}

/// Derives `Answer`, `HasSym`, and a compile-time typestate builder (`Answer::new()`) for a plain
/// deed answer struct.
///
/// Inside a deed, construct the symbolic answer with `rec!(Booked { paid })` or
/// `Booked::new().paid(paid).build()`. Callers of `app.run(deed, req).await?` receive the plain
/// `Booked` struct back.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[derive(Answer, Debug, PartialEq, Eq)]
/// pub struct Booked {
///     pub paid: Cents,
/// }
/// ```
#[proc_macro_derive(Answer)]
pub fn derive_answer(item: TokenStream) -> TokenStream {
    deed::answer(item)
}

/// Derives `Finite` and `Stored` for a unit-variant enum stored as `snake_case` text.
///
/// Inside a deed, `Val<Status>` supports `==` / `!=` against plain `Status::Active` variants and
/// exhaustive `match rec.status { Status::Active => .., Status::Closed => .. }`.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
/// pub enum Status {
///     Active,
///     Closed,
/// }
/// ```
#[proc_macro_derive(Finite)]
pub fn derive_finite(item: TokenStream) -> TokenStream {
    derives::finite(item)
}

/// Derives `Rejection` for a deed's refusal enum.
///
/// Every variant name is its wire refusal code. Optional `#[from(OtherErr)]`,
/// `#[from(OtherErr, prefix = Prefix)]`, `#[from(OtherErr::Var)]`, and `#[from_skip]` attributes
/// generate `From<OtherErr>` conversions.
///
/// # Example
///
/// ```rust,ignore
/// use mithaq::prelude::*;
///
/// #[derive(Debug, PartialEq, Eq, Rejection)]
/// pub enum Refuse {
///     NoRoom,
///     RoomClosed,
///     Taken,
///     Insufficient,
/// }
/// ```
#[proc_macro_derive(Rejection, attributes(from, from_skip))]
pub fn derive_rejection(item: TokenStream) -> TokenStream {
    derives::rejection(item)
}

/// Declares a fire-and-forget post-commit message kind (advanced hook; re-exported under
/// `mithaq::hooks`).
#[proc_macro_attribute]
pub fn message(attr: TokenStream, item: TokenStream) -> TokenStream {
    records::message(attr, item)
}

/// Derives structured JSON payload encoding for an outbox/message shape (advanced hook;
/// re-exported under `mithaq::hooks`).
#[proc_macro_derive(Payload, attributes(stored_as, payload, given))]
pub fn payload(item: TokenStream) -> TokenStream {
    derives::payload(item)
}

/// Declares a state machine on an enum (advanced hook; re-exported under `mithaq::hooks`).
#[proc_macro_attribute]
pub fn state_machine(attr: TokenStream, item: TokenStream) -> TokenStream {
    machine::state_machine(attr, item)
}

/// Declares a derived state function on a kind (advanced hook; re-exported under
/// `mithaq::hooks`).
#[proc_macro_attribute]
pub fn state_of(attr: TokenStream, item: TokenStream) -> TokenStream {
    machine::state_of(attr, item)
}
