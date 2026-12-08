//! Mithaq 0.2 schema metadata, typestate record builders, typed field tokens, and application
//! specification traits (`#[mithaq::store]`, `#[mithaq::kind]`, `mithaq::app!`).

use std::marker::PhantomData;

use crate::model::{Expr, Value, Write};
use crate::outbox::SpecOf;
use crate::trace::{mode, Mode};
use crate::world::{
    register, Commits, CommitsIn, Constraint, IntoKey, Kind, NeedsNoLock, RefPolicy, Spec,
    StoredBy, UNIQUE_KEY,
};

use crate::stored::Stored;
use crate::val::{IntoVal, Val};

// ---------------------------------------------------------------------------
// Store and schema descriptors
// ---------------------------------------------------------------------------

/// The backing store keeper declared on `#[mithaq::store(keeper = ..)]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeeperKind {
    /// PostgreSQL keeper (`mithaq-pg`).
    Postgres,
    /// In-memory keeper (`mithaq-runtime::Memory`).
    Memory,
    /// Any other keeper, by the name given to `#[store(keeper = ..)]` (`sqlite`, `my_kv`): its
    /// adapter declares what it offers.
    Custom(&'static str),
}

impl KeeperKind {
    /// The keeper's name as written in `#[store(keeper = ..)]`.
    pub const fn name(self) -> &'static str {
        match self {
            KeeperKind::Postgres => "postgres",
            KeeperKind::Memory => "memory",
            KeeperKind::Custom(n) => n,
        }
    }
}

/// What an outside store promises, declared on it: `#[store(keeper = gateway, once_per_key,
/// readable)]`. The design relies on these facts; at startup the adapter's offer must give each.
///
/// - `once_per_key`: a second request with the same key does nothing new (an idempotency key);
/// - `readable`: its records can be read back;
/// - `written_once`: key-addressed, a write over an existing key is refused (no overwrite);
/// - `honours_deadline`: it makes no first commit after the deadline a request names;
/// - `cancel_wins`: a cancel by the key refuses a later create with that key;
/// - `version_match`: a write may name the version of the record it read, and lands only while
///   that version is the stored one (`If-Match`).
///   The design credits it in two shapes: a deed deciding in the store that replaces the one
///   record it read, sent at the version read (its read-set validation); and a step replacing a
///   record a deed read as a snapshot, at the version read (kept where the step lands).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Promises {
    pub once_per_key: bool,
    pub readable: bool,
    pub written_once: bool,
    pub honours_deadline: bool,
    pub cancel_wins: bool,
    pub version_match: bool,
}

impl Promises {
    /// Each property promised, by its name in `#[store(..)]`.
    pub fn names(self) -> Vec<&'static str> {
        [
            (self.once_per_key, "once_per_key"),
            (self.readable, "readable"),
            (self.written_once, "written_once"),
            (self.honours_deadline, "honours_deadline"),
            (self.cancel_wins, "cancel_wins"),
            (self.version_match, "version_match"),
        ]
        .into_iter()
        .filter_map(|(on, n)| on.then_some(n))
        .collect()
    }
}

/// An outside store as declared with `#[store]`: the keeper named and what it promises. A store
/// whose keeper is not a database (`postgres`, `memory`, `sqlite`) is an outside store; its arena
/// is the type's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outside {
    /// The keeper named in `#[store(keeper = ..)]` (`gateway`).
    pub keeper: &'static str,
    /// What it promises.
    pub promises: Promises,
}

/// Marker implemented by `#[mithaq::store]` structs (e.g. `Venue`).
pub trait StoreDef: crate::Arena {
    /// The declared keeper for this store.
    const KEEPER: KeeperKind;
}

/// A declared unique constraint on a `#[mithaq::kind]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UniqueSchema {
    /// Plain field names forming the unique key (empty for pure expression uniques).
    pub fields: &'static [&'static str],
    /// Expression text when declared via `#[unique(by = fn_name(field))]`.
    pub expr: Option<&'static str>,
    /// Partial predicate text when declared via `#[unique(..., when = cond)]`.
    pub when: Option<&'static str>,
    /// Pre-formatted `Offer::uniques` entry (`fields`, expression, and optional `"where ..."`).
    pub offer_cols: &'static [&'static str],
    /// True if any referenced column is `Option<T>` (`NULL`s distinct / `whereHeld`).
    pub nullable: bool,
}

