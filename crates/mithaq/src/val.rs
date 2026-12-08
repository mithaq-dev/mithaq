//! Core [`Val<T>`], [`Cond`], [`IntoVal`], and explicit value operations.

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

use crate::model::{Atom, BinOp, CmpOp, Expr, Value};
use crate::values::{FieldValue, Finite};

use crate::stored::{Arithmetic, Ordered, Stored};
use crate::table;

/// A traced or concrete value inside a Mithaq 0.2 deed: a request field, a stored field, or an
/// expression computed from them.
///
/// # Ergonomics inside `#[deed]` and `#[deed_fn]`
///
/// Inside `#[deed]` and `#[deed_fn]`, `Val<T>` mixes directly with plain Rust literals and values:
/// - **Comparisons & logic:** `==`, `!=`, `<`, `<=`, `>`, `>=`, `!`, `&&`, `||` build lazy [`Cond`]
///   trees without asking the tracer (including null-guarded `Val<Option<T>> == Val<Option<T>>`,
///   `opt == Some(v)`, and `opt == None`).
/// - **Heterogeneous `if`/`else` & `match`:** value-position branches may mix `Val<T>` with plain
///   `T` (including 2- through 6-tuples such as `(Some(c.id), true, c.percent_off)` paired with
///   `(None, false, 0)`, `(r.a, r.b)` paired with `(0, "anon")`,
///   `match req.role { RoleCase::Member { level, .. } => level, RoleCase::Guest => 0 }`,
///   `if flag { acct.name } else { "anon" }`, `if flag { acct.note } else { None }`).
/// - **Optional builders & updates:** `.note(None)`, `.note(Some("hi"))`, `.coupon_id(opt_val)`,
///   and `r.note.set(None)` all work without turbofish.
/// - **Optional unwrapping & defaults:** `opt.ok_or(Refuse::Missing)?`, `opt.and_then(..)`, and
///   `world.get(Wallet::key(id)).map(|w| w.balance).unwrap_or(0)`.
/// - **Accumulators & conversions:** `let mut sum = Val::zero();`, `Val::from(x)`, and `"hi".into()`.
///
/// # Why `==`, `<`, and `if cond` do not compile without `#[deed]` / `#[deed_fn]`
///
/// `Val<T>` **intentionally does not implement [`PartialEq`] or [`PartialOrd`]**. Rust's
/// standard comparison traits must return a plain `bool`, which would force an immediate tracer
/// ask on every comparison. Instead, `#[deed]` and `#[deed_fn]` rewrite `==`, `!=`, `<`, `<=`,
/// `>`, `>=`, `!`, `&&`, `||`, `if`, `match`, `.unwrap_or(..)`, and `.setter(None)` into calls to
/// [`crate::ops`].
///
/// If you see either of these compiler errors, you wrote a comparison or branch outside a
/// `#[deed]` / `#[deed_fn]` function (or inside another macro):
///
/// 1. `error[E0369]: binary operation '==' cannot be applied to type 'Val<...>'` (or `<`, `<=`,
///    `>`, `>=`):
///    **Fix:** add `#[deed_fn]` to the helper function, or use the explicit method
///    `a.equals(b)` / `a.less(b)` / [`ops::eq(&a, &b)`](crate::ops::eq).
///
///    ```compile_fail,E0369
///    use mithaq::{self, Val};
///    mithaq::with_run(|| {
///        let a: Val<i64> = mithaq::lit(1);
///        let b: Val<i64> = mithaq::lit(2);
///        let _ = a == b;
///    });
///    ```
///
///    ```compile_fail,E0369
///    use mithaq::{self, Val};
///    mithaq::with_run(|| {
///        let a: Val<i64> = mithaq::lit(1);
///        let b: Val<i64> = mithaq::lit(2);
///        let _ = a < b;
///    });
///    ```
///
/// 2. `error[E0308]: mismatched types: expected 'bool', found 'Val<bool>'` (on `if cond { .. }`):
///    **Fix:** add `#[deed_fn]` to the helper function, or branch explicitly with
///    `if cond.decide() { .. }` / [`ops::decide(cond)`](crate::ops::decide).
///
///    ```compile_fail,E0308
///    use mithaq::{self, Cond};
///    mithaq::with_run(|| {
///        let c: Cond = mithaq::lit(true);
///        if c {}
///    });
///    ```
///
/// # `Copy` and run-scoped lifetime
///
/// `Val<T>` is always [`Copy`] (even when `T` is `String` or `Option<String>`): it stores a `u32`
/// index into the active run's thread-local value table. In debug builds it also carries the
/// originating run's scope id and panics clearly if a `Val<T>` is used after its run ends.
pub struct Val<T> {
    slot: u32,
    #[cfg(debug_assertions)]
    scope: u32,
    _ty: PhantomData<(*const (), fn() -> T)>,
}

