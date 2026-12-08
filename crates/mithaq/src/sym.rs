//! Plain request types and their symbolic twins: [`HasSym`], [`Sym`], [`Request`], [`Item`], and
//! [`Req`], the request a 0.2 deed is called with.
//!
//! `#[derive(Request)]` flattens a plain struct (its scalars, nested structs, fixed arrays and
//! enums with data) into one list of scalar inputs ([`Request::slots`]). The same list is read
//! three ways: as the stand-in's named inputs while tracing, as literals at request time
//! ([`Request::flatten`]), and back into the symbolic twin [`Sym<R>`] the deed body sees
//! ([`Request::build`]).

use std::any::TypeId;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Mutex, OnceLock};

use crate::model::{Expr, Value};
use crate::values::Ty;

use crate::stored::{Date, Instant, Stored};
use crate::val::{Cond, Val};

/// Symbolic twin of an optional composite request field (`Option<NestedRequest>`,
/// `Option<Option<T>>`, `Option<[T; N]>`): flattened into a presence `bool` input plus optional
/// inner inputs. Match it inside `#[deed]` / `#[deed_fn]` with `match` or `if let Some(v) = ..`.
pub struct OptSym<S> {
    present: Val<bool>,
    inner: S,
}

impl<S: Clone> Clone for OptSym<S> {
    fn clone(&self) -> Self {
        Self { present: self.present, inner: self.inner.clone() }
    }
}

impl<S: Copy> Copy for OptSym<S> {}

impl<S> OptSym<S> {
    /// Builds an [`OptSym`] from its presence flag and inner symbolic value.
    #[doc(hidden)]
    pub fn new(present: Val<bool>, inner: S) -> Self {
        Self { present, inner }
    }

    /// Whether this optional request field is present, as a lazy [`Cond`] asking nothing.
    pub fn is_some(&self) -> Cond {
        self.present
    }

    /// Whether this optional request field is absent, as a lazy [`Cond`] asking nothing.
    pub fn is_none(&self) -> Cond {
        self.present.not()
    }
}

impl<S> crate::ops::CaseOp for OptSym<S> {
    type Output = Option<S>;
    #[track_caller]
    fn op_case(self) -> Option<S> {
        if self.present.decide() {
            Some(self.inner)
        } else {
            None
        }
    }
}

/// A plain type with a symbolic twin: what a deed body sees in its place.
///
/// A stored scalar (`i64`, `bool`, `String`, `Option<T>`, a `#[derive(Stored)]` newtype, a
/// `#[derive(Finite)]` enum) is seen as a [`Val<T>`]; a `#[derive(Request)]` or `#[derive(Answer)]`
/// struct as a struct of its fields' twins; `[T; N]` as `[Sym<T>; N]`; `Option<NestedRequest>` and
/// `Option<Option<T>>` as [`OptSym`].
pub trait HasSym {
    /// The symbolic twin.
    type Sym;
    /// The symbolic twin of `Option<Self>`.
    type OptSym;
}

/// The symbolic twin of `T`: `Sym<BookRoom>` is what `req` is inside a `#[deed]` taking a
/// `BookRoom`.
pub type Sym<T> = <T as HasSym>::Sym;

/// One flattened request input: its name, as the tracer names it (`room`, `coupon?` for an
/// optional value, `pair.0`, `reply.case`), its type and, for a few-valued type, its values.
#[derive(Clone, Debug)]
pub struct Slot {
    /// The input's name.
    pub name: String,
    /// Its storage type.
    pub ty: Ty,
    /// Its values, for a few-valued type; empty otherwise.
    pub domain: Vec<Value>,
    /// Inside a field marked `#[logged]`: told to the service's observer (`Outcome::logged`).
    pub logged: bool,
}

