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

/// Microseconds in one UTC calendar day.
const DAY_MICROS: i64 = 86_400_000_000;

/// A UTC calendar day stored as PostgreSQL `DATE` (represented internally as microseconds at
/// `00:00:00 UTC` since the Unix epoch `1970-01-01`).
///
/// Implements [`Stored`] (`Ty::Date`) and [`Ordered`], so calendar dates can be stored in
/// `#[kind]` structs, passed in `#[derive(Request)]` / `#[derive(Answer)]` types, wrapped in
/// `#[derive(Stored)]` newtypes, and compared with `==`, `!=`, `<`, `<=`, `>`, `>=`, `.min()`,
/// and `.max()` inside deeds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub struct Date(pub i64);

impl Date {
    /// Constructs a [`Date`] from a proleptic Gregorian `(year, month, day)`.
    ///
    /// Panics if `month` is outside `1..=12` or `day` is outside `1..=31`.
    pub const fn from_ymd(year: i32, month: u8, day: u8) -> Self {
        assert!(month >= 1 && month <= 12, "month out of range 1..=12");
        assert!(day >= 1 && day <= 31, "day out of range 1..=31");
        // Howard Hinnant's civil-from-days inverse algorithm (proleptic Gregorian, exact for all i32 years).
        let y = year as i64 - if month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let m = month as i64;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        Date(days * DAY_MICROS)
    }

    /// Constructs a [`Date`] from whole days since `1970-01-01`.
    pub const fn from_unix_days(days: i64) -> Self {
        Date(days * DAY_MICROS)
    }

    /// Constructs a [`Date`] from microseconds at UTC midnight since `1970-01-01`.
    pub const fn from_micros(us: i64) -> Self {
        Date(us.div_euclid(DAY_MICROS) * DAY_MICROS)
    }

    /// Returns whole days since `1970-01-01`.
    pub const fn as_unix_days(self) -> i64 {
        self.0.div_euclid(DAY_MICROS)
    }

    /// Returns microseconds at UTC midnight since `1970-01-01`.
    pub const fn as_micros(self) -> i64 {
        self.0
    }

    /// Adds `days` calendar days to this date.
    pub const fn add_days(self, days: i64) -> Self {
        Date(self.0 + days * DAY_MICROS)
    }

    /// Returns the proleptic Gregorian `(year, month, day)`.
    pub const fn to_ymd(self) -> (i32, u8, u8) {
        let z = self.as_unix_days() + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = y + if m <= 2 { 1 } else { 0 };
        (year as i32, m as u8, d as u8)
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (y, m, d) = self.to_ymd();
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

impl Stored for Date {
    type Owned = Date;
    const TY: Ty = Ty::Date;

    fn to_value(&self) -> Value {
        Value::Int(self.0)
    }

    fn from_value(v: &Value) -> Option<Date> {
        v.as_int().map(Date)
    }
}

impl Ordered for Date {}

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
