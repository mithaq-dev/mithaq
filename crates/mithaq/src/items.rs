//! 0.2's sources of records to write from ([`Items`]: a request [`List`], a [`Sel`], a [`Group`])
//! and the verbs that write one record per item: `world.insert_each`, `world.put_each`,
//! `group.replace_with`.
//!
//! While tracing, a source is its one stand-in item, as 0.1's `insert_all` / `set_or_insert_all` /
//! `replace_all` trace it; at request time, each item.

use std::ops::Deref;
use std::panic::Location;

use crate::concrete::concrete;
use crate::model::{Expr, Over, Write};
use crate::trace::{loc_text, mode, site_text, Mode};
use crate::world::{closure_values, CommitsIn, Deed, Source, Spec, World};

use crate::handles::{
    Direct, ExclusiveLock, FreeTarget, Group, KindView, LockMode, One, OwnedSel, Query, Rec, Sel,
    Whole, V2_SITE,
};
use crate::schema::{put_record, IntoRecord};
use crate::sym::{Item, List};

/// What `insert_each`, `put_each` and `replace_with` write from: a request list, a selection, a
/// group. Each item is given to the closure: a list's item, a record of a selection or group.
pub trait Items {
    /// One item.
    type Elem;
    #[doc(hidden)]
    fn over(&self) -> Over;
    #[doc(hidden)]
    fn elems(self) -> Vec<Self::Elem>;
    #[doc(hidden)]
    fn note(&self, at: &str);
    #[doc(hidden)]
    fn visit_each(self, f: impl FnMut(&Self::Elem));
}

impl<I: Item> Items for List<I> {
    type Elem = I::Sym;
    fn over(&self) -> Over {
        Over::List(self.list_expr())
    }
    fn elems(self) -> Vec<I::Sym> {
        self.into_iter().collect()
    }
    fn note(&self, _: &str) {}
    fn visit_each(self, mut f: impl FnMut(&I::Sym)) {
        for e in self {
            f(&e);
        }
    }
}

impl<I: Item> Items for &List<I>
where
    I::Sym: Clone,
{
    type Elem = I::Sym;
    fn over(&self) -> Over {
        Over::List(self.list_expr())
    }
    fn elems(self) -> Vec<I::Sym> {
        self.iter().collect()
    }
    fn note(&self, _: &str) {}
    fn visit_each(self, mut f: impl FnMut(&I::Sym)) {
        for e in self.iter() {
            f(&e);
        }
    }
}

impl<K: KindView> Items for Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Elem = Rec<K, Direct>;
    fn over(&self) -> Over {
        Source::over(&self.0)
    }
    fn elems(self) -> Vec<Rec<K, Direct>> {
        self.0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<K, Direct>)) {
        self.0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<K: KindView> Items for &Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Elem = Rec<K, Direct>;
    fn over(&self) -> Over {
        Source::over(&self.0)
    }
    fn elems(self) -> Vec<Rec<K, Direct>> {
        self.0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<K, Direct>)) {
        self.0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<C: KindView, M: LockMode> Items for OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
{
    type Elem = Rec<C, M::Pin>;
    fn over(&self) -> Over {
        Source::over(&self.0)
    }
    fn elems(self) -> Vec<Rec<C, M::Pin>> {
        self.0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<C, M::Pin>)) {
        self.0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<C: KindView, M: LockMode> Items for &OwnedSel<C, M>
where
    C::Rec: Deref<Target = C::Fields>,
{
    type Elem = Rec<C, M::Pin>;
    fn over(&self) -> Over {
        Source::over(&self.0)
    }
    fn elems(self) -> Vec<Rec<C, M::Pin>> {
        self.0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<C, M::Pin>)) {
        self.0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<C: KindView, M: LockMode, A> Items for Group<C, M, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    type Elem = Rec<C, M::Pin>;
    fn over(&self) -> Over {
        Source::over(&self.all().0)
    }
    fn elems(self) -> Vec<Rec<C, M::Pin>> {
        self.all().0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.all().0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<C, M::Pin>)) {
        self.all().0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<C: KindView, M: LockMode, A> Items for &Group<C, M, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    type Elem = Rec<C, M::Pin>;
    fn over(&self) -> Over {
        Source::over(&self.all().0)
    }
    fn elems(self) -> Vec<Rec<C, M::Pin>> {
        self.all().0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.all().0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<C, M::Pin>)) {
        self.all().0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<K: KindView, M, A> Items for Whole<K, M, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Elem = Rec<K, Direct>;
    fn over(&self) -> Over {
        Source::over(&self.all().0)
    }
    fn elems(self) -> Vec<Rec<K, Direct>> {
        self.all().0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.all().0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<K, Direct>)) {
        self.all().0.each(|r| f(&Rec::from_rec(r)))
    }
}

impl<K: KindView, M, A> Items for &Whole<K, M, A>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Elem = Rec<K, Direct>;
    fn over(&self) -> Over {
        Source::over(&self.all().0)
    }
    fn elems(self) -> Vec<Rec<K, Direct>> {
        self.all().0.records().iter().map(Rec::from_rec).collect()
    }
    fn note(&self, at: &str) {
        Source::note(&self.all().0, at)
    }
    fn visit_each(self, mut f: impl FnMut(&Rec<K, Direct>)) {
        self.all().0.each(|r| f(&Rec::from_rec(r)))
    }
}

