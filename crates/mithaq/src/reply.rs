//! Plain answers: [`Answer`], its value tree, [`Out<A>`] (what a 0.2 deed's run answers) and
//! [`IntoSym`], the setter conversion of [`rec!`](crate::rec).

use std::fmt;
use std::marker::PhantomData;

use crate::model::{Expr, Value};

use crate::stored::{Date, Instant, Stored};
use crate::sym::HasSym;
use crate::val::{IntoVal, Val};

/// An answer's values, as built inside the run: leaves are expressions (inputs, reads, literals),
/// so they outlive the run's value table.
#[derive(Clone, Debug, PartialEq)]
pub enum Tree {
    /// One value.
    Leaf(Expr),
    /// A struct: its type's name and its fields, in order.
    Node(&'static str, Vec<(&'static str, Tree)>),
}

/// A plain type a deed can answer: `()`, a stored scalar, `Option<T>` of one, or a
/// `#[derive(Answer)]` struct. Inside the deed it is built as its [`Sym`](crate::Sym); a
/// committed run gives the plain value back ([`Out::plain`]).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a 0.2 deed's answer",
    label = "add `#[derive(mithaq::Answer)]` to `{Self}`, or answer `()` or a stored value"
)]
pub trait Answer: HasSym + Sized {
    /// The symbolic answer's values.
    fn tree(sym: &Self::Sym) -> Tree;
    /// The plain answer, where every value is known.
    fn decode(t: &Tree) -> Option<Self>;
}

impl HasSym for () {
    type Sym = ();
    type OptSym = crate::sym::OptSym<()>;
}

impl Answer for () {
    fn tree(_: &()) -> Tree {
        Tree::Node("()", vec![])
    }
    fn decode(_: &Tree) -> Option<()> {
        Some(())
    }
}

/// The answer of a stored scalar: one value.
#[doc(hidden)]
pub fn scalar_tree<T: Stored<Owned = T> + 'static>(v: &Val<T>) -> Tree {
    Tree::Leaf(v.to_expr())
}

/// A stored scalar from its answer's value.
#[doc(hidden)]
pub fn scalar_decode<T: Stored<Owned = T> + 'static>(t: &Tree) -> Option<T> {
    match t {
        Tree::Leaf(e) => T::from_value(&e.val()?),
        Tree::Node(..) => None,
    }
}

macro_rules! scalar_answer {
    ($($t:ty),* $(,)?) => {$(
        impl Answer for $t {
            fn tree(v: &Val<$t>) -> Tree { scalar_tree(v) }
            fn decode(t: &Tree) -> Option<$t> { scalar_decode(t) }
        }
    )*};
}

scalar_answer!(i64, bool, String, Instant, Date);
#[cfg(feature = "uuid")]
scalar_answer!(uuid::Uuid);

/// An absent value (`None` built in the deed, a literal null) answers nothing, as a 0.1 `Option`
/// answer does: the tracer asked whether it is there, a question of the decision.
impl<T: Stored<Owned = T> + HasSym<OptSym = Val<Option<T>>> + 'static> Answer for Option<T> {
    fn tree(v: &Val<Option<T>>) -> Tree {
        scalar_tree(v)
    }
    fn decode(t: &Tree) -> Option<Option<T>> {
        scalar_decode(t)
    }
}

/// A field's value in [`rec!`](crate::rec): a value of the field's type, a [`Val`] of it, or
/// (for an optional field) one of the `Option` forms [`IntoVal`] takes; for a nested answer, its
/// symbolic struct.
pub trait IntoSym<S> {
    /// Converts `self` into the field's symbolic value.
    fn into_sym(self) -> S;
}

impl IntoSym<()> for () {
    fn into_sym(self) -> () {
        self
    }
}

impl<T: Stored<Owned = T> + 'static, X: IntoVal<T>> IntoSym<Val<T>> for X {
    fn into_sym(self) -> Val<T> {
        self.into_val()
    }
}

/// What a 0.2 deed's run answers: the answer's values, read back as the plain answer with
/// [`Out::plain`].
pub struct Out<A> {
    tree: Tree,
    _p: PhantomData<fn() -> A>,
}

impl<A> Clone for Out<A> {
    fn clone(&self) -> Self {
        Out { tree: self.tree.clone(), _p: PhantomData }
    }
}

impl<A: Answer> Out<A> {
    /// Records the symbolic answer's values (inside the run).
    pub fn of(sym: &A::Sym) -> Self {
        Out { tree: A::tree(sym), _p: PhantomData }
    }

    /// The answer's values.
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The plain answer, or `None` while a value is still symbolic (a traced run).
    pub fn try_plain(&self) -> Option<A> {
        A::decode(&self.tree)
    }

    /// The plain answer of a committed run, whose values are all known.
    ///
    /// Panics on a traced run's answer, whose values are inputs and reads.
    pub fn plain(&self) -> A {
        self.try_plain()
            .expect("mithaq: the answer of a traced run is symbolic; `plain` reads a committed run's answer")
    }
}

impl<A> fmt::Debug for Out<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Out({:?})", self.tree)
    }
}

fn walk(t: &Tree, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
    match t {
        Tree::Leaf(Expr::Lit(Value::Null)) => {}
        Tree::Leaf(e) => out.push((name.to_string(), at.to_string(), e.clone())),
        Tree::Node(ty, fields) => {
            let base = if name.is_empty() { *ty } else { name };
            for (f, sub) in fields {
                walk(sub, &format!("{base}.{f}"), at, out);
            }
        }
    }
}

impl<A> crate::answer::AnswerValue for Out<A> {
    fn answer_values(&self, name: &str, at: &str, out: &mut Vec<(String, String, Expr)>) {
        walk(&self.tree, name, at, out);
    }
}

/// Builds a `#[mithaq::kind]` record or `#[derive(Answer)]` struct's symbolic value by
/// expanding to its `T::new()` typestate builder chain with field shorthand:
/// `rec!(Booked { paid })`, `rec!(Booking { id: req.booking, paid, .. })`.
///
/// Each field accepts any value implementing [`IntoVal`](crate::IntoVal) (or [`IntoSym`] for
/// nested answers); optional (`Option<T>`) fields may be omitted; missing required fields fail to
/// compile naming the missing field.
#[macro_export]
macro_rules! rec {
    (:: $($ty:ident)::+ { $($rest:tt)* }) => {
        $crate::rec!(@fields ::$($ty)::+::new(), $($rest)*)
    };
    ($($ty:ident)::+ { $($rest:tt)* }) => {
        $crate::rec!(@fields $($ty)::+::new(), $($rest)*)
    };
    (@fields $acc:expr $(,)?) => { $acc.build() };
    (@fields $acc:expr, .. $(,)?) => { $acc.build() };
    (@fields $acc:expr, $field:ident : None $(, $($rest:tt)*)?) => {
        $crate::rec!(@fields $acc.$field($crate::ops::NoneValue) $(, $($rest)*)?)
    };
    (@fields $acc:expr, $field:ident : $val:expr $(, $($rest:tt)*)?) => {
        $crate::rec!(@fields $acc.$field($val) $(, $($rest)*)?)
    };
    (@fields $acc:expr, $field:ident $(, $($rest:tt)*)?) => {
        $crate::rec!(@fields $acc.$field($field) $(, $($rest)*)?)
    };
}
