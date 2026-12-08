//! 0.2's handles and verbs: [`Query`], [`Rec`], [`Sel`], [`Group`] and [`Held`], read with
//! `world.get` / `world.lock` / `world.lock_shared` / `world.hold` and written with
//! `world.insert` / `insert_or_skip` / `insert_or_same` / `put` / `update` / `delete`.
//!
//! Every verb lowers to the 0.1 write or read it names, so a deed written with them exports the
//! same design as the 0.1 form (Venue Desk is checked byte for byte).

use std::marker::PhantomData;
use std::ops::{AddAssign, Deref, SubAssign};
use std::panic::Location;

use crate::model::{BinOp, CmpOp, Expr, Write};
use crate::trace::{here, loc_text};
use crate::values::Int;
use crate::world::{
    by_key, key_of_rec, CommitsIn, Deed, FromRef, IntoKey, Kind, Lockable, Query as Read, RecRef, Sel as Sel1,
    Select, Site, SiteWrite, Spec, World,
};

use crate::ops::DecideOp;
use crate::schema::{by_key_parts, insert_or_nothing_record, insert_record, put_record, Field, IntoRecord};
use crate::stored::{Arithmetic, Stored};
use crate::table;
use crate::val::{bin_expr, IntoVal, Val};

// ---------------------------------------------------------------- what `#[kind]` generates

/// What `#[kind]` generates for the handles: the field view a [`Rec`] dereferences to and the
/// update view an `update` closure writes through.
pub trait KindView: Kind
where
    Self::Rec: Deref<Target = Self::Fields>,
{
    /// The record's fields as values (`rec.paid`): `Copy`.
    type Fields: Copy;
    /// The fields an `update` closure may write (`r.balance += paid`, `r.open.set(v)`): every
    /// field but the key and an `#[owner]` field.
    type Upd;
    /// The owner kind of an `#[owner]` field (`()` for a kind with none).
    type Owner;
    /// A marker named after the `#[owner]` field (`()` for a kind with none), for the message.
    type Via;
    /// The update view.
    fn upd() -> Self::Upd;
}

/// A kind written directly. Every kind is, except one with an `#[owner]` field, whose records are
/// written only through the owner's [`Group`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` is owned by `{Owner}` and cannot be written directly; write it through `{Via}.owned::<{Self}>()`",
    label = "an owned kind, written here without its owner",
    note = "hold the owner first: `let {Via} = world.hold({Owner}::key(..));` or `world.lock({Owner}::key(..))`, then `{Via}.owned::<{Self}>()` gives its records"
)]
pub trait FreeTarget<Owner = (), Via = ()> {}

/// A kind whose records belong to the record an `#[owner]` field names.
pub trait Owned: KindView
where
    Self::Rec: Deref<Target = Self::Fields>,
{
    /// The `#[owner]` field's name.
    const FIELD: &'static str;
}

// ---------------------------------------------------------------- the site of the verbs

/// The one write site of every 0.2 verb: it admits any write of the deed's arena (the verbs are
/// typed by the arena at compile time, `CommitsIn`).
#[doc(hidden)]
pub static V2_SITE: Site = Site {
    id: "mithaq::verb",
    file: file!(),
    line: 0,
    part: "",
    writes: &[SiteWrite { kind: "?", op: "?", fields: &["*"], mark: false }],
};

/// A `#[deed_fn]` that writes with the verbs lists their site when entered.
#[doc(hidden)]
pub fn enter_verbs() {
    crate::trace::discover(std::slice::from_ref(&V2_SITE));
}

/// A verb's write. `world` types it: only a kind of the deed's arena is written.
#[track_caller]
fn write<D: Deed, K: Kind + CommitsIn<D::In>>(world: &World<D>, s: Spec) {
    let _ = world;
    crate::world::write_v2(&V2_SITE, s, Location::caller());
}

fn write_at<D: Deed, K: Kind + CommitsIn<D::In>>(world: &World<D>, s: Spec, loc: &'static Location<'static>) {
    let _ = world;
    crate::world::write_v2(&V2_SITE, s, loc);
}

// ---------------------------------------------------------------- queries

/// A query names one record: a key, a unique lookup, `.first()`.
pub struct One;
/// A query names some records: `K::filter(..)`.
pub struct Many;
/// A query names every record of a kind: `K::all()`.
pub struct All;
/// A query names one group of a kind: `K::group(..)`.
pub struct Grouped;

