//! Overloaded operator and control-flow lowering target for `#[deed]` and `#[deed_fn]`.
//!
//! Every function in this module accepts **both** plain Rust operands (preserving standard Rust
//! semantics, including short-circuiting `&&`/`||`) and [`Val<T>`] / [`Cond`]
//! operands (building lazy condition trees without asking the tracer, and asking once at
//! [`decide`] or [`case`]).

use crate::model::{CmpOp, Expr, Value};
use crate::values::Finite;

use crate::stored::{Date, Instant, Ordered, Stored};
use crate::val::{cmp_cond, lit, CaseVal, Cond, IntoVal, Val};

pub use crate::val::NoneValue;

// ---------------------------------------------------------------------------
// Equality: ops::eq / ops::ne
// ---------------------------------------------------------------------------

/// Trait backing [`eq`] and [`ne`].
///
/// Implemented generically for all plain Rust `PartialEq<R>` types (returning `bool`) and for
/// [`Val<T>`] operands (returning [`Cond`] without asking the tracer). Because `Val<T>`
/// intentionally omits `PartialEq`, these implementations never overlap.
pub trait EqOp<Rhs: ?Sized> {
    /// `bool` for plain Rust operands; [`Cond`] when an operand is a [`Val`].
    type Output;
    /// Evaluates `self == rhs`.
    fn op_eq(&self, rhs: &Rhs) -> Self::Output;
    /// Evaluates `self != rhs`.
    fn op_ne(&self, rhs: &Rhs) -> Self::Output;
}

impl<L: PartialEq<R> + ?Sized, R: ?Sized> EqOp<R> for L {
    type Output = bool;
    fn op_eq(&self, rhs: &R) -> bool {
        self == rhs
    }
    fn op_ne(&self, rhs: &R) -> bool {
        self != rhs
    }
}

impl<T: Stored<Owned = T> + 'static> EqOp<Val<T>> for Val<T> {
    type Output = Cond;
    fn op_eq(&self, rhs: &Val<T>) -> Cond {
        T::eq_cond(self.to_expr(), rhs.to_expr())
    }
    fn op_ne(&self, rhs: &Val<T>) -> Cond {
        self.op_eq(rhs).not()
    }
}

macro_rules! eq_val_plain {
    ($($t:ty),* $(,)?) => {$(
        impl EqOp<$t> for Val<$t> {
            type Output = Cond;
            fn op_eq(&self, rhs: &$t) -> Cond {
                cmp_cond(self.to_expr(), CmpOp::Eq, Expr::Lit(rhs.to_value()))
            }
            fn op_ne(&self, rhs: &$t) -> Cond {
                self.op_eq(rhs).not()
            }
        }
        impl EqOp<Val<$t>> for $t {
            type Output = Cond;
            fn op_eq(&self, rhs: &Val<$t>) -> Cond {
                cmp_cond(Expr::Lit(self.to_value()), CmpOp::Eq, rhs.to_expr())
            }
            fn op_ne(&self, rhs: &Val<$t>) -> Cond {
                self.op_eq(rhs).not()
            }
        }
    )*};
}

eq_val_plain!(i64, bool, String, Instant, Date);
#[cfg(feature = "uuid")]
eq_val_plain!(uuid::Uuid);

/// Borrowed conversion into [`Val<T>`] for optional equality (`opt == Some(val)` / `opt == Some(plain)`).
pub trait IntoValRef<T: Stored<Owned = T> + 'static> {
    /// Converts `&self` into a run-scoped [`Val<T>`].
    fn ref_into_val(&self) -> Val<T>;
}

impl<T: Stored<Owned = T> + 'static> IntoValRef<T> for Val<T> {
    fn ref_into_val(&self) -> Val<T> {
        *self
    }
}

impl<T: Stored<Owned = T> + 'static> IntoValRef<T> for T {
    fn ref_into_val(&self) -> Val<T> {
        Val::from_expr(Expr::Lit(self.to_value()))
    }
}

impl IntoValRef<String> for &str {
    fn ref_into_val(&self) -> Val<String> {
        Val::from_expr(Expr::Lit(Value::Text((*self).to_string())))
    }
}

/// Guarded presence comparison for `Val<Option<T>> == Option<U>` (`opt == Some(val)`, `opt == None::<T>`):
/// checks `is_none()` for `None`, and `is_some() && inner == val` for `Some(val)` so nullable fields
/// are always guarded against `unguardedRead` (`M0101`).
impl<T: Stored<Owned = T> + 'static, U: IntoValRef<T>> EqOp<Option<U>> for Val<Option<T>> {
    type Output = Cond;
    fn op_eq(&self, rhs: &Option<U>) -> Cond {
        match rhs {
            None => self.is_none(),
            Some(v) => {
                let rhs_val = v.ref_into_val();
                self.is_some().and(cmp_cond(self.to_expr(), CmpOp::Eq, rhs_val.to_expr()))
            }
        }
    }
    fn op_ne(&self, rhs: &Option<U>) -> Cond {
        self.op_eq(rhs).not()
    }
}

/// Symmetric guarded presence comparison for `Option<U> == Val<Option<T>>`.
impl<T: Stored<Owned = T> + 'static, U: IntoValRef<T>> EqOp<Val<Option<T>>> for Option<U> {
    type Output = Cond;
    fn op_eq(&self, rhs: &Val<Option<T>>) -> Cond {
        rhs.op_eq(self)
    }
    fn op_ne(&self, rhs: &Val<Option<T>>) -> Cond {
        rhs.op_ne(self)
    }
}

/// Trait backing [`eq_none`] and [`ne_none`] for bare `opt == None` / `opt != None` without turbofish.
pub trait EqNoneOp {
    /// `bool` for plain `Option<T>`; [`Cond`] for [`Val<Option<T>>`] and [`OptSym`](crate::OptSym).
    type Output;
    /// Evaluates `self == None`.
    fn op_eq_none(&self) -> Self::Output;
    /// Evaluates `self != None`.
    fn op_ne_none(&self) -> Self::Output;
}

