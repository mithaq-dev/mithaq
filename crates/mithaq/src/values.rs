//! The values a decision computes with. Each holds an `Expr`: a known value at request time, a
//! stand-in while tracing. A stand-in never shows its value: comparing it is a question.
//!
//! Few-valued types (`bool`, enums, `Option`) are lazy: a field or request value of such a type is
//! a `Few<T>`, which can be copied into a write without asking anything. Only `.get()` (or `==`,
//! `is_none()`) asks which value it is.

use crate::model::*;
use crate::trace::{ask, here};
use std::cmp::Ordering;
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Add, Div, Mul, Neg, Sub};

/// How a field is stored, so a keeper can fetch and write it.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Ty {
    Int,
    Bool,
    Text,
    Key,
    Instant,
    Date,
    Duration,
    Raw,
    Enum,
}

/// A value a field holds and a decision reads.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid `mithaq` field value",
    label = "use a kit value (`Int`, `Text`, `bool`, `Few<bool>`, `Instant`, `Date`, `Duration`, `Key`, `Raw`, `Option<..>`) or `#[derive(Finite)]` enum"
)]
pub trait FieldValue: Sized + Clone {
    /// The storage type tag for this field value.
    const TY: Ty;
    /// Read from an expression: a stand-in, or a question for the few-valued types.
    fn read(e: Expr) -> Self;
    #[doc(hidden)]
    fn expr(&self) -> Expr;
    /// A request list's values per item, by the names the tracer gives them
    /// (`name[*]`: each item's key; `name[*].field`: each item's field): the read plan binds a
    /// read keyed by every item to them. Nothing for a value that is not a list.
    fn items(&self, _name: &str) -> Vec<(String, Value)> {
        vec![]
    }
    /// A request sum type's data (`Sum`): more request values, by name.
    fn more_inputs(&self) -> Vec<(&'static str, Expr)> {
        vec![]
    }
    /// Their types.
    fn more_tys() -> Vec<(&'static str, Ty)> {
        vec![]
    }
    /// Every value of a few-valued type, as stored (an enum's variants, a flag's two,
    /// an absent-or-value's null and its value's); nothing for the others.
    fn domain() -> Vec<Value> {
        vec![]
    }
    /// This request value with each of its parts replaced by `f(label, type, value)`:
    /// the differential test's request generator. A value not known (a stand-in) stays.
    fn remap(&self, label: &str, f: &mut Remap) -> Self {
        match self.expr().val() {
            Some(v) => Self::read(Expr::Lit(f(label, Self::TY, &v))),
            None => self.clone(),
        }
    }
    /// Why a list's item is outside its type (`Item::outside_item`); nothing for a value
    /// that is not a list.
    fn outside_items(&self, _label: &str) -> Option<String> {
        None
    }
}

/// A request value's generator: `(label, type, value)` to the value put in its place.
pub type Remap<'a> = dyn FnMut(&str, Ty, &Value) -> Value + 'a;

/// The form a field of type `T` takes in a record or a request: `T` itself, or `Few<T>`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be stored in a `#[kind]` or `#[request]` field",
    label = "for enums, add `#[derive(Finite)]`; otherwise use a kit value type"
)]
pub trait Stored {
    /// The traced kit representation held for this stored type.
    type Held: FieldValue;
}
/// The traced kit value type corresponding to a stored field type `T`.
pub type Val<T> = <T as Stored>::Held;

#[track_caller]
fn cmp_ask(l: Expr, op: CmpOp, r: Expr) -> bool {
    cmp_ask_at(l, op, r, std::panic::Location::caller())
}

/// A comparison asked at the deed's line (a kit-made predicate: the lock's reads).
pub(crate) fn cmp_ask_at(l: Expr, op: CmpOp, r: Expr, at: &'static std::panic::Location<'static>) -> bool {
    if crate::concrete::concrete() {
        let a = Atom::Cmp { l, op, r };
        let ans = a.eval().unwrap_or_else(|| panic!("fault: a comparison with no answer at request time ({a:?})"));
        return crate::concrete::tape(ans) == 0;
    }
    here(at);
    let atom = Atom::Cmp { l, op, r };
    let known = atom.eval();
    ask(atom, known) == 0
}

/// A comparison as a value: yes or no, by the answer the question would get, asked of no one.
pub(crate) fn test(l: Expr, op: CmpOp, r: Expr) -> Few<bool> {
    // at request time too it stays its comparison (see `lazy`)
    Few::read(Expr::If { test: Box::new(Atom::Cmp { l, op, r }), then: Box::new(Expr::Lit(Value::Bool(true))), els: Box::new(Expr::Lit(Value::Bool(false))) })
}

/// The question a yes/no value stands for: its comparison, when it is one (`is_lt`), else its truth.
fn truth_of(e: Expr) -> Atom {
    match e {
        Expr::If { test, then, els } if *then == Expr::Lit(Value::Bool(true)) && *els == Expr::Lit(Value::Bool(false)) => *test,
        e => Atom::Truth(e),
    }
}

/// The question a yes/no value stands for, and whether it is that question's yes
/// (`false` for a negated one, `!x.is_none()`): asking it asks the question itself.
fn polar(e: Expr) -> (Atom, bool) {
    match e {
        Expr::If { test, then, els } if *then == Expr::Lit(Value::Bool(false)) && *els == Expr::Lit(Value::Bool(true)) => (*test, false),
        e => (truth_of(e), true),
    }
}

fn bin(op: BinOp, l: Expr, r: Expr) -> Expr {
    // on plain values the sum is done as it is written: a literal, not a tree
    if let (true, Expr::Lit(_), Expr::Lit(_)) = (crate::concrete::concrete(), &l, &r) {
        let e = Expr::Bin { op, l: Box::new(l), r: Box::new(r) };
        return match e.val() {
            Some(v) => Expr::Lit(v),
            None => e,
        };
    }
    Expr::Bin { op, l: Box::new(l), r: Box::new(r) }
}

macro_rules! dual {
    ($(#[$m:meta])* $name:ident, $ty:expr) => {
        $(#[$m])*
        /// A traced value of this type: a literal, a request input, a field read, or an expression over
        /// them. A deed computes with it as with the plain type; the trace records how it was computed.
        #[derive(Clone)]
        pub struct $name(pub(crate) Expr);
        impl FieldValue for $name {
            const TY: Ty = $ty;
            fn read(e: Expr) -> Self { $name(e) }
            fn expr(&self) -> Expr { self.0.clone() }
        }
        impl Stored for $name { type Held = $name; }
        impl From<&$name> for $name { fn from(v: &$name) -> Self { v.clone() } }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                match self.0.val() { Some(v) => write!(f, "{v:?}"), None => write!(f, "<{}>", stringify!($name)) }
            }
        }
        impl $name {
            /// `self == o` as a lazy yes/no, asking nothing.
            pub fn is_eq(&self, o: impl Into<$name>) -> Few<bool> { test(self.0.clone(), CmpOp::Eq, o.into().0) }
            /// Wraps this value as present (`Some`), without asking.
            ///
            /// ```rust,ignore
            /// # use mithaq::prelude::*;
            /// # fn wrap(v: Text) -> Few<Option<Text>> {
            /// let name: Few<Option<Text>> = v.some();
            /// # name
            /// # }
            /// ```
            pub fn some(&self) -> Few<Option<$name>> { Few(self.0.clone(), PhantomData) }
        }
        impl PartialEq for $name {
            #[track_caller]
            fn eq(&self, o: &Self) -> bool { cmp_ask(self.0.clone(), CmpOp::Eq, o.0.clone()) }
            #[allow(clippy::partialeq_ne_impl)]
            #[track_caller]
            fn ne(&self, o: &Self) -> bool { !cmp_ask(self.0.clone(), CmpOp::Eq, o.0.clone()) }
        }
    };
}

macro_rules! ordered {
    ($name:ident) => {
        impl PartialOrd for $name {
            fn partial_cmp(&self, _: &Self) -> Option<Ordering> {
                panic!("an Option, tuple, or derived comparison is not traced: compare the inner values with <, <=, >, >= directly, or use .is_lt(..)")
            }
            #[track_caller]
            fn lt(&self, o: &Self) -> bool { cmp_ask(self.0.clone(), CmpOp::Lt, o.0.clone()) }
            #[track_caller]
            fn le(&self, o: &Self) -> bool { cmp_ask(self.0.clone(), CmpOp::Le, o.0.clone()) }
            #[track_caller]
            fn gt(&self, o: &Self) -> bool { cmp_ask(self.0.clone(), CmpOp::Gt, o.0.clone()) }
            #[track_caller]
            fn ge(&self, o: &Self) -> bool { cmp_ask(self.0.clone(), CmpOp::Ge, o.0.clone()) }
        }
        impl $name {
            /// Returns the smaller of `self` and `o`.
            pub fn min(self, o: impl Into<Self>) -> Self { $name(bin(BinOp::Min, self.0, o.into().0)) }
            /// Returns the larger of `self` and `o`.
            pub fn max(self, o: impl Into<Self>) -> Self { $name(bin(BinOp::Max, self.0, o.into().0)) }
            /// `self < o` as a lazy yes/no, asking nothing (`.select(a, b)` picks by it).
            pub fn is_lt(&self, o: impl Into<$name>) -> Few<bool> { test(self.0.clone(), CmpOp::Lt, o.into().0) }
            /// `self <= o` as a lazy yes/no, asking nothing.
            pub fn is_le(&self, o: impl Into<$name>) -> Few<bool> { test(self.0.clone(), CmpOp::Le, o.into().0) }
            /// `self > o` as a lazy yes/no, asking nothing.
            pub fn is_gt(&self, o: impl Into<$name>) -> Few<bool> { test(self.0.clone(), CmpOp::Gt, o.into().0) }
            /// `self >= o` as a lazy yes/no, asking nothing.
            pub fn is_ge(&self, o: impl Into<$name>) -> Few<bool> { test(self.0.clone(), CmpOp::Ge, o.into().0) }
        }
    };
}