/// A plain type that can be passed to a deed: flattened into scalar inputs.
///
/// Implemented by `#[derive(Request)]` (structs and enums with data), `#[derive(Item)]`, every
/// stored scalar, `Option<T>`, `[T; N]` and `Vec<I>` for an [`Item`] `I`.
pub trait Request: HasSym + Sized {
    /// The inputs `Self` flattens to, named under `name`.
    fn slots(name: &str, out: &mut Vec<Slot>);
    /// The values of those inputs, in the same order.
    fn flatten(&self, out: &mut Vec<Value>);
    /// The symbolic twin, from the inputs' expressions in the same order.
    fn build(src: &mut dyn Iterator<Item = Expr>) -> Self::Sym;
    /// A list's values per item (`name[*]`, `name[*].field`); nothing for other types.
    fn items(&self, _name: &str, _out: &mut Vec<(String, Value)>) {}

    /// The inputs `Option<Self>` flattens to, named under `name`.
    #[doc(hidden)]
    fn opt_slots(name: &str, out: &mut Vec<Slot>);
    /// The values of `Option<Self>`, in the same order.
    #[doc(hidden)]
    fn opt_flatten(opt: &Option<Self>, out: &mut Vec<Value>);
    /// The symbolic twin of `Option<Self>`, from the inputs' expressions in the same order.
    #[doc(hidden)]
    fn opt_build(src: &mut dyn Iterator<Item = Expr>) -> Self::OptSym;
    /// Any nested list values inside `Option<Self>`.
    #[doc(hidden)]
    fn opt_items(_opt: &Option<Self>, _name: &str, _out: &mut Vec<(String, Value)>) {}
}

/// An element type of a request list (`Vec<I>`), `#[derive(Item)]`.
pub trait Item: Request {}

/// Joins a prefix and a field name: `room`, `pair.room`.
#[doc(hidden)]
pub fn join(prefix: &str, field: &str) -> String {
    if prefix.is_empty() {
        field.to_string()
    } else {
        format!("{prefix}.{field}")
    }
}

/// The next input of a flattened request.
#[doc(hidden)]
pub fn next_input(src: &mut dyn Iterator<Item = Expr>) -> Expr {
    src.next()
        .expect("mithaq: a request has fewer inputs than its type flattens to")
}

/// Optional slot layout for a stored scalar `T`: one nullable slot `name?`.
#[doc(hidden)]
pub fn opt_scalar_slots<T: Stored<Owned = T> + 'static>(name: &str, out: &mut Vec<Slot>) {
    out.push(Slot {
        name: format!("{name}?"),
        ty: <Option<T> as Stored>::TY,
        domain: <Option<T> as Stored>::domain(),
        logged: false,
    });
}

/// Optional flatten for a stored scalar `T`.
#[doc(hidden)]
pub fn opt_scalar_flatten<T: Stored<Owned = T> + 'static>(opt: &Option<T>, out: &mut Vec<Value>) {
    out.push(Stored::to_value(opt));
}

/// Optional symbolic builder for a stored scalar `T`.
#[doc(hidden)]
pub fn opt_scalar_build<T: Stored<Owned = T> + 'static>(src: &mut dyn Iterator<Item = Expr>) -> Val<Option<T>> {
    Val::from_expr(next_input(src))
}

/// Optional slot layout for a composite request type `T`: a presence `bool` flag (`name.present`)
/// followed by `T`'s own slots under `name.value`, each non-list slot marked optional (`?`) with
/// `Null` allowed in any few-valued domain. List (`Ty::Raw`) slots keep their bare name so
/// `name.value[*]` item lists match `Req::rows_of` and the planner's call-list discovery.
#[doc(hidden)]
pub fn opt_sym_slots<T: Request>(name: &str, out: &mut Vec<Slot>) {
    out.push(Slot {
        name: join(name, "present"),
        ty: Ty::Bool,
        domain: <bool as Stored>::domain(),
        logged: false,
    });
    let start = out.len();
    T::slots(&join(name, "value"), out);
    for s in &mut out[start..] {
        if s.ty != Ty::Raw && !s.name.ends_with('?') {
            s.name.push('?');
        }
        if !s.domain.is_empty() && !s.domain.contains(&Value::Null) {
            s.domain.insert(0, Value::Null);
        }
    }
}