impl<T: Stored<Owned = T> + 'static> EqNoneOp for Val<Option<T>> {
    type Output = Cond;
    fn op_eq_none(&self) -> Cond {
        self.is_none()
    }
    fn op_ne_none(&self) -> Cond {
        self.is_some()
    }
}

impl<S> EqNoneOp for crate::sym::OptSym<S> {
    type Output = Cond;
    fn op_eq_none(&self) -> Cond {
        self.is_none()
    }
    fn op_ne_none(&self) -> Cond {
        self.is_some()
    }
}

impl<T> EqNoneOp for Option<T> {
    type Output = bool;
    fn op_eq_none(&self) -> bool {
        self.is_none()
    }
    fn op_ne_none(&self) -> bool {
        self.is_some()
    }
}

/// Lowering of `opt == None` / `None == opt` (avoids type-inference ambiguity on bare `None`).
pub fn eq_none<T: EqNoneOp + ?Sized>(lhs: &T) -> T::Output {
    lhs.op_eq_none()
}

/// Lowering of `opt != None` / `None != opt` (avoids type-inference ambiguity on bare `None`).
pub fn ne_none<T: EqNoneOp + ?Sized>(lhs: &T) -> T::Output {
    lhs.op_ne_none()
}

impl EqOp<&str> for Val<String> {
    type Output = Cond;
    fn op_eq(&self, rhs: &&str) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Eq, Expr::Lit(Value::Text((*rhs).to_string())))
    }
    fn op_ne(&self, rhs: &&str) -> Cond {
        self.op_eq(rhs).not()
    }
}

impl EqOp<str> for Val<String> {
    type Output = Cond;
    fn op_eq(&self, rhs: &str) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Eq, Expr::Lit(Value::Text(rhs.to_string())))
    }
    fn op_ne(&self, rhs: &str) -> Cond {
        self.op_eq(rhs).not()
    }
}

impl EqOp<Val<String>> for &str {
    type Output = Cond;
    fn op_eq(&self, rhs: &Val<String>) -> Cond {
        cmp_cond(Expr::Lit(Value::Text((*self).to_string())), CmpOp::Eq, rhs.to_expr())
    }
    fn op_ne(&self, rhs: &Val<String>) -> Cond {
        self.op_eq(rhs).not()
    }
}

impl EqOp<Val<String>> for str {
    type Output = Cond;
    fn op_eq(&self, rhs: &Val<String>) -> Cond {
        cmp_cond(Expr::Lit(Value::Text(self.to_string())), CmpOp::Eq, rhs.to_expr())
    }
    fn op_ne(&self, rhs: &Val<String>) -> Cond {
        self.op_eq(rhs).not()
    }
}

/// Lowering of `a == b`: returns `bool` on plain Rust values and [`Cond`] on [`Val<T>`] without
/// asking the tracer.
pub fn eq<L: EqOp<R> + ?Sized, R: ?Sized>(lhs: &L, rhs: &R) -> L::Output {
    lhs.op_eq(rhs)
}

/// Lowering of `a != b`: returns `bool` on plain Rust values and [`Cond`] on [`Val<T>`] without
/// asking the tracer.
pub fn ne<L: EqOp<R> + ?Sized, R: ?Sized>(lhs: &L, rhs: &R) -> L::Output {
    lhs.op_ne(rhs)
}

// ---------------------------------------------------------------------------
// Ordering: ops::lt / ops::le / ops::gt / ops::ge
// ---------------------------------------------------------------------------

/// Trait backing [`lt`], [`le`], [`gt`], and [`ge`].
///
/// Implemented generically for all plain Rust `PartialOrd<R>` types (returning `bool`) and for
/// [`Val<T>`] where `T: Ordered` (returning [`Cond`] without asking the tracer).
pub trait OrdOp<Rhs: ?Sized> {
    /// `bool` for plain Rust operands; [`Cond`] when an operand is a [`Val`].
    type Output;
    /// Evaluates `self < rhs`.
    fn op_lt(&self, rhs: &Rhs) -> Self::Output;
    /// Evaluates `self <= rhs`.
    fn op_le(&self, rhs: &Rhs) -> Self::Output;
    /// Evaluates `self > rhs`.
    fn op_gt(&self, rhs: &Rhs) -> Self::Output;
    /// Evaluates `self >= rhs`.
    fn op_ge(&self, rhs: &Rhs) -> Self::Output;
}

impl<L: PartialOrd<R> + ?Sized, R: ?Sized> OrdOp<R> for L {
    type Output = bool;
    fn op_lt(&self, rhs: &R) -> bool {
        self < rhs
    }
    fn op_le(&self, rhs: &R) -> bool {
        self <= rhs
    }
    fn op_gt(&self, rhs: &R) -> bool {
        self > rhs
    }
    fn op_ge(&self, rhs: &R) -> bool {
        self >= rhs
    }
}

impl<T: Ordered> OrdOp<Val<T>> for Val<T> {
    type Output = Cond;
    fn op_lt(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Lt, rhs.to_expr())
    }
    fn op_le(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Le, rhs.to_expr())
    }
    fn op_gt(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Gt, rhs.to_expr())
    }
    fn op_ge(&self, rhs: &Val<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Ge, rhs.to_expr())
    }
}

impl OrdOp<i64> for Val<i64> {
    type Output = Cond;
    fn op_lt(&self, rhs: &i64) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Lt, Expr::Lit(Value::Int(*rhs)))
    }
    fn op_le(&self, rhs: &i64) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Le, Expr::Lit(Value::Int(*rhs)))
    }
    fn op_gt(&self, rhs: &i64) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Gt, Expr::Lit(Value::Int(*rhs)))
    }
    fn op_ge(&self, rhs: &i64) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Ge, Expr::Lit(Value::Int(*rhs)))
    }
}