/// A boolean condition value: composes lazily without asking the tracer until branched on via
/// [`Cond::decide`] or [`ops::decide`](crate::ops::decide).
pub type Cond = Val<bool>;

// Manual `Clone`/`Copy` so `Val<T>` is `Copy` even when `T` is not `Copy` (e.g. `Val<String>`).
impl<T> Clone for Val<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Val<T> {}

impl<T> fmt::Debug for Val<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(debug_assertions)]
        let scope = self.scope;
        #[cfg(not(debug_assertions))]
        let scope = 0;

        match table::try_get(self.slot, scope) {
            Some(expr) => match expr.val() {
                Some(v) => write!(f, "Val({v:?})"),
                None => write!(f, "Val<{}>(#{})", std::any::type_name::<T>(), self.slot),
            },
            None => write!(f, "Val<{}>(stale #{})", std::any::type_name::<T>(), self.slot),
        }
    }
}

impl<T> Val<T> {
    /// Allocates an [`Expr`] in the active run's value table and returns its typed [`Val<T>`].
    pub fn from_expr(expr: Expr) -> Self {
        let (slot, _scope) = table::alloc(expr);
        Self {
            slot,
            #[cfg(debug_assertions)]
            scope: _scope,
            _ty: PhantomData,
        }
    }

    /// Reads the underlying [`Expr`] from the active run's value table.
    ///
    /// Panics in debug builds if this `Val` escaped the run that created it.
    pub fn to_expr(self) -> Expr {
        #[cfg(debug_assertions)]
        let scope = self.scope;
        #[cfg(not(debug_assertions))]
        let scope = 0;
        table::get(self.slot, scope)
    }

    /// Bridges from a 0.1 [`FieldValue`] (`Int`, `Text`, `Key<K>`, `Few<T>`, etc.) into `Val<T>`.
    pub fn from_field<F: FieldValue>(v: &F) -> Self {
        Self::from_expr(v.expr())
    }

    /// Bridges from `Val<T>` into a 0.1 [`FieldValue`] (`Int`, `Text`, `Key<K>`, `Few<T>`, etc.).
    pub fn into_field<F: FieldValue>(self) -> F {
        F::read(self.to_expr())
    }
}

impl<T: Stored<Owned = T> + 'static> Val<T> {
    /// Allocates a symbolic request input named `name` (for tracing).
    pub fn input(name: impl Into<String>) -> Self {
        let mut s = name.into();
        if T::OPTIONAL && !s.ends_with('?') {
            s.push('?');
        }
        Self::from_expr(Expr::Input(s))
    }

    /// Returns the concrete Rust value when known (concrete runs or literals), or `None` while
    /// tracing symbolically.
    pub fn concrete_value(self) -> Option<T> {
        self.to_expr().val().and_then(|v| T::from_value(&v))
    }

    /// Wraps this value as present (`Some`) without asking the tracer.
    pub fn some(self) -> Val<Option<T>> {
        Val::from_expr(self.to_expr())
    }

    /// Builds `self == rhs` as a lazy [`Cond`] without asking the tracer.
    ///
    /// For `Val<Option<T>>`, guards nullness on both operands so comparing two nullable values
    /// never triggers an unguarded read (`M0101`).
    pub fn equals(self, rhs: impl IntoVal<T>) -> Cond {
        T::eq_cond(self.to_expr(), rhs.into_val().to_expr())
    }

    /// Builds `self != rhs` as a lazy [`Cond`] without asking the tracer.
    ///
    /// Represented as `!equals(self, rhs)` so that asking it emits the exact same
    /// `Atom::Cmp { op: CmpOp::Eq }` question (with inverted answer) as Mithaq 0.1.
    pub fn not_equals(self, rhs: impl IntoVal<T>) -> Cond {
        self.equals(rhs).not()
    }
}

impl Val<()> {
    /// Allocates a literal value of any [`Stored`] type (including `&str` -> `Val<String>`).
    pub fn lit<S: Stored>(value: S) -> Val<S::Owned> {
        Val::from_expr(Expr::Lit(value.to_value()))
    }
}

/// Allocates a literal value of any [`Stored`] type (`i64`, `bool`, `String`, `&str` -> `Val<String>`,
/// `Option<T>`, or any domain newtype).
pub fn lit<S: Stored>(value: S) -> Val<S::Owned> {
    Val::from_expr(Expr::Lit(value.to_value()))
}

/// `Val::from(x)` is [`lit(x)`](lit) for every owned [`Stored`] value: `Val::from(0i64)`,
/// `Val::from(false)`, `Val::from("hi".to_string())`, `Val::from(Cents(0))`,
/// `Val::from(Status::Active)`.
impl<T: Stored<Owned = T> + 'static> From<T> for Val<T> {
    fn from(value: T) -> Self {
        lit(value)
    }
}