/// Enforcement promise for a `#[reference(to = K, ..)]` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefMode {
    /// Unenforced reference (promises nothing about the store).
    Plain,
    /// Store-enforced foreign key (`enforced`, optionally `deferred`).
    Enforced {
        /// Whether the store checks the foreign key at commit time (`DEFERRABLE INITIALLY DEFERRED`).
        deferred: bool,
    },
    /// Target may be deleted independently (`may_be_gone`).
    MayBeGone,
}

/// A declared reference field on a `#[mithaq::kind]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefSchema {
    /// The referring field name on this kind.
    pub field: &'static str,
    /// Single-element slice `[field]` for zero-leak `Offer::foreign_keys` construction.
    pub field_slice: &'static [&'static str],
    /// The referenced target kind name.
    pub target_kind: &'static str,
    /// The target kind's primary key field name(s).
    pub target_key: &'static [&'static str],
    /// Enforcement promise (`Plain`, `Enforced`, or `MayBeGone`).
    pub mode: RefMode,
}

/// An adapter index hint declared via `#[index(a, b)]` (ignored by the checker).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexSchema {
    /// Indexed field names in order.
    pub fields: &'static [&'static str],
}

/// Complete static schema descriptor for a `#[mithaq::kind]` struct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindSchema {
    /// Rust kind name (e.g. `"Booking"`).
    pub name: &'static str,
    /// Arena name (e.g. `"Records"`).
    pub arena: &'static str,
    /// Store table / collection name (`stored_as = "bookings"`).
    pub stored_as: &'static str,
    /// Primary key field name(s).
    pub key: &'static [&'static str],
    /// Declared unique constraints besides the primary key.
    pub uniques: &'static [UniqueSchema],
    /// Declared references (`#[reference(to = K, ..)]`).
    pub references: &'static [RefSchema],
    /// Owning reference field (`#[owner]`), if any.
    pub owner_field: Option<&'static str>,
    /// Grouping field(s) marked `#[group]`.
    pub group_fields: &'static [&'static str],
    /// Adapter index hints (`#[index(..)]`).
    pub indexes: &'static [IndexSchema],
}

/// Complete schema descriptor for an application declared with `mithaq::app!`.
#[derive(Clone, Debug)]
pub struct AppSchema {
    /// Store type name (e.g. `"Venue"`).
    pub store: &'static str,
    /// Arena name (e.g. `"Records"`).
    pub arena: &'static str,
    /// Backing keeper (`Postgres`, `Memory`, or another by its name).
    pub keeper: KeeperKind,
    /// Every kind in the application catalog.
    pub kinds: Vec<&'static KindSchema>,
}

// ---------------------------------------------------------------------------
// Compile-time key and reference checks
// ---------------------------------------------------------------------------

/// Associates a `#[mithaq::kind]` with its plain Rust primary key type.
pub trait KindKey: Kind {
    /// Plain key type (`T` for a single `#[key]`, `(T1, T2, ...)` for composite keys).
    type Key: 'static;
}

/// Compile-time check that a `#[reference(to = Self)]` field's type (`Found`, unwrapped from
/// `Option<Found>` if optional) matches `Self`'s declared `#[key]` type.
#[diagnostic::on_unimplemented(
    message = "reference field type `{Found}` does not match `{Self}`'s key type",
    label = "expected `{Self}`'s `#[key]` type, found `{Found}`",
    note = "a `#[reference(to = {Self})]` field must have the same type as `{Self}`'s `#[key]` field (or `Option<..>` of it)"
)]
pub trait ReferenceTarget<Found>: KindKey {}

/// Marker trait implemented by `#[mithaq::message]` kinds (fire-and-forget post-commit bells).
pub trait MessageKind: Kind {}