dual!(
    /// A whole number (counts, money in minor units, versions, positions).
    Int, Ty::Int
);
ordered!(Int);
dual!(
    Instant, Ty::Instant
);
ordered!(Instant);
dual!(
    /// A calendar day (microseconds at its midnight, UTC).
    Date, Ty::Date
);
ordered!(Date);
dual!(
    /// A length of time, in microseconds.
    Duration, Ty::Duration
);
ordered!(Duration);
dual!(
    /// Text: compared for equality; anything else goes through a function (`opaque`).
    /// Does not implement `Display`, because while tracing a deed the value is a symbolic
    /// stand-in rather than a concrete string.
    Text, Ty::Text
);
dual!(
    /// A stored value the decision only copies (bytes, json, arrays).
    Raw, Ty::Raw
);

/// A JSON object a field stores, given as a typed shape (`#[derive(Payload)]`): each field
/// a key, named as the field or by `#[stored_as("..")]` (a dotted key nests: `recipient.name`).
pub trait Payload {
    /// The shape's name (its type's).
    const NAME: &'static str;
    /// Each field's key, in the shape's order.
    const KEYS: &'static [&'static str];
    /// Each field's value, in the shape's order.
    fn args(&self) -> Vec<Expr>;
}

impl Raw {
    /// The shape as its JSON object (`Raw::of(PassSent { recipient, days, pass_name })`):
    /// computed at request time from the fields' values, which the planner sees one by one.
    #[track_caller]
    pub fn of<P: Payload>(shape: P) -> Raw {
        Raw::of_parts(P::NAME, P::KEYS, shape.args())
    }
    /// A shape's JSON object from its name, keys and values (a `#[derive(Payload)]`
    /// enum's variant).
    #[doc(hidden)]
    #[track_caller]
    pub fn of_parts(name: &str, keys: &[&str], args: Vec<Expr>) -> Raw {
        let mut all = vec![Expr::Lit(Value::Text(keys.join(",")))];
        all.extend(args);
        opaque::<Raw>(name, &all, payload_json)
    }
    /// An empty JSON/value list (`[]`).
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// let empty = Raw::empty_list();
    /// ```
    pub fn empty_list() -> Raw {
        Raw(Expr::Lit(Value::List(vec![])))
    }
    /// An empty JSON object (`"{}"`).
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// let empty = Raw::empty_object();
    /// ```
    pub fn empty_object() -> Raw {
        Raw(Expr::Lit(Value::Text("{}".into())))
    }
    /// A literal JSON/text value wrapped as [`Raw`].
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// let payload = Raw::json_lit("{}");
    /// ```
    pub fn json_lit(s: &str) -> Raw {
        Raw(Expr::Lit(Value::Text(s.into())))
    }
}

/// A kind's field stored as several stored parts (`#[stored_as(kind, data)] body: Body`): a
/// `#[derive(Payload)]` enum whose variant is one part and whose data is the other, so the two
/// cannot disagree.
pub trait MultiField: Sized {
    /// Each column's type, in the field's order.
    const TYS: &'static [Ty];
    /// FieldValue `n`'s value.
    fn expr(&self, n: usize) -> Expr;
    /// FieldValue `n`'s values, where it has few.
    fn domain(n: usize) -> Vec<Value>;
    /// No default: `..Default::default()` on the kind refuses it.
    fn unset() -> Self {
        panic!("a field stored as several columns has no default: give it")
    }
}

/// A payload's JSON: the keys (the first argument, joined by `,`), then their values.
fn payload_json(v: &[Value]) -> Value {
    fn json(v: &Value) -> serde_json::Value {
        match v {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => (*b).into(),
            Value::Int(i) => (*i).into(),
            Value::Text(t) => t.clone().into(),
            Value::List(items) => items.iter().map(json).collect(),
        }
    }
    let Value::Text(keys) = &v[0] else { panic!("fault: a payload's keys are text") };
    let mut out = serde_json::Map::new();
    for (k, x) in keys.split(',').zip(&v[1..]) {
        match k.split_once('.') {
            Some((outer, inner)) => {
                let o = out.entry(outer).or_insert_with(|| serde_json::Value::Object(Default::default()));
                o.as_object_mut().expect("an object").insert(inner.into(), json(x));
            }
            None => {
                out.insert(k.to_string(), json(x));
            }
        }
    }
    Value::Text(serde_json::Value::Object(out).to_string())
}

impl Int {
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// let count = Int::ZERO;
    /// ```
    pub const ZERO: Int = Int(Expr::Lit(Value::Int(0)));
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// let next = Int::ONE;
    /// ```
    pub const ONE: Int = Int(Expr::Lit(Value::Int(1)));
    /// Literal integer `i`.
    pub fn lit(i: i64) -> Self { Int(Expr::Lit(Value::Int(i))) }
    /// The plain number, where it is known: an answer's field after its request committed, or a
    /// literal. `None` for a value that is still symbolic (inside `decide` while a deed is traced).
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// assert_eq!((Int::lit(40) - Int::lit(15)).value(), Some(25));
    /// ```
    pub fn value(&self) -> Option<i64> { self.0.val().and_then(|v| v.as_int()) }
}
impl From<i64> for Int {
    fn from(i: i64) -> Self { Int::lit(i) }
}
impl From<i32> for Int {
    fn from(i: i32) -> Self { Int::lit(i as i64) }
}
impl Add for Int {
    type Output = Int;
    fn add(self, o: Int) -> Int { Int(bin(BinOp::Add, self.0, o.0)) }
}
impl Sub for Int {
    type Output = Int;
    fn sub(self, o: Int) -> Int { Int(bin(BinOp::Sub, self.0, o.0)) }
}
impl Mul for Int {
    type Output = Int;
    fn mul(self, o: Int) -> Int { Int(bin(BinOp::Mul, self.0, o.0)) }
}
impl Div for Int {
    type Output = Int;
    fn div(self, o: Int) -> Int { Int(bin(BinOp::Div, self.0, o.0)) }
}
impl Neg for Int {
    type Output = Int;
    fn neg(self) -> Int { Int(bin(BinOp::Sub, Expr::Lit(Value::Int(0)), self.0)) }
}
macro_rules! int_with_i64 {
    ($($tr:ident $f:ident $op:ident),*) => {$(
        impl $tr<i64> for Int { type Output = Int; fn $f(self, o: i64) -> Int { Int(bin(BinOp::$op, self.0, Expr::Lit(Value::Int(o)))) } }
        impl $tr<i64> for &Int { type Output = Int; fn $f(self, o: i64) -> Int { Int(bin(BinOp::$op, self.0.clone(), Expr::Lit(Value::Int(o)))) } }
        impl $tr<Int> for i64 { type Output = Int; fn $f(self, o: Int) -> Int { Int(bin(BinOp::$op, Expr::Lit(Value::Int(self)), o.0)) } }
        impl $tr<&Int> for i64 { type Output = Int; fn $f(self, o: &Int) -> Int { Int(bin(BinOp::$op, Expr::Lit(Value::Int(self)), o.0.clone())) } }
        impl $tr<&Int> for Int { type Output = Int; fn $f(self, o: &Int) -> Int { Int(bin(BinOp::$op, self.0, o.0.clone())) } }
        impl $tr<&Int> for &Int { type Output = Int; fn $f(self, o: &Int) -> Int { Int(bin(BinOp::$op, self.0.clone(), o.0.clone())) } }
        impl $tr<Int> for &Int { type Output = Int; fn $f(self, o: Int) -> Int { Int(bin(BinOp::$op, self.0.clone(), o.0)) } }
    )*};
}
int_with_i64!(Add add Add, Sub sub Sub, Mul mul Mul, Div div Div);
impl std::ops::AddAssign<i64> for Int {
    fn add_assign(&mut self, o: i64) { *self = self.clone() + o; }
}
impl PartialEq<i64> for Int {
    #[track_caller]
    fn eq(&self, o: &i64) -> bool { cmp_ask(self.0.clone(), CmpOp::Eq, Expr::Lit(Value::Int(*o))) }
}
impl PartialEq<Int> for i64 {
    #[track_caller]
    fn eq(&self, o: &Int) -> bool { *o == *self }
}
impl PartialOrd<i64> for Int {
    fn partial_cmp(&self, _: &i64) -> Option<Ordering> { panic!("an Option, tuple, or derived comparison is not traced: compare the inner values with <, <=, >, >= directly, or use .is_lt(..)") }
    #[track_caller]
    fn lt(&self, o: &i64) -> bool { cmp_ask(self.0.clone(), CmpOp::Lt, Expr::Lit(Value::Int(*o))) }
    #[track_caller]
    fn le(&self, o: &i64) -> bool { cmp_ask(self.0.clone(), CmpOp::Le, Expr::Lit(Value::Int(*o))) }
    #[track_caller]
    fn gt(&self, o: &i64) -> bool { cmp_ask(self.0.clone(), CmpOp::Gt, Expr::Lit(Value::Int(*o))) }
    #[track_caller]
    fn ge(&self, o: &i64) -> bool { cmp_ask(self.0.clone(), CmpOp::Ge, Expr::Lit(Value::Int(*o))) }
}
impl PartialOrd<Int> for i64 {
    fn partial_cmp(&self, _: &Int) -> Option<Ordering> { panic!("an Option, tuple, or derived comparison is not traced: compare the inner values with <, <=, >, >= directly, or use .is_lt(..)") }
    #[track_caller]
    fn lt(&self, o: &Int) -> bool { *o > *self }
    #[track_caller]
    fn le(&self, o: &Int) -> bool { *o >= *self }
    #[track_caller]
    fn gt(&self, o: &Int) -> bool { *o < *self }
    #[track_caller]
    fn ge(&self, o: &Int) -> bool { *o <= *self }
}