/// Optional flatten for a composite request type `T`.
#[doc(hidden)]
pub fn opt_sym_flatten<T: Request>(opt: &Option<T>, out: &mut Vec<Value>) {
    match opt {
        Some(inner) => {
            out.push(Value::Bool(true));
            inner.flatten(out);
        }
        None => {
            out.push(Value::Bool(false));
            let mut s = Vec::new();
            T::slots("", &mut s);
            for slot in s {
                if slot.ty == Ty::Raw {
                    out.push(Value::List(Vec::new()));
                } else {
                    out.push(Value::Null);
                }
            }
        }
    }
}

/// Optional symbolic builder for a composite request type `T`.
#[doc(hidden)]
pub fn opt_sym_build<T: Request>(src: &mut dyn Iterator<Item = Expr>) -> OptSym<T::Sym> {
    let present = Val::from_expr(next_input(src));
    let inner = T::build(src);
    OptSym::new(present, inner)
}

/// Optional list-items flattening for a composite request type `T`.
#[doc(hidden)]
pub fn opt_sym_items<T: Request>(opt: &Option<T>, name: &str, out: &mut Vec<(String, Value)>) {
    if let Some(inner) = opt {
        inner.items(&join(name, "value"), out);
    }
}

macro_rules! scalar_request {
    ($($t:ty),* $(,)?) => {$(
        impl HasSym for $t {
            type Sym = Val<$t>;
            type OptSym = Val<Option<$t>>;
        }
        impl Request for $t {
            fn slots(name: &str, out: &mut Vec<Slot>) {
                out.push(Slot { name: name.to_string(), ty: <$t as Stored>::TY, domain: <$t as Stored>::domain(), logged: false });
            }
            fn flatten(&self, out: &mut Vec<Value>) {
                out.push(Stored::to_value(self));
            }
            fn build(src: &mut dyn Iterator<Item = Expr>) -> Val<$t> {
                Val::from_expr(next_input(src))
            }
            fn opt_slots(name: &str, out: &mut Vec<Slot>) {
                opt_scalar_slots::<$t>(name, out);
            }
            fn opt_flatten(opt: &Option<$t>, out: &mut Vec<Value>) {
                opt_scalar_flatten(opt, out);
            }
            fn opt_build(src: &mut dyn Iterator<Item = Expr>) -> Val<Option<$t>> {
                opt_scalar_build::<$t>(src)
            }
        }
        impl Item for $t {}
    )*};
}

scalar_request!(i64, bool, String, Instant, Date);
#[cfg(feature = "uuid")]
scalar_request!(uuid::Uuid);

/// Optional request field: delegates to `T::OptSym` (`Val<Option<T>>` for stored scalars;
/// `OptSym<T::Sym>` for nested requests, `Option<T>`, arrays, and lists).
impl<T: HasSym> HasSym for Option<T> {
    type Sym = T::OptSym;
    type OptSym = OptSym<T::OptSym>;
}

impl<T: Request> Request for Option<T> {
    fn slots(name: &str, out: &mut Vec<Slot>) {
        T::opt_slots(name, out);
    }
    fn flatten(&self, out: &mut Vec<Value>) {
        T::opt_flatten(self, out);
    }
    fn build(src: &mut dyn Iterator<Item = Expr>) -> T::OptSym {
        T::opt_build(src)
    }
    fn items(&self, name: &str, out: &mut Vec<(String, Value)>) {
        T::opt_items(self, name, out);
    }
    fn opt_slots(name: &str, out: &mut Vec<Slot>) {
        opt_sym_slots::<Self>(name, out);
    }
    fn opt_flatten(opt: &Option<Self>, out: &mut Vec<Value>) {
        opt_sym_flatten(opt, out);
    }
    fn opt_build(src: &mut dyn Iterator<Item = Expr>) -> OptSym<T::OptSym> {
        opt_sym_build::<Self>(src)
    }
    fn opt_items(opt: &Option<Self>, name: &str, out: &mut Vec<(String, Value)>) {
        opt_sym_items(opt, name, out);
    }
}

