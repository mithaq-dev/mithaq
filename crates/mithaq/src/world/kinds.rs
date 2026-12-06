use super::*;
// ---------------------------------------------------------------- arenas and kinds

/// An arena: the part of the world one keeper keeps. Which keeper is deployment's choice.
pub trait Arena: 'static {
    /// The arena's declared name.
    const NAME: &'static str;
    /// An outside store's declaration (`#[store(keeper = gateway, once_per_key)]`): its keeper and
    /// what it promises. `None`: the database, whose offer its adapter gives.
    const OUTSIDE: Option<crate::Outside> = None;
}

/// A kind's description.
#[allow(missing_docs)]
#[derive(Debug)]
pub struct KindInfo {
    pub name: &'static str,
    pub arena: &'static str,
    pub key: &'static [&'static str],
    pub fields: &'static [(&'static str, Ty)],
    pub refs: &'static [(&'static str, &'static str)],
    /// Records of this kind are owed records (the work an effect still owes).
    pub outbox: bool,
    /// Not records: messages to an outside reader, sent after the commit (`#[message]`).
    pub message: bool,
    /// The fields declared `Option`: the others never hold nothing.
    pub optional: &'static [&'static str],
    /// Its arena's declaration where that arena is an outside store ([`Arena::OUTSIDE`]).
    pub outside: Option<crate::Outside>,
}

#[allow(missing_docs)]
impl KindInfo {
    pub fn ty(&self, field: &str) -> Ty {
        self.fields.iter().find(|c| c.0 == field).map(|c| c.1).unwrap_or(Ty::Raw)
    }
}

/// A stored record kind declared with `#[kind]`.
pub trait Kind: Sized + 'static {
    /// The arena whose keeper stores this kind.
    type Arena: Arena;
    /// What guards its writes: `Free`, or `Through<T>` (a staged kind,).
    type Guard: Guard;
    /// The read-only record handle type (`<Kind>Rec`).
    type Rec: FromRef;
    /// Static metadata describing this kind's fields, keys, and references.
    const INFO: &'static KindInfo;
    /// Where its record ids come from, `#[kind(.., ids = ..)]`; `None` where undeclared.
    const IDS: Option<Ids> = None;
    /// The record's fields, as written by an insert.
    fn values(&self) -> Vec<(String, Expr)>;
    /// Every value a few-valued field can hold, as stored (`FieldValue::domain`).
    fn domain(_field: &str) -> Vec<Value> {
        vec![]
    }
}