/// Full 0.2 kind metadata implemented by `#[mithaq::kind]`.
pub trait KindSpec: KindKey {
    /// Static schema metadata used to derive deployment tables, uniques, and foreign keys.
    const SCHEMA: &'static KindSchema;

    /// Record-level constraints declared via `#[check(..)]` on this kind.
    fn constraints() -> Vec<Constraint> {
        vec![]
    }

    /// Schema-level reference policies (`enforced` / `may_be_gone`) declared on this kind.
    fn ref_policies() -> Vec<RefPolicy> {
        Self::SCHEMA
            .references
            .iter()
            .filter(|r| r.field_slice.len() == 1)
            .filter_map(|r| match r.mode {
                RefMode::Plain => None,
                RefMode::Enforced { .. } => Some(RefPolicy {
                    kind: Self::SCHEMA.name,
                    field: r.field,
                    target: r.target_kind,
                    keep: StoredBy::Store,
                }),
                RefMode::MayBeGone => Some(RefPolicy {
                    kind: Self::SCHEMA.name,
                    field: r.field,
                    target: r.target_kind,
                    keep: StoredBy::MayBeGone,
                }),
            })
            .collect()
    }
}

/// Application specification generated by `mithaq::app!`.
pub trait AppSpec: StoreDef + Sized {
    /// Returns the derived application schema (tables, uniques, enforced FKs).
    fn schema() -> AppSchema;

    /// Builds the full isolated [`Catalog`](crate::inspect::Catalog) for this application.
    fn catalog() -> crate::inspect::Catalog;

    /// Validates the SSI isolation guard across all deeds in this application.
    fn validate_isolation() -> Result<(), crate::world::IsolationError> {
        Self::catalog().check_isolation()
    }

    /// Calls `v.deed::<D>()` for each deed of `app!`, typed: how a runtime (the relay) finds the
    /// deeds it can run itself.
    fn each_deed<V: EachDeed>(v: &mut V) {
        let _ = v;
    }
}

/// A visitor of an application's deeds by type ([`AppSpec::each_deed`]).
///
/// ```rust,ignore
/// struct Names(Vec<&'static str>);
/// impl EachDeed for Names {
///     fn deed<D: mithaq::Deed>(&mut self) {
///         self.0.push(D::NAME);
///     }
/// }
/// let mut n = Names(vec![]);
/// Records::each_deed(&mut n);
/// ```
pub trait EachDeed {
    /// Visits deed `D`.
    fn deed<D: crate::Deed>(&mut self);
}

/// A deed of the application `App`: generated by `app!` for each deed it lists, whatever store the
/// deed decides in. An application runs only its own deeds (`PgApp::run`).
///
/// ```rust,ignore
/// app! { pub Shop { kinds: [Change, File], deeds: [change_avatar, retouch] } }
/// // retouch: DeedOf<Shop>, though it decides in `Media` (`World<Media>`)
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a deed of the application `{App}`",
    label = "an application runs only the deeds its `app!` lists",
    note = "list it in `{App}`'s `app!` (`deeds: [..]`), or run it with the application that lists it"
)]
pub trait DeedOf<App>: crate::Deed {}

// ---------------------------------------------------------------------------
// Typestate builder contract & record values
// ---------------------------------------------------------------------------

/// Compile-time witness that a required field `Field` on kind `Kind` has been set on its builder.
#[diagnostic::on_unimplemented(
    message = "missing required field `{Field}` on `{Kind}`",
    label = "set the missing field on `{Kind}::new()` before finishing the record",
    note = "every non-`Option` field on `{Kind}` must be set; optional (`Option<T>`) fields may be omitted"
)]
pub trait FieldProvided<Kind, Field, const SET: bool> {}

impl<Kind, Field> FieldProvided<Kind, Field, true> for () {}