enum Q<K: Kind> {
    Key(Vec<(String, Expr)>),
    All,
    Group { field: &'static str, value: Expr },
    Sel { sel: Select<K>, order: Vec<(&'static str, bool)>, limit: Option<Expr>, first: bool },
}

/// A description of records, not yet read. `C` is [`One`], [`Many`], [`All`] or [`Grouped`]:
/// `world.get` of a `One` answers `Option<Rec<K>>`, of the others a [`Sel<K>`]; `world.lock` of
/// [`Grouped`] answers a [`Group<K>`] and of [`All`] a [`Whole<K>`].
#[must_use = "a query reads nothing until it is passed to `world.get`, `world.lock` or a write"]
pub struct Query<K: Kind, C = Many> {
    q: Q<K>,
    _c: PhantomData<C>,
}

impl<K: Kind> Query<K, One> {
    #[doc(hidden)]
    pub fn key(parts: Vec<(String, Expr)>) -> Self {
        Query { q: Q::Key(parts), _c: PhantomData }
    }
    #[doc(hidden)]
    pub fn unique(sel: Select<K>) -> Self {
        Query { q: Q::Sel { sel, order: vec![], limit: None, first: false }, _c: PhantomData }
    }
}

impl<K: Kind> Query<K, All> {
    #[doc(hidden)]
    pub fn all() -> Self {
        Query { q: Q::All, _c: PhantomData }
    }
    #[track_caller]
    fn into_many(self) -> Query<K, Many> {
        Query::many(crate::world::select_at::<K>(Location::caller(), |_| true))
    }
    /// In field `f`'s order, rising (`.desc()` turns it).
    #[track_caller]
    pub fn order_by<T>(self, f: Field<K, T>) -> Query<K, Many> {
        self.into_many().order_by(f)
    }
    /// The first `n` records only.
    #[track_caller]
    pub fn limit(self, n: impl IntoVal<i64>) -> Query<K, Many> {
        self.into_many().limit(n)
    }
    /// The first record (in the order given), if any.
    #[track_caller]
    pub fn first(self) -> Query<K, One> {
        self.into_many().first()
    }
}

impl<K: Kind> Query<K, Grouped> {
    #[doc(hidden)]
    pub fn group(field: &'static str, value: Expr) -> Self {
        Query { q: Q::Group { field, value }, _c: PhantomData }
    }
    fn group_sel(field: &'static str, value: Expr, loc: &'static Location<'static>) -> Select<K> {
        crate::world::select_at::<K>(loc, move |r| {
            crate::values::cmp_ask_at(r.rec_ref().field(field), CmpOp::Eq, value.clone(), loc)
        })
        .locked_by(&[field])
    }
    #[track_caller]
    fn into_many(self) -> Query<K, Many> {
        let loc = Location::caller();
        match self.q {
            Q::Group { field, value } => Query::many(Self::group_sel(field, value, loc)),
            _ => unreachable!("a grouped query names one group"),
        }
    }
    /// In field `f`'s order, rising (`.desc()` turns it).
    #[track_caller]
    pub fn order_by<T>(self, f: Field<K, T>) -> Query<K, Many> {
        self.into_many().order_by(f)
    }
    /// The first `n` records only.
    #[track_caller]
    pub fn limit(self, n: impl IntoVal<i64>) -> Query<K, Many> {
        self.into_many().limit(n)
    }
    /// The first record (in the order given), if any.
    #[track_caller]
    pub fn first(self) -> Query<K, One> {
        self.into_many().first()
    }
}

impl<K: Kind> Query<K, Many> {
    #[doc(hidden)]
    pub fn many(sel: Select<K>) -> Self {
        Query { q: Q::Sel { sel, order: vec![], limit: None, first: false }, _c: PhantomData }
    }
    fn map(self, f: impl FnOnce(&mut Vec<(&'static str, bool)>, &mut Option<Expr>, &mut bool)) -> Self {
        let mut q = self.q;
        if let Q::Sel { order, limit, first, .. } = &mut q {
            f(order, limit, first);
        }
        Query { q, _c: PhantomData }
    }
    /// In field `f`'s order, rising (`.desc()` turns it).
    pub fn order_by<T>(self, f: Field<K, T>) -> Self {
        self.map(|o, _, _| o.push((f.name, false)))
    }
    /// The last `order_by`, falling.
    pub fn desc(self) -> Self {
        self.map(|o, _, _| {
            if let Some(l) = o.last_mut() {
                l.1 = true;
            }
        })
    }
    /// The first `n` records only.
    pub fn limit(self, n: impl IntoVal<i64>) -> Self {
        let n = n.into_val().to_expr();
        self.map(|_, l, _| *l = Some(n))
    }
    /// The first record (in the order given), if any.
    pub fn first(self) -> Query<K, One> {
        let q = self.map(|_, l, f| {
            l.get_or_insert(Expr::Lit(crate::model::Value::Int(1)));
            *f = true;
        });
        Query { q: q.q, _c: PhantomData }
    }
}

impl<K: Kind, C> Query<K, C> {
    /// The selection as read, ordered and limited.
    #[track_caller]
    fn read_sel(sel: Select<K>, order: Vec<(&'static str, bool)>, limit: Option<Expr>) -> Sel1<K> {
        let mut s = sel.run();
        for (f, d) in order {
            s = s.order_by_name(f, d);
        }
        if let Some(n) = limit {
            s = s.limit(Int(n));
        }
        s
    }
}

/// What `world.get` answers for a query: `Option<Rec<K>>` for [`One`], [`Sel<K>`] for [`Many`].
pub trait Get {
    /// The answer.
    type Out;
    #[doc(hidden)]
    fn fetch(self, loc: &'static Location<'static>) -> Self::Out;
}

fn rec_of<K: KindView>(r: K::Rec) -> Rec<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    Rec::new(r)
}

impl<K: KindView> Get for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Option<Rec<K>>;
    fn fetch(self, loc: &'static Location<'static>) -> Option<Rec<K>> {
        here(loc);
        match self.q {
            Q::Key(k) => by_key_parts::<K>(k).run_at(loc).map(rec_of::<K>),
            Q::Sel { sel, order, limit, first: _ } => Self::read_sel(sel, order, limit).one_at(loc).map(rec_of::<K>),
            Q::All | Q::Group { .. } => unreachable!("a One query names one record"),
        }
    }
}

impl<K: KindView> Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    /// The record a key names, asked nothing (a join by key): absent at request time, a fault.
    pub(crate) fn joined(self, loc: &'static Location<'static>) -> Rec<K> {
        here(loc);
        match self.q {
            Q::Key(k) => rec_of::<K>(crate::world::present(by_key_parts::<K>(k), "a joined record is there")),
            _ => panic!("{}: a join names its record by key (`K::key(..)`)", loc_text(loc)),
        }
    }
}

impl<K: KindView> Get for Query<K, Many>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn fetch(self, loc: &'static Location<'static>) -> Sel<K> {
        here(loc);
        match self.q {
            Q::Sel { sel, order, limit, .. } => Sel(Self::read_sel(sel, order, limit)),
            Q::Key(_) | Q::All | Q::Group { .. } => unreachable!("a Many query names a selection"),
        }
    }
}

impl<K: KindView> Get for Query<K, All>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn fetch(self, loc: &'static Location<'static>) -> Sel<K> {
        here(loc);
        Sel(crate::world::select_at::<K>(loc, |_| true).run())
    }
}

impl<K: KindView> Get for Query<K, Grouped>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn fetch(self, loc: &'static Location<'static>) -> Sel<K> {
        here(loc);
        match self.q {
            Q::Group { field, value } => Sel(Query::<K, Grouped>::group_sel(field, value, loc).run()),
            _ => unreachable!("a Grouped query names one group"),
        }
    }
}

impl<K: KindView> Get for Select<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn fetch(self, loc: &'static Location<'static>) -> Sel<K> {
        here(loc);
        Sel(self.run())
    }
}

/// `world.read(K::key(..))`, `world.read(K::by_handle(..))` (and `world.require(q, r)?`): the
/// record, as `world.get` answers it.
impl<K: KindView> Read for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Option<Rec<K>>;
    #[track_caller]
    fn run(self) -> Option<Rec<K>> {
        self.fetch(Location::caller())
    }
    fn run_at(self, at: &'static Location<'static>) -> Option<Rec<K>> {
        self.fetch(at)
    }
}

/// `world.read(K::filter(..).order_by(..))`: the 0.1 selection (of any kind).
impl<K: Kind> Read for Query<K, Many> {
    type Out = Sel1<K>;
    #[track_caller]
    fn run(self) -> Sel1<K> {
        here(Location::caller());
        match self.q {
            Q::Sel { sel, order, limit, .. } => Self::read_sel(sel, order, limit),
            Q::Key(_) | Q::All | Q::Group { .. } => unreachable!("a Many query names a selection"),
        }
    }
}

/// `world.read(K::all())`: the 0.1 selection of every record of `K`.
impl<K: Kind> Read for Query<K, All> {
    type Out = Sel1<K>;
    #[track_caller]
    fn run(self) -> Sel1<K> {
        here(Location::caller());
        crate::world::select::<K>(|_| true).run()
    }
}

/// `world.read(K::group(..))`: the 0.1 selection of one group, locked by its `#[group]` field.
impl<K: Kind> Read for Query<K, Grouped> {
    type Out = Sel1<K>;
    #[track_caller]
    fn run(self) -> Sel1<K> {
        let loc = Location::caller();
        here(loc);
        match self.q {
            Q::Group { field, value } => Query::<K, Grouped>::group_sel(field, value, loc).run(),
            _ => unreachable!("a Grouped query names one group"),
        }
    }
}

/// Lock mode marker for an exclusively held handle (`world.lock(K::all())`,
/// `world.lock(K::group(v))`, `world.hold(K::key(id)).owned::<C>()`). Permits both reads and writes.
pub struct ExclusiveLock;

/// Lock mode marker for a shared (read-only) handle (`world.lock_shared(K::all())`,
/// `world.lock_shared(K::group(v))`). Permits reads only; mutations are compile-time errors.
pub struct SharedLock;

/// Associates a handle's lock mode ([`ExclusiveLock`] or [`SharedLock`]) with the record pin
/// marker yielded when reading from a [`Group`] or [`OwnedSel`].
pub trait LockMode {
    /// Pin marker on records read through a handle in this lock mode (`Pinned` for exclusive,
    /// `SharedPinned` for shared).
    type Pin;
}

impl LockMode for ExclusiveLock {
    type Pin = Pinned;
}

impl LockMode for SharedLock {
    type Pin = SharedPinned;
}

/// `world.lock(q)` on a `One` query: reads the record and holds a key exclusively to the commit.
impl<A, K: KindView> Lockable<A> for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Option<Rec<K, Direct, A>>;
    fn take(self, at: String, loc: &'static Location<'static>) -> Self::Held {
        if let Q::Key(k) = &self.q {
            Lockable::<()>::take(by_key_parts::<K>(k.clone()).exclusive(), at, loc);
        }
        self.fetch(loc).map(Rec::with_arena)
    }
}

/// `world.lock(q)` on a `Many` query: reads the selection (its decisions derive its lock).
impl<A, K: KindView> Lockable<A> for Query<K, Many>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Sel<K>;
    fn take(self, _: String, loc: &'static Location<'static>) -> Self::Held {
        self.fetch(loc)
    }
}