/// Converts a string slice literal into a [`Val<String>`]: `let s: Val<String> = "anon".into();`.
impl From<&str> for Val<String> {
    fn from(value: &str) -> Self {
        lit(value)
    }
}

impl<T: Arithmetic> Val<T> {
    /// A literal zero for numeric accumulators (e.g. `let mut sum = Val::zero();`).
    ///
    /// Works for both `Val<i64>` and `#[stored(arithmetic)]` newtypes such as `Val<Cents>`.
    pub fn zero() -> Self {
        Val::from_expr(Expr::Lit(Value::Int(0)))
    }
}

impl<T: crate::values::Finite + Stored<Owned = T> + 'static> Val<T> {
    /// Whether the value is `variant`, as a lazy [`Cond`]: `status.is(Status::Active)`, with no
    /// import. `#[derive(Finite)]` also gives `status.is_active()` through the trait `<Name>Is`
    /// it declares beside the enum (in scope where the enum is; import it elsewhere).
    pub fn is(self, variant: T) -> Cond {
        self.equals(lit(variant))
    }
}

impl Val<crate::stored::Instant> {
    /// Extracts the underlying UTC microseconds since the Unix epoch as a [`Val<i64>`].
    pub fn as_micros(self) -> Val<i64> {
        Val::from_expr(self.to_expr())
    }

    /// Constructs a [`Val<Instant>`] from UTC microseconds since the Unix epoch.
    pub fn from_micros(us: impl IntoVal<i64>) -> Self {
        Val::from_expr(us.into_val().to_expr())
    }

    /// Adds `secs` whole seconds (`secs * 1_000_000` microseconds) to this timestamp.
    pub fn add_secs(self, secs: impl IntoVal<i64>) -> Self {
        let delta = match secs.into_val().to_expr() {
            Expr::Lit(Value::Int(s)) => match s.checked_mul(1_000_000) {
                Some(us) => Expr::Lit(Value::Int(us)),
                None => bin_expr(BinOp::Mul, Expr::Lit(Value::Int(s)), Expr::Lit(Value::Int(1_000_000))),
            },
            e => bin_expr(BinOp::Mul, e, Expr::Lit(Value::Int(1_000_000))),
        };
        Val::from_expr(bin_expr(BinOp::Add, self.to_expr(), delta))
    }

    /// Subtracts `secs` whole seconds (`secs * 1_000_000` microseconds) from this timestamp.
    pub fn sub_secs(self, secs: impl IntoVal<i64>) -> Self {
        let delta = match secs.into_val().to_expr() {
            Expr::Lit(Value::Int(s)) => match s.checked_mul(1_000_000) {
                Some(us) => Expr::Lit(Value::Int(us)),
                None => bin_expr(BinOp::Mul, Expr::Lit(Value::Int(s)), Expr::Lit(Value::Int(1_000_000))),
            },
            e => bin_expr(BinOp::Mul, e, Expr::Lit(Value::Int(1_000_000))),
        };
        Val::from_expr(bin_expr(BinOp::Sub, self.to_expr(), delta))
    }
}

// ---------------------------------------------------------------------------
// Ordered operations (<, <=, >, >=, min, max)
// ---------------------------------------------------------------------------

impl<T: Ordered> Val<T> {
    /// Builds `self < rhs` as a lazy [`Cond`] without asking the tracer.
    pub fn less(self, rhs: impl IntoVal<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Lt, rhs.into_val().to_expr())
    }

    /// Builds `self <= rhs` as a lazy [`Cond`] without asking the tracer.
    pub fn less_eq(self, rhs: impl IntoVal<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Le, rhs.into_val().to_expr())
    }

    /// Builds `self > rhs` as a lazy [`Cond`] without asking the tracer.
    pub fn greater(self, rhs: impl IntoVal<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Gt, rhs.into_val().to_expr())
    }

    /// Builds `self >= rhs` as a lazy [`Cond`] without asking the tracer.
    pub fn greater_eq(self, rhs: impl IntoVal<T>) -> Cond {
        cmp_cond(self.to_expr(), CmpOp::Ge, rhs.into_val().to_expr())
    }

    /// Returns the smaller of `self` and `rhs` without branching.
    pub fn min(self, rhs: impl IntoVal<T>) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Min, self.to_expr(), rhs.into_val().to_expr()))
    }

    /// Returns the larger of `self` and `rhs` without branching.
    pub fn max(self, rhs: impl IntoVal<T>) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Max, self.to_expr(), rhs.into_val().to_expr()))
    }
}

// ---------------------------------------------------------------------------
// Arithmetic operators (+, -, *, /, unary -)
// ---------------------------------------------------------------------------