impl<T: Item> Item for Option<T> {}

/// A fixed array: one input per element, `name.0` .. `name.{N-1}`.
impl<T: HasSym, const N: usize> HasSym for [T; N] {
    type Sym = [T::Sym; N];
    type OptSym = OptSym<[T::Sym; N]>;
}

impl<T: Request, const N: usize> Request for [T; N] {
    fn slots(name: &str, out: &mut Vec<Slot>) {
        for k in 0..N {
            T::slots(&join(name, &k.to_string()), out);
        }
    }
    fn flatten(&self, out: &mut Vec<Value>) {
        for x in self {
            x.flatten(out);
        }
    }
    fn build(src: &mut dyn Iterator<Item = Expr>) -> [T::Sym; N] {
        std::array::from_fn(|_| T::build(src))
    }
    fn items(&self, name: &str, out: &mut Vec<(String, Value)>) {
        for (k, x) in self.iter().enumerate() {
            x.items(&join(name, &k.to_string()), out);
        }
    }
    fn opt_slots(name: &str, out: &mut Vec<Slot>) {
        opt_sym_slots::<Self>(name, out);
    }
    fn opt_flatten(opt: &Option<Self>, out: &mut Vec<Value>) {
        opt_sym_flatten(opt, out);
    }
    fn opt_build(src: &mut dyn Iterator<Item = Expr>) -> OptSym<[T::Sym; N]> {
        opt_sym_build::<Self>(src)
    }
    fn opt_items(opt: &Option<Self>, name: &str, out: &mut Vec<(String, Value)>) {
        opt_sym_items(opt, name, out);
    }
}

impl<T: Item, const N: usize> Item for [T; N] {}

/// A request list as a deed sees it: one symbolic item standing for every item.
///
/// Its input is the list (`name`); each item's fields are the inputs `name[*].field`, bound per
/// item at request time. Run-scoped and [`Copy`] (just like [`Val<T>`]), so structs and enums
/// containing `Vec<I>` (directly or nested) keep `Copy` symbolic twins.
pub struct List<I: HasSym> {
    /// The item every item stands for.
    pub each: I::Sym,
    /// Slot in the active run's value table holding the list's `Expr` (`Expr::Input("lines")`
    /// while tracing, or `Expr::Lit(Value::List(rows))` at request time).
    slot: u32,
    #[cfg(debug_assertions)]
    scope: u32,
    _p: PhantomData<(*const (), fn() -> I)>,
}

impl<I: HasSym> Clone for List<I>
where
    I::Sym: Clone,
{
    fn clone(&self) -> Self {
        Self {
            each: self.each.clone(),
            slot: self.slot,
            #[cfg(debug_assertions)]
            scope: self.scope,
            _p: PhantomData,
        }
    }
}

impl<I: HasSym> Copy for List<I> where I::Sym: Copy {}

impl<I: HasSym> List<I> {
    pub(crate) fn list_expr(&self) -> Expr {
        #[cfg(debug_assertions)]
        let scope = self.scope;
        #[cfg(not(debug_assertions))]
        let scope = 0;
        crate::table::get(self.slot, scope)
    }

    /// The number of items in the list.
    pub fn len(&self) -> crate::val::Val<i64> {
        let list = self.list_expr();
        match &list {
            Expr::Lit(Value::List(rows)) | Expr::Call { val: Some(Value::List(rows)), .. }
                if rows.iter().all(|r| matches!(r, Value::List(_))) =>
            {
                crate::val::Val::from_expr(Expr::Lit(Value::Int(rows.len() as i64)))
            }
            _ => crate::val::Val::from_expr(Expr::Call {
                name: "len".into(),
                args: vec![list],
                val: None,
                f: None,
            }),
        }
    }