/// A finished record ready to insert or upsert into `K`: implemented by `K` itself (plain struct),
/// `NewRecord<K>` (from `mithaq::rec!` or `.build()`), and `K`'s typestate builder once every required
/// field has been set.
pub trait IntoRecord<K: Kind> {
    /// Converts this record into `(field_name, expr)` pairs for the tracer and runtime.
    fn into_values(self) -> Vec<(String, Expr)>;
}

/// Symbolic new record produced by `K::new()...build()` or `mithaq::rec!(K { .. })`.
#[derive(Clone, Debug)]
pub struct NewRecord<K: Kind> {
    values: Vec<(String, Expr)>,
    _kind: PhantomData<fn() -> K>,
}

impl<K: Kind> NewRecord<K> {
    /// Creates a `NewRecord<K>` from its ordered `(field_name, expr)` values.
    #[doc(hidden)]
    pub fn from_values(values: Vec<(String, Expr)>) -> Self {
        Self {
            values,
            _kind: PhantomData,
        }
    }

    /// Borrows the underlying `(field_name, expr)` values.
    pub fn values(&self) -> &[(String, Expr)] {
        &self.values
    }
}

impl<K: Kind> IntoRecord<K> for NewRecord<K> {
    fn into_values(self) -> Vec<(String, Expr)> {
        self.values
    }
}

/// Converts a builder's fixed slot array into `(field_name, expr)` pairs, substituting `Null`
/// for any omitted optional field.
#[doc(hidden)]
pub fn collect_builder_slots<const N: usize>(
    names: [&'static str; N],
    slots: [Option<Expr>; N],
) -> Vec<(String, Expr)> {
    names
        .into_iter()
        .zip(slots)
        .map(|(n, e)| (n.to_string(), e.unwrap_or(Expr::Lit(Value::Null))))
        .collect()
}

// ---------------------------------------------------------------------------
// Typed field tokens and write specs
// ---------------------------------------------------------------------------

/// A typed field token on a 0.2 kind (`Coupon::used`, `Booking::paid`).
pub struct Field<K, T> {
    /// The field's declared name.
    pub name: &'static str,
    _p: PhantomData<fn() -> (K, T)>,
}

impl<K, T> Clone for Field<K, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, T> Copy for Field<K, T> {}

impl<K, T> Field<K, T> {
    /// Creates a typed field token for `name`.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _p: PhantomData,
        }
    }

    /// The field's name with its value type erased, as
    /// [`OutboxEntry::OPEN_WHILE_ABSENT`](crate::hooks::OutboxEntry::OPEN_WHILE_ABSENT) lists it.
    pub const fn erase(self) -> crate::values::FieldName<K> {
        crate::values::FieldName::new(self.name)
    }
}

/// A field update specification for a record of `K` (returned by `rec.set(..)`,
/// `rec.set_with(..)`, `K::at(..)`, `K::put(..)`, `K::set_or_insert(..)`).
pub struct SetSpec<K: Kind> {
    key: Vec<(String, Expr)>,
    sets: Vec<(String, Expr)>,
    if_absent: Option<Vec<(String, Expr)>>,
    _p: PhantomData<K>,
}

impl<K: Kind> SetSpec<K> {
    /// Sets field `f` to `v`.
    pub fn set<T: Stored<Owned = T> + 'static>(
        mut self,
        f: Field<K, T>,
        v: impl IntoVal<T>,
    ) -> Self {
        self.sets.push((f.name.into(), v.into_val().to_expr()));
        self
    }

    /// Sets field `f` to a function of its value at commit time (`+=`, `-=`, etc.).
    pub fn set_with<T: Stored<Owned = T> + 'static>(
        mut self,
        f: Field<K, T>,
        g: impl FnOnce(Val<T>) -> Val<T>,
    ) -> Self {
        let old = Val::<T>::from_expr(Expr::Old);
        let next = g(old).to_expr().canon_old();
        self.sets.push((f.name.into(), next));
        self
    }
}

impl<K: Kind> From<SetSpec<K>> for Spec {
    fn from(s: SetSpec<K>) -> Spec {
        if s.sets.is_empty() && s.if_absent.is_none() && mode() != Mode::Trace {
            return Spec { ws: vec![] };
        }
        Spec {
            ws: vec![Write::Set {
                kind: K::INFO.name.into(),
                key: s.key,
                sets: s.sets,
                if_absent: s.if_absent,
            }],
        }
    }
}