impl Duration {
    /// A constant duration of `us` microseconds.
    pub const fn micros(us: i64) -> Self { Duration(Expr::Lit(Value::Int(us))) }
    /// A constant duration of `s` seconds.
    pub const fn seconds(s: i64) -> Self { Duration::micros(s * 1_000_000) }
    /// A constant duration of `m` minutes.
    pub const fn minutes(m: i64) -> Self { Duration::seconds(m * 60) }
    /// A constant duration of `h` hours.
    pub const fn hours(h: i64) -> Self { Duration::minutes(h * 60) }
    /// A constant duration of `d` days.
    pub const fn days(d: i64) -> Self { Duration::hours(d * 24) }
    /// `n` days, `n` computed.
    pub fn days_of(n: Int) -> Self { Duration(bin(BinOp::Mul, n.0, Expr::Lit(Value::Int(86_400_000_000)))) }
    /// Truncates this duration to whole seconds.
    pub fn whole_seconds(self) -> Int { Int(bin(BinOp::Div, self.0, Expr::Lit(Value::Int(1_000_000)))) }
    /// Truncates this duration to whole days.
    pub fn whole_days(self) -> Int { Int(bin(BinOp::Div, self.0, Expr::Lit(Value::Int(86_400_000_000)))) }
    /// The bound in microseconds, when it is a constant (an ending's window).
    pub fn constant_us(&self) -> i64 { self.0.val().and_then(|v| v.as_int()).unwrap_or(-1) }
}
impl Add for Duration {
    type Output = Duration;
    fn add(self, o: Duration) -> Duration { Duration(bin(BinOp::Add, self.0, o.0)) }
}
impl Sub for Duration {
    type Output = Duration;
    fn sub(self, o: Duration) -> Duration { Duration(bin(BinOp::Sub, self.0, o.0)) }
}
impl Add<Duration> for Instant {
    type Output = Instant;
    fn add(self, o: Duration) -> Instant { Instant(bin(BinOp::Add, self.0, o.0)) }
}
impl Sub<Duration> for Instant {
    type Output = Instant;
    fn sub(self, o: Duration) -> Instant { Instant(bin(BinOp::Sub, self.0, o.0)) }
}
impl Sub for Instant {
    type Output = Duration;
    fn sub(self, o: Instant) -> Duration { Duration(bin(BinOp::Sub, self.0, o.0)) }
}
impl Instant {
    /// An instant at `us` microseconds since the Unix epoch.
    pub fn micros(us: i64) -> Self { Instant(Expr::Lit(Value::Int(us))) }
    /// The instant as a number of microseconds.
    pub fn as_micros(&self) -> Int { Int(self.0.clone()) }
    /// The calendar day this instant falls on (UTC).
    pub fn date(self) -> Date {
        let day = Expr::Lit(Value::Int(86_400_000_000));
        Date(bin(BinOp::Mul, bin(BinOp::Div, self.0, day.clone()), day))
    }
}
impl Date {
    /// Returns the midnight [`Instant`] at the start of this UTC date.
    pub fn start(self) -> Instant { Instant(self.0) }
}

impl Text {
    /// Literal text `s`.
    pub fn lit(s: &str) -> Self { Text(Expr::Lit(Value::Text(s.to_string()))) }
}
impl From<&str> for Text {
    fn from(s: &str) -> Self { Text::lit(s) }
}
impl From<&String> for Text {
    fn from(s: &String) -> Self { Text::lit(s) }
}
impl From<String> for Text {
    fn from(s: String) -> Self { Text::lit(&s) }
}
impl PartialEq<&str> for Text {
    #[track_caller]
    fn eq(&self, o: &&str) -> bool { cmp_ask(self.0.clone(), CmpOp::Eq, Expr::Lit(Value::Text(o.to_string()))) }
}

/// A key whose record nothing promises is there: a request's, a selection's, one built
/// from a value. Reading it asks whether it is there (`world.read(K::by_key(..))`).
pub struct Unknown;
/// Marks a key kept present by a declared reference (`#[reference(to = K)]`, which the store
/// keeps): only a reference field's accessor gives such a key, and only such a key is followed
/// (`world.follow`) with no existence question.
pub struct Present;

/// The key of a record of kind `K`.
#[repr(C)]
pub struct Key<K, P = Unknown>(pub(crate) Expr, PhantomData<fn() -> (K, P)>, Option<std::rc::Rc<[(String, Expr)]>>);
/// A present key is a key: it reads, compares and is stored as one.
impl<K> std::ops::Deref for Key<K, Present> {
    type Target = Key<K>;
    fn deref(&self) -> &Key<K> {
        // SAFETY: `Key<K, Present>` and `Key<K, Unknown>` differ only in a zero-sized marker
        // (`PhantomData`), and `#[repr(C)]` lays both out alike.
        unsafe { &*(self as *const Key<K, Present> as *const Key<K>) }
    }
}
impl<K> Key<K> {
    /// Literal key with text `s`.
    pub fn lit(s: &str) -> Self { Key(Expr::Lit(Value::Text(s.to_string())), PhantomData, None) }
    #[doc(hidden)]
    pub fn of(e: Expr) -> Self { Key(e, PhantomData, None) }
}
impl<K, P> Key<K, P> {
    /// The same value as the key of another kind (a grant keyed by its payment's id).
    pub fn cast<K2>(&self) -> Key<K2> { Key(self.0.clone(), PhantomData, None) }
    /// The key as nothing promises it (a present key read again, compared, or stored).
    pub fn unknown(&self) -> Key<K> { Key(self.0.clone(), PhantomData, None) }
    /// Wraps this key as present (`Some`), without asking.
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Account { #[key] pub id: Key<Account>, pub balance: Int }
    /// # fn wrap(acct: &AccountRec) -> Few<Option<Key<Account>>> {
    /// let account_id: Few<Option<Key<Account>>> = acct.id().some();
    /// # account_id
    /// # }
    /// # fn main() {}
    /// ```
    pub fn some(&self) -> Few<Option<Key<K>>> { Few(self.0.clone(), PhantomData) }
    /// The key's underlying value as [`Text`].
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Account { #[key] pub id: Key<Account> }
    /// # fn as_txt(id: &Key<Account>) -> Text {
    /// let id_text: Text = id.as_text();
    /// # id_text
    /// # }
    /// # fn main() {}
    /// ```
    pub fn as_text(&self) -> Text { Text(self.0.clone()) }
}
impl<K> Key<K, Present> {
    #[doc(hidden)]
    pub fn __referenced(k: Key<K>) -> Self { Key(k.0, PhantomData, None) }
    #[doc(hidden)]
    pub fn __referenced_at(parts: Vec<(String, Expr)>) -> Self {
        Key(parts[0].1.clone(), PhantomData, Some(parts.into()))
    }
    /// The key's parts, named as `K`'s key fields (`key` its first's name, for a single key).
    pub fn parts(&self, key: &[&str]) -> Vec<(String, Expr)> {
        match &self.2 {
            Some(p) => p.to_vec(),
            None => vec![(key[0].to_string(), self.0.clone())],
        }
    }
}
impl<K, P> Clone for Key<K, P> {
    fn clone(&self) -> Self { Key(self.0.clone(), PhantomData, self.2.clone()) }
}
impl<K, P> FieldValue for Key<K, P> {
    const TY: Ty = Ty::Key;
    fn read(e: Expr) -> Self { Key(e, PhantomData, None) }
    fn expr(&self) -> Expr { self.0.clone() }
}
impl<K> Stored for Key<K> { type Held = Key<K>; }
impl<K, P> From<&Key<K, P>> for Key<K> {
    fn from(v: &Key<K, P>) -> Self { v.unknown() }
}
impl<K> From<Key<K, Present>> for Key<K> {
    fn from(v: Key<K, Present>) -> Self { v.unknown() }
}
impl<K, P> fmt::Debug for Key<K, P> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0.val() { Some(v) => write!(f, "{v:?}"), None => write!(f, "<Key>") }
    }
}
impl<K, P, Q> PartialEq<Key<K, Q>> for Key<K, P> {
    #[track_caller]
    fn eq(&self, o: &Key<K, Q>) -> bool { cmp_ask(self.0.clone(), CmpOp::Eq, o.0.clone()) }
    #[allow(clippy::partialeq_ne_impl)]
    #[track_caller]
    fn ne(&self, o: &Key<K, Q>) -> bool { !cmp_ask(self.0.clone(), CmpOp::Eq, o.0.clone()) }
}

impl FieldValue for bool {
    const TY: Ty = Ty::Bool;
    fn read(e: Expr) -> Self {
        // a lazy yes/no of several tests (`a & b`, `!a | b`) is asked test by test, as `&&` and
        // `||` would ask them; a plain test is its own question
        if let Expr::If { test, then, els } = &e {
            let both_bool = |x: &Expr| matches!(x, Expr::Lit(Value::Bool(_)) | Expr::If { .. });
            if both_bool(then) && both_bool(els) {
                let known = test.eval();
                let next = if ask((**test).clone(), known) == 0 { then } else { els };
                // a plain yes or no is the answer, asked of no one
                return match &**next {
                    Expr::Lit(Value::Bool(b)) => *b,
                    e => bool::read(e.clone()),
                };
            }
        }
        let (atom, yes) = polar(e);
        let known = atom.eval();
        (ask(atom, known) == 0) == yes
    }
    fn expr(&self) -> Expr { Expr::Lit(Value::Bool(*self)) }
    fn domain() -> Vec<Value> { vec![Value::Bool(true), Value::Bool(false)] }
    fn remap(&self, _: &str, _: &mut Remap) -> Self { *self }
}
impl Stored for bool { type Held = Few<bool>; }