/// Read, query, and write constructors shared by every [`Kind`].
pub trait KindOps: Kind {
    /// Read or lock the record of this kind with key `k`.
    fn by_key(k: impl IntoKey<Self>) -> ByKey<Self> {
        by_key(k)
    }
    /// A lock over the whole kind.
    fn whole() -> ByKey<Self> {
        whole::<Self>()
    }
    /// Select the records of this kind matching `pred`.
    #[track_caller]
    fn select(pred: impl Fn(&Self::Rec) -> bool) -> Select<Self> {
        select::<Self>(pred)
    }
    /// Insert a new record `rec` (refused if its key already exists).
    fn insert(rec: Self) -> SpecOf<Self> {
        SpecOf::new(insert(rec, false))
    }
    /// Insert `rec`, or accept an already-present record with the same fields.
    fn insert_or_same(rec: Self) -> SpecOf<Self> {
        SpecOf::new(insert(rec, true))
    }
    /// Insert `rec`, or do nothing if its key already exists.
    fn insert_or_nothing(rec: Self) -> SpecOf<Self> {
        SpecOf::new(insert_or_nothing(rec))
    }
    /// Update `rec`'s fields at its key, or insert `rec` if absent.
    fn set_or_insert(rec: Self) -> SetSpec<Self> {
        set_or_insert(rec)
    }
    /// Delete the record at key `k` (refused if absent).
    fn delete(k: impl IntoKey<Self>) -> SpecOf<Self> {
        SpecOf::new(delete(k, false))
    }
    /// Delete the record at key `k` if present.
    fn delete_if_present(k: impl IntoKey<Self>) -> SpecOf<Self> {
        SpecOf::new(delete(k, true))
    }
    /// Delete every record in selection `sel`.
    fn delete_all(sel: &Sel<Self>) -> SpecOf<Self> {
        SpecOf::new(delete_all(sel))
    }
    /// The record `k` names, to set fields of (refused if it is absent).
    fn at(k: impl IntoKey<Self>) -> SetSpec<Self> {
        set_on::<Self>(k)
    }
    /// This record at its key, whatever was there: every field set, or the record inserted.
    fn put(rec: Self) -> SetSpec<Self> {
        put(rec)
    }
    /// Delete the records the predicate selects; it reads nothing.
    #[track_caller]
    fn delete_where(pred: impl Fn(&Self::Rec) -> bool) -> SpecOf<Self> {
        SpecOf::new(delete_where::<Self>(pred))
    }
    /// For each item of a request list, delete the records of its selection.
    fn delete_each<T: Item>(list: &List<T>, each: impl Fn(&T) -> Sel<Self>) -> SpecOf<Self> {
        SpecOf::new(delete_each::<Self, T>(list, each))
    }
    /// For each item of a request list, the upsert `f` builds.
    fn set_or_insert_all<T: Item>(list: &List<T>, f: impl Fn(&T) -> SetSpec<Self>) -> SpecOf<Self> {
        SpecOf::new(set_or_insert_all::<Self, T>(list, f))
    }
    /// Insert one record per element of `src`.
    #[track_caller]
    fn insert_all<S: Source>(src: &S, f: impl Fn(&S::Elem) -> Self) -> SpecOf<Self> {
        SpecOf::new(insert_all(src, f))
    }
    /// Replace every record in `sel` with records built from `src`.
    #[track_caller]
    fn replace_all<S: Source>(sel: &Sel<Self>, src: &S, f: impl Fn(&S::Elem) -> Self) -> SpecOf<Self> {
        SpecOf::new(replace_all(sel, src, f))
    }
}

impl<K: Kind> KindOps for K {}

#[allow(missing_docs)]
pub fn register(info: &'static KindInfo) {
    crate::registry::active_registry().register_kind(info);
}

#[allow(missing_docs)]
pub fn kind_info(name: &str) -> Option<&'static KindInfo> {
    crate::registry::active_registry().kind_info(name)
}

/// Where a kind's record ids come from, declared on the kind (`#[kind(.., ids =..)]`):
/// `CallerSupplied` the caller mints a fresh one per insert and never reuses it, even a deleted
/// record's; `Generated` the runtime mints it; `Derived` a natural, composite, computed or external
/// key, which may come back; `Counter` embeds a field of a record the deed read and raised by a
/// positive constant in the same message (`#[kind(ids = counter(District, d_next_o_id))]`: TPC-C's
/// new-order number).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[allow(missing_docs)]
pub enum Ids {
    CallerSupplied,
    Generated,
    Derived,
    Counter { kind: &'static str, field: &'static str },
}

/// Records `K`'s declared id source by name (`kinds!` does it for every kind it lists).
pub fn declare_ids<K: Kind>() {
    if let Some(i) = K::IDS {
        crate::registry::active_registry().declare_ids(K::INFO.name, i);
    }
}

/// The id source kind `name` declares, if it declares one.
pub fn declared_ids(name: &str) -> Option<Ids> {
    crate::registry::active_registry().declared_ids(name)
}

/// Every declared id source registered so far, by kind name.
pub fn declared_id_sources() -> Vec<(&'static str, Ids)> {
    crate::registry::active_registry().declared_id_sources()
}

/// Records a schema-level reference policy (`enforced` or `may_be_gone`) in the active registry.
pub fn declare_ref_policy(policy: RefPolicy) {
    crate::registry::active_registry().declare_ref_policy(policy);
}

/// Every schema-level reference policy registered in the active registry.
pub fn declared_ref_policies() -> Vec<RefPolicy> {
    crate::registry::active_registry().declared_ref_policies()
}