    /// Whether the list has no items, as a lazy [`Cond`] asking nothing.
    pub fn is_empty(&self) -> Cond {
        self.len().equals(0)
    }
}

impl<I: Item> List<I> {
    /// Builds a computed `List<I>` from an expression (e.g., `Folded::into_list`), using `name`
    /// for its symbolic stand-in item slots during tracing.
    pub(crate) fn from_computed(name: &str, expr: Expr) -> Self {
        let mut shape = Vec::new();
        I::slots(&format!("{name}[*]"), &mut shape);
        let mut inputs = shape.into_iter().map(|s| Expr::Input(s.name));
        let (slot, _scope) = crate::table::alloc(expr);
        List {
            each: I::build(&mut inputs),
            slot,
            #[cfg(debug_assertions)]
            scope: _scope,
            _p: PhantomData,
        }
    }

    fn concrete_rows(&self) -> Option<Vec<I::Sym>> {
        match self.list_expr() {
            Expr::Lit(Value::List(rows)) | Expr::Call { val: Some(Value::List(rows)), .. }
                if rows.iter().all(|r| matches!(r, Value::List(_))) =>
            {
                Some(
                    rows.into_iter()
                        .map(|r| {
                            let Value::List(vs) = r else { unreachable!() };
                            I::build(&mut vs.into_iter().map(Expr::Lit))
                        })
                        .collect(),
                )
            }
            _ => None,
        }
    }

    /// Iterates over the items in the list without consuming it.
    pub fn iter(&self) -> std::vec::IntoIter<I::Sym>
    where
        I::Sym: Clone,
    {
        match self.concrete_rows() {
            Some(rows) => rows.into_iter(),
            None => vec![self.each.clone()].into_iter(),
        }
    }
}

/// `for line in req.lines { .. }`: while tracing, the body runs once, for the item every item
/// stands for, as 0.1's `List::iter()` traces it, and each write in it is made per item (`each`
/// over the list); at request time, once per item given.
impl<I: Item> IntoIterator for List<I> {
    type Item = I::Sym;
    type IntoIter = std::vec::IntoIter<I::Sym>;
    fn into_iter(self) -> Self::IntoIter {
        match self.concrete_rows() {
            Some(rows) => rows.into_iter(),
            None => vec![self.each].into_iter(),
        }
    }
}

impl<I: Item> HasSym for Vec<I> {
    type Sym = List<I>;
    type OptSym = OptSym<List<I>>;
}

impl<I: Item> Request for Vec<I> {
    fn slots(name: &str, out: &mut Vec<Slot>) {
        out.push(Slot { name: name.to_string(), ty: Ty::Raw, domain: vec![], logged: false });
    }
    fn flatten(&self, out: &mut Vec<Value>) {
        let keys = self
            .iter()
            .map(|i| {
                let mut v = Vec::new();
                i.flatten(&mut v);
                v.into_iter().next().unwrap_or(Value::Null)
            })
            .collect();
        out.push(Value::List(keys));
    }
    fn build(src: &mut dyn Iterator<Item = Expr>) -> List<I> {
        let list = next_input(src);
        let name = match &list {
            Expr::Input(n) => n.clone(),
            _ => "list".into(),
        };
        let mut shape = Vec::new();
        I::slots(&format!("{name}[*]"), &mut shape);
        let mut inputs = shape.into_iter().map(|s| Expr::Input(s.name));
        let (slot, _scope) = crate::table::alloc(list);
        List {
            each: I::build(&mut inputs),
            slot,
            #[cfg(debug_assertions)]
            scope: _scope,
            _p: PhantomData,
        }
    }
    fn items(&self, name: &str, out: &mut Vec<(String, Value)>) {
        let mut shape = Vec::new();
        I::slots(&format!("{name}[*]"), &mut shape);
        let rows: Vec<Vec<Value>> = self
            .iter()
            .map(|i| {
                let mut v = Vec::new();
                i.flatten(&mut v);
                v
            })
            .collect();
        // the first slot is the item's key (`name[*].first`), listed as `name[*]` too
        let head = format!("{name}[*]");
        out.push((head.clone(), Value::List(rows.iter().map(|r| r.first().cloned().unwrap_or(Value::Null)).collect())));
        for (k, s) in shape.iter().enumerate() {
            if s.name != head {
                out.push((s.name.clone(), Value::List(rows.iter().map(|r| r.get(k).cloned().unwrap_or(Value::Null)).collect())));
            }
        }
    }
    fn opt_slots(name: &str, out: &mut Vec<Slot>) {
        opt_sym_slots::<Self>(name, out);
    }
    fn opt_flatten(opt: &Option<Self>, out: &mut Vec<Value>) {
        opt_sym_flatten(opt, out);
    }
    fn opt_build(src: &mut dyn Iterator<Item = Expr>) -> OptSym<List<I>> {
        opt_sym_build::<Self>(src)
    }
    fn opt_items(opt: &Option<Self>, name: &str, out: &mut Vec<(String, Value)>) {
        opt_sym_items(opt, name, out);
    }
}