impl<A, R, K: Kind + CommitsIn<A>> Commits<A, R> for SetSpec<K>
where
    K::Guard: NeedsNoLock,
{
    fn spec(self) -> Spec {
        self.into()
    }
}

/// Builds an insert write spec from any [`IntoRecord<K>`] (`K::new()..`, `mithaq::rec!`, or plain `K`).
#[doc(hidden)]
pub fn insert_record<K: Kind>(rec: impl IntoRecord<K>, same: bool) -> SpecOf<K> {
    register(K::INFO);
    SpecOf::new(Spec {
        ws: vec![Write::Insert {
            kind: K::INFO.name.into(),
            fields: rec.into_values(),
            same,
            on: vec![],
        }],
    })
}

/// Builds an `insert_or_nothing` write spec from any [`IntoRecord<K>`].
#[doc(hidden)]
pub fn insert_or_nothing_record<K: Kind>(rec: impl IntoRecord<K>) -> SpecOf<K> {
    register(K::INFO);
    SpecOf::new(Spec {
        ws: vec![Write::Insert {
            kind: K::INFO.name.into(),
            fields: rec.into_values(),
            same: true,
            on: vec![UNIQUE_KEY.into()],
        }],
    })
}

/// Builds a `SetSpec<K>` targeting key `k` (refused if absent).
#[doc(hidden)]
pub fn set_on<K: Kind>(k: impl IntoKey<K>) -> SetSpec<K> {
    register(K::INFO);
    SetSpec {
        key: k.key(),
        sets: vec![],
        if_absent: None,
        _p: PhantomData,
    }
}

/// Builds a `set_or_insert` [`SetSpec<K>`] from any [`IntoRecord<K>`].
#[doc(hidden)]
pub fn set_or_insert_record<K: Kind>(rec: impl IntoRecord<K>) -> SetSpec<K> {
    register(K::INFO);
    let values = rec.into_values();
    let key = K::INFO
        .key
        .iter()
        .map(|c| {
            (
                c.to_string(),
                values
                    .iter()
                    .find(|(f, _)| f == c)
                    .map(|(_, e)| e.clone())
                    .unwrap_or(Expr::Lit(Value::Null)),
            )
        })
        .collect();
    SetSpec {
        key,
        sets: vec![],
        if_absent: Some(values),
        _p: PhantomData,
    }
}

/// Builds a `put` [`SetSpec<K>`] (sets every non-key field if present, inserts if absent).
#[doc(hidden)]
pub fn put_record<K: Kind>(rec: impl IntoRecord<K>) -> SetSpec<K> {
    let mut s = set_or_insert_record(rec);
    let fields = s.if_absent.clone().unwrap_or_default();
    s.sets = fields
        .into_iter()
        .filter(|(f, _)| !K::INFO.key.contains(&f.as_str()))
        .collect();
    s
}

/// Builds a key lookup from explicit `(field_name, expr)` pairs.
#[doc(hidden)]
pub fn by_key_parts<K: Kind>(parts: Vec<(String, Expr)>) -> crate::world::ByKey<K> {
    struct RawKey(Vec<(String, Expr)>);
    impl<K> IntoKey<K> for RawKey {
        fn key(self) -> Vec<(String, Expr)> {
            self.0
        }
    }
    crate::world::by_key::<K>(RawKey(parts))
}

/// Builds a delete spec from explicit `(field_name, expr)` pairs.
#[doc(hidden)]
pub fn delete_parts<K: Kind>(parts: Vec<(String, Expr)>, if_present: bool) -> SpecOf<K> {
    struct RawKey(Vec<(String, Expr)>);
    impl<K> IntoKey<K> for RawKey {
        fn key(self) -> Vec<(String, Expr)> {
            self.0
        }
    }
    SpecOf::new(crate::world::delete::<K>(RawKey(parts), if_present))
}