/// `world.lock(K::all())`: holds every record of `K` exclusively to the commit (`Whole<K, ExclusiveLock, A>`).
impl<A, K: KindView> Lockable<A> for Query<K, All>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Whole<K, ExclusiveLock, A>;
    fn take(self, at: String, loc: &'static Location<'static>) -> Whole<K, ExclusiveLock, A> {
        Lockable::<()>::take(crate::world::whole::<K>().exclusive(), at, loc);
        Whole(PhantomData)
    }
}

/// `world.lock(K::group(v))`: holds the group of `K` on its `#[group]` field (`Group<K, ExclusiveLock, A>`).
/// Decisions read through the returned [`Group`] stay locked on the `#[group]` field even when
/// narrowed by `.filter(..)`, and write-only uses (`group.insert(..)`) still hold the exclusive
/// group lock without needing a dummy read.
impl<A, K: KindView> Lockable<A> for Query<K, Grouped>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Group<K, ExclusiveLock, A>;
    fn take(self, at: String, _loc: &'static Location<'static>) -> Group<K, ExclusiveLock, A> {
        match self.q {
            Q::Group { field, value } => {
                crate::trace::push_claim(crate::model::LockRef {
                    kind: K::INFO.name.into(),
                    key: vec![(field.to_string(), value.clone())],
                    shared: false,
                    group: true,
                    at,
                });
                Group::locked(field, value)
            }
            _ => unreachable!("a Grouped query names one group"),
        }
    }
}

/// What `world.lock_shared` takes: a key (`K::key(..)`), a group (`K::group(..)`), or a whole kind
/// (`K::all()`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be locked shared directly",
    label = "expected a key (`K::key(..)`), a group (`K::group(..)`), or a whole kind (`K::all()`)",
    note = "to read a filtered selection under a shared lock, lock the group or whole kind first (`world.lock_shared(K::group(v))` or `world.lock_shared(K::all())`) and then call `.filter(..)` on the returned handle"
)]
pub trait LockShared<A = ()> {
    /// What the shared lock answers.
    type Held;
    #[doc(hidden)]
    fn take_shared(self, at: String, loc: &'static Location<'static>) -> Self::Held;
}

impl<A, K: KindView> LockShared<A> for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Option<Rec<K>>;
    fn take_shared(self, at: String, loc: &'static Location<'static>) -> Option<Rec<K>> {
        if let Q::Key(k) = &self.q {
            Lockable::<()>::take(by_key_parts::<K>(k.clone()), at, loc);
        }
        self.fetch(loc)
    }
}

impl<A, K: KindView> LockShared<A> for Query<K, All>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Whole<K, SharedLock, A>;
    fn take_shared(self, at: String, loc: &'static Location<'static>) -> Whole<K, SharedLock, A> {
        Lockable::<()>::take(crate::world::whole::<K>(), at, loc);
        Whole(PhantomData)
    }
}

impl<A, K: KindView> LockShared<A> for Query<K, Grouped>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Held = Group<K, SharedLock, A>;
    fn take_shared(self, at: String, _loc: &'static Location<'static>) -> Group<K, SharedLock, A> {
        match self.q {
            Q::Group { field, value } => {
                crate::trace::push_claim(crate::model::LockRef {
                    kind: K::INFO.name.into(),
                    key: vec![(field.to_string(), value.clone())],
                    shared: true,
                    group: true,
                    at,
                });
                Group::locked(field, value)
            }
            _ => unreachable!("a Grouped query names one group"),
        }
    }
}

// ---------------------------------------------------------------- records

/// Where a [`Rec`] came from: read directly (by key, a lookup, a selection).
pub struct Direct;
/// Where a [`Rec`] came from: an exclusively locked [`Group`]'s read, checked to be the owner's.
pub struct Pinned;
/// Where a [`Rec`] came from: a shared (read-only) [`Group`]'s read. Cannot be mutated.
pub struct SharedPinned;

/// One record, read. `Copy`; its fields are values: `rec.paid`.
pub struct Rec<K: KindView, P = Direct, A = ()>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fields: K::Fields,
    slot: u32,
    #[cfg(debug_assertions)]
    scope: u32,
    _p: PhantomData<(*const (), fn() -> (P, A))>,
}

impl<K: KindView, P, A> Clone for Rec<K, P, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn clone(&self) -> Self {
        *self
    }
}
impl<K: KindView, P, A> Copy for Rec<K, P, A> where K::Rec: Deref<Target = K::Fields> {}

impl<K: KindView, P, A> Deref for Rec<K, P, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Target = K::Fields;
    fn deref(&self) -> &K::Fields {
        #[cfg(debug_assertions)]
        table::check_rec_scope(self.scope);
        &self.fields
    }
}

impl<K: KindView, P, A> Rec<K, P, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn new(r: K::Rec) -> Self {
        let fields = *r;
        let (slot, _scope) = table::alloc_rec(crate::world::FromRef::rec_ref(&r).clone());
        Rec {
            fields,
            slot,
            #[cfg(debug_assertions)]
            scope: _scope,
            _p: PhantomData,
        }
    }
    fn with_arena<B>(self) -> Rec<K, P, B> {
        Rec {
            fields: self.fields,
            slot: self.slot,
            #[cfg(debug_assertions)]
            scope: self.scope,
            _p: PhantomData,
        }
    }
    pub(crate) fn from_rec(r: &K::Rec) -> Self {
        let fields = **r;
        let (slot, _scope) = table::alloc_rec(crate::world::FromRef::rec_ref(r).clone());
        Rec {
            fields,
            slot,
            #[cfg(debug_assertions)]
            scope: _scope,
            _p: PhantomData,
        }
    }
    fn rec_ref(&self) -> RecRef {
        #[cfg(debug_assertions)]
        let scope = self.scope;
        #[cfg(not(debug_assertions))]
        let scope = 0;
        table::get_rec(self.slot, scope)
    }
    /// Where the record was read from.
    pub(crate) fn src(&self) -> crate::model::Src {
        self.rec_ref().src
    }
    fn key(&self) -> Vec<(String, Expr)> {
        key_of_rec(K::INFO, &self.rec_ref())
    }
    /// The 0.1 record this handle names.
    pub fn record(&self) -> K::Rec {
        K::Rec::from_ref(self.rec_ref())
    }
    /// The 0.1 write of field `f` to `v` (`world.write(rec.set(K::f, v))`).
    pub fn set<T: Stored<Owned = T> + 'static>(&self, f: Field<K, T>, v: impl IntoVal<T>) -> crate::schema::SetSpec<K> {
        crate::schema::set_on::<K>(*self).set(f, v)
    }
    /// The 0.1 write of field `f` to a function of its value at the commit.
    pub fn set_with<T: Stored<Owned = T> + 'static>(&self, f: Field<K, T>, g: impl FnOnce(Val<T>) -> Val<T>) -> crate::schema::SetSpec<K> {
        crate::schema::set_on::<K>(*self).set_with(f, g)
    }
    /// The records of `C` this record owns. Write through what `world.lock` or `world.hold`
    /// returns so the owner is held and commits in the deed's arena.
    pub fn owned<C: Owned<Owner = K>>(&self) -> Group<C, ExclusiveLock, A>
    where
        C::Rec: Deref<Target = C::Fields>,
    {
        Group::of(self.key().remove(0).1)
    }
}

impl<K: KindView, P, A> IntoKey<K> for Rec<K, P, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn key(self) -> Vec<(String, Expr)> {
        Rec::key(&self)
    }
}

impl<K: KindView> IntoKey<K> for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn key(self) -> Vec<(String, Expr)> {
        match self.q {
            Q::Key(k) => k,
            _ => panic!("`Group::get` takes a key (`id` or `K::key(..)`); use `group.filter(..).one()` for a filtered lookup"),
        }
    }
}