impl OrdOp<Val<i64>> for i64 {
    type Output = Cond;
    fn op_lt(&self, rhs: &Val<i64>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(*self)), CmpOp::Lt, rhs.to_expr())
    }
    fn op_le(&self, rhs: &Val<i64>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(*self)), CmpOp::Le, rhs.to_expr())
    }
    fn op_gt(&self, rhs: &Val<i64>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(*self)), CmpOp::Gt, rhs.to_expr())
    }
    fn op_ge(&self, rhs: &Val<i64>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(*self)), CmpOp::Ge, rhs.to_expr())
    }
}

impl OrdOp<Instant> for Val<Instant> {
    type Output = Cond;
    fn op_lt(&self, rhs: &Instant) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Lt, Expr::Lit(Value::Int(rhs.0)))
    }
    fn op_le(&self, rhs: &Instant) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Le, Expr::Lit(Value::Int(rhs.0)))
    }
    fn op_gt(&self, rhs: &Instant) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Gt, Expr::Lit(Value::Int(rhs.0)))
    }
    fn op_ge(&self, rhs: &Instant) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Ge, Expr::Lit(Value::Int(rhs.0)))
    }
}

impl OrdOp<Val<Instant>> for Instant {
    type Output = Cond;
    fn op_lt(&self, rhs: &Val<Instant>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Lt, rhs.to_expr())
    }
    fn op_le(&self, rhs: &Val<Instant>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Le, rhs.to_expr())
    }
    fn op_gt(&self, rhs: &Val<Instant>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Gt, rhs.to_expr())
    }
    fn op_ge(&self, rhs: &Val<Instant>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Ge, rhs.to_expr())
    }
}

impl OrdOp<Date> for Val<Date> {
    type Output = Cond;
    fn op_lt(&self, rhs: &Date) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Lt, Expr::Lit(Value::Int(rhs.0)))
    }
    fn op_le(&self, rhs: &Date) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Le, Expr::Lit(Value::Int(rhs.0)))
    }
    fn op_gt(&self, rhs: &Date) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Gt, Expr::Lit(Value::Int(rhs.0)))
    }
    fn op_ge(&self, rhs: &Date) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Ge, Expr::Lit(Value::Int(rhs.0)))
    }
}

impl OrdOp<Val<Date>> for Date {
    type Output = Cond;
    fn op_lt(&self, rhs: &Val<Date>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Lt, rhs.to_expr())
    }
    fn op_le(&self, rhs: &Val<Date>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Le, rhs.to_expr())
    }
    fn op_gt(&self, rhs: &Val<Date>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Gt, rhs.to_expr())
    }
    fn op_ge(&self, rhs: &Val<Date>) -> Cond {
        cmp_cond(Expr::Lit(Value::Int(self.0)), CmpOp::Ge, rhs.to_expr())
    }
}

/// Lowering of `a < b`.
pub fn lt<L: OrdOp<R> + ?Sized, R: ?Sized>(lhs: &L, rhs: &R) -> L::Output {
    lhs.op_lt(rhs)
}

/// Lowering of `a <= b`.
pub fn le<L: OrdOp<R> + ?Sized, R: ?Sized>(lhs: &L, rhs: &R) -> L::Output {
    lhs.op_le(rhs)
}

/// Lowering of `a > b`.
pub fn gt<L: OrdOp<R> + ?Sized, R: ?Sized>(lhs: &L, rhs: &R) -> L::Output {
    lhs.op_gt(rhs)
}

/// Lowering of `a >= b`.
pub fn ge<L: OrdOp<R> + ?Sized, R: ?Sized>(lhs: &L, rhs: &R) -> L::Output {
    lhs.op_ge(rhs)
}

// ---------------------------------------------------------------------------
// Boolean negation: ops::not
// ---------------------------------------------------------------------------

/// Trait backing [`not`].
pub trait NotOp {
    /// `bool` for `bool`; [`Cond`] for [`Cond`].
    type Output;
    /// Evaluates `!self`.
    fn op_not(self) -> Self::Output;
}

/// Plain Rust operands keep their own `!` (a `bool`'s negation, an integer's bitwise not).
impl<T: std::ops::Not> NotOp for T {
    type Output = T::Output;
    fn op_not(self) -> T::Output {
        !self
    }
}

impl NotOp for Cond {
    type Output = Cond;
    fn op_not(self) -> Cond {
        self.not()
    }
}

/// Lowering of `!c`: returns `bool` for `bool` and [`Cond`] for [`Cond`] without asking.
pub fn not<T: NotOp>(c: T) -> T::Output {
    c.op_not()
}

// ---------------------------------------------------------------------------
// Boolean conjunction / disjunction: ops::and / ops::or
// ---------------------------------------------------------------------------

/// Trait backing [`and`] and [`or`].
///
/// Short-circuits on plain `bool` operands; builds a lazy [`Cond`] tree without asking on
/// [`Cond`] operands.
pub trait LogicOp<Rhs> {
    /// `bool` when both sides are plain `bool`; [`Cond`] when either side is a [`Cond`].
    type Output;
    /// Evaluates `self && rhs()`.
    fn op_and(self, rhs: impl FnOnce() -> Rhs) -> Self::Output;
    /// Evaluates `self || rhs()`.
    fn op_or(self, rhs: impl FnOnce() -> Rhs) -> Self::Output;
}

impl LogicOp<bool> for bool {
    type Output = bool;
    fn op_and(self, rhs: impl FnOnce() -> bool) -> bool {
        self && rhs()
    }
    fn op_or(self, rhs: impl FnOnce() -> bool) -> bool {
        self || rhs()
    }
}

impl LogicOp<Cond> for Cond {
    type Output = Cond;
    fn op_and(self, rhs: impl FnOnce() -> Cond) -> Cond {
        self.and(rhs())
    }
    fn op_or(self, rhs: impl FnOnce() -> Cond) -> Cond {
        self.or(rhs())
    }
}