// ---------------------------------------------------------------------------
// Req<R>: the request a 0.2 deed is called with
// ---------------------------------------------------------------------------

/// A flattened input with a `'static` name, as the 0.1 tracer's `Request` lists them.
struct StaticSlot {
    name: &'static str,
    ty: Ty,
    domain: Vec<Value>,
    logged: bool,
}

/// The inputs of `R`, flattened once per type.
fn shape<R: Request + 'static>() -> &'static [StaticSlot] {
    static SHAPES: OnceLock<Mutex<HashMap<TypeId, &'static [StaticSlot]>>> = OnceLock::new();
    let mut m = SHAPES.get_or_init(Default::default).lock().unwrap();
    m.entry(TypeId::of::<R>()).or_insert_with(|| {
        let mut out = Vec::new();
        R::slots("", &mut out);
        // a top-level struct's fields are named without a leading dot
        let v: Vec<StaticSlot> = out
            .into_iter()
            .map(|s| StaticSlot { name: Box::leak(s.name.into_boxed_str()), ty: s.ty, domain: s.domain, logged: s.logged })
            .collect();
        Box::leak(v.into_boxed_slice())
    })
}

/// The request of a 0.2 deed: the plain request flattened to its inputs' values, or the tracer's
/// stand-in. Made from the plain struct: `Req::new(BookRoom { .. })` or `BookRoom { .. }.into()`.
pub struct Req<R> {
    /// `None`: the stand-in.
    vals: Option<Vec<Value>>,
    items: Vec<(String, Value)>,
    _p: PhantomData<fn() -> R>,
}

impl<R> Clone for Req<R> {
    fn clone(&self) -> Self {
        Req { vals: self.vals.clone(), items: self.items.clone(), _p: PhantomData }
    }
}

impl<R> std::fmt::Debug for Req<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Req").field("vals", &self.vals).field("items", &self.items).finish()
    }
}