pub(crate) fn bin_expr(op: BinOp, l: Expr, r: Expr) -> Expr {
    if let (true, Expr::Lit(_), Expr::Lit(_)) = (crate::concrete::concrete(), &l, &r) {
        let e = Expr::Bin { op, l: Box::new(l), r: Box::new(r) };
        return match e.val() {
            Some(v) => Expr::Lit(v),
            None => e,
        };
    }
    Expr::Bin { op, l: Box::new(l), r: Box::new(r) }
}

impl<T: Arithmetic, R: IntoVal<T>> Add<R> for Val<T> {
    type Output = Val<T>;
    fn add(self, rhs: R) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Add, self.to_expr(), rhs.into_val().to_expr()))
    }
}

impl<T: Arithmetic, R: IntoVal<T>> Sub<R> for Val<T> {
    type Output = Val<T>;
    fn sub(self, rhs: R) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Sub, self.to_expr(), rhs.into_val().to_expr()))
    }
}

impl<T: Arithmetic, R: IntoVal<T>> AddAssign<R> for Val<T> {
    fn add_assign(&mut self, rhs: R) {
        *self = *self + rhs;
    }
}

impl<T: Arithmetic, R: IntoVal<T>> SubAssign<R> for Val<T> {
    fn sub_assign(&mut self, rhs: R) {
        *self = *self - rhs;
    }
}

impl<T: Arithmetic, R: IntoVal<T>> Mul<R> for Val<T> {
    type Output = Val<T>;
    fn mul(self, rhs: R) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Mul, self.to_expr(), rhs.into_val().to_expr()))
    }
}

impl<T: Arithmetic, R: IntoVal<T>> Div<R> for Val<T> {
    type Output = Val<T>;
    fn div(self, rhs: R) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Div, self.to_expr(), rhs.into_val().to_expr()))
    }
}

impl<T: Arithmetic> Neg for Val<T> {
    type Output = Val<T>;
    fn neg(self) -> Val<T> {
        Val::from_expr(bin_expr(BinOp::Sub, Expr::Lit(Value::Int(0)), self.to_expr()))
    }
}

impl Add<Val<i64>> for i64 {
    type Output = Val<i64>;
    fn add(self, rhs: Val<i64>) -> Val<i64> {
        Val::from_expr(bin_expr(BinOp::Add, Expr::Lit(Value::Int(self)), rhs.to_expr()))
    }
}

impl Sub<Val<i64>> for i64 {
    type Output = Val<i64>;
    fn sub(self, rhs: Val<i64>) -> Val<i64> {
        Val::from_expr(bin_expr(BinOp::Sub, Expr::Lit(Value::Int(self)), rhs.to_expr()))
    }
}

impl Mul<Val<i64>> for i64 {
    type Output = Val<i64>;
    fn mul(self, rhs: Val<i64>) -> Val<i64> {
        Val::from_expr(bin_expr(BinOp::Mul, Expr::Lit(Value::Int(self)), rhs.to_expr()))
    }
}

impl Div<Val<i64>> for i64 {
    type Output = Val<i64>;
    fn div(self, rhs: Val<i64>) -> Val<i64> {
        Val::from_expr(bin_expr(BinOp::Div, Expr::Lit(Value::Int(self)), rhs.to_expr()))
    }
}

// ---------------------------------------------------------------------------
// Cond (Val<bool>) combinators and branching
// ---------------------------------------------------------------------------

pub(crate) fn lazy_atom(atom: Atom) -> Cond {
    Val::from_expr(Expr::If {
        test: Box::new(atom),
        then: Box::new(Expr::Lit(Value::Bool(true))),
        els: Box::new(Expr::Lit(Value::Bool(false))),
    })
}

pub(crate) fn cmp_cond(l: Expr, op: CmpOp, r: Expr) -> Cond {
    lazy_atom(Atom::Cmp { l, op, r })
}

/// Null-guarded equality for two `Option<T>` expressions (`Val<Option<T>> == Val<Option<T>>`):
/// asks `Null(l)` once, then `Null(r)` once, and only evaluates `CmpOp::Eq(l, r)` when both are
/// non-null — preserving exact tape parity in both trace and concrete modes and avoiding `M0101`.
pub(crate) fn opt_eq_cond(l: Expr, r: Expr) -> Cond {
    let r_none = lazy_atom(Atom::Null(r.clone()));
    let r_some_eq = r_none.not().and(cmp_cond(l.clone(), CmpOp::Eq, r));
    Val::from_expr(Expr::If {
        test: Box::new(Atom::Null(l)),
        then: Box::new(r_none.to_expr()),
        els: Box::new(r_some_eq.to_expr()),
    })
}

fn is_bool_tree(e: &Expr) -> bool {
    matches!(e, Expr::Lit(Value::Bool(_)) | Expr::If { .. })
}