// ---------------------------------------------------------------- selections

/// A selection is not iterated record by record.
#[diagnostic::on_unimplemented(
    message = "a selection is written as a whole, not record by record",
    label = "`{Self}` is not iterated",
    note = "write it with `world.update(sel, |r| ..)`, `world.delete(sel)` or `world.insert_each(sel, |r| ..)`; decide on it with `sel.any(|r| ..)`, `sel.all(|r| ..)`, `sel.sum(K::f)`"
)]
pub trait WrittenAsAWhole {}

/// Some records, read: `is_empty()`, `len()`, `sum(K::f)`, `any(..)`, `filter(..)`, `one()`.
pub struct Sel<K: KindView>(pub(crate) Sel1<K>)
where
    K::Rec: Deref<Target = K::Fields>;

impl<K: KindView> Clone for Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn clone(&self) -> Self {
        Sel(self.0.clone())
    }
}

impl<K: KindView> IntoIterator for Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
    Sel<K>: WrittenAsAWhole,
{
    type Item = Rec<K>;
    type IntoIter = std::vec::IntoIter<Rec<K>>;
    fn into_iter(self) -> Self::IntoIter {
        unreachable!("`WrittenAsAWhole` is implemented by no selection")
    }
}

impl<K: KindView> Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    /// No record is selected.
    #[track_caller]
    pub fn is_empty(&self) -> bool {
        !self.0.exists_at(Location::caller())
    }
    /// The number of records.
    pub fn len(&self) -> Val<i64> {
        Val::from_expr(self.0.count().0)
    }
    /// The sum of field `f` over the records.
    pub fn sum<T: Stored<Owned = T> + 'static>(&self, f: Field<K, T>) -> Val<T> {
        Val::from_expr(self.0.sum(crate::values::Field::<K, Int>::new(f.name)).0)
    }
    /// Some record satisfies `pred` (asked once, for the selection).
    #[track_caller]
    pub fn any<C: DecideOp>(&self, pred: impl Fn(&K::Rec) -> C) -> bool {
        let loc = Location::caller();
        self.0.any_at(loc, |r| pred(r).op_decide_at(loc))
    }
    /// Every record satisfies `pred`.
    #[track_caller]
    pub fn all<C: DecideOp>(&self, pred: impl Fn(&K::Rec) -> C) -> bool {
        let loc = Location::caller();
        !self.0.any_at(loc, |r| !pred(r).op_decide_at(loc))
    }
    /// The records that satisfy `pred`.
    #[track_caller]
    pub fn filter<C: DecideOp>(&self, pred: impl Fn(&K::Rec) -> C) -> Sel<K> {
        let loc = Location::caller();
        Sel(self.0.filter_at(loc, |r| pred(r).op_decide_at(loc)))
    }
    /// The one record (the selection is by a unique key), if any.
    #[track_caller]
    pub fn one(&self) -> Option<Rec<K>> {
        self.0.one_at(Location::caller()).map(rec_of::<K>)
    }
    /// The first record in field `f`'s order, if any.
    ///
    /// Note: on a `Query` (before `world.get`), chain `Query::order_by(K::f).first()`; on an
    /// already-fetched `Sel`, pass the ordering field directly (`sel.first(K::f)` or
    /// `sel.first_by(K::f)`).
    #[track_caller]
    pub fn first(&self, f: Field<K, impl Sized>) -> Option<Rec<K>> {
        self.0.pick_at(Location::caller(), Some((f.name, false))).map(rec_of::<K>)
    }
    /// The first record in field `f`'s ascending order, if any.
    #[track_caller]
    pub fn first_by(&self, f: Field<K, impl Sized>) -> Option<Rec<K>> {
        self.0.pick_at(Location::caller(), Some((f.name, false))).map(rec_of::<K>)
    }
    /// The last record in field `f`'s order, if any.
    #[track_caller]
    pub fn last(&self, f: Field<K, impl Sized>) -> Option<Rec<K>> {
        self.0.pick_at(Location::caller(), Some((f.name, true))).map(rec_of::<K>)
    }
    /// The last record in field `f`'s ascending order, if any.
    #[track_caller]
    pub fn last_by(&self, f: Field<K, impl Sized>) -> Option<Rec<K>> {
        self.0.pick_at(Location::caller(), Some((f.name, true))).map(rec_of::<K>)
    }
    /// Visits each selected record (`Rec<K, Direct>`), e.g. `sel.for_each(|r| world.delete(r))`.
    ///
    /// While tracing, runs once on the selection's stand-in record; at request time, once per
    /// matching record. Direct writes to `#[owner]` kinds inside `Sel::for_each` remain a
    /// compile-time error; use `owner.owned::<C>().filter(..).for_each(..)` instead.
    #[track_caller]
    pub fn for_each(&self, mut f: impl FnMut(Rec<K, Direct>)) {
        let loc = Location::caller();
        self.0.each_at(loc, |r| f(Rec::from_rec(r)));
    }
    /// Views this selection with this deed's own writes overlaid so far, for `.fold(..)`.
    pub fn as_written(&self) -> Sel<K> {
        Sel(self.0.as_written())
    }
    /// Folds this selection's records in pure Rust; finish with `.into_val(..)` or `.into_list(..)`.
    #[track_caller]
    pub fn fold<A>(&self, init: A, f: impl Fn(A, &crate::world::Record<K>) -> A) -> crate::world::Folded<A> {
        self.0.fold(init, f)
    }
}

/// Bridge trait allowing Mithaq 0.2 selection/group handles to be chained into [`crate::Folded::and_fold`].
pub trait AsSel<K: Kind> {
    #[doc(hidden)]
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<K>) -> R) -> R;
}

impl<K: KindView> AsSel<K> for &Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<K>) -> R) -> R {
        f(&self.0)
    }
}

impl<K: KindView> AsSel<K> for Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<K>) -> R) -> R {
        f(&self.0)
    }
}

impl<C: KindView, M> AsSel<C> for &OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
{
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<C>) -> R) -> R {
        f(&self.0)
    }
}

impl<C: KindView, M> AsSel<C> for OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
{
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<C>) -> R) -> R {
        f(&self.0)
    }
}

impl<C: KindView, M: LockMode, A> AsSel<C> for &Group<C, M, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    #[track_caller]
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<C>) -> R) -> R {
        let all = self.all();
        f(&all.0)
    }
}

impl<K: KindView, M, A> AsSel<K> for &Whole<K, M, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    #[track_caller]
    fn with_raw_sel<R>(self, f: impl FnOnce(&Sel1<K>) -> R) -> R {
        let all = self.all();
        f(&all.0)
    }
}

/// A selection narrowed from a held [`Group<C>`] (`notes.filter(..)` or `notes.all()`).
///
/// Carries the owner/group provenance and owner-pinned filter from its [`Group`], so
/// `world.delete(notes.filter(..))` and `world.update(notes.filter(..), |n| ..)` compile on
/// `#[owner]` kinds while direct `world.delete(Note::filter(..))` stays a compile-time error.
pub struct OwnedSel<C: KindView, M = ExclusiveLock>(pub(crate) Sel1<C>, PhantomData<fn() -> M>)
where
    C::Rec: Deref<Target = C::Fields>;

impl<C: KindView, M> Clone for OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
{
    fn clone(&self) -> Self {
        OwnedSel(self.0.clone(), PhantomData)
    }
}

impl<C: KindView, M: LockMode> IntoIterator for OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
    OwnedSel<C, M>: WrittenAsAWhole,
{
    type Item = Rec<C, M::Pin>;
    type IntoIter = std::vec::IntoIter<Rec<C, M::Pin>>;
    fn into_iter(self) -> Self::IntoIter {
        unreachable!("`WrittenAsAWhole` is implemented by no selection")
    }
}