impl LogicOp<bool> for Cond {
    type Output = Cond;
    fn op_and(self, rhs: impl FnOnce() -> bool) -> Cond {
        self.and(rhs())
    }
    fn op_or(self, rhs: impl FnOnce() -> bool) -> Cond {
        self.or(rhs())
    }
}

impl LogicOp<Cond> for bool {
    type Output = Cond;
    fn op_and(self, rhs: impl FnOnce() -> Cond) -> Cond {
        if self {
            rhs()
        } else {
            crate::val::lit(false)
        }
    }
    fn op_or(self, rhs: impl FnOnce() -> Cond) -> Cond {
        if self {
            crate::val::lit(true)
        } else {
            rhs()
        }
    }
}

/// Lowering of `a && b`: short-circuits on plain `bool`, builds a lazy [`Cond`] tree on `Cond`
/// without asking the tracer.
pub fn and<L: LogicOp<R>, R>(a: L, b: impl FnOnce() -> R) -> L::Output {
    a.op_and(b)
}

/// Lowering of `a || b`: short-circuits on plain `bool`, builds a lazy [`Cond`] tree on `Cond`
/// without asking the tracer.
pub fn or<L: LogicOp<R>, R>(a: L, b: impl FnOnce() -> R) -> L::Output {
    a.op_or(b)
}

// ---------------------------------------------------------------------------
// Branching: ops::decide
// ---------------------------------------------------------------------------

/// Trait backing [`decide`].
pub trait DecideOp {
    /// Converts `self` to a branchable `bool`, asking the tracer once for [`Cond`].
    #[track_caller]
    fn op_decide(self) -> bool;

    /// Converts `self` to a branchable `bool`, attributing any tracer ask to `at`.
    #[doc(hidden)]
    fn op_decide_at(self, at: &'static std::panic::Location<'static>) -> bool
    where
        Self: Sized,
    {
        crate::trace::here(at);
        self.op_decide()
    }
}

impl DecideOp for bool {
    #[track_caller]
    fn op_decide(self) -> bool {
        self
    }

    fn op_decide_at(self, _at: &'static std::panic::Location<'static>) -> bool {
        self
    }
}

impl DecideOp for Cond {
    #[track_caller]
    fn op_decide(self) -> bool {
        self.decide()
    }

    fn op_decide_at(self, at: &'static std::panic::Location<'static>) -> bool {
        self.decide_at(at)
    }
}

/// Lowering of `if c { .. }`: passes plain `bool` through unchanged; asks the tracer once at the
/// caller's source location for [`Cond`].
#[track_caller]
pub fn decide<T: DecideOp>(c: T) -> bool {
    c.op_decide()
}

// ---------------------------------------------------------------------------
// Pattern matching: ops::case
// ---------------------------------------------------------------------------

/// Trait backing [`case`].
///
/// Unwraps traced values once at the caller's location:
/// - `Val<Option<T>>` -> `Option<Val<T>>`
/// - `Val<bool>` -> `bool`
/// - `Val<E>` (for `E: Finite + Stored`) -> `E`
///
/// Plain Rust scrutinees (`Option<T>`, `Result<T, E>`, `bool`, integers, strings, references,
/// `Finite` enums) pass through unchanged without touching the tracer.
pub trait CaseOp {
    /// Scrutinee type exposed to the `match` / `if let` pattern.
    type Output;
    /// Extracts the matchable scrutinee.
    #[track_caller]
    fn op_case(self) -> Self::Output;
}

impl<T: CaseVal> CaseOp for Val<T> {
    type Output = T::Output;
    #[track_caller]
    fn op_case(self) -> Self::Output {
        T::case_val(self)
    }
}

impl<T> CaseOp for Option<T> {
    type Output = Option<T>;
    #[track_caller]
    fn op_case(self) -> Option<T> {
        self
    }
}

impl<T, E> CaseOp for Result<T, E> {
    type Output = Result<T, E>;
    #[track_caller]
    fn op_case(self) -> Result<T, E> {
        self
    }
}

impl<'a> CaseOp for &'a str {
    type Output = &'a str;
    #[track_caller]
    fn op_case(self) -> &'a str {
        self
    }
}

impl<E: Finite> CaseOp for E {
    type Output = E;
    #[track_caller]
    fn op_case(self) -> E {
        self
    }
}

macro_rules! case_passthrough {
    ($($t:ty),* $(,)?) => {$(
        impl CaseOp for $t {
            type Output = $t;
            #[track_caller]
            fn op_case(self) -> $t {
                self
            }
        }
    )*};
}

case_passthrough!(bool, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, char, String, ());

impl<A: CaseOp, B: CaseOp> CaseOp for (A, B) {
    type Output = (A::Output, B::Output);
    #[track_caller]
    fn op_case(self) -> (A::Output, B::Output) {
        (self.0.op_case(), self.1.op_case())
    }
}

impl<A: CaseOp, B: CaseOp, C: CaseOp> CaseOp for (A, B, C) {
    type Output = (A::Output, B::Output, C::Output);
    #[track_caller]
    fn op_case(self) -> (A::Output, B::Output, C::Output) {
        (self.0.op_case(), self.1.op_case(), self.2.op_case())
    }
}

/// Lowering of `match e { .. }`, `if let P = e`, and `let P = e else { .. }`.
///
/// Asks the tracer once at the caller's source location for traced scrutinees
/// (`Val<Option<T>> -> Option<Val<T>>`, `Val<bool> -> bool`, `Val<E> -> E` for `E: Finite + Stored`)
/// and passes plain Rust scrutinees through unchanged.
#[track_caller]
pub fn case<T: CaseOp>(v: T) -> T::Output {
    v.op_case()
}

// ---------------------------------------------------------------------------
// The scrutinee of a lowered `match`: traced values asked, everything else passed through
// ---------------------------------------------------------------------------