impl<T: FieldValue> FieldValue for Option<T> {
    const TY: Ty = T::TY;
    fn read(e: Expr) -> Self {
        let atom = Atom::Null(e.clone());
        let known = atom.eval();
        if ask(atom, known) == 0 { None } else { Some(T::read(e)) }
    }
    fn expr(&self) -> Expr {
        match self {
            None => Expr::Lit(Value::Null),
            Some(v) => v.expr(),
        }
    }
    fn domain() -> Vec<Value> { [vec![Value::Null], T::domain()].concat() }
    fn remap(&self, _: &str, _: &mut Remap) -> Self { self.clone() }
}
impl<T: FieldValue> Stored for Option<T> { type Held = Few<Option<T>>; }

/// A few-valued value, lazy: copied into a write as it is; `.get()` asks which value it is.
///
/// # Optional fields (`Few<Option<T>>`)
///
/// Value types (`Int`, `Text`, `Instant`, `Date`, `Duration`, `Raw`, `Key<K, P>`, `Finite` enums,
/// `bool`, `i64`) implement `From<T>` and `From<&T>` for `Few<Option<T>>`, so inside
/// [`rec!`](crate::rec) or `.set(Field, val)` a present optional value can be written directly as
/// `val` or `&val`, and an absent one as `None`.
///
/// # Using `.get()` in conditions
///
/// `Few<T>` is lazy: comparing it or branching on it in `if` requires `.get()` (which records the
/// question in the deed's trace).
pub struct Few<T>(pub(crate) Expr, PhantomData<fn() -> T>);
impl<T> Clone for Few<T> {
    fn clone(&self) -> Self { Few(self.0.clone(), PhantomData) }
}
impl<T: FieldValue> Few<T> {
    /// Which value it is: the question, answered.
    #[track_caller]
    pub fn get(&self) -> T {
        here(std::panic::Location::caller());
        T::read(self.0.clone())
    }
}
impl<T: FieldValue> FieldValue for Few<T> {
    const TY: Ty = T::TY;
    fn read(e: Expr) -> Self { Few(e, PhantomData) }
    fn expr(&self) -> Expr { self.0.clone() }
    fn domain() -> Vec<Value> { T::domain() }
}
impl<T: FieldValue> From<T> for Few<T> {
    fn from(v: T) -> Self { Few(v.expr(), PhantomData) }
}
impl<T: FieldValue> From<&Few<T>> for Few<T> {
    fn from(v: &Few<T>) -> Self { v.clone() }
}
impl<T: FieldValue + PartialEq> PartialEq<T> for Few<T> {
    #[track_caller]
    fn eq(&self, o: &T) -> bool { self.get() == *o }
}
impl Few<bool> {
    /// `yes` where this is true, else `no`: one value, no question asked (the keeper
    /// computes it where it commits; a branch would double the paths). Pick into a value type
    /// (`Int`, `Instant`, ..) or a `Few<T>`; picking into a plain `bool` or enum asks.
    pub fn select<T: FieldValue>(&self, yes: impl Into<T>, no: impl Into<T>) -> T {
        let (atom, pos) = polar(self.0.clone());
        let (yes, no) = if pos { (yes.into().expr(), no.into().expr()) } else { (no.into().expr(), yes.into().expr()) };
        if crate::concrete::concrete() {
            let t = atom.eval().unwrap_or_else(|| panic!("fault: a pick with no answer at request time"));
            return T::read(if t == 0 { yes } else { no });
        }
        T::read(Expr::If { test: Box::new(atom), then: Box::new(yes), els: Box::new(no) })
    }
}

impl<T: FieldValue> Few<Option<T>> {
    /// Absent, as a lazy yes/no (`.get()` asks it).
    pub fn is_none(&self) -> Few<bool> {
        lazy(Atom::Null(self.0.clone()))
    }
    /// Present, as a lazy yes/no (`.get()` asks it).
    pub fn is_some(&self) -> Few<bool> {
        !self.is_none()
    }
    /// Present and `f` holds of the value, lazily (no for absent).
    pub fn is_some_and(&self, f: impl FnOnce(T) -> Few<bool>) -> Few<bool> {
        either(&self.is_none(), false.into(), f(T::read(self.0.clone())))
    }
    /// Absent, or `f` holds of the value, lazily.
    pub fn is_none_or(&self, f: impl FnOnce(T) -> Few<bool>) -> Few<bool> {
        either(&self.is_none(), true.into(), f(T::read(self.0.clone())))
    }
    /// The value, or `d` where absent (`COALESCE`), asking nothing.
    pub fn unwrap_or(&self, d: impl Into<T>) -> T {
        self.is_none().select::<T>(d, T::read(self.0.clone()))
    }
    /// Present, as the schema says it is (`expect(why)`): asks nothing; absent at request
    /// time, a fault (a defect), never a rejection path.
    #[track_caller]
    pub fn expect(&self, why: &str) -> Few<T> {
        crate::trace::note_defect(why, std::panic::Location::caller());
        if crate::trace::mode() != crate::trace::Mode::Trace && self.0.val() == Some(Value::Null) {
            panic!("fault: a defect: {why}");
        }
        Few(self.0.clone(), PhantomData)
    }
    /// Absent, as the schema says it is: asks nothing; present at request time, a fault.
    #[track_caller]
    pub fn expect_none(&self, why: &str) {
        crate::trace::note_defect(why, std::panic::Location::caller());
        if crate::trace::mode() != crate::trace::Mode::Trace && self.0.val().is_some_and(|v| v != Value::Null) {
            panic!("fault: a defect: {why}");
        }
    }
}
impl<T: FieldValue> Few<Option<T>> {
    /// Absent (`None`), without asking.
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// let empty: Few<Option<Int>> = Few::none();
    /// ```
    pub fn none() -> Self {
        Few(Expr::Lit(Value::Null), PhantomData)
    }
    /// Re-wraps the inner expression as `Few<T>` without asking, for use after an explicit
    /// `is_none` / `is_some` check.
    pub fn present_few(&self) -> Few<T> {
        Few(self.0.clone(), PhantomData)
    }
    /// Present and equal to one of `of`, as a lazy yes/no (no for absent).
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Finite)]
    /// # pub enum AccountReason { Closed, Frozen }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Account { #[key] pub id: Key<Account>, pub status_reason: Option<AccountReason> }
    /// # fn check(acct: &AccountRec) -> Few<bool> {
    /// acct.status_reason().is_in_some(&[AccountReason::Closed, AccountReason::Frozen])
    /// # }
    /// # fn main() {}
    /// ```
    pub fn is_in_some(&self, of: &[T]) -> Few<bool> {
        lazy(Atom::In { e: self.0.clone(), list: Expr::Lit(Value::List(of.iter().map(|x| x.expr().val().expect("a literal")).collect())) })
    }
    /// Converts an `Option<T>` into `Few<Option<T>>` (`None` becomes `Expr::Lit(Value::Null)`).
    pub fn from_option(o: Option<T>) -> Self {
        match o {
            Some(v) => Few(v.expr(), PhantomData),
            None => Few(Expr::Lit(Value::Null), PhantomData),
        }
    }
}
/// A test as a lazy yes/no, asking nothing (`sum_of`'s closures).
pub(crate) fn lazy(a: Atom) -> Few<bool> {
    // at request time too it stays its test (over plain values): asked, it is answered as the trace
    // asked it (`!x.is_none` asks whether `x` is absent, on both runs' tapes)
    Few::read(Expr::If { test: Box::new(a), then: Box::new(Expr::Lit(Value::Bool(true))), els: Box::new(Expr::Lit(Value::Bool(false))) })
}

impl<T: FieldValue> Few<T> {
    /// One of these values, as a lazy yes/no (no for nothing).
    pub fn is_in(&self, of: &[T]) -> Few<bool> {
        lazy(Atom::In { e: self.0.clone(), list: Expr::Lit(Value::List(of.iter().map(|x| x.expr().val().expect("a literal")).collect())) })
    }
}
/// Not, lazily.
impl std::ops::Not for Few<bool> {
    type Output = Few<bool>;
    fn not(self) -> Few<bool> {
        either(&self, false.into(), true.into())
    }
}

/// `yes` where `c` holds, else `no`, as a lazy yes/no, its tests kept (never folded,
/// at request time either: asked, `a & b` asks `a` then `b` on both runs' tapes, as `&&` would).
fn either(c: &Few<bool>, yes: Few<bool>, no: Few<bool>) -> Few<bool> {
    if let Expr::Lit(Value::Bool(b)) = c.0 {
        return if b { yes } else { no };
    }
    let (atom, pos) = polar(c.0.clone());
    let (yes, no) = if pos { (yes.0, no.0) } else { (no.0, yes.0) };
    Few::read(Expr::If { test: Box::new(atom), then: Box::new(yes), els: Box::new(no) })
}
impl std::ops::Not for &Few<bool> {
    type Output = Few<bool>;
    fn not(self) -> Few<bool> {
        !self.clone()
    }
}
macro_rules! lazy_logic {
    ($tr:ident $f:ident, |$a:ident, $b:ident| $body:expr) => {
        impl<R: Into<Few<bool>>> std::ops::$tr<R> for Few<bool> {
            type Output = Few<bool>;
            fn $f(self, o: R) -> Few<bool> {
                let ($a, $b) = (self, o.into());
                $body
            }
        }
        impl<R: Into<Few<bool>>> std::ops::$tr<R> for &Few<bool> {
            type Output = Few<bool>;
            fn $f(self, o: R) -> Few<bool> {
                let ($a, $b) = (self.clone(), o.into());
                $body
            }
        }
    };
}
// `a & b`, `a | b`: both, either, lazily (`&&`/`||` would force a `bool`: a question)
lazy_logic!(BitAnd bitand, |a, b| either(&a, b, false.into()));
lazy_logic!(BitOr bitor, |a, b| either(&a, true.into(), b));

impl<T: FieldValue> Few<T> {
    /// `self == o` between two traced values, as a lazy yes/no.
    pub fn is_eq(&self, o: impl Into<Few<T>>) -> Few<bool> {
        test(self.0.clone(), CmpOp::Eq, o.into().0)
    }
}