impl<C: KindView, M: LockMode> OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
{
    /// No record is selected.
    #[track_caller]
    pub fn is_empty(&self) -> bool {
        !self.0.exists_at(Location::caller())
    }
    /// The number of records.
    pub fn len(&self) -> Val<i64> {
        Val::from_expr(self.0.count().0)
    }
    /// The sum of field `f` over the records.
    pub fn sum<T: Stored<Owned = T> + 'static>(&self, f: Field<C, T>) -> Val<T> {
        Val::from_expr(self.0.sum(crate::values::Field::<C, Int>::new(f.name)).0)
    }
    /// Some record satisfies `pred` (asked once, for the selection).
    #[track_caller]
    pub fn any<P: DecideOp>(&self, pred: impl Fn(&C::Rec) -> P) -> bool {
        let loc = Location::caller();
        self.0.any_at(loc, |r| pred(r).op_decide_at(loc))
    }
    /// Every record satisfies `pred`.
    #[track_caller]
    pub fn all<P: DecideOp>(&self, pred: impl Fn(&C::Rec) -> P) -> bool {
        let loc = Location::caller();
        !self.0.any_at(loc, |r| !pred(r).op_decide_at(loc))
    }
    /// Further narrows this owned selection to the records that satisfy `pred`, preserving owner provenance.
    #[track_caller]
    pub fn filter<P: DecideOp>(&self, pred: impl Fn(&C::Rec) -> P) -> OwnedSel<C, M> {
        let loc = Location::caller();
        OwnedSel(self.0.filter_at(loc, |r| pred(r).op_decide_at(loc)), PhantomData)
    }
    /// Orders this owned selection rising by field `f` (chain `.desc()` to reverse).
    pub fn order_by<T>(&self, f: Field<C, T>) -> OwnedSel<C, M> {
        OwnedSel(self.0.order_by_name(f.name, false), PhantomData)
    }
    /// Turns the most recent `order_by` on this owned selection descending.
    pub fn desc(&self) -> OwnedSel<C, M> {
        OwnedSel(self.0.desc_last(), PhantomData)
    }
    /// Keeps only the first `n` records of this owned selection, preserving owner provenance.
    pub fn limit(&self, n: impl IntoVal<i64>) -> OwnedSel<C, M> {
        OwnedSel(self.0.limit(Int(n.into_val().to_expr())), PhantomData)
    }
    /// The one record (when at most one matches), pinned to its owner/group.
    #[track_caller]
    pub fn one(&self) -> Option<Rec<C, M::Pin>> {
        self.0.one_at(Location::caller()).map(Rec::new)
    }
    /// The first matching record (in any prior `order_by` order), if any, pinned to its
    /// owner/group. For an explicit field order without chaining `.order_by(C::f)`, use
    /// [`OwnedSel::first_by`].
    #[track_caller]
    pub fn first(&self) -> Option<Rec<C, M::Pin>> {
        let loc = Location::caller();
        self.0
            .limit(Int(Expr::Lit(crate::model::Value::Int(1))))
            .one_at(loc)
            .map(Rec::new)
    }
    /// The first record in field `f`'s ascending order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn first_by(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        self.0.pick_at(Location::caller(), Some((f.name, false))).map(Rec::new)
    }
    /// The last record in field `f`'s ascending order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn last(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        self.0.pick_at(Location::caller(), Some((f.name, true))).map(Rec::new)
    }
    /// The last record in field `f`'s ascending order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn last_by(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        self.0.pick_at(Location::caller(), Some((f.name, true))).map(Rec::new)
    }
    /// Visits each owned/grouped record (`Rec<C, M::Pin>`). On an exclusively locked group this
    /// yields `Rec<C, Pinned>` so `world.delete(r)` and `world.update(r, ..)` compile directly on
    /// `#[owner]` kinds; on a shared group it yields `Rec<C, SharedPinned>` (read-only).
    #[track_caller]
    pub fn for_each(&self, mut f: impl FnMut(Rec<C, M::Pin>)) {
        let loc = Location::caller();
        self.0.each_at(loc, |r| f(Rec::from_rec(r)));
    }
    /// Views this owned/grouped selection with this deed's own writes overlaid so far, for `.fold(..)`.
    pub fn as_written(&self) -> OwnedSel<C, M> {
        OwnedSel(self.0.as_written(), PhantomData)
    }
    /// Folds this selection's records in pure Rust; finish with `.into_val(..)` or `.into_list(..)`.
    #[track_caller]
    pub fn fold<A>(&self, init: A, f: impl Fn(A, &crate::world::Record<C>) -> A) -> crate::world::Folded<A> {
        self.0.fold(init, f)
    }
}

// ---------------------------------------------------------------- owners and groups

/// A key held to the commit without reading its record (`world.hold`).
#[must_use = "a held key gives the owner's records: `held.owned::<C>()`"]
pub struct Held<K: Kind, A = ()>(Vec<(String, Expr)>, PhantomData<(*const (), fn() -> (K, A))>);

impl<K: Kind, A> Held<K, A> {
    /// The records of `C` the held key owns.
    pub fn owned<C: Owned<Owner = K>>(&self) -> Group<C, ExclusiveLock, A>
    where
        C::Rec: Deref<Target = C::Fields>,
    {
        Group::of(self.0[0].1.clone())
    }
}

/// Every record of `K`, held by a whole-kind lock (`world.lock(K::all())` or
/// `world.lock_shared(K::all())`). Only an exclusively held [`Whole<K, ExclusiveLock, A>`]
/// permits writes, and only when `K: CommitsIn<A>`.
pub struct Whole<K: KindView, M = ExclusiveLock, A = ()>(PhantomData<(*const (), fn() -> (K, M, A))>)
where
    K::Rec: Deref<Target = K::Fields>;

impl<K: KindView, M, A> Clone for Whole<K, M, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: KindView, M, A> Copy for Whole<K, M, A> where K::Rec: Deref<Target = K::Fields> {}

impl<K: KindView, M, A> Whole<K, M, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    /// The records of `K` that `pred` accepts.
    #[track_caller]
    pub fn filter<P: DecideOp>(&self, pred: impl Fn(&K::Rec) -> P) -> Sel<K> {
        let loc = Location::caller();
        here(loc);
        Sel(crate::world::select_at::<K>(loc, |r| pred(r).op_decide_at(loc)).run())
    }
    /// Every record of `K`.
    #[track_caller]
    pub fn all(&self) -> Sel<K> {
        let loc = Location::caller();
        here(loc);
        Sel(crate::world::select_at::<K>(loc, |_| true).run())
    }
    /// No record of `K` exists.
    #[track_caller]
    pub fn is_empty(&self) -> bool {
        let loc = Location::caller();
        !crate::world::select_at::<K>(loc, |_| true).run().exists_at(loc)
    }
    /// The number of records of `K`.
    #[track_caller]
    pub fn len(&self) -> Val<i64> {
        let loc = Location::caller();
        Val::from_expr(crate::world::select_at::<K>(loc, |_| true).run().count().0)
    }
    /// The sum of field `f` over every record of `K`.
    #[track_caller]
    pub fn sum<T: Stored<Owned = T> + 'static>(&self, f: Field<K, T>) -> Val<T> {
        let loc = Location::caller();
        Val::from_expr(crate::world::select_at::<K>(loc, |_| true).run().sum(crate::values::Field::<K, Int>::new(f.name)).0)
    }
    /// Some record of `K` satisfies `pred`.
    #[track_caller]
    pub fn any<P: DecideOp>(&self, pred: impl Fn(&K::Rec) -> P) -> bool {
        let loc = Location::caller();
        crate::world::select_at::<K>(loc, |r| pred(r).op_decide_at(loc)).run().exists_at(loc)
    }
    /// Every record of `K` satisfies `pred`.
    #[track_caller]
    pub fn all_match<P: DecideOp>(&self, pred: impl Fn(&K::Rec) -> P) -> bool {
        let loc = Location::caller();
        !crate::world::select_at::<K>(loc, |_| true).run().any_at(loc, |r| !pred(r).op_decide_at(loc))
    }
    /// Visits every record of `K` (`Rec<K, Direct>`).
    #[track_caller]
    pub fn for_each(&self, mut f: impl FnMut(Rec<K, Direct>)) {
        let loc = Location::caller();
        self.all().0.each_at(loc, |r| f(Rec::from_rec(r)));
    }
    /// Views every record of `K` with this deed's own writes overlaid so far, for `.fold(..)`.
    #[track_caller]
    pub fn as_written(&self) -> Sel<K> {
        self.all().as_written()
    }
    /// Folds every record of `K` in pure Rust; finish with `.into_val(..)` or `.into_list(..)`.
    #[track_caller]
    pub fn fold<Acc>(&self, init: Acc, f: impl Fn(Acc, &crate::world::Record<K>) -> Acc) -> crate::world::Folded<Acc> {
        self.all().0.fold(init, f)
    }
    /// The record of `K` at `key`, if any, under the whole kind's lock (as [`Group::get`] reads one
    /// of its group): `let all = world.lock(K::all()); if let Some(r) = all.get(K::key(id)) { .. }`.
    #[track_caller]
    pub fn get(&self, key: impl IntoKey<K>) -> Option<Rec<K, Direct>> {
        here(Location::caller());
        by_key::<K>(key).run().map(Rec::new)
    }
}