/// Negates a boolean condition tree without dropping or folding any test atoms (preserving exact
/// tape parity between trace mode and concrete mode).
fn not_expr(e: Expr) -> Expr {
    match e {
        Expr::If { test, then, els } if is_bool_tree(&then) && is_bool_tree(&els) => Expr::If {
            test,
            then: Box::new(not_leaf(*then)),
            els: Box::new(not_leaf(*els)),
        },
        other => Expr::If {
            test: Box::new(Atom::Truth(other)),
            then: Box::new(Expr::Lit(Value::Bool(false))),
            els: Box::new(Expr::Lit(Value::Bool(true))),
        },
    }
}

fn not_leaf(e: Expr) -> Expr {
    match e {
        Expr::Lit(Value::Bool(b)) => Expr::Lit(Value::Bool(!b)),
        other => not_expr(other),
    }
}

/// Conjoins `lhs` and `rhs` as a lazy decision tree: `lhs`'s `true` leaves become `rhs`, while
/// `false` leaves short-circuit to `false`. Never folds a bare `Expr::Lit(Bool)` at the root so
/// a stored `bool` field in concrete mode asks identically to trace mode.
fn and_expr(lhs: Expr, rhs: Expr) -> Expr {
    match lhs {
        Expr::If { test, then, els } if is_bool_tree(&then) && is_bool_tree(&els) => Expr::If {
            test,
            then: Box::new(and_leaf(*then, rhs.clone())),
            els: Box::new(and_leaf(*els, rhs)),
        },
        other => Expr::If {
            test: Box::new(Atom::Truth(other)),
            then: Box::new(rhs),
            els: Box::new(Expr::Lit(Value::Bool(false))),
        },
    }
}

fn and_leaf(e: Expr, rhs: Expr) -> Expr {
    match e {
        Expr::Lit(Value::Bool(true)) => rhs,
        Expr::Lit(Value::Bool(false)) => Expr::Lit(Value::Bool(false)),
        other => and_expr(other, rhs),
    }
}

/// Disjoins `lhs` and `rhs` as a lazy decision tree: `lhs`'s `false` leaves become `rhs`, while
/// `true` leaves short-circuit to `true`.
fn or_expr(lhs: Expr, rhs: Expr) -> Expr {
    match lhs {
        Expr::If { test, then, els } if is_bool_tree(&then) && is_bool_tree(&els) => Expr::If {
            test,
            then: Box::new(or_leaf(*then, rhs.clone())),
            els: Box::new(or_leaf(*els, rhs)),
        },
        other => Expr::If {
            test: Box::new(Atom::Truth(other)),
            then: Box::new(Expr::Lit(Value::Bool(true))),
            els: Box::new(rhs),
        },
    }
}

fn or_leaf(e: Expr, rhs: Expr) -> Expr {
    match e {
        Expr::Lit(Value::Bool(true)) => Expr::Lit(Value::Bool(true)),
        Expr::Lit(Value::Bool(false)) => rhs,
        other => or_expr(other, rhs),
    }
}

/// Evaluates a condition tree by asking each atom in short-circuit order.
fn decide_expr(e: Expr) -> bool {
    if let Expr::If { test, then, els } = &e {
        if is_bool_tree(then) && is_bool_tree(els) {
            let known = test.eval();
            let next = if crate::trace::ask((**test).clone(), known) == 0 {
                then
            } else {
                els
            };
            return match &**next {
                Expr::Lit(Value::Bool(b)) => *b,
                other => decide_expr(other.clone()),
            };
        }
    }
    let atom = Atom::Truth(e);
    let known = atom.eval();
    crate::trace::ask(atom, known) == 0
}

/// Builds a non-branching `ite` expression over a condition tree.
fn select_expr(c: Expr, yes: Expr, no: Expr) -> Expr {
    match c {
        Expr::If { test, then, els } if is_bool_tree(&then) && is_bool_tree(&els) => {
            let pick = |branch: Expr, y: Expr, n: Expr| match branch {
                Expr::Lit(Value::Bool(true)) => y,
                Expr::Lit(Value::Bool(false)) => n,
                other => select_expr(other, y, n),
            };
            if crate::concrete::concrete() {
                let t = test
                    .eval()
                    .unwrap_or_else(|| panic!("fault: a pick with no answer at request time"));
                return if t == 0 {
                    pick(*then, yes, no)
                } else {
                    pick(*els, yes, no)
                };
            }
            Expr::If {
                test,
                then: Box::new(pick(*then, yes.clone(), no.clone())),
                els: Box::new(pick(*els, yes, no)),
            }
        }
        other => {
            let test = Box::new(Atom::Truth(other));
            if crate::concrete::concrete() {
                let t = test
                    .eval()
                    .unwrap_or_else(|| panic!("fault: a pick with no answer at request time"));
                return if t == 0 { yes } else { no };
            }
            Expr::If {
                test,
                then: Box::new(yes),
                els: Box::new(no),
            }
        }
    }
}