impl<T: FieldValue> Few<T> {
    /// The same value, as present (`Some`), without asking.
    pub fn some(&self) -> Few<Option<T>> { Few(self.0.clone(), PhantomData) }
}
impl<E: Finite + FieldValue> Few<E> {
    /// The enum's stored tag as [`Text`].
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Finite)]
    /// # pub enum Standing { Good, Suspended }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Account { #[key] pub id: Key<Account>, pub standing: Standing }
    /// # fn as_txt(acct: &AccountRec) -> Text {
    /// let standing_text: Text = acct.standing().as_text();
    /// # standing_text
    /// # }
    /// # fn main() {}
    /// ```
    pub fn as_text(&self) -> Text { Text(self.0.clone()) }
}
impl<T> fmt::Debug for Few<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0.val() { Some(v) => write!(f, "{v:?}"), None => write!(f, "<Few>") }
    }
}

/// An enum stored as text: the tracer tries each variant (`#[derive(Finite)]`).
pub trait Finite: Sized + Copy + 'static {
    /// All variants paired with their stored string representation.
    const VARIANTS: &'static [(Self, &'static str)];
    /// Returns the stored string name of this variant.
    fn stored(&self) -> &'static str {
        Self::VARIANTS.iter().find(|(v, _)| std::mem::discriminant(v) == std::mem::discriminant(self)).map(|(_, s)| *s).unwrap()
    }
    /// Reads a finite enum value from a traced expression.
    fn read_finite(e: Expr) -> Self {
        let of: Vec<String> = Self::VARIANTS.iter().map(|(_, s)| s.to_string()).collect();
        let atom = Atom::Variant { e, of };
        let known = atom.eval();
        Self::VARIANTS[ask(atom, known)].0
    }
}

/// What a patch field does to a stored optional value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchState {
    /// Leave the stored field unchanged.
    Keep,
    /// Clear the stored optional field to `NULL`.
    Clear,
    /// Set the stored optional field to `value`.
    Set,
}
impl Finite for PatchState {
    const VARIANTS: &'static [(Self, &'static str)] = &[(PatchState::Keep, "keep"), (PatchState::Clear, "clear"), (PatchState::Set, "set")];
}
impl FieldValue for PatchState {
    const TY: Ty = Ty::Enum;
    fn read(e: Expr) -> Self { Self::read_finite(e) }
    fn expr(&self) -> Expr { Expr::Lit(Value::Text(self.stored().to_string())) }
}
impl Stored for PatchState { type Held = Few<PatchState>; }

/// A request field that keeps, clears or sets a stored optional value. Lazy like a `Few`:
/// `rec.patch(field, &req.cap)` writes it asking nothing (nothing on keep, the null on clear, the
/// value on set); `.state` asks which it is. At request time its value is `[state, value]`.
pub struct Patch<T: Stored> {
    whole: Expr,
    /// Lazy patch state (`Keep`, `Clear`, or `Set`).
    pub state: Few<PatchState>,
    /// The new value when `state` is `PatchState::Set`.
    pub value: Val<T>,
}
impl<T: Stored> Clone for Patch<T> {
    fn clone(&self) -> Self { Patch { whole: self.whole.clone(), state: self.state.clone(), value: self.value.clone() } }
}
impl<T: Stored> Patch<T> {
    fn known(state: PatchState, value: Value) -> Self {
        let whole = Expr::Lit(Value::List(vec![Value::Text(state.stored().into()), value.clone()]));
        Patch { whole, state: Few::read(state.expr()), value: <Val<T> as FieldValue>::read(Expr::Lit(value)) }
    }
    /// Leave the stored value as it is.
    pub fn keep() -> Self { Self::known(PatchState::Keep, Value::Null) }
    /// Store nothing (the null).
    pub fn clear() -> Self { Self::known(PatchState::Clear, Value::Null) }
    /// Store this value.
    pub fn set(v: impl Into<Val<T>>) -> Self { Self::known(PatchState::Set, v.into().expr().val().unwrap_or(Value::Null)) }
    /// Which it is, lazy (`.get()` asks).
    pub fn state(&self) -> Few<PatchState> { self.state.clone() }
    /// Merges this patch against `stored`, returning `(merged, changed)`.
    ///
    /// Asks `self.state` (three paths), and compares `self.value` against `stored` only when
    /// `PatchState::Set`.
    #[track_caller]
    pub fn merge(&self, stored: Few<Option<Val<T>>>) -> (Few<Option<Val<T>>>, bool)
    where
        Val<T>: PartialEq,
    {
        match self.state().get() {
            PatchState::Keep => (stored, false),
            PatchState::Clear => (Few::none(), stored.is_some().get()),
            PatchState::Set => (Few::from_option(Some(self.value.clone())), stored != Some(self.value.clone())),
        }
    }
}
impl<T: Stored> FieldValue for Patch<T> {
    const TY: Ty = <Val<T> as FieldValue>::TY;
    fn read(e: Expr) -> Self {
        match &e {
            Expr::Input(n) => Patch { whole: e.clone(), state: Few::read(Expr::Input(format!("{n}.state"))), value: <Val<T> as FieldValue>::read(Expr::Input(format!("{n}.value"))) },
            Expr::Lit(Value::List(v)) if v.len() == 2 => Patch { whole: e.clone(), state: Few::read(Expr::Lit(v[0].clone())), value: <Val<T> as FieldValue>::read(Expr::Lit(v[1].clone())) },
            other => panic!("a patch is a request value, [state, value]; got {other:?}"),
        }
    }
    fn expr(&self) -> Expr { self.whole.clone() }
    /// The same state; a set value remapped (`name.value`).
    fn remap(&self, label: &str, f: &mut Remap) -> Self {
        match self.whole.val() {
            Some(Value::List(v)) if v.len() == 2 && v[1] != Value::Null => {
                let x = f(&format!("{label}.value"), Self::TY, &v[1]);
                Self::read(Expr::Lit(Value::List(vec![v[0].clone(), x])))
            }
            _ => self.clone(),
        }
    }
}
impl<T: Stored> Stored for Patch<T> { type Held = Patch<T>; }

/// A list a request carries, or one a function computes. While tracing it is one stand-in item.
#[derive(Clone)]
pub struct List<T> {
    pub(crate) expr: Expr,
    /// The items in this list.
    pub items: Vec<T>,
}

impl<T: Item> List<T> {
    /// Constructs a literal list from concrete items.
    pub fn new(items: Vec<T>) -> Self {
        let vals: Vec<Value> = items.iter().filter_map(|i| i.key_expr().val()).collect();
        List { expr: Expr::Lit(Value::List(vals)), items }
    }
    /// A list a function computes from its arguments (the opaque function for a fold: the ledger's periods).
    pub fn computed(name: &str, args: &[Expr], f: impl FnOnce(&[Value]) -> Vec<Value>) -> Self {
        let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
        match vals {
            Some(v) if crate::concrete::concrete() => {
                let items = f(&v);
                let v = Value::List(items.clone());
                crate::concrete::named(name, &v);
                List { expr: Expr::Lit(v), items: items.iter().map(T::from_value).collect() }
            }
            Some(v) if crate::trace::mode() == crate::trace::Mode::Real => {
                let items = f(&v);
                // the list keeps its arguments, with its value
                let expr = Expr::Call { name: name.into(), args: args.to_vec(), val: Some(Value::List(items.clone())), f: None };
                List { expr, items: items.iter().map(T::from_value).collect() }
            }
            _ => {
                let expr = Expr::Call { name: name.into(), args: args.to_vec(), val: None, f: None };
                List { expr, items: vec![T::stand_in(name)] }
            }
        }
    }
    /// The list of one value each item gives (`assets.project(ClipAsset::upload)`): at request time
    /// those values; while tracing, a request value named after the list and the field (a
    /// projection of the request, not an opaque function: `list.contains(&x)` in a selection is `x
    /// = ANY(list)` at the keeper).
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # #[item] pub struct LineItem { pub amount: Int }
    /// # fn amounts(items: &List<LineItem>) -> List<Int> {
    /// let amounts = items.project(LineItem::amount);
    /// # amounts
    /// # }
    /// # fn main() {}
    /// ```
    pub fn project<U: FieldValue>(&self, field: ItemField<T, U>) -> List<U> {
        let items: Vec<U> = self.items.iter().map(|item| field.get(item)).collect();
        match crate::trace::mode() {
            crate::trace::Mode::Real | crate::trace::Mode::Concrete => List::new(items),
            crate::trace::Mode::Trace => {
                let list = match &self.expr {
                    Expr::Input(n) => n.clone(),
                    _ => "list".into(),
                };
                List { expr: Expr::Input(format!("{list}[*].{}", field.name)), items }
            }
        }
    }
    /// Returns the number of items in the list.
    pub fn len(&self) -> Int {
        match crate::trace::mode() {
            crate::trace::Mode::Real | crate::trace::Mode::Concrete => Int::lit(self.items.len() as i64),
            crate::trace::Mode::Trace => Int(Expr::Call { name: "len".into(), args: vec![self.expr.clone()], val: None, f: None }),
        }
    }
    /// Iterates over the items in the list.
    pub fn iter(&self) -> std::slice::Iter<'_, T> { self.items.iter() }
    /// The value is one of the items' keys.
    #[track_caller]
    pub fn contains<C: FieldValue>(&self, x: &C) -> bool {
        here(std::panic::Location::caller());
        // while tracing, a list of `#[item]` records tests its items' key field: noted by the
        // list's name for the export (`list_key`), which otherwise sees only the list
        if let (Expr::Input(l), Some(it)) = (&self.expr, self.items.first()) {
            if let Expr::Input(k) = it.key_expr() {
                if let Some(f) = k.strip_prefix(&format!("{l}[*].")) {
                    crate::registry::active_registry().record_list_key(l, f);
                }
            }
        }
        let atom = Atom::In { e: x.expr(), list: self.expr.clone() };
        let known = atom.eval();
        ask(atom, known) == 0
    }
}