impl<K: KindView, A> Whole<K, ExclusiveLock, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    /// Inserts a new record of `K` (refused if its key already exists).
    #[track_caller]
    pub fn insert(&self, new: impl IntoRecord<K>)
    where
        K: CommitsIn<A> + FreeTarget<K::Owner, K::Via>,
    {
        crate::world::write_v2(&V2_SITE, insert_record::<K>(new, false).0, Location::caller());
    }
    /// Inserts a new record of `K`, or does nothing if its unique key is taken.
    #[track_caller]
    pub fn insert_or_skip(&self, new: impl IntoRecord<K>)
    where
        K: CommitsIn<A> + FreeTarget<K::Owner, K::Via>,
    {
        crate::world::write_v2(&V2_SITE, insert_or_nothing_record::<K>(new).0, Location::caller());
    }
    /// Inserts a new record of `K`, or accepts an identical record already there.
    #[track_caller]
    pub fn insert_or_same(&self, new: impl IntoRecord<K>)
    where
        K: CommitsIn<A> + FreeTarget<K::Owner, K::Via>,
    {
        crate::world::write_v2(&V2_SITE, insert_record::<K>(new, true).0, Location::caller());
    }
}

/// The records of one owner (`#[owner]`) or one group (`#[group]`), held: read through any lock
/// mode, and inserted, updated, replaced, and deleted only through an exclusively held handle
/// (`M = ExclusiveLock`) whose kind commits in the deed's arena (`C: CommitsIn<A>`).
pub struct Group<C: KindView, M = ExclusiveLock, A = ()>
where
    C::Rec: Deref<Target = C::Fields>,
{
    pub(crate) field: &'static str,
    pub(crate) owner: Expr,
    /// Non-empty for a `#[group]` lock (`world.lock(K::group(v))`): keeps the lock on this field
    /// even when narrowed by `.filter(..)`. `None` for an `#[owner]` group (the owner is locked).
    pub(crate) lock_by: Option<&'static str>,
    _p: PhantomData<(*const (), fn() -> (C, M, A))>,
}

impl<C: KindView, M, A> Clone for Group<C, M, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    fn clone(&self) -> Self {
        Group {
            field: self.field,
            owner: self.owner.clone(),
            lock_by: self.lock_by,
            _p: PhantomData,
        }
    }
}

impl<C: Owned, M, A> Group<C, M, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    fn of(owner: Expr) -> Self {
        Group { field: C::FIELD, owner, lock_by: None, _p: PhantomData }
    }
}

impl<C: KindView, M: LockMode, A> Group<C, M, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    fn locked(field: &'static str, owner: Expr) -> Self {
        Group { field, owner, lock_by: Some(field), _p: PhantomData }
    }
    fn is_mine(&self, r: &C::Rec, loc: &'static Location<'static>) -> bool {
        crate::values::cmp_ask_at(r.rec_ref().field(self.field), CmpOp::Eq, self.owner.clone(), loc)
    }
    /// The group's records `pred` accepts, preserving owner/group provenance.
    #[track_caller]
    pub fn filter<P: DecideOp>(&self, pred: impl Fn(&C::Rec) -> P) -> OwnedSel<C, M> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc) && pred(r).op_decide_at(loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        OwnedSel(s.run(), PhantomData)
    }
    /// Every record of the group, preserving owner/group provenance.
    #[track_caller]
    pub fn all(&self) -> OwnedSel<C, M> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        OwnedSel(s.run(), PhantomData)
    }
    /// No record is in the group.
    #[track_caller]
    pub fn is_empty(&self) -> bool {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        !s.run().exists_at(loc)
    }
    /// The number of records in the group.
    #[track_caller]
    pub fn len(&self) -> Val<i64> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        Val::from_expr(s.run().count().0)
    }
    /// The sum of field `f` over the group's records.
    #[track_caller]
    pub fn sum<T: Stored<Owned = T> + 'static>(&self, f: Field<C, T>) -> Val<T> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(fld) = self.lock_by {
            s = s.locked_by(&[fld]);
        }
        Val::from_expr(s.run().sum(crate::values::Field::<C, Int>::new(f.name)).0)
    }
    /// Some record of the group satisfies `pred`.
    #[track_caller]
    pub fn any<P: DecideOp>(&self, pred: impl Fn(&C::Rec) -> P) -> bool {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc) && pred(r).op_decide_at(loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        s.run().exists_at(loc)
    }
    /// Every record of the group satisfies `pred`.
    #[track_caller]
    pub fn all_match<P: DecideOp>(&self, pred: impl Fn(&C::Rec) -> P) -> bool {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        !s.run().any_at(loc, |r| !pred(r).op_decide_at(loc))
    }
    /// The one record in the group, if any, pinned to its owner/group.
    #[track_caller]
    pub fn one(&self) -> Option<Rec<C, M::Pin>> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        s.run().one_at(loc).map(Rec::new)
    }
    /// The first record of the group in field `f`'s order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn first(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        self.first_by(f)
    }
    /// The first record of the group in field `f`'s ascending order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn first_by(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(fld) = self.lock_by {
            s = s.locked_by(&[fld]);
        }
        s.run().pick_at(loc, Some((f.name, false))).map(Rec::new)
    }
    /// The last record of the group in field `f`'s order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn last(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        self.last_by(f)
    }
    /// The last record of the group in field `f`'s ascending order, if any, pinned to its owner/group.
    #[track_caller]
    pub fn last_by(&self, f: Field<C, impl Sized>) -> Option<Rec<C, M::Pin>> {
        let loc = Location::caller();
        here(loc);
        let mut s = crate::world::select_at::<C>(loc, |r| self.is_mine(r, loc));
        if let Some(fld) = self.lock_by {
            s = s.locked_by(&[fld]);
        }
        s.run().pick_at(loc, Some((f.name, true))).map(Rec::new)
    }
    /// Visits each record in the group (`Rec<C, M::Pin>`). On an exclusively locked group this
    /// yields `Rec<C, Pinned>` so `world.delete(r)` and `world.update(r, ..)` compile directly on
    /// `#[owner]` kinds; on a shared group it yields `Rec<C, SharedPinned>` (read-only).
    #[track_caller]
    pub fn for_each(&self, mut f: impl FnMut(Rec<C, M::Pin>)) {
        let loc = Location::caller();
        self.all().0.each_at(loc, |r| f(Rec::from_rec(r)));
    }
    /// Views this group's records with this deed's own writes overlaid so far, for `.fold(..)`.
    #[track_caller]
    pub fn as_written(&self) -> OwnedSel<C, M> {
        self.all().as_written()
    }
    /// Folds this group's records in pure Rust; finish with `.into_val(..)` or `.into_list(..)`.
    #[track_caller]
    pub fn fold<Acc>(&self, init: Acc, f: impl Fn(Acc, &crate::world::Record<C>) -> Acc) -> crate::world::Folded<Acc> {
        self.all().0.fold(init, f)
    }
    /// The record at `key`, if it belongs to the group.
    #[track_caller]
    pub fn get(&self, key: impl IntoKey<C>) -> Option<Rec<C, M::Pin>> {
        let loc = Location::caller();
        here(loc);
        if self.lock_by.is_some() {
            let found = by_key::<C>(key).run()?;
            let owner = found.rec_ref().field(self.field);
            return (owner == self.owner || crate::values::cmp_ask_at(owner, CmpOp::Eq, self.owner.clone(), loc))
                .then(|| Rec::new(found));
        }
        let found = by_key::<C>(key).run();
        // "the record is the owner's" is a decision, named by this call's place
        let mine = crate::trace::precondition(&loc_text(loc), || found.as_ref().is_some_and(|r| self.is_mine(r, loc)));
        found.filter(|_| mine).map(Rec::new)
    }
}