impl Cond {
    /// Negates this condition without asking the tracer.
    pub fn not(self) -> Cond {
        Val::from_expr(not_expr(self.to_expr()))
    }

    /// Logical conjunction (`self && rhs`) as a lazy [`Cond`] tree, asking nothing.
    pub fn and(self, rhs: impl IntoVal<bool>) -> Cond {
        Val::from_expr(and_expr(self.to_expr(), rhs.into_val().to_expr()))
    }

    /// Logical disjunction (`self || rhs`) as a lazy [`Cond`] tree, asking nothing.
    pub fn or(self, rhs: impl IntoVal<bool>) -> Cond {
        Val::from_expr(or_expr(self.to_expr(), rhs.into_val().to_expr()))
    }

    /// Asks the tracer (or evaluates concretely onto the tape) whether this condition holds,
    /// recording the caller's source location.
    #[track_caller]
    pub fn decide(self) -> bool {
        self.decide_at(std::panic::Location::caller())
    }

    pub(crate) fn decide_at(self, at: &'static std::panic::Location<'static>) -> bool {
        crate::trace::here(at);
        decide_expr(self.to_expr())
    }

    /// Chooses `yes` when this condition holds and `no` otherwise, without branching or asking
    /// the tracer (lowers to IR `ite`).
    pub fn then_else<T: Stored<Owned = T> + 'static>(
        self,
        yes: impl IntoVal<T>,
        no: impl IntoVal<T>,
    ) -> Val<T> {
        Val::from_expr(select_expr(
            self.to_expr(),
            yes.into_val().to_expr(),
            no.into_val().to_expr(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Optional values: Val<Option<T>>
// ---------------------------------------------------------------------------

impl<T: Stored<Owned = T> + 'static> Val<Option<T>> {
    /// An absent (`None`) value, without asking the tracer.
    pub fn none() -> Self {
        Val::from_expr(Expr::Lit(Value::Null))
    }

    /// Whether this optional value is absent (`None`), as a lazy [`Cond`] asking nothing.
    pub fn is_none(self) -> Cond {
        lazy_atom(Atom::Null(self.to_expr()))
    }

    /// Whether this optional value is present (`Some`), as a lazy [`Cond`] asking nothing.
    pub fn is_some(self) -> Cond {
        self.is_none().not()
    }

    /// Returns the inner value when present, or `default` when absent, without branching (`ite`).
    pub fn unwrap_or(self, default: impl IntoVal<T>) -> Val<T> {
        let e = self.to_expr();
        let inner: Val<T> = Val::from_expr(e);
        self.is_none().then_else(default, inner)
    }

    /// [`unwrap_or`](Self::unwrap_or) with the default built by `f`. `f` runs once whether the
    /// value is present or not (the choice is a traced `ite`, not a branch), so it must not write.
    pub fn unwrap_or_else<D: IntoVal<T>>(self, f: impl FnOnce() -> D) -> Val<T> {
        self.unwrap_or(f())
    }

    /// Transforms the inner value when present, keeping `None` when absent, without branching.
    pub fn map<U: Stored<Owned = U> + 'static>(
        self,
        f: impl FnOnce(Val<T>) -> Val<U>,
    ) -> Val<Option<U>> {
        let e = self.to_expr();
        if crate::concrete::concrete() && e.val() == Some(Value::Null) {
            return Val::none();
        }
        let mapped = f(Val::from_expr(e)).some();
        self.is_none().then_else(Val::<Option<U>>::none(), mapped)
    }

    /// Returns `Ok(val)` when present or `Err(err)` when absent, asking the tracer once at the
    /// caller's source location (equivalent to `if let Some(v) = opt { v } else { return Err(err); }`).
    #[track_caller]
    pub fn ok_or<E>(self, err: E) -> Result<Val<T>, E> {
        self.case().ok_or(err)
    }

    /// Returns `Ok(val)` when present or `Err(err())` when absent, asking the tracer once at the
    /// caller's source location.
    #[track_caller]
    pub fn ok_or_else<E>(self, err: impl FnOnce() -> E) -> Result<Val<T>, E> {
        self.case().ok_or_else(err)
    }

    /// Chains another optional computation when present, keeping `None` when absent, without
    /// branching (`ite`).
    pub fn and_then<U: Stored<Owned = U> + 'static>(
        self,
        f: impl FnOnce(Val<T>) -> Val<Option<U>>,
    ) -> Val<Option<U>> {
        let e = self.to_expr();
        if crate::concrete::concrete() && e.val() == Some(Value::Null) {
            return Val::none();
        }
        let mapped = f(Val::from_expr(e));
        self.is_none().then_else(Val::<Option<U>>::none(), mapped)
    }
}

/// Extension methods on `Option<Val<T>>` (e.g. `world.get(..).map(|w| w.balance)`).
///
/// Inside `#[deed]` / `#[deed_fn]`, `.unwrap_or(0)` works directly via [`crate::ops::unwrap_or`];
/// outside deeds, [`OptValExt::unwrap_or_val`] provides the same convenience explicitly.
pub trait OptValExt<T: Stored<Owned = T> + 'static> {
    /// Returns the contained [`Val<T>`] or converts `default` via [`IntoVal`].
    fn unwrap_or_val(self, default: impl IntoVal<T>) -> Val<T>;
}

