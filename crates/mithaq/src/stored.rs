//! Plain Rust boundary types that can live inside [`Val<T>`](crate::Val).

use crate::model::Value;
use crate::values::Ty;

/// A plain Rust type that can cross a deed boundary and be represented inside [`Val<T>`](crate::Val).
///
/// Built-in implementations cover `i64`, `bool`, `String`, `&str` (whose canonical owned type is
/// `String`), and `Option<T>`. Domain newtypes (e.g. `RoomId(pub i64)`, `Cents(pub i64)`,
/// `BookingId(pub String)`) implement `Stored` with `#[derive(Stored)]` (`#[stored(ordered)]`,
/// `#[stored(arithmetic)]`, `#[stored(fresh)]`), or [`stored_newtype!`](crate::stored_newtype).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be stored in a `mithaq::Val`",
    label = "use a plain stored type (`i64`, `bool`, `String`, `Option<T>`) or implement `mithaq::Stored`"
)]
pub trait Stored: Sized {
    /// The canonical owned type stored inside [`Val<Self::Owned>`](crate::Val).
    ///
    /// For owned types (`i64`, `bool`, `String`, `Option<T>`, domain newtypes), `Owned = Self`.
    /// For `&str`, `Owned = String`.
    type Owned: Stored<Owned = Self::Owned> + 'static;

    /// Storage type tag used by the tracer and planner.
    const TY: Ty;

    /// Whether this type is nullable (`Option<T>`).
    #[doc(hidden)]
    const OPTIONAL: bool = false;

    /// Converts a concrete Rust value into Mithaq's wire [`Value`].
    fn to_value(&self) -> Value;

    /// Converts a Mithaq wire [`Value`] back into the canonical owned Rust type.
    fn from_value(v: &Value) -> Option<Self::Owned>;

    /// All values of a few-valued type (`bool`, `Option<T>`, `Finite` enums); empty otherwise.
    fn domain() -> Vec<Value> {
        vec![]
    }

    /// Builds `l == r` as a lazy [`Cond`](crate::Cond).
    ///
    /// Defaults to a direct `CmpOp::Eq` comparison; overridden on `Option<T>` to guard nulls
    /// so comparing two `Val<Option<T>>` values never triggers an unguarded read (`M0101`).
    #[doc(hidden)]
    fn eq_cond(l: crate::model::Expr, r: crate::model::Expr) -> crate::val::Cond {
        crate::val::cmp_cond(l, crate::model::CmpOp::Eq, r)
    }
}

/// Marker trait for stored types that support ordering (`<`, `<=`, `>`, `>=`, `.min()`, `.max()`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not support ordered comparisons inside a deed",
    label = "implement `mithaq::Ordered` for ordered numeric/temporal types"
)]
pub trait Ordered: Stored<Owned = Self> + 'static {}

/// Marker trait for stored numeric types that support arithmetic (`+`, `-`, `*`, `/`, unary `-`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not support arithmetic inside a deed",
    label = "implement `mithaq::Arithmetic` for numeric types such as `i64` or `Cents`"
)]
pub trait Arithmetic: Ordered {}

impl Stored for i64 {
    type Owned = i64;
    const TY: Ty = Ty::Int;

    fn to_value(&self) -> Value {
        Value::Int(*self)
    }

    fn from_value(v: &Value) -> Option<i64> {
        v.as_int()
    }
}

impl Ordered for i64 {}
impl Arithmetic for i64 {}

impl Stored for bool {
    type Owned = bool;
    const TY: Ty = Ty::Bool;

    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }

    fn from_value(v: &Value) -> Option<bool> {
        v.as_bool()
    }

    fn domain() -> Vec<Value> {
        vec![Value::Bool(true), Value::Bool(false)]
    }
}

impl Stored for String {
    type Owned = String;
    const TY: Ty = Ty::Text;

    fn to_value(&self) -> Value {
        Value::Text(self.clone())
    }

    fn from_value(v: &Value) -> Option<String> {
        match v {
            Value::Text(s) => Some(s.clone()),
            _ => None,
        }
    }
}

impl Stored for &str {
    type Owned = String;
    const TY: Ty = Ty::Text;

    fn to_value(&self) -> Value {
        Value::Text((*self).to_string())
    }

    fn from_value(v: &Value) -> Option<String> {
        String::from_value(v)
    }
}

impl<T: Stored<Owned = T> + 'static> Stored for Option<T> {
    type Owned = Option<T>;
    const TY: Ty = T::TY;
    const OPTIONAL: bool = true;

    fn to_value(&self) -> Value {
        match self {
            None => Value::Null,
            Some(inner) => inner.to_value(),
        }
    }

    fn from_value(v: &Value) -> Option<Option<T>> {
        match v {
            Value::Null => Some(None),
            other => T::from_value(other).map(Some),
        }
    }

    fn domain() -> Vec<Value> {
        let mut d = vec![Value::Null];
        d.extend(T::domain());
        d
    }

    fn eq_cond(l: crate::model::Expr, r: crate::model::Expr) -> crate::val::Cond {
        crate::val::opt_eq_cond(l, r)
    }
}

/// A UTC timestamp in microseconds since the Unix epoch (`1970-01-01T00:00:00Z`), stored as
/// `TIMESTAMPTZ` in Postgres.
///
/// Implements [`Stored`] (`Ty::Instant`) and [`Ordered`], so timestamps can be stored in
/// `#[kind]` structs, passed in `#[derive(Request)]` / `#[derive(Answer)]` types, and compared
/// with `==`, `!=`, `<`, `<=`, `>`, `>=`, `.min()`, and `.max()` inside deeds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub struct Instant(pub i64);

impl Instant {
    /// Constructs an [`Instant`] from microseconds since the Unix epoch.
    pub const fn from_micros(us: i64) -> Self {
        Instant(us)
    }

    /// Constructs an [`Instant`] from whole seconds since the Unix epoch.
    pub const fn from_secs(secs: i64) -> Self {
        Instant(secs * 1_000_000)
    }

    /// Returns microseconds since the Unix epoch.
    pub const fn as_micros(self) -> i64 {
        self.0
    }

    /// Adds `secs` whole seconds to this timestamp.
    pub const fn add_secs(self, secs: i64) -> Self {
        Instant(self.0 + secs * 1_000_000)
    }

    /// Subtracts `secs` whole seconds from this timestamp.
    pub const fn sub_secs(self, secs: i64) -> Self {
        Instant(self.0 - secs * 1_000_000)
    }

    /// Returns the current wall-clock UTC timestamp.
    pub fn now() -> Self {
        let us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0);
        Instant(us)
    }
}

impl Stored for Instant {
    type Owned = Instant;
    const TY: Ty = Ty::Instant;

    fn to_value(&self) -> Value {
        Value::Int(self.0)
    }

    fn from_value(v: &Value) -> Option<Instant> {
        v.as_int().map(Instant)
    }
}

impl Ordered for Instant {}

#[cfg(feature = "uuid")]
impl Stored for uuid::Uuid {
    type Owned = uuid::Uuid;
    const TY: Ty = Ty::Key;

    fn to_value(&self) -> Value {
        Value::Text(self.to_string())
    }

    fn from_value(v: &Value) -> Option<uuid::Uuid> {
        match v {
            Value::Text(s) => uuid::Uuid::parse_str(s).ok(),
            _ => None,
        }
    }
}

/// Marker for an id a caller mints fresh and never reuses (`#[stored(fresh)]`): the only key
/// type `ids = fresh` will accept.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a fresh id",
    label = "mark the key type `#[stored(fresh)]` if callers mint it fresh and never reuse it"
)]
pub trait FreshId: Stored {}