impl<C: KindView, A> Group<C, ExclusiveLock, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    #[track_caller]
    fn insert_checked_arena(&self, new: impl IntoRecord<C>) {
        let mut values = new.into_values();
        match values.iter_mut().find(|(f, _)| f == self.field) {
            Some((_, e)) => {
                if self.lock_by.is_some() && crate::trace::mode() == crate::trace::Mode::Trace && *e != self.owner {
                    panic!("{}: a new {} whose group ({}) is not the locked group", loc_text(Location::caller()), C::INFO.name, self.field);
                }
                *e = self.owner.clone();
            }
            None => values.push((self.field.to_string(), self.owner.clone())),
        }
        crate::world::write_v2(&V2_SITE, insert_record::<C>(Raw(values), false).0, Location::caller());
    }
    /// A new record of the group: its `#[owner]` / `#[group]` field is the group's value.
    #[track_caller]
    pub fn insert(&self, new: impl IntoRecord<C>)
    where
        C: CommitsIn<A>,
    {
        self.insert_checked_arena(new);
    }
}

struct Raw(Vec<(String, Expr)>);
impl<K: Kind> IntoRecord<K> for Raw {
    fn into_values(self) -> Vec<(String, Expr)> {
        self.0
    }
}

// ---------------------------------------------------------------- update closures

thread_local! {
    static SETS: std::cell::RefCell<Vec<(String, Expr)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A field of an `update` closure's record: `r.balance += paid` (applied at the commit),
/// `r.open.set(v)` (this value).
pub struct Assign<K, T> {
    name: &'static str,
    _p: PhantomData<(*const (), fn() -> (K, T))>,
}

impl<K, T: Stored<Owned = T> + 'static> Assign<K, T> {
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        Assign { name, _p: PhantomData }
    }
    /// Writes `v`.
    pub fn set(&mut self, v: impl IntoVal<T>) {
        let e = v.into_val().to_expr();
        SETS.with(|s| s.borrow_mut().push((self.name.to_string(), e)));
    }
    fn rel(&mut self, op: BinOp, v: Val<T>) {
        let e = bin_expr(op, Expr::Old, v.to_expr()).canon_old();
        SETS.with(|s| s.borrow_mut().push((self.name.to_string(), e)));
    }
}

impl<K, T: Stored<Owned = T> + 'static> Assign<K, Option<T>> {
    /// Clears this optional field (`None` / `NULL`) without requiring a turbofish.
    pub fn clear(&mut self) {
        let e = Val::<Option<T>>::none().to_expr();
        SETS.with(|s| s.borrow_mut().push((self.name.to_string(), e)));
    }
}

impl<K, T: Stored<Owned = T> + 'static> crate::ops::MithaqSetter for Assign<K, Option<T>> {}

impl<K, T: Arithmetic + Stored<Owned = T> + 'static, V: IntoVal<T>> AddAssign<V> for Assign<K, T> {
    fn add_assign(&mut self, v: V) {
        self.rel(BinOp::Add, v.into_val());
    }
}

impl<K, T: Arithmetic + Stored<Owned = T> + 'static, V: IntoVal<T>> SubAssign<V> for Assign<K, T> {
    fn sub_assign(&mut self, v: V) {
        self.rel(BinOp::Sub, v.into_val());
    }
}

fn sets_of<K: KindView>(f: impl FnOnce(&mut K::Upd)) -> Vec<(String, Expr)>
where
    K::Rec: Deref<Target = K::Fields>,
{
    SETS.with(|s| s.borrow_mut().clear());
    let mut u = K::upd();
    f(&mut u);
    SETS.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

fn set_spec<K: Kind>(key: Vec<(String, Expr)>, sets: Vec<(String, Expr)>) -> Spec {
    crate::world::register(K::INFO);
    Spec { ws: vec![Write::Set { kind: K::INFO.name.into(), key, sets, if_absent: None }] }
}

fn delete_spec<K: Kind>(key: Vec<(String, Expr)>) -> Spec {
    crate::schema::delete_parts::<K>(key, false).0
}

// ---------------------------------------------------------------- write targets

/// What `world.update` and `world.delete` write: a key or a record (one write by its key), or a
/// query, selection or group (every record it holds).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not something `world.update` / `world.delete` writes",
    label = "expected `K::key(..)`, `K::by_<unique>(..)`, a query, a `Rec`, a `Sel` or a `Group`"
)]
pub trait Target<K: KindView>
where
    K::Rec: Deref<Target = K::Fields>,
{
    #[doc(hidden)]
    fn targets(self, loc: &'static Location<'static>) -> Targets<K>;
}

#[doc(hidden)]
pub enum Targets<K: KindView>
where
    K::Rec: Deref<Target = K::Fields>,
{
    Key(Vec<(String, Expr)>),
    Keys(Vec<Vec<(String, Expr)>>),
    Records(Sel1<K>),
    None,
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        match self.q {
            Q::Key(k) => Targets::Key(k),
            q => match (Query::<K, One> { q, _c: PhantomData }).fetch(loc) {
                Some(r) => Targets::Key(r.key()),
                None => Targets::None,
            },
        }
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for Query<K, Many>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        match self.q {
            Q::Sel { sel, order, limit: Some(Expr::Lit(crate::model::Value::Int(n))), .. } if !order.is_empty() => {
                Targets::Keys(top_n::<K>(sel, order, n, loc))
            }
            q => Targets::Records((Query::<K, Many> { q, _c: PhantomData }).fetch(loc).0),
        }
    }
}

/// (B4) The first `n` records in `order`, each written by its own key: pick `i` is the last, in
/// the order turned, of the first `i + 1` (the `i`-th), so each write is at a record the
/// selection found, carried as a key (`orderStatistic(r, nth(0))`) under the group's lock, which
/// the checker credits where a write over a `limit` is refused. Fewer than `n` records: the
/// writes of those there are.
// Limitation: assumes distinct order-field values within the selection (ties may pick one
// record twice); a `nth(i)` source in the model will be needed for tie-broken ordering.
fn top_n<K: KindView>(sel: Select<K>, order: Vec<(&'static str, bool)>, n: i64, loc: &'static Location<'static>) -> Vec<Vec<(String, Expr)>>
where
    K::Rec: Deref<Target = K::Fields>,
{
    let [(f, desc)] = order[..] else { panic!("{}: a top-N write takes one `order_by` field", loc_text(loc)) };
    here(loc);
    let s = sel.run().order_by_name(f, desc);
    // how many there are, of the first `n`: asked once per pick (`count >= i + 1`)
    let count = Val::<i64>::from_expr(s.limit(Int::lit(n)).count().0);
    let mut keys = Vec::new();
    for i in 0..n {
        if !count.greater(i).decide_at(loc) {
            break;
        }
        let first = s.limit(Int::lit(i + 1));
        let pick = if desc { first.pick_at(loc, Some((f, false))) } else { first.pick_at(loc, Some((f, true))) };
        let Some(r) = pick else { break };
        keys.push(key_of_rec(K::INFO, r.rec_ref()));
    }
    keys
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for Select<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.run())
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>, A> Target<K> for Rec<K, Direct, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Key(self.key())
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>, A> Target<K> for &Rec<K, Direct, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Key(self.key())
    }
}