impl<T: Stored<Owned = T> + 'static> OptValExt<T> for Option<Val<T>> {
    fn unwrap_or_val(self, default: impl IntoVal<T>) -> Val<T> {
        match self {
            Some(v) => v,
            None => default.into_val(),
        }
    }
}

// ---------------------------------------------------------------------------
// Case analysis hook: Val<T>::case() / ops::case(v)
// ---------------------------------------------------------------------------

/// Hook defining how [`Val<Self>::case`] and [`ops::case`](crate::ops::case) branch on a traced
/// value (`Val<Option<T>>`, `Val<bool>`, or `Val<E>` for a [`Finite`] enum).
pub trait CaseVal: Stored<Owned = Self> + 'static {
    /// The Rust value returned for pattern matching (`Option<Val<T>>`, `bool`, or `E`).
    type Output;

    /// Performs a single tracer ask at the caller's source location and returns the matched value.
    #[track_caller]
    fn case_val(val: Val<Self>) -> Self::Output;
}

impl CaseVal for bool {
    type Output = bool;

    #[track_caller]
    fn case_val(val: Val<bool>) -> bool {
        val.decide()
    }
}

impl<T: Stored<Owned = T> + 'static> CaseVal for Option<T> {
    type Output = Option<Val<T>>;

    #[track_caller]
    fn case_val(val: Val<Option<T>>) -> Option<Val<T>> {
        crate::trace::here(std::panic::Location::caller());
        let e = val.to_expr();
        let atom = Atom::Null(e.clone());
        let known = atom.eval();
        if crate::trace::ask(atom, known) == 0 {
            None
        } else {
            Some(Val::from_expr(e))
        }
    }
}

impl<E: Finite + Stored<Owned = E> + 'static> CaseVal for E {
    type Output = E;

    #[track_caller]
    fn case_val(val: Val<E>) -> E {
        crate::trace::here(std::panic::Location::caller());
        let e = val.to_expr();
        let of: Vec<String> = E::VARIANTS.iter().map(|(_, s)| (*s).to_string()).collect();
        let atom = Atom::Variant { e, of };
        let known = atom.eval();
        E::VARIANTS[crate::trace::ask(atom, known)].0
    }
}

impl<T: CaseVal> Val<T> {
    /// Branches on this value once at the caller's location:
    /// - `Val<Option<T>>` -> `Option<Val<T>>`
    /// - `Val<bool>` -> `bool`
    /// - `Val<E>` (for `E: Finite`) -> `E`
    #[track_caller]
    pub fn case(self) -> T::Output {
        T::case_val(self)
    }
}

// ---------------------------------------------------------------------------
// IntoVal<T> conversions
// ---------------------------------------------------------------------------

/// Unambiguous marker for bare `None` passed to a Mithaq builder setter, `rec!`, or `Assign::set`.
///
/// Inside `#[deed]` / `#[deed_fn]`, bare `None` passed to a [`crate::ops::MithaqSetter`] receiver
/// is lowered to `NoneValue` so `.note(None)`, `.coupon_id(opt_val)`, `.note(Some("hi"))`, and
/// `r.note.set(None)` all compile simultaneously without turbofish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoneValue;

/// One-directional conversion into [`Val<T>`].
///
/// Accepts:
/// - `T` and `Val<T>` -> `Val<T>`
/// - `&str` -> `Val<String>`
/// - For `Option<T>`: `T`, `Val<T>`, `Option<T>`, `Option<Val<T>>`, `Val<Option<T>>`, and
///   [`NoneValue`] -> `Val<Option<T>>` (plus `&str` and `Option<&str>` -> `Val<Option<String>>`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be converted into a `Val<{T}>`",
    label = "expected a `{T}` or `Val<{T}>` (note: `None` can only be passed to `Option<..>` fields)"
)]
pub trait IntoVal<T: Stored<Owned = T> + 'static> {
    /// Converts `self` into a run-scoped [`Val<T>`].
    fn into_val(self) -> Val<T>;
}

impl<T: Stored<Owned = T> + 'static> IntoVal<Option<T>> for NoneValue {
    fn into_val(self) -> Val<Option<T>> {
        Val::none()
    }
}