/// The scrutinee of a `match`, `if let` or `let .. else` that `#[deed]` / `#[deed_fn]` lowered:
/// `(&&Scrutinee::new(e)).case()`. A [`CaseOp`] scrutinee (a [`Val`], a stored few-valued field)
/// is asked once at this line; any other value is matched as it is, unchanged.
///
/// A place matched through a reference (`match &x`) is not lowered: write that to match a
/// non-`Copy` value by reference.
pub struct Scrutinee<T>(std::cell::Cell<Option<T>>);

impl<T> Scrutinee<T> {
    /// Wraps the scrutinee.
    pub fn new(v: T) -> Self {
        Scrutinee(std::cell::Cell::new(Some(v)))
    }

    fn take(&self) -> T {
        self.0.take().expect("mithaq: a scrutinee is matched once")
    }
}

/// The traced half of [`Scrutinee`]: a [`CaseOp`] value, asked.
pub trait CaseTraced {
    /// What the patterns see.
    type Output;
    /// Asks once at the caller's line.
    #[track_caller]
    fn case(&self) -> Self::Output;
}

impl<T: CaseOp> CaseTraced for &Scrutinee<T> {
    type Output = T::Output;
    #[track_caller]
    fn case(&self) -> T::Output {
        self.take().op_case()
    }
}

/// The plain half of [`Scrutinee`]: any other value, unchanged.
pub trait CasePlain {
    /// The value itself.
    type Output;
    /// Returns the value.
    fn case(&self) -> Self::Output;
}

impl<T> CasePlain for Scrutinee<T> {
    type Output = T;
    fn case(&self) -> T {
        self.take()
    }
}

// ---------------------------------------------------------------------------
// Heterogeneous branch unification: Branch<A, B>, ArmPair/ArmLeaf, Unify<Rhs>
// ---------------------------------------------------------------------------

/// Unifies two value-producing `if`/`else` or `match` arms without closures (so `return`, `?`,
/// `break`, and `continue` keep targeting the enclosing function or loop).
///
/// Implemented coherently for:
/// - homogeneous `T` + `T` -> `T` (every Rust type)
/// - `Val<T>` + `T` and `T` + `Val<T>` -> `Val<T>` (including [`Cond`] (`Val<bool>`) + `bool` and
///   `bool` + [`Cond`] -> [`Cond`], as well as `Val<Option<T>>` + `None` / `Some(plain)`)
/// - `Val<String>` + `&str` and `&str` + `Val<String>` -> `Val<String>`
/// - `Val<Option<T>>` + `Val<T>` and `Val<T>` + `Val<Option<T>>` -> `Val<Option<T>>`
/// - `&String` + `&str` and `&str` + `&String` -> `&str`
#[diagnostic::on_unimplemented(
    message = "branches have incompatible types `{Self}` and `{Rhs}`",
    label = "expected matching types (or a `Val<T>` paired with a plain `T`)"
)]
pub trait Unify<Rhs> {
    /// The unified branch output type.
    type Output;
    /// Converts the left arm into [`Self::Output`].
    fn unify_left(self) -> Self::Output;
    /// Converts the right arm into [`Self::Output`].
    fn unify_right(rhs: Rhs) -> Self::Output;
}

impl<T> Unify<T> for T {
    type Output = T;
    fn unify_left(self) -> T {
        self
    }
    fn unify_right(rhs: T) -> T {
        rhs
    }
}

impl<T: Stored<Owned = T> + 'static> Unify<T> for Val<T> {
    type Output = Val<T>;
    fn unify_left(self) -> Val<T> {
        self
    }
    fn unify_right(rhs: T) -> Val<T> {
        lit(rhs)
    }
}

impl<T: Stored<Owned = T> + 'static> Unify<Val<T>> for T {
    type Output = Val<T>;
    fn unify_left(self) -> Val<T> {
        lit(self)
    }
    fn unify_right(rhs: Val<T>) -> Val<T> {
        rhs
    }
}

impl Unify<&str> for Val<String> {
    type Output = Val<String>;
    fn unify_left(self) -> Val<String> {
        self
    }
    fn unify_right(rhs: &str) -> Val<String> {
        lit(rhs)
    }
}

impl Unify<Val<String>> for &str {
    type Output = Val<String>;
    fn unify_left(self) -> Val<String> {
        lit(self)
    }
    fn unify_right(rhs: Val<String>) -> Val<String> {
        rhs
    }
}

impl<T: Stored<Owned = T> + 'static> Unify<Val<T>> for Val<Option<T>> {
    type Output = Val<Option<T>>;
    fn unify_left(self) -> Val<Option<T>> {
        self
    }
    fn unify_right(rhs: Val<T>) -> Val<Option<T>> {
        rhs.some()
    }
}

impl<T: Stored<Owned = T> + 'static> Unify<Val<Option<T>>> for Val<T> {
    type Output = Val<Option<T>>;
    fn unify_left(self) -> Val<Option<T>> {
        self.some()
    }
    fn unify_right(rhs: Val<Option<T>>) -> Val<Option<T>> {
        rhs
    }
}

impl<'a> Unify<&'a str> for &'a String {
    type Output = &'a str;
    fn unify_left(self) -> &'a str {
        self.as_str()
    }
    fn unify_right(rhs: &'a str) -> &'a str {
        rhs
    }
}

impl<'a> Unify<&'a String> for &'a str {
    type Output = &'a str;
    fn unify_left(self) -> &'a str {
        self
    }
    fn unify_right(rhs: &'a String) -> &'a str {
        rhs.as_str()
    }
}

/// Tagged 2-arm branch wrapper emitted by `#[deed]` / `#[deed_fn]` for value-position `if`/`else`
/// and 2-arm `match` expressions.
pub enum Branch<A, B> {
    /// First non-diverging arm.
    A(A),
    /// Second non-diverging arm.
    B(B),
}

/// Coalesces a 2-arm [`Branch<A, B>`] into `<A as Unify<B>>::Output`.
pub fn branch<A: Unify<B>, B>(v: Branch<A, B>) -> A::Output {
    match v {
        Branch::A(a) => a.unify_left(),
        Branch::B(b) => A::unify_right(b),
    }
}