/// The item field a traced `contains` over the call's list `name` (of `#[item]` records)
/// tests; none where no trace tested one, or two traces of that name tested two fields.
pub fn list_key(name: &str) -> Option<String> {
    crate::registry::active_registry().list_key(name)
}

/// An item of a list: a value, or a struct declared `#[item]`.
pub trait Item: Sized + Clone {
    /// Creates a symbolic stand-in item for tracing a request list named `list`.
    fn stand_in(list: &str) -> Self;
    /// Returns the expression representing this item's key.
    fn key_expr(&self) -> Expr;
    /// Decodes an item from a runtime [`Value`](crate::Value).
    fn from_value(v: &Value) -> Self;
    /// An `#[item]`'s fields' values, by name (a value item has none: it is its key).
    fn fields(&self) -> Vec<(&'static str, Value)> {
        vec![]
    }
    /// `FieldValue::remap` for an item (`label`: the list's `name[*]`).
    fn remap_item(&self, label: &str, f: &mut Remap) -> Self;
    /// Why this item is outside its type (a field's few-valued type without its value),
    /// by its label (`name[k]`, `name[k].field`).
    fn outside_item(&self, _label: &str) -> Option<String> {
        None
    }
}

impl<C: FieldValue> Item for C {
    fn stand_in(list: &str) -> Self { C::read(Expr::Input(format!("{list}[*]"))) }
    fn key_expr(&self) -> Expr { self.expr() }
    fn from_value(v: &Value) -> Self { C::read(Expr::Lit(v.clone())) }
    fn remap_item(&self, label: &str, f: &mut Remap) -> Self { FieldValue::remap(self, label, f) }
    fn outside_item(&self, label: &str) -> Option<String> { crate::world::outside_domain(label, self) }
}

impl<T: Item> FieldValue for List<T> {
    const TY: Ty = Ty::Raw;
    fn read(e: Expr) -> Self {
        let name = match &e {
            Expr::Input(n) => n.clone(),
            _ => "list".into(),
        };
        List { expr: e, items: vec![T::stand_in(&name)] }
    }
    fn expr(&self) -> Expr { self.expr.clone() }
    /// Its length from `f("name[#]", Int, n)` (0 to n + 1, items repeated in turn), each
    /// item remapped.
    fn remap(&self, label: &str, f: &mut Remap) -> Self {
        let n = self.items.len();
        if n == 0 || self.expr.val().is_none() {
            return self.clone();
        }
        let m = match f(&format!("{label}[#]"), Ty::Int, &Value::Int(n as i64)) {
            Value::Int(m) => m.clamp(0, n as i64 + 1) as usize,
            _ => n,
        };
        let at = format!("{label}[*]");
        List::new((0..m).map(|k| self.items[k % n].remap_item(&at, f)).collect())
    }
    fn outside_items(&self, label: &str) -> Option<String> {
        self.items.iter().enumerate().find_map(|(k, i)| i.outside_item(&format!("{label}[{k}]")))
    }
    fn items(&self, name: &str) -> Vec<(String, Value)> {
        let mut out = vec![(format!("{name}[*]"), Value::List(self.items.iter().map(|i| i.key_expr().val().unwrap_or(Value::Null)).collect()))];
        let fields: Vec<Vec<(&'static str, Value)>> = self.items.iter().map(|i| i.fields()).collect();
        if let Some(first) = fields.first() {
            for (k, (f, _)) in first.iter().enumerate() {
                out.push((format!("{name}[*].{f}"), Value::List(fields.iter().map(|fs| fs.get(k).map(|x| x.1.clone()).unwrap_or(Value::Null)).collect())));
            }
        }
        out
    }
}
impl<T: Item> Stored for List<T> { type Held = List<T>; }

thread_local! {
    pub(crate) static HATCH_AT: std::cell::Cell<Option<&'static std::panic::Location<'static>>> = const { std::cell::Cell::new(None) };
}

/// A function the tracer does not look into (the opaque function). At request time it runs on the values;
/// while tracing its result is a stand-in that names it and its arguments.
#[track_caller]
pub fn opaque<T: FieldValue>(name: &str, args: &[Expr], f: fn(&[Value]) -> Value) -> T {
    let at = std::panic::Location::caller();
    HATCH_AT.with(|h| h.set(Some(at)));
    if crate::concrete::concrete() {
        let vals: Vec<Value> = args.iter().map(crate::concrete::lit_of).collect();
        return T::read(Expr::Lit(f(&vals)));
    }
    let vals: Option<Vec<Value>> = args.iter().map(|a| a.val()).collect();
    let val = vals.map(|v| f(&v));
    T::read(Expr::Call { name: name.into(), args: args.to_vec(), val, f: Some(CallFn(f)) })
}

/// A type with an order, for `max`: the value types, and an absent-or-value of one.
pub trait Ordered: Stored {
    type Base: FieldValue;
}
impl Ordered for Int {
    type Base = Int;
}
impl Ordered for Instant {
    type Base = Instant;
}
impl Ordered for Date {
    type Base = Date;
}
impl Ordered for Duration {
    type Base = Duration;
}
impl<T: Ordered + FieldValue> Ordered for Option<T> {
    type Base = T::Base;
}

/// A field-equality predicate for [`crate::Pool::take`], built with [`Field::eq`].
///
/// ```rust,ignore
/// # use mithaq::prelude::*;
/// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
/// # #[kind(arena = Records, ids = caller_supplied)]
/// # pub struct Account { #[key] pub id: Key<Account> }
/// # #[kind(arena = Records, ids = caller_supplied)]
/// # pub struct Shard { #[key] pub id: Key<Shard>, pub account_id: Key<Account>, pub shard: Int, pub used: Int, pub share: Int }
/// # #[kind(arena = Records, ids = caller_supplied)]
/// # pub struct ShardUse { #[key] pub id: Key<ShardUse>, pub shard: Int }
/// # #[derive(Debug, Rejection)] pub enum PoolErr { Exhausted }
/// # fn take_one(account: &Key<Account>, taken: ShardUse) -> impl mithaq::Commits<Records, PoolErr> {
/// Pool::take(
/// &[Shard::account_id.eq(account)],
/// Shard::used,
/// Shard::share,
/// taken,
/// &[(ShardUse::shard, Shard::shard)],
/// PoolErr::Exhausted,
/// )
/// # }
/// # fn main() {}
/// ```
pub struct FieldEq<K> {
    pub(crate) name: &'static str,
    pub(crate) expr: Expr,
    _k: PhantomData<fn() -> K>,
}

/// A typed field of an [`Item`] struct, generated by `#[item]` for [`List::project`].
///
/// ```rust,ignore
/// # use mithaq::prelude::*;
/// # #[item] pub struct LineItem { pub amount: Int }
/// # fn amounts(items: &List<LineItem>) -> List<Int> {
/// let amounts = items.project(LineItem::amount);
/// # amounts
/// # }
/// # fn main() {}
/// ```
pub struct ItemField<T, U> {
    /// The field's name on the item struct.
    pub name: &'static str,
    get: fn(&T) -> U,
}
impl<T, U> ItemField<T, U> {
    /// Creates an [`ItemField`] from a field name and accessor function.
    pub const fn new(name: &'static str, get: fn(&T) -> U) -> Self {
        ItemField { name, get }
    }
    /// Reads this field's value from an item.
    pub fn get(&self, item: &T) -> U {
        (self.get)(item)
    }
}
impl<T, U> Clone for ItemField<T, U> {
    fn clone(&self) -> Self { *self }
}
impl<T, U> Copy for ItemField<T, U> {}

/// A type-erased field name belonging to kind `K`, produced by [`Field::erase`].
///
/// Used where a declaration accepts fields of `K` with different value types, such as
/// [`OutboxEntry::OPEN_WHILE_ABSENT`](crate::hooks::OutboxEntry::OPEN_WHILE_ABSENT).
///
/// ```rust,ignore
/// # use mithaq::prelude::*;
/// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
/// # #[kind(arena = Records, ids = caller_supplied)]
/// # pub struct MarkRec { #[key] pub id: Key<MarkRec>, pub completed_at: Option<Instant>, pub failed_at: Option<Instant> }
/// const OPEN_WHILE_ABSENT: &'static [FieldName<MarkRec>] = &[
/// MarkRec::completed_at.erase(),
/// MarkRec::failed_at.erase(),
/// ];
/// # fn main() {}
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct FieldName<K>(pub &'static str, PhantomData<fn() -> K>);
impl<K> FieldName<K> {
    /// Creates a [`FieldName`] from a static field name.
    pub const fn new(name: &'static str) -> Self {
        FieldName(name, PhantomData)
    }
}
impl<K> Clone for FieldName<K> {
    fn clone(&self) -> Self { *self }
}
impl<K> Copy for FieldName<K> {}

/// A typed field of a kind, as in `Room::capacity`: kind `K`, value type `T`.
pub struct Field<K, T> {
    /// The column/field name on kind `K`.
    pub name: &'static str,
    _p: PhantomData<fn() -> (K, T)>,
}
impl<K, T> Field<K, T> {
    /// Creates a typed [`Field`] handle for `name`.
    pub const fn new(name: &'static str) -> Self { Field { name, _p: PhantomData } }
    /// Erases the field's value type while retaining its owning kind `K`.
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct MarkRec { #[key] pub id: Key<MarkRec>, pub completed_at: Option<Instant> }
    /// # fn main() {
    /// let name: FieldName<MarkRec> = MarkRec::completed_at.erase();
    /// # }
    /// ```
    pub const fn erase(self) -> FieldName<K> {
        FieldName(self.name, PhantomData)
    }
    /// Alias for [`Field::erase`].
    pub const fn erased(self) -> FieldName<K> {
        self.erase()
    }
    /// Matches records where this field equals `val`, for [`crate::hooks::Pool::take`].
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Account { #[key] pub id: Key<Account> }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct Shard { #[key] pub id: Key<Shard>, pub account_id: Key<Account> }
    /// # fn filter(account: &Key<Account>) -> FieldEq<Shard> {
    /// Shard::account_id.eq(account)
    /// # }
    /// # fn main() {}
    /// ```
    pub fn eq(&self, val: impl Into<Val<T>>) -> FieldEq<K>
    where
        T: Stored,
    {
        FieldEq { name: self.name, expr: val.into().expr(), _k: PhantomData }
    }
}
impl<K, T> Clone for Field<K, T> {
    fn clone(&self) -> Self { *self }
}
impl<K, T> Copy for Field<K, T> {}

// ---------------------------------------------------------------- typed opaque functions

/// A plain Rust value a `#[opaque]` function takes or gives, and the kit value that
/// stands for it while tracing (`&str` is `Text`, `i64` is `Int`, `bool` is `Few<bool>`, an
/// `Option` of one is the absent-or-value).
#[allow(missing_docs)]
pub trait Plain<'a>: Sized {
    type Kit: FieldValue;
    fn from_value(v: &'a Value) -> Self;
    fn to_value(self) -> Value;
}
/// An opaque function's result, while tracing: the kit value standing for the plain one.
/// A type of its own: the deed asks of it as of that kit value (it reads as one), but the store
/// cannot compute it, so an aggregate does not take it (`sum_of` is a compile error, m09) and
/// `count_where` refuses it while tracing, naming the line.
pub struct Opaque<T: Plain<'static>>(T::Kit);
impl<T: Plain<'static>> Opaque<T> {
    /// The kit value it stands for, to compose with values the deed computes (never one the
    /// store computes: an aggregate refuses it while tracing).
    pub fn value(self) -> T::Kit { self.0 }
}
impl<T: Plain<'static>> std::ops::Deref for Opaque<T> {
    type Target = T::Kit;
    fn deref(&self) -> &T::Kit { &self.0 }
}
impl<T: Plain<'static>> Clone for Opaque<T> {
    fn clone(&self) -> Self { Opaque(self.0.clone()) }
}
impl<T: Plain<'static>> FieldValue for Opaque<T> {
    const TY: Ty = <T::Kit as FieldValue>::TY;
    fn read(e: Expr) -> Self { Opaque(T::Kit::read(e)) }
    fn expr(&self) -> Expr { self.0.expr() }
}
impl<T: Plain<'static>, P> Carries<P> for Opaque<T> where T::Kit: Carries<P> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<T: Plain<'static>, U: Plain<'static>> PartialEq<Opaque<U>> for Opaque<T>
where
    T::Kit: PartialEq<U::Kit>,
{
    #[track_caller]
    fn eq(&self, o: &Opaque<U>) -> bool { self.0 == o.0 }
}
macro_rules! opaque_eq {
    ($($kit:ident),*) => {$(
        impl<T: Plain<'static>> PartialEq<$kit> for Opaque<T>
        where
            T::Kit: PartialEq<$kit>,
        {
            #[track_caller]
            fn eq(&self, o: &$kit) -> bool { self.0 == *o }
        }
        impl<T: Plain<'static>> PartialEq<Opaque<T>> for $kit
        where
            T::Kit: PartialEq<$kit>,
        {
            #[track_caller]
            fn eq(&self, o: &Opaque<T>) -> bool { o.0 == *self }
        }
    )*};
}
opaque_eq!(Int, Date, Instant, Duration, Text);

macro_rules! opaque_ord {
    ($($kit:ident),*) => {$(
        impl<T: Plain<'static>> PartialOrd<$kit> for Opaque<T>
        where
            T::Kit: PartialEq<$kit> + PartialOrd<$kit>,
        {
            fn partial_cmp(&self, o: &$kit) -> Option<Ordering> { self.0.partial_cmp(o) }
            #[track_caller]
            fn lt(&self, o: &$kit) -> bool { self.0 < *o }
            #[track_caller]
            fn le(&self, o: &$kit) -> bool { self.0 <= *o }
            #[track_caller]
            fn gt(&self, o: &$kit) -> bool { self.0 > *o }
            #[track_caller]
            fn ge(&self, o: &$kit) -> bool { self.0 >= *o }
        }
        impl<T: Plain<'static>> PartialOrd<Opaque<T>> for $kit
        where
            T::Kit: PartialEq<$kit> + PartialOrd<$kit>,
            $kit: PartialOrd<T::Kit>,
        {
            fn partial_cmp(&self, o: &Opaque<T>) -> Option<Ordering> {
                o.0.partial_cmp(self).map(Ordering::reverse)
            }
            #[track_caller]
            fn lt(&self, o: &Opaque<T>) -> bool { *self < o.0 }
            #[track_caller]
            fn le(&self, o: &Opaque<T>) -> bool { *self <= o.0 }
            #[track_caller]
            fn gt(&self, o: &Opaque<T>) -> bool { *self > o.0 }
            #[track_caller]
            fn ge(&self, o: &Opaque<T>) -> bool { *self >= o.0 }
        }
    )*};
}
opaque_ord!(Int, Date, Instant, Duration);

impl<K, P, T: Plain<'static>> PartialEq<Key<K, P>> for Opaque<T>
where
    T::Kit: PartialEq<Key<K, P>>,
{
    #[track_caller]
    fn eq(&self, o: &Key<K, P>) -> bool { self.0 == *o }
}
impl<K, P, T: Plain<'static>> PartialEq<Opaque<T>> for Key<K, P>
where
    T::Kit: PartialEq<Key<K, P>>,
{
    #[track_caller]
    fn eq(&self, o: &Opaque<T>) -> bool { o.0 == *self }
}
impl<T: Plain<'static>> From<Opaque<Option<T>>> for Few<Option<T::Kit>> {
    fn from(o: Opaque<Option<T>>) -> Self { o.0 }
}
impl<T: Plain<'static>> From<&Opaque<Option<T>>> for Few<Option<T::Kit>> {
    fn from(o: &Opaque<Option<T>>) -> Self { o.0.clone() }
}
impl From<Opaque<bool>> for Few<bool> {
    fn from(o: Opaque<bool>) -> Self { o.0 }
}
impl From<&Opaque<bool>> for Few<bool> {
    fn from(o: &Opaque<bool>) -> Self { o.0.clone() }
}
impl<E: Finite + Plain<'static, Kit = Few<E>>> From<Opaque<E>> for Few<E> {
    fn from(o: Opaque<E>) -> Self { o.0 }
}
impl<E: Finite + Plain<'static, Kit = Few<E>>> From<&Opaque<E>> for Few<E> {
    fn from(o: &Opaque<E>) -> Self { o.0.clone() }
}
impl From<Opaque<String>> for Text {
    fn from(o: Opaque<String>) -> Self { o.0 }
}
impl From<&Opaque<String>> for Text {
    fn from(o: &Opaque<String>) -> Self { o.0.clone() }
}
impl From<Opaque<i64>> for Int {
    fn from(o: Opaque<i64>) -> Self { o.0 }
}
impl From<&Opaque<i64>> for Int {
    fn from(o: &Opaque<i64>) -> Self { o.0.clone() }
}
/// What an aggregate computes over each record: a value the store computes, never a
/// opaque function's (probe m09).
#[diagnostic::on_unimplemented(
    message = "an aggregate is computed by the keeper, and `{Self}` is an opaque function's value",
    label = "the keeper cannot compute an `#[opaque]` function inside `sum_of`",
    note = "compute the opaque function's input in the sum, or fold the records to Rust with `.fold(..)` (the precondition is then held over every record's inputs)"
)]
pub trait Traced<T> {
    fn traced(self) -> T;
}
impl Traced<Int> for Int {
    fn traced(self) -> Int { self }
}