/// A record a read found: where it comes from, and its values at request time.
#[allow(missing_docs)]
#[derive(Clone)]
pub struct RecRef {
    pub src: Src,
    pub vals: Option<RecVals>,
    /// A keyed read as written: the fields this request's earlier sets of the
    /// record gave, each a function of the record as read and of those writes.
    pub over: Option<Rc<Vec<(String, Expr)>>>,
}

#[allow(missing_docs)]
impl RecRef {
    pub fn field(&self, f: &str) -> Expr {
        if let Some((_, e)) = self.over.as_ref().and_then(|o| o.iter().find(|(n, _)| n == f)) {
            return e.clone();
        }
        // a concrete run's record: its value, no provenance
        if let (Some(v), true) = (&self.vals, cc::concrete() || matches!(self.src, Src::Elem { depth: u32::MAX, .. })) {
            return Expr::Lit(v.get(f).cloned().unwrap_or(Value::Null));
        }
        let val = self.vals.as_ref().map(|v| v.get(f).cloned().unwrap_or(Value::Null));
        Expr::Field { src: self.src.clone(), field: f.into(), val }
    }
    pub fn read<C: FieldValue>(&self, f: &str) -> C {
        C::read(self.field(f))
    }
}

#[allow(missing_docs)]
pub trait FromRef {
    fn from_ref(r: RecRef) -> Self;
    fn rec_ref(&self) -> &RecRef;
}

/// What names one record of `K`: its key, `K::key(..)`, or a record already read.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a key of `{K}`",
    label = "expected a value of `{K}`'s `#[key]` type, `K::key(..)`, or a `{K}` record",
    note = "pass the key value (`req.id`), `K::key(..)`, or a `Rec<{K}>`"
)]
pub trait IntoKey<K> {
    /// Returns the `(field_name, expr)` pairs forming this key.
    fn key(self) -> Vec<(String, Expr)>;
}
/// A present key reads as the key it is.
impl<K, X> IntoKey<K> for Key<X, Present>
where
    Key<X>: IntoKey<K>,
{
    fn key(self) -> Vec<(String, Expr)> { self.unknown().key() }
}
impl<K, X> IntoKey<K> for &Key<X, Present>
where
    Key<X>: IntoKey<K>,
{
    fn key(self) -> Vec<(String, Expr)> { self.unknown().key() }
}
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not kept present by a declared reference",
    label = "`follow` asks nothing, so its key must come from a `#[reference]` field",
    note = "read it with `world.read(K::by_key(..))`, which asks whether it is there"
)]
pub trait Followable<K> {
    fn present(self) -> Key<K, Present>;
}
impl<K> Followable<K> for Key<K, Present> {
    fn present(self) -> Key<K, Present> { self }
}

pub(super) struct Referenced<K>(pub(super) Key<K, Present>);
impl<K: Kind> IntoKey<K> for Referenced<K> {
    fn key(self) -> Vec<(String, Expr)> { self.0.parts(K::INFO.key) }
}

#[allow(missing_docs)]
pub fn key_of_rec(info: &KindInfo, r: &RecRef) -> Vec<(String, Expr)> {
    match (&r.src, &r.vals) {
        (Src::Rec { key, .. }, _) => key.clone(),
        (_, Some(v)) => info.key.iter().map(|c| (c.to_string(), Expr::Lit(v.get(*c).cloned().unwrap_or(Value::Null)))).collect(),
        (src, None) => info.key.iter().map(|c| (c.to_string(), Expr::Field { src: src.clone(), field: c.to_string(), val: None })).collect(),
    }
}

pub(super) fn known_key(key: &[(String, Expr)]) -> Option<Vec<(String, Value)>> {
    key.iter().map(|(c, e)| e.val().map(|v| (c.clone(), v))).collect()
}

pub(super) fn rec_key(info: &KindInfo, vals: &RecVals) -> Vec<(String, Expr)> {
    info.key.iter().map(|c| (c.to_string(), Expr::Lit(vals.get(*c).cloned().unwrap_or(Value::Null)))).collect()
}