/// Leaf node of a balanced multi-arm branch tree (3+ non-diverging arms).
pub enum ArmLeaf<T> {
    /// A single arm's value.
    One(T),
}

/// Binary branch node of a balanced multi-arm branch tree (3+ non-diverging arms).
pub enum ArmPair<L, R> {
    /// Left subtree of arms.
    Left(L),
    /// Right subtree of arms.
    Right(R),
}

/// Coalesces a balanced tree of [`ArmPair`] / [`ArmLeaf`] arms via [`Unify`].
pub trait Coalesce {
    /// The unified output type of all arms in the tree.
    type Output;
    /// Extracts the unified value.
    fn coalesce(self) -> Self::Output;
}

impl<T> Coalesce for ArmLeaf<T> {
    type Output = T;
    fn coalesce(self) -> T {
        let ArmLeaf::One(v) = self;
        v
    }
}

impl<L: Coalesce, R: Coalesce> Coalesce for ArmPair<L, R>
where
    L::Output: Unify<R::Output>,
{
    type Output = <L::Output as Unify<R::Output>>::Output;
    fn coalesce(self) -> Self::Output {
        match self {
            ArmPair::Left(l) => l.coalesce().unify_left(),
            ArmPair::Right(r) => <L::Output as Unify<R::Output>>::unify_right(r.coalesce()),
        }
    }
}

/// Coalesces a 3+ arm balanced branch tree into its unified output type.
pub fn coalesce<T: Coalesce>(v: T) -> T::Output {
    v.coalesce()
}

/// Element-wise branch unification for 2- through 6-tuples without overlapping `impl<T> Unify<T> for T`.
///
/// Emitted by `#[deed]` / `#[deed_fn]` when a value-position `if`/`else` or `match` produces
/// tuples, so arms may mix plain literals and [`Val<T>`] (for example,
/// `(Some(c.id), true, c.percent_off)` paired with `(None, false, 0)`, or `(r.a, r.b)` paired with
/// `(0, "anon")`) while plain Rust tuples still unify to their plain types.
#[diagnostic::on_unimplemented(
    message = "branches have incompatible tuple types `{Self}` and `{Rhs}`",
    label = "expected matching tuples (with `Val<T>` elements paired with plain `T`)"
)]
pub trait UnifyTuple<Rhs> {
    /// The unified tuple output type.
    type Output;
    /// Converts the left arm into [`Self::Output`].
    fn unify_tuple_left(self) -> Self::Output;
    /// Converts the right arm into [`Self::Output`].
    fn unify_tuple_right(rhs: Rhs) -> Self::Output;
}

macro_rules! impl_unify_tuple {
    ($(($A:ident, $B:ident, $idx:tt)),+ $(,)?) => {
        impl<$($A: Unify<$B>, $B),+> UnifyTuple<($($B,)+)> for ($($A,)+) {
            type Output = ($($A::Output,)+);
            fn unify_tuple_left(self) -> Self::Output {
                ($(self.$idx.unify_left(),)+)
            }
            fn unify_tuple_right(rhs: ($($B,)+)) -> Self::Output {
                ($($A::unify_right(rhs.$idx),)+)
            }
        }
    };
}

impl_unify_tuple!((A0, B0, 0), (A1, B1, 1));
impl_unify_tuple!((A0, B0, 0), (A1, B1, 1), (A2, B2, 2));
impl_unify_tuple!((A0, B0, 0), (A1, B1, 1), (A2, B2, 2), (A3, B3, 3));
impl_unify_tuple!((A0, B0, 0), (A1, B1, 1), (A2, B2, 2), (A3, B3, 3), (A4, B4, 4));
impl_unify_tuple!((A0, B0, 0), (A1, B1, 1), (A2, B2, 2), (A3, B3, 3), (A4, B4, 4), (A5, B5, 5));

/// Coalesces a 2-arm tuple [`Branch<A, B>`] into `<A as UnifyTuple<B>>::Output`.
pub fn branch_tuple<A: UnifyTuple<B>, B>(v: Branch<A, B>) -> A::Output {
    match v {
        Branch::A(a) => a.unify_tuple_left(),
        Branch::B(b) => A::unify_tuple_right(b),
    }
}

/// Coalesces a balanced tree of [`ArmPair`] / [`ArmLeaf`] tuple arms via [`UnifyTuple`].
pub trait CoalesceTuple {
    /// The unified tuple output type of all arms in the tree.
    type Output;
    /// Extracts the unified tuple.
    fn coalesce_tuple(self) -> Self::Output;
}

impl<T> CoalesceTuple for ArmLeaf<T> {
    type Output = T;
    fn coalesce_tuple(self) -> T {
        let ArmLeaf::One(v) = self;
        v
    }
}

impl<L: CoalesceTuple, R: CoalesceTuple> CoalesceTuple for ArmPair<L, R>
where
    L::Output: UnifyTuple<R::Output>,
{
    type Output = <L::Output as UnifyTuple<R::Output>>::Output;
    fn coalesce_tuple(self) -> Self::Output {
        match self {
            ArmPair::Left(l) => l.coalesce_tuple().unify_tuple_left(),
            ArmPair::Right(r) => <L::Output as UnifyTuple<R::Output>>::unify_tuple_right(r.coalesce_tuple()),
        }
    }
}

/// Coalesces a 3+ arm balanced tuple branch tree into its unified tuple output type.
pub fn coalesce_tuple<T: CoalesceTuple>(v: T) -> T::Output {
    v.coalesce_tuple()
}

// ---------------------------------------------------------------------------
// Setter bare-`None` autoref dispatch: MithaqSetter + SetterProbe
// ---------------------------------------------------------------------------

/// Marker trait implemented by Mithaq typestate builders (`<Kind>Builder`, `<Answer>Builder`) and
/// `Assign<K, Option<T>>`, so bare `None` passed to their setter methods inside `#[deed]` /
/// `#[deed_fn]` lowers to [`NoneValue`] while plain Rust receivers (`Vec::push(None)`,
/// `Option::or(None)`, `Cell::set(None)`) still receive `Option::None`.
pub trait MithaqSetter {}