impl<'a> Plain<'a> for &'a str {
    type Kit = Text;
    fn from_value(v: &'a Value) -> Self {
        match v {
            Value::Text(t) => t.as_str(),
            _ => "",
        }
    }
    fn to_value(self) -> Value { Value::Text(self.to_string()) }
}
impl<'a> Plain<'a> for String {
    type Kit = Text;
    fn from_value(v: &'a Value) -> Self { <&str as Plain>::from_value(v).to_string() }
    fn to_value(self) -> Value { Value::Text(self) }
}
impl<'a> Plain<'a> for i64 {
    type Kit = Int;
    fn from_value(v: &'a Value) -> Self { v.as_int().unwrap_or(0) }
    fn to_value(self) -> Value { Value::Int(self) }
}
impl<'a> Plain<'a> for bool {
    type Kit = Few<bool>;
    fn from_value(v: &'a Value) -> Self { matches!(v, Value::Bool(true)) }
    fn to_value(self) -> Value { Value::Bool(self) }
}
impl<'a> Plain<'a> for Value {
    type Kit = Raw;
    fn from_value(v: &'a Value) -> Self { v.clone() }
    fn to_value(self) -> Value { self }
}
impl<'a, T: Plain<'a>> Plain<'a> for Option<T> {
    type Kit = Few<Option<T::Kit>>;
    fn from_value(v: &'a Value) -> Self {
        match v {
            Value::Null => None,
            v => Some(T::from_value(v)),
        }
    }
    fn to_value(self) -> Value { self.map(T::to_value).unwrap_or(Value::Null) }
}

/// A key an opaque function derives, as its text; the kit value standing for it is `Key<K>`.
pub struct Id<K>(pub String, PhantomData<fn() -> K>);
impl<K> Id<K> {
    /// Wraps a raw key string as an [`Id<K>`].
    pub fn new(text: String) -> Self { Id(text, PhantomData) }
}
impl<'a, K: 'static> Plain<'a> for Id<K> {
    type Kit = Key<K>;
    fn from_value(v: &'a Value) -> Self { Id::new(<&str as Plain>::from_value(v).to_string()) }
    fn to_value(self) -> Value { Value::Text(self.0) }
}
impl<K: 'static> From<Opaque<Id<K>>> for Key<K> {
    fn from(o: Opaque<Id<K>>) -> Self { o.0 }
}
impl<K: 'static> From<&Opaque<Id<K>>> for Key<K> {
    fn from(o: &Opaque<Id<K>>) -> Self { o.0.clone() }
}
/// A calendar day an opaque function gives, in microseconds at its midnight; the kit value is `Date`.
pub struct Day(pub i64);
impl<'a> Plain<'a> for Day {
    type Kit = Date;
    fn from_value(v: &'a Value) -> Self { Day(v.as_int().unwrap_or(0)) }
    fn to_value(self) -> Value { Value::Int(self.0) }
}
impl From<Opaque<Day>> for Date {
    fn from(o: Opaque<Day>) -> Self { o.0 }
}
impl From<&Opaque<Day>> for Date {
    fn from(o: &Opaque<Day>) -> Self { o.0.clone() }
}
impl<'a> Plain<'a> for Duration {
    type Kit = Duration;
    fn from_value(v: &'a Value) -> Self { Duration::micros(v.as_int().unwrap_or(0)) }
    fn to_value(self) -> Value { self.0.val().unwrap_or(Value::Null) }
}
impl From<Opaque<Duration>> for Duration {
    fn from(o: Opaque<Duration>) -> Self { o.0 }
}
impl From<&Opaque<Duration>> for Duration {
    fn from(o: &Opaque<Duration>) -> Self { o.0.clone() }
}
impl<'a> Plain<'a> for Instant {
    type Kit = Instant;
    fn from_value(v: &'a Value) -> Self { Instant::micros(v.as_int().unwrap_or(0)) }
    fn to_value(self) -> Value { self.0.val().unwrap_or(Value::Null) }
}
impl From<Opaque<Instant>> for Instant {
    fn from(o: Opaque<Instant>) -> Self { o.0 }
}
impl From<&Opaque<Instant>> for Instant {
    fn from(o: &Opaque<Instant>) -> Self { o.0.clone() }
}
impl<'a, T: Plain<'a>> Plain<'a> for Vec<T> {
    type Kit = Raw;
    fn from_value(v: &'a Value) -> Self {
        match v {
            Value::List(items) => items.iter().map(T::from_value).collect(),
            _ => vec![],
        }
    }
    fn to_value(self) -> Value {
        Value::List(self.into_iter().map(T::to_value).collect())
    }
}
impl<T: Plain<'static>> From<Opaque<Vec<T>>> for Raw {
    fn from(o: Opaque<Vec<T>>) -> Self { o.0 }
}
impl<T: Plain<'static>> From<&Opaque<Vec<T>>> for Raw {
    fn from(o: &Opaque<Vec<T>>) -> Self { o.0.clone() }
}
impl From<Opaque<Value>> for Raw {
    fn from(o: Opaque<Value>) -> Self { o.0 }
}
impl From<&Opaque<Value>> for Raw {
    fn from(o: &Opaque<Value>) -> Self { o.0.clone() }
}
impl<'a> Plain<'a> for &'a [Value] {
    type Kit = Raw;
    fn from_value(v: &'a Value) -> Self {
        match v {
            Value::List(items) => items.as_slice(),
            _ => &[],
        }
    }
    fn to_value(self) -> Value { Value::List(self.to_vec()) }
}