/// The values the closure gives per item: once, on the stand-in, with what it ranges over
/// (tracing); else per item.
enum Each {
    All(Over, Vec<(String, Expr)>),
    Per(Vec<Vec<(String, Expr)>>),
}

fn each<S: Items>(src: S, loc: &'static Location<'static>, f: impl Fn(&S::Elem) -> Vec<(String, Expr)>) -> Each {
    if !concrete() {
        src.note(&loc_text(loc));
    }
    match mode() {
        Mode::Trace => {
            let over = src.over();
            let e = src.elems().into_iter().next().expect("a stand-in item");
            let fields = closure_values(&over, &site_text(loc), || f(&e));
            Each::All(over, fields)
        }
        Mode::Real | Mode::Concrete => Each::Per(src.elems().iter().map(f).collect()),
    }
}

fn insert<K: KindView>(fields: Vec<(String, Expr)>) -> Write
where
    K::Rec: Deref<Target = K::Fields>,
{
    Write::Insert { kind: K::INFO.name.into(), fields, same: false, on: vec![] }
}

impl<D: Deed> World<D> {
    /// One new record per item of `src` (a request list, a selection, a group):
    /// `world.insert_each(req.items, |x| Listing::new().id(x.id)..)`.
    #[track_caller]
    pub fn insert_each<K, S, R>(&self, src: S, f: impl Fn(&S::Elem) -> R)
    where
        K: KindView + CommitsIn<D::In> + FreeTarget<K::Owner, K::Via>,
        K::Rec: Deref<Target = K::Fields>,
        S: Items,
        R: IntoRecord<K>,
    {
        let loc = Location::caller();
        crate::world::register(K::INFO);
        // a request list: one insert per item, written once for the stand-in (`each` over the
        // list, each item's key locked `perItem`), as a loop of `world.insert` exports
        if matches!(src.over(), Over::List(_)) {
            return src.visit_each(|e| crate::world::write_v2(&V2_SITE, crate::schema::insert_record::<K>(f(e), false).0, loc));
        }
        let ws = match each(src, loc, |e| f(e).into_values()) {
            Each::All(over, fields) => vec![Write::InsertAll { kind: K::INFO.name.into(), over, fields }],
            Each::Per(rows) => rows.into_iter().map(insert::<K>).collect(),
        };
        crate::world::write_v2(&V2_SITE, Spec { ws }, loc);
    }

    /// One new record per item of `src`, each built from the item and the record of `J` the item
    /// names by key (a join): `world.insert_each_joined(items.all(), |it| Question::key(it.question_id),
    /// |it, q| RunItem::new().id(it.id).answer_ver(q.answer_ver))`. The joined record must be there
    /// (a `#[reference(to = J)]` field keeps it): absent at request time, a fault. Exported as the
    /// each's join (`each(source(r), [join((scan J), {.-1 = s0.f})], ..)`), held per row.
    #[track_caller]
    pub fn insert_each_joined<K, J, S, R>(&self, src: S, by: impl Fn(&S::Elem) -> Query<J, One>, f: impl Fn(&S::Elem, &Rec<J>) -> R)
    where
        K: KindView + CommitsIn<D::In> + FreeTarget<K::Owner, K::Via>,
        K::Rec: Deref<Target = K::Fields>,
        J: KindView,
        J::Rec: Deref<Target = J::Fields>,
        S: Items,
        R: IntoRecord<K>,
    {
        let loc = Location::caller();
        self.insert_each(src, |e| f(e, &by(e).joined(loc)))
    }

    /// Per item of `src`, the record at its key, whatever was there (`world.put` per item).
    #[track_caller]
    pub fn put_each<K, S, R>(&self, src: S, f: impl Fn(&S::Elem) -> R)
    where
        K: KindView + CommitsIn<D::In> + FreeTarget<K::Owner, K::Via>,
        K::Rec: Deref<Target = K::Fields>,
        S: Items,
        R: IntoRecord<K>,
    {
        let loc = Location::caller();
        src.visit_each(|e| crate::world::write_v2(&V2_SITE, put_record::<K>(f(e)).into(), loc));
    }
}

impl<C: KindView, A> Group<C, ExclusiveLock, A>
where
    C::Rec: Deref<Target = C::Fields>,
{
    /// The group's records, replaced by one new record per item of `src`, as one write: each has
    /// its `#[owner]` / `#[group]` field set to the group's value.
    #[track_caller]
    pub fn replace_with<S: Items, R: IntoRecord<C>>(&self, src: S, f: impl Fn(&S::Elem) -> R)
    where
        C: CommitsIn<A>,
    {
        let loc = Location::caller();
        let Over::Sel(sel) = Source::over(&self.all().0) else { unreachable!("a group is a selection") };
        let owned = |mut values: Vec<(String, Expr)>| {
            match values.iter_mut().find(|(n, _)| n == self.field) {
                Some((_, e)) => *e = self.owner.clone(),
                None => values.push((self.field.to_string(), self.owner.clone())),
            }
            values
        };
        let ws = match each(src, loc, |e| owned(f(e).into_values())) {
            Each::All(over, fields) => vec![Write::ReplaceAll { sel, kind: C::INFO.name.into(), over, fields }],
            Each::Per(rows) => std::iter::once(Write::DeleteWhere { sel }).chain(rows.into_iter().map(insert::<C>)).collect(),
        };
        crate::world::write_v2(&V2_SITE, Spec { ws }, loc);
    }
}