impl<R: Request + 'static> Req<R> {
    /// The request a caller makes from the plain struct.
    pub fn new(r: R) -> Self {
        let mut vals = Vec::new();
        r.flatten(&mut vals);
        let mut items = Vec::new();
        r.items("", &mut items);
        Req { vals: Some(vals), items, _p: PhantomData }
    }

    /// The flattened inputs' names, in order (for tests and tools).
    pub fn input_names() -> Vec<&'static str> {
        shape::<R>().iter().map(|s| s.name).collect()
    }

    /// The flattened inputs' values (`None` for the stand-in).
    pub fn values(&self) -> Option<&[Value]> {
        self.vals.as_deref()
    }

    fn exprs(&self) -> Vec<Expr> {
        let s = shape::<R>();
        match &self.vals {
            None => s.iter().map(|x| Expr::Input(x.name.to_string())).collect(),
            Some(v) => v.iter().cloned().map(Expr::Lit).collect(),
        }
    }

    /// The symbolic twin the deed body sees, inside a run. A list is given as its rows (each the
    /// item's inputs, from [`Request::items`]), so the body ranges over the items given.
    pub fn sym(&self) -> R::Sym {
        let s = shape::<R>();
        let exprs: Vec<Expr> = match &self.vals {
            None => self.exprs(),
            Some(v) => s.iter().zip(v).map(|(slot, v)| Expr::Lit(if slot.ty == Ty::Raw { self.rows_of(slot.name).unwrap_or_else(|| v.clone()) } else { v.clone() })).collect(),
        };
        R::build(&mut exprs.into_iter())
    }

    /// The items of list `name`, row by row: each a `Value::List` of the item's inputs in order.
    fn rows_of(&self, name: &str) -> Option<Value> {
        let head = format!("{name}[*]");
        let prefix = format!("{head}.");
        let cols: Vec<&Vec<Value>> = self
            .items
            .iter()
            .filter(|(n, _)| n.starts_with(&prefix))
            .filter_map(|(_, v)| if let Value::List(vs) = v { Some(vs) } else { None })
            .collect();
        let head_vals = self
            .items
            .iter()
            .find(|(n, _)| *n == head)
            .and_then(|(_, v)| if let Value::List(vs) = v { Some(vs) } else { None })?;
        if cols.is_empty() {
            // Scalar list (`Vec<AccountId>`, `Vec<i64>`, etc.): single slot per item at `name[*]`.
            Some(Value::List(
                head_vals.iter().cloned().map(|v| Value::List(vec![v])).collect(),
            ))
        } else {
            let n = head_vals.len();
            Some(Value::List(
                (0..n)
                    .map(|k| Value::List(cols.iter().map(|c| c.get(k).cloned().unwrap_or(Value::Null)).collect()))
                    .collect(),
            ))
        }
    }
}

impl<R: Request + 'static> From<R> for Req<R> {
    fn from(r: R) -> Self {
        Req::new(r)
    }
}

impl<R: Request + 'static> crate::world::Request for Req<R> {
    fn stand_in() -> Self {
        Req { vals: None, items: vec![], _p: PhantomData }
    }
    fn inputs(&self) -> Vec<(&'static str, Expr)> {
        shape::<R>().iter().map(|s| s.name).zip(self.exprs()).collect()
    }
    fn input_tys() -> Vec<(&'static str, Ty)> {
        shape::<R>().iter().map(|s| (s.name, s.ty)).collect()
    }
    fn items(&self) -> Vec<(String, Value)> {
        self.items.clone()
    }
    fn remap(&self, f: &mut crate::values::Remap) -> Self {
        let vals = self.vals.as_ref().map(|vs| {
            shape::<R>().iter().zip(vs).map(|(s, v)| if s.ty == Ty::Raw { v.clone() } else { f(s.name, s.ty, v) }).collect()
        });
        Req { vals, items: self.items.clone(), _p: PhantomData }
    }
    fn domains() -> Vec<(&'static str, Vec<Value>)> {
        shape::<R>().iter().map(|s| (s.name, s.domain.clone())).collect()
    }
    fn outside_type(&self) -> Option<String> {
        let vs = self.vals.as_ref()?;
        shape::<R>().iter().zip(vs).find_map(|(s, v)| {
            (crate::world::few_valued(&s.domain) && !s.domain.contains(v))
                .then(|| format!("{}: {v:?} is not a value of its type", s.name))
        })
    }
    fn logged(&self) -> Vec<(&'static str, Value)> {
        let Some(vs) = &self.vals else { return vec![] };
        shape::<R>().iter().zip(vs).filter(|(s, _)| s.logged).map(|(s, v)| (s.name.trim_end_matches('?'), v.clone())).collect()
    }
}