/// Autoref probe for single-argument `recv.method(None)` calls lowered by `#[deed]` / `#[deed_fn]`.
pub struct SetterProbe<'a, T: ?Sized>(pub &'a T);

/// Specialized half of [`SetterProbe`]: produces [`NoneValue`] for [`MithaqSetter`] receivers.
pub trait AsMithaqNone {
    /// Returns [`NoneValue`] for a Mithaq setter receiver.
    fn make_none(&self) -> NoneValue {
        NoneValue
    }
}

impl<T: MithaqSetter + ?Sized> AsMithaqNone for &SetterProbe<'_, T> {}

/// Fallback half of [`SetterProbe`]: produces standard `Option::None` for plain Rust receivers.
pub trait AsPlainNone {
    /// Returns `Option::None` for any plain Rust receiver.
    fn make_none<U>(&self) -> Option<U> {
        None
    }
}

impl<T: ?Sized> AsPlainNone for SetterProbe<'_, T> {}

// ---------------------------------------------------------------------------
// Call bare-`None` autoref dispatch: MithaqNoneRet + CallProbe1..CallProbe8
// ---------------------------------------------------------------------------

/// Marker trait for Mithaq return types whose function calls accept [`NoneValue`] for bare `None`
/// arguments inside `#[deed]` / `#[deed_fn]` (e.g. `#[opaque]` functions returning [`Val<T>`] or
/// tuples of [`Val`], `#[deed_fn]` helpers returning `Val<T>` / `Result<Val<T>, E>`, and
/// `K::by_<unique>(None)` returning [`Query`](crate::Query)).
///
/// Plain Rust functions (`std::mem::replace(&mut x, None)`, `Option::Some(None)`, `Box::new(None)`,
/// plain helpers) either do not return a `MithaqNoneRet` or do not accept [`NoneValue`], so they
/// fall back cleanly to standard `Option::None`.
pub trait MithaqNoneRet {}

impl MithaqNoneRet for () {}
impl<T> MithaqNoneRet for Val<T> {}
impl<A, B> MithaqNoneRet for (Val<A>, Val<B>) {}
impl<A, B, C> MithaqNoneRet for (Val<A>, Val<B>, Val<C>) {}
impl<A, B, C, D> MithaqNoneRet for (Val<A>, Val<B>, Val<C>, Val<D>) {}
impl<A, B, C, D, E> MithaqNoneRet for (Val<A>, Val<B>, Val<C>, Val<D>, Val<E>) {}
impl<A, B, C, D, E, F> MithaqNoneRet for (Val<A>, Val<B>, Val<C>, Val<D>, Val<E>, Val<F>) {}
impl<K: crate::world::Kind, C> MithaqNoneRet for crate::handles::Query<K, C> {}
impl<K: crate::handles::KindView, P, A> MithaqNoneRet for crate::handles::Rec<K, P, A>
where
    K::Rec: std::ops::Deref<Target = K::Fields>,
{
}
impl<K: crate::handles::KindView> MithaqNoneRet for crate::handles::Sel<K>
where
    K::Rec: std::ops::Deref<Target = K::Fields>,
{
}
impl<C: crate::handles::KindView, M> MithaqNoneRet for crate::handles::OwnedSel<C, M>
where
    C::Rec: std::ops::Deref<Target = C::Fields>,
{
}
impl<C: crate::handles::KindView, M, A> MithaqNoneRet for crate::handles::Group<C, M, A>
where
    C::Rec: std::ops::Deref<Target = C::Fields>,
{
}
impl<K: crate::handles::KindView, M, A> MithaqNoneRet for crate::handles::Whole<K, M, A>
where
    K::Rec: std::ops::Deref<Target = K::Fields>,
{
}
impl<K: crate::world::Kind, A> MithaqNoneRet for crate::handles::Held<K, A> {}
impl<S> MithaqNoneRet for crate::sym::OptSym<S> {}
impl<I: crate::sym::HasSym> MithaqNoneRet for crate::sym::List<I> {}
impl<T: MithaqNoneRet, E> MithaqNoneRet for Result<T, E> {}
impl<T: MithaqNoneRet> MithaqNoneRet for Option<T> {}

/// Non-`None` argument carried through a bare-`None` call probe unchanged.
pub struct KeepArg<T>(pub T);

/// Bare `None` argument inside a call lowered by `#[deed]` / `#[deed_fn]`.
pub struct BareNone;

/// Resolves a probed call argument for a Mithaq callee (`BareNone` -> [`NoneValue`]).
pub trait ResolveMithaqArg {
    /// The resolved argument type.
    type Out;
    /// Resolves this argument.
    fn resolve_mithaq(self) -> Self::Out;
}

impl<T> ResolveMithaqArg for KeepArg<T> {
    type Out = T;
    fn resolve_mithaq(self) -> T {
        self.0
    }
}

impl ResolveMithaqArg for BareNone {
    type Out = NoneValue;
    fn resolve_mithaq(self) -> NoneValue {
        NoneValue
    }
}

/// Resolves a probed call argument for a plain Rust callee (`BareNone` -> `Option<U>::None`).
pub trait ResolvePlainArg<T> {
    /// Resolves this argument.
    fn resolve_plain(self) -> T;
}

impl<T> ResolvePlainArg<T> for KeepArg<T> {
    fn resolve_plain(self) -> T {
        self.0
    }
}

impl<U> ResolvePlainArg<Option<U>> for BareNone {
    fn resolve_plain(self) -> Option<U> {
        None
    }
}

/// Specialized half of bare-`None` call dispatch: calls a Mithaq callee with [`NoneValue`].
pub trait MithaqCall {
    /// The callee's return type.
    type Output;
    /// Invokes the callee with bare `None` arguments lowered to [`NoneValue`].
    #[track_caller]
    fn call_none(&self) -> Self::Output;
}