impl<K: KindView, A> Target<K> for Rec<K, Pinned, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Key(self.key())
    }
}

impl<K: KindView, A> Target<K> for &Rec<K, Pinned, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Key(self.key())
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.0)
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for &Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.0.clone())
    }
}

impl<K: KindView> Target<K> for OwnedSel<K, ExclusiveLock>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.0)
    }
}

impl<K: KindView> Target<K> for &OwnedSel<K, ExclusiveLock>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, _: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.0.clone())
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for Query<K, All>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.fetch(loc).0)
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>> Target<K> for Query<K, Grouped>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        Targets::Records(self.fetch(loc).0)
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>, A> Target<K> for Whole<K, ExclusiveLock, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        here(loc);
        Targets::Records(crate::world::select_at::<K>(loc, |_| true).run())
    }
}

impl<K: KindView + FreeTarget<K::Owner, K::Via>, A> Target<K> for &Whole<K, ExclusiveLock, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        (*self).targets(loc)
    }
}

impl<K: KindView, A> Target<K> for Group<K, ExclusiveLock, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        (&self).targets(loc)
    }
}

impl<K: KindView, A> Target<K> for &Group<K, ExclusiveLock, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    fn targets(self, loc: &'static Location<'static>) -> Targets<K> {
        here(loc);
        let mut s = crate::world::select_at::<K>(loc, |r| self.is_mine(r, loc));
        if let Some(f) = self.lock_by {
            s = s.locked_by(&[f]);
        }
        Targets::Records(s.run())
    }
}

// ---------------------------------------------------------------- the verbs

impl<D: Deed> World<D> {
    /// Reads a query: `Option<Rec<K>>` for a key, a unique lookup or `.first()`; a [`Sel<K>`]
    /// otherwise. A decision on it is protected (a lock or a commit-time check is derived).
    #[track_caller]
    pub fn get<Q: Get>(&self, q: Q) -> Q::Out {
        q.fetch(Location::caller())
    }

    /// Reads a key's record, a group, or a whole kind and holds it shared to the commit.
    #[track_caller]
    #[must_use = "a lock is held to the commit; use what it read or write `world.hold(..)`"]
    pub fn lock_shared<L: LockShared<D::In>>(&self, q: L) -> L::Held {
        let loc = Location::caller();
        q.take_shared(loc_text(loc), loc)
    }

    /// Holds a key exclusively to the commit without reading its record; its owned records are
    /// `held.owned::<C>()`.
    #[track_caller]
    pub fn hold<K: KindView>(&self, q: Query<K, One>) -> Held<K, D::In>
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        let loc = Location::caller();
        let Q::Key(k) = q.q else { panic!("{}: `world.hold` takes a key: `K::key(..)`", loc_text(loc)) };
        Lockable::<()>::take(by_key_parts::<K>(k.clone()).exclusive(), loc_text(loc), loc);
        Held(k, PhantomData)
    }

    /// Inserts a new record (refused if its key exists).
    #[track_caller]
    pub fn insert<K: Kind + CommitsIn<D::In> + KindView + FreeTarget<K::Owner, K::Via>>(&self, new: impl IntoRecord<K>)
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        write::<D, K>(self, insert_record::<K>(new, false).0);
    }

    /// Inserts a new record, or nothing where its unique key is taken.
    #[track_caller]
    pub fn insert_or_skip<K: Kind + CommitsIn<D::In> + KindView + FreeTarget<K::Owner, K::Via>>(&self, new: impl IntoRecord<K>)
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        write::<D, K>(self, insert_or_nothing_record::<K>(new).0);
    }

    /// Inserts a new record, or accepts the same record already there.
    #[track_caller]
    pub fn insert_or_same<K: Kind + CommitsIn<D::In> + KindView + FreeTarget<K::Owner, K::Via>>(&self, new: impl IntoRecord<K>)
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        write::<D, K>(self, insert_record::<K>(new, true).0);
    }

    /// Writes every field of the record at its key, inserting it where absent.
    #[track_caller]
    pub fn put<K: Kind + CommitsIn<D::In> + KindView + FreeTarget<K::Owner, K::Via>>(&self, new: impl IntoRecord<K>)
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        write::<D, K>(self, put_record::<K>(new).into());
    }

    /// Updates the target's records: `world.update(wallet, |w| w.balance -= paid)`. `+=` / `-=`
    /// are applied at the commit; `.set(v)` writes `v`.
    #[track_caller]
    pub fn update<K: Kind + CommitsIn<D::In> + KindView>(&self, target: impl Target<K>, f: impl Fn(&mut K::Upd))
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        let loc = Location::caller();
        here(loc);
        match target.targets(loc) {
            Targets::Key(key) => write_at::<D, K>(self, set_spec::<K>(key, sets_of::<K>(&f)), loc),
            Targets::Keys(keys) => keys.into_iter().for_each(|key| write_at::<D, K>(self, set_spec::<K>(key, sets_of::<K>(&f)), loc)),
            Targets::Records(sel) => sel.each_at(loc, |r| write_at::<D, K>(self, set_spec::<K>(key_of_rec(K::INFO, r.rec_ref()), sets_of::<K>(&f)), loc)),
            Targets::None => {}
        }
    }

    /// Deletes the target's records: one by its key, or every record a query or selection holds.
    #[track_caller]
    pub fn delete<K: Kind + CommitsIn<D::In> + KindView>(&self, target: impl Target<K>)
    where
        K::Rec: Deref<Target = K::Fields>,
    {
        let loc = Location::caller();
        here(loc);
        match target.targets(loc) {
            Targets::Key(key) => write_at::<D, K>(self, delete_spec::<K>(key), loc),
            Targets::Keys(keys) => keys.into_iter().for_each(|key| write_at::<D, K>(self, delete_spec::<K>(key), loc)),
            Targets::Records(sel) => write_at::<D, K>(self, crate::world::delete_all(&sel), loc),
            Targets::None => {}
        }
    }

    /// A new record of an owner or group, through its [`Group`]: `notes.insert(Note::new()..)` is
    /// the same; this spelling reads as the other verbs.
    #[track_caller]
    pub fn insert_into<C: KindView + CommitsIn<D::In>, A>(&self, group: &Group<C, ExclusiveLock, A>, new: impl IntoRecord<C>)
    where
        C::Rec: Deref<Target = C::Fields>,
    {
        group.insert_checked_arena(new);
    }

    /// Queues a fire-and-forget post-commit message (e.g., PostgreSQL `NOTIFY` rung after
    /// `COMMIT` in its own `synchronous_commit = off` transaction, holding no `NotifyQueueLock`
    /// during the business commit). Only delivered if the deed commits.
    #[track_caller]
    pub fn notify<M: crate::schema::MessageKind + CommitsIn<D::In>>(&self, msg: impl IntoRecord<M>) {
        let loc = Location::caller();
        crate::world::register(M::INFO);
        let ws = vec![crate::model::Write::Message {
            kind: M::INFO.name.into(),
            fields: msg.into_values(),
        }];
        crate::world::write_v2(&V2_SITE, Spec { ws }, loc);
    }
}