impl<T: Stored<Owned = T> + 'static> IntoVal<T> for Val<T> {
    fn into_val(self) -> Val<T> {
        self
    }
}

impl<T: Stored<Owned = T> + 'static> IntoVal<T> for T {
    fn into_val(self) -> Val<T> {
        Val::from_expr(Expr::Lit(self.to_value()))
    }
}

impl<T: Stored<Owned = T> + 'static> IntoVal<Option<T>> for T {
    fn into_val(self) -> Val<Option<T>> {
        Val::from_expr(Expr::Lit(self.to_value()))
    }
}

impl<T: Stored<Owned = T> + 'static> IntoVal<Option<T>> for Val<T> {
    fn into_val(self) -> Val<Option<T>> {
        self.some()
    }
}

impl<T: Stored<Owned = T> + 'static> IntoVal<Option<T>> for Option<Val<T>> {
    fn into_val(self) -> Val<Option<T>> {
        match self {
            Some(v) => v.some(),
            None => Val::none(),
        }
    }
}

impl IntoVal<String> for &str {
    fn into_val(self) -> Val<String> {
        Val::from_expr(Expr::Lit(Value::Text(self.to_string())))
    }
}

impl IntoVal<Option<String>> for &str {
    fn into_val(self) -> Val<Option<String>> {
        Val::from_expr(Expr::Lit(Value::Text(self.to_string())))
    }
}

impl IntoVal<Option<String>> for Option<&str> {
    fn into_val(self) -> Val<Option<String>> {
        match self {
            Some(s) => Val::from_expr(Expr::Lit(Value::Text(s.to_string()))),
            None => Val::none(),
        }
    }
}

/// Conversion into [`Val<Option<T>>`] for optional builder setters (`Order::new().note(None)`,
/// `.coupon_id(opt_val)`, `.note(Some("hi"))`, `.note(val)`).
///
/// Implemented for every type that implements [`IntoVal<Option<T>>`]: `T`, `Val<T>`,
/// `Val<Option<T>>`, `Option<T>`, `Option<Val<T>>`, [`NoneValue`], and (for `String`) `&str` and
/// `Option<&str>`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be converted into an optional `Val<Option<{T}>>`",
    label = "expected `None`, `Some(..)`, `{T}`, `Val<{T}>`, `Option<Val<{T}>>`, or `Val<Option<{T}>>`"
)]
pub trait IntoOptVal<T: Stored<Owned = T> + 'static> {
    /// Converts `self` into a run-scoped [`Val<Option<T>>`].
    fn into_opt_val(self) -> Val<Option<T>>;
}

impl<T: Stored<Owned = T> + 'static, V: IntoVal<Option<T>>> IntoOptVal<T> for V {
    fn into_opt_val(self) -> Val<Option<T>> {
        self.into_val()
    }
}

/// An `#[opaque]` function's call: run on the values where they are known (a concrete run), else
/// a stand-in naming the function and its arguments.
#[doc(hidden)]
#[track_caller]
pub fn opaque_call<T>(name: &str, args: Vec<Expr>, f: fn(&[Value]) -> Value) -> Val<T> {
    crate::values::HATCH_AT.with(|h| h.set(Some(std::panic::Location::caller())));
    if crate::concrete::concrete() {
        let vals: Vec<Value> = args.iter().map(crate::concrete::lit_of).collect();
        return Val::from_expr(Expr::Lit(f(&vals)));
    }
    let val = args.iter().map(|a| a.val()).collect::<Option<Vec<Value>>>().map(|v| f(&v));
    Val::from_expr(Expr::Call { name: name.into(), args, val, f: Some(crate::model::CallFn(f)) })
}

/// Concrete fast-path helper for tuple-returning `#[opaque]` functions: records caller location
/// and, in concrete mode, returns the concrete argument values so the plain function runs once.
#[doc(hidden)]
#[track_caller]
pub fn opaque_concrete_args(args: &[Expr]) -> Option<Vec<Value>> {
    crate::values::HATCH_AT.with(|h| h.set(Some(std::panic::Location::caller())));
    if crate::concrete::concrete() {
        Some(args.iter().map(crate::concrete::lit_of).collect())
    } else {
        None
    }
}

/// Projection helper for tuple-returning `#[opaque]` functions with a precomputed concrete value
/// so the plain body evaluates at most once even when all arguments are literal in trace/real mode.
#[doc(hidden)]
#[track_caller]
pub fn opaque_call_val<T>(
    name: &str,
    args: Vec<Expr>,
    val: Option<Value>,
    f: fn(&[Value]) -> Value,
) -> Val<T> {
    crate::values::HATCH_AT.with(|h| h.set(Some(std::panic::Location::caller())));
    Val::from_expr(Expr::Call {
        name: name.into(),
        args,
        val,
        f: Some(crate::model::CallFn(f)),
    })
}