/// Fallback half of bare-`None` call dispatch: calls a plain Rust callee with `Option::None`.
pub trait PlainCall<Args> {
    /// The callee's return type.
    type Output;
    /// Invokes the callee with bare `None` arguments kept as `Option::None`.
    #[track_caller]
    fn call_none(&self) -> Self::Output;
}

macro_rules! impl_call_probe {
    ($name:ident, $(($A:ident, $T:ident, $a:ident)),+ $(,)?) => {
        /// Autoref probe for function calls with bare `None` arguments lowered by `#[deed]` /
        /// `#[deed_fn]`.
        pub struct $name<F, $($A),+>(std::cell::Cell<Option<(F, $($A),+)>>);

        impl<F, $($A),+> $name<F, $($A),+> {
            /// Wraps the callee and its probed arguments.
            pub fn new(f: F, $($a: $A),+) -> Self {
                Self(std::cell::Cell::new(Some((f, $($a),+))))
            }
        }

        impl<F, $($A: ResolveMithaqArg),+, R: MithaqNoneRet> MithaqCall for &$name<F, $($A),+>
        where
            F: FnOnce($($A::Out),+) -> R,
        {
            type Output = R;
            #[track_caller]
            fn call_none(&self) -> R {
                let (f, $($a),+) = self.0.take().expect("mithaq: a call probe runs once");
                f($($a.resolve_mithaq()),+)
            }
        }

        impl<F, $($A: ResolvePlainArg<$T>, $T),+, R> PlainCall<($($T,)+)> for $name<F, $($A),+>
        where
            F: FnOnce($($T),+) -> R,
        {
            type Output = R;
            #[track_caller]
            fn call_none(&self) -> R {
                let (f, $($a),+) = self.0.take().expect("mithaq: a call probe runs once");
                f($($a.resolve_plain()),+)
            }
        }
    };
}

impl_call_probe!(CallProbe1, (A0, T0, a0));
impl_call_probe!(CallProbe2, (A0, T0, a0), (A1, T1, a1));
impl_call_probe!(CallProbe3, (A0, T0, a0), (A1, T1, a1), (A2, T2, a2));
impl_call_probe!(CallProbe4, (A0, T0, a0), (A1, T1, a1), (A2, T2, a2), (A3, T3, a3));
impl_call_probe!(CallProbe5, (A0, T0, a0), (A1, T1, a1), (A2, T2, a2), (A3, T3, a3), (A4, T4, a4));
impl_call_probe!(CallProbe6, (A0, T0, a0), (A1, T1, a1), (A2, T2, a2), (A3, T3, a3), (A4, T4, a4), (A5, T5, a5));
impl_call_probe!(CallProbe7, (A0, T0, a0), (A1, T1, a1), (A2, T2, a2), (A3, T3, a3), (A4, T4, a4), (A5, T5, a5), (A6, T6, a6));
impl_call_probe!(CallProbe8, (A0, T0, a0), (A1, T1, a1), (A2, T2, a2), (A3, T3, a3), (A4, T4, a4), (A5, T5, a5), (A6, T6, a6), (A7, T7, a7));

// ---------------------------------------------------------------------------
// `.unwrap_or(default)` lowering: UnwrapOrOp<D>
// ---------------------------------------------------------------------------

/// Trait backing [`unwrap_or`], supporting plain `Option<T>` / `Result<T, E>` alongside
/// `Option<Val<T>>`, `Result<Val<T>, E>`, and `Val<Option<T>>` with plain defaults such as
/// `world.get(Wallet::key(id)).map(|w| w.balance).unwrap_or(0)`.
pub trait UnwrapOrOp<D> {
    /// The unwrapped output type.
    type Output;
    /// Returns the contained value or `default`.
    fn op_unwrap_or(self, default: D) -> Self::Output;
}

impl<T> UnwrapOrOp<T> for Option<T> {
    type Output = T;
    fn op_unwrap_or(self, default: T) -> T {
        self.unwrap_or(default)
    }
}

impl<T: Stored<Owned = T> + 'static> UnwrapOrOp<T> for Option<Val<T>> {
    type Output = Val<T>;
    fn op_unwrap_or(self, default: T) -> Val<T> {
        self.unwrap_or_else(|| lit(default))
    }
}

impl UnwrapOrOp<&str> for Option<Val<String>> {
    type Output = Val<String>;
    fn op_unwrap_or(self, default: &str) -> Val<String> {
        self.unwrap_or_else(|| lit(default))
    }
}

impl<'a> UnwrapOrOp<&'a String> for Option<&'a str> {
    type Output = &'a str;
    fn op_unwrap_or(self, default: &'a String) -> &'a str {
        self.unwrap_or(default.as_str())
    }
}

impl<T: Stored<Owned = T> + 'static, D: IntoVal<T>> UnwrapOrOp<D> for Val<Option<T>> {
    type Output = Val<T>;
    fn op_unwrap_or(self, default: D) -> Val<T> {
        self.unwrap_or(default)
    }
}

impl<T, E> UnwrapOrOp<T> for Result<T, E> {
    type Output = T;
    fn op_unwrap_or(self, default: T) -> T {
        self.unwrap_or(default)
    }
}

impl<T: Stored<Owned = T> + 'static, E> UnwrapOrOp<T> for Result<Val<T>, E> {
    type Output = Val<T>;
    fn op_unwrap_or(self, default: T) -> Val<T> {
        self.unwrap_or_else(|_| lit(default))
    }
}

impl<E> UnwrapOrOp<&str> for Result<Val<String>, E> {
    type Output = Val<String>;
    fn op_unwrap_or(self, default: &str) -> Val<String> {
        self.unwrap_or_else(|_| lit(default))
    }
}

/// Lowering of `recv.unwrap_or(default)` inside `#[deed]` / `#[deed_fn]`.
pub fn unwrap_or<R: UnwrapOrOp<D>, D>(recv: R, default: D) -> R::Output {
    recv.op_unwrap_or(default)
}