/// A kit value (or `Finite` enum) that stands for the plain value `P` an opaque or
/// fold function takes (an instant, a date, a length of time are their microseconds; a key its
/// text; a list its items).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be passed to an `#[opaque]`/`#[fold]` parameter expecting `{P}`",
    label = "type mismatch between kit value `{Self}` and plain Rust parameter `{P}`"
)]
pub trait Carries<P> {
    /// Returns the traced expression for this value.
    fn carry_expr(&self) -> Expr;
}
impl Carries<&'static str> for Text {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<String> for Text {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Text {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<K, P> Carries<&'static str> for Key<K, P> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<K, P> Carries<String> for Key<K, P> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<K, P> Carries<Value> for Key<K, P> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<i64> for Int {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Int {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<i64> for Instant {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Instant> for Instant {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Instant {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<i64> for Date {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Date {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<i64> for Duration {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Duration> for Duration {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Duration {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<bool> for Few<bool> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Few<bool> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl Carries<Value> for Raw {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
// a stored value the decision only copies, as its text (a file's first bytes in hex)
impl Carries<&'static str> for Raw {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<P, T: FieldValue> Carries<Option<P>> for Few<Option<T>> where T: Carries<P> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<E: Finite + FieldValue> Carries<E> for Few<E> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<E: Finite + FieldValue> Carries<Value> for Few<E> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<E: Finite> Carries<E> for E {
    fn carry_expr(&self) -> Expr { Expr::Lit(Value::Text(self.stored().to_string())) }
}
impl<T: Item + Carries<P>, P> Carries<Vec<P>> for List<T> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<T: Item> Carries<&'static [Value]> for List<T> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}
impl<T: Item> Carries<Value> for List<T> {
    fn carry_expr(&self) -> Expr { FieldValue::expr(self) }
}

// ---------------------------------------------------------------- request sum types

/// A request field that is an enum with data (`#[derive(Sum)] enum Fetched { NotAsked, Absent,
/// Found(Details) }`). `.get()` asks which variant it is, as a `Few` does, and only that variant's
/// data is traced on its path. A variant's data is a `#[request]` struct.
pub trait SumOf: Clone + 'static {
    /// The variants, as stored (snake case).
    const NAMES: &'static [&'static str];
    /// Returns the zero-based index of the active variant.
    fn index(&self) -> usize;
    /// Variant `i`, its data the stand-ins the tracer reads.
    fn stand_in(i: usize) -> Self;
    /// Its data's values, by name.
    fn payload_inputs(&self) -> Vec<(&'static str, Expr)>;
    /// Every variant's data's names and types.
    fn payload_tys() -> Vec<(&'static str, Ty)>;
    /// The same variant, its data remapped (`Request::remap`).
    fn remap_payload(&self, f: &mut Remap) -> Self;
}

/// The held form of a `SumOf` request field.
#[derive(Clone)]
#[allow(dead_code)]
pub struct Sum<E> {
    tag: Expr,
    val: Option<E>,
}

#[allow(dead_code)]
impl<E: SumOf> Sum<E> {
    /// Which variant it is: the question, answered; the variant with its data.
    #[track_caller]
    pub fn get(&self) -> E {
        here(std::panic::Location::caller());
        let atom = Atom::Variant { e: self.tag.clone(), of: E::NAMES.iter().map(|s| s.to_string()).collect() };
        let known = atom.eval();
        let i = ask(atom, known);
        match &self.val {
            Some(v) => v.clone(),
            None => E::stand_in(i),
        }
    }
}

impl<E: SumOf> From<E> for Sum<E> {
    fn from(v: E) -> Self {
        Sum { tag: Expr::Lit(Value::Text(E::NAMES[v.index()].to_string())), val: Some(v) }
    }
}

impl<E: SumOf> FieldValue for Sum<E> {
    const TY: Ty = Ty::Enum;
    fn read(e: Expr) -> Self {
        Sum { tag: e, val: None }
    }
    fn expr(&self) -> Expr {
        self.tag.clone()
    }
    fn domain() -> Vec<Value> {
        E::NAMES.iter().map(|s| Value::Text(s.to_string())).collect()
    }
    /// Every variant's data by name: the variant's own, nothing for the others' (the stand-ins
    /// while tracing).
    fn more_inputs(&self) -> Vec<(&'static str, Expr)> {
        let own = self.val.as_ref().map(|v| v.payload_inputs()).unwrap_or_default();
        E::payload_tys()
            .into_iter()
            .map(|(n, _)| match own.iter().find(|(m, _)| *m == n) {
                Some((_, e)) => (n, e.clone()),
                None if self.val.is_some() => (n, Expr::Lit(Value::Null)),
                None => (n, Expr::Input(n.to_string())),
            })
            .collect()
    }
    fn more_tys() -> Vec<(&'static str, Ty)> {
        E::payload_tys()
    }
    /// The same variant, its data remapped.
    fn remap(&self, _: &str, f: &mut Remap) -> Self {
        match &self.val {
            Some(v) => Sum::from(v.remap_payload(f)),
            None => self.clone(),
        }
    }
}

// Per-type conversions into `Few<Option<T>>` (avoiding a blanket `FieldValue` impl which conflicts
// with `From<Opaque<Option<T>>>` under).
macro_rules! some_from { ($($t:ident),*) => {$(
    impl From<$t> for Few<Option<$t>> { fn from(v: $t) -> Self { Few(v.0, PhantomData) } }
    impl From<&$t> for Few<Option<$t>> { fn from(v: &$t) -> Self { Few(v.0.clone(), PhantomData) } }
)*}; }
some_from!(Int, Text, Instant, Date, Duration, Raw);
impl<K, P> From<Key<K, P>> for Few<Option<Key<K>>> { fn from(v: Key<K, P>) -> Self { Few(v.0, PhantomData) } }
impl<K, P> From<&Key<K, P>> for Few<Option<Key<K>>> { fn from(v: &Key<K, P>) -> Self { Few(v.0.clone(), PhantomData) } }
impl<E: Finite + FieldValue> From<E> for Few<Option<E>> { fn from(v: E) -> Self { Few(v.expr(), PhantomData) } }
impl<T: FieldValue> From<Few<T>> for Few<Option<T>> { fn from(v: Few<T>) -> Self { Few(v.0, PhantomData) } }
impl<T: FieldValue> From<&Few<T>> for Few<Option<T>> { fn from(v: &Few<T>) -> Self { Few(v.0.clone(), PhantomData) } }
impl From<bool> for Few<Option<bool>> { fn from(v: bool) -> Self { Few(v.expr(), PhantomData) } }
impl From<i64> for Few<Option<Int>> { fn from(v: i64) -> Self { Few(Expr::Lit(Value::Int(v)), PhantomData) } }

impl PartialEq<Text> for &str {
    #[track_caller]
    fn eq(&self, o: &Text) -> bool { *o == *self }
}
