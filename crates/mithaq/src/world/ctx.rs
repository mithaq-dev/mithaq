use super::*;
// ---------------------------------------------------------------- the world

/// The handle a decision reads and writes through. Its state is the notebook's. It
/// knows its deed, `World<D>`: a write commits only in `D::In` (`Commits`). A guarantee's test, which
/// writes nothing, takes the plain `&World` (`World<NoDeed>`).
pub struct World<D = NoDeed> {
    _p: PhantomData<fn() -> D>,
}

/// The deed of a world that writes nothing (a guarantee's test).
pub struct NoDeed;

/// A write the deed's world takes: a write of kinds kept in the arena the deed decides
/// in (`A`, the deed's `In`), refused at the commit, if at all, with a code of the deed's own
/// rejections (`R`, its `Rejection`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a write this deed can commit: it commits in `{A}` and rejects with `{R}`",
    label = "a write rejected with another deed's code, or in another arena",
    note = "a commit's code (a pool's take) is a value of the deed's own `Rejection` (study probe m05)"
)]
pub trait Commits<A, R> {
    /// Converts this write into its underlying `Spec`.
    fn spec(self) -> Spec;
}
/// A kind kept in arena `A`. A write of another arena does not compile (study probe m03).
#[diagnostic::on_unimplemented(
    message = "a write of `{Self}` commits in another arena than this deed decides in (`{A}`)",
    label = "`{Self}` is not kept in `{A}`",
    note = "a write in another arena is a later step: `world.outbox::<Step>(write, mark)` with the step's mark in `{A}`"
)]
pub trait CommitsIn<A> {}
impl<A, R, K: Kind + CommitsIn<A>> Commits<A, R> for SpecOf<K>
where
    K::Guard: NeedsNoLock,
{
    fn spec(self) -> Spec {
        self.0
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
/// A pool's take writes two kinds, the pool's part and the taken record, and is refused
/// with a code of the deed's own rejections.
impl<A, R: Rejection, K: Kind + CommitsIn<A>, T: Kind + CommitsIn<A>> Commits<A, R> for Take<K, T, R>
where
    K::Guard: NeedsNoLock,
    T::Guard: NeedsNoLock,
{
    fn spec(self) -> Spec {
        self.0
    }
}

/// No port uses it.
#[doc(hidden)]
pub fn any_arena(s: impl Into<Spec>) -> AnyArena {
    AnyArena(s.into())
}
#[doc(hidden)]
pub struct AnyArena(Spec);
impl<A, R> Commits<A, R> for AnyArena {
    fn spec(self) -> Spec {
        self.0
    }
}

/// A pool's take (`Pool::take`): a write of the part `K` and of the taken record `T`,
/// refused with `R`'s code when no part has room.
pub struct Take<K, T, R>(pub(super) Spec, pub(super) PhantomData<(K, T, R)>);

/// An effect step's ending: the missing commit commits (a completion) within a bound.
#[allow(missing_docs)]
pub struct Completion<D>(i64, bool, PhantomData<D>);
#[allow(missing_docs)]
impl<D: Named> Completion<D> {
    pub fn within(d: Duration) -> Self {
        Completion(d.constant_us(), false, PhantomData)
    }
    /// Completed by `D` observing the party (kernel `observed::decides_as_ending`): a
    /// refetch, a webhook, the asking request's own continuation. No bound: under drive forward
    /// the record waits until one observes.
    pub fn observed() -> Self {
        Completion(0, true, PhantomData)
    }
}
/// An effect's compensation: what committed is undone, by deed `D`, within a bound.
#[allow(missing_docs)]
pub struct Compensation<D>(i64, bool, PhantomData<D>);
#[allow(missing_docs)]
impl<D: Named> Compensation<D> {
    pub fn within(d: Duration) -> Self {
        Compensation(d.constant_us(), false, PhantomData)
    }
    /// Compensated by `D` only on the party's definite rejection or partial outcome, as
    /// observed (kernel `observed::drives_forward`): never on absent.
    pub fn on_rejection() -> Self {
        Compensation(0, true, PhantomData)
    }
}

/// A precondition's mark policy (kernel `policy::MarkPolicy`, scoped by `scope::MarkScopes`,
/// bounded by `wait::WaitBounds`): what a precondition does when a record it reads carries an
/// in-flight mark: refuse with a code, wait for at most a bound, or proceed. `precondition = cases`:
/// the questions outside every named precondition. No attribute declares one yet (see
/// `docs/ROADMAP-0.3.md`, "Declaring what a deed does on an in-flight record"), so none is exported.
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct MarkPolicy {
    pub precondition: &'static str,
    pub reads: Vec<&'static str>,
    pub on: OnMark,
    /// `refuse` told as an answer, not a rejection variant.
    pub as_answer: bool,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub enum OnMark {
    Refuse(&'static str),
    Wait { code: &'static str, within_us: i64 },
    Proceed,
}

/// The model declares it; the checker holds its rule (`through::staged_claims_hold`).
#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub struct Dependent {
    pub kind: &'static str,
    pub field: &'static str,
    pub target: &'static str,
    pub tfield: &'static str,
}

#[allow(missing_docs)]
impl Dependent {
    pub fn path(&self) -> String {
        format!("{}>{}.{}", self.field, self.target, self.tfield)
    }
}

#[allow(missing_docs)]
pub fn declare_dependent(s: &[Dependent]) {
    crate::registry::active_registry().declare_dependent(s);
}

#[allow(missing_docs)]
pub fn dependent() -> Vec<Dependent> {
    crate::registry::active_registry().dependent()
}

/// A token relay (kernel `owed::token_relay`): owed deliveries of `queue` records can repeat on the
/// same record; each queuing request stamps its own token in `token` (a re-queue stamps it anew),
/// and a delivery clears or puts off the queued record only while that token stands, so a late
/// older delivery commits nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenRelay {
    pub queue: &'static str,
    pub token: &'static str,
}

#[allow(missing_docs)]
pub fn declare_relays(s: &[TokenRelay]) {
    crate::registry::active_registry().declare_relays(s);
}

#[allow(missing_docs)]
pub fn relays() -> Vec<TokenRelay> {
    crate::registry::active_registry().relays()
}

/// A fencing relay (kernel `owed::fence_relay`), declared on its fence kind (`impl FenceRelay`):
/// one fence record per target, whose `counter` the queuing lifts (the queued record `Q` keyed by
/// the target and the new number) and whose `fence` the deliveries lift; both only rise, and the
/// fence record is never deleted.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared as a `FenceRelay`",
    label = "implement `FenceRelay` for `{Self}`",
    note = "a fencing relay pairs a fence kind with its queued step kind `Q`"
)]
pub trait FenceRelay: Kind {
    /// Queued outbox step kind advanced by this relay.
    type Queued: Kind;
    /// Target key field on `Self`.
    const TARGET: FieldName<Self>;
    /// Counter field on `Self`.
    const COUNTER: Field<Self, Int>;
    /// Fence field on `Self`.
    const FENCE: Field<Self, Int>;
}

/// What a delivery's `world.lift` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lift {
    /// Above the fence: the fence lifted to the number, the queued record removed.
    Committed,
    /// At or below the fence, the record still queued: overtaken by a newer number, removed by its run.
    Overtaken,
    /// At or below the fence, the record gone: a late copy of a delivery that committed.
    Late,
}

/// A declared fencing relay, as the checker reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct FenceDecl {
    pub kind: &'static str,
    pub target: &'static str,
    pub counter: &'static str,
    pub fence: &'static str,
    pub queued: &'static str,
}

#[allow(missing_docs)]
pub fn fence_relay<F: FenceRelay>() {
    register(F::INFO);
    register(<F::Queued as Kind>::INFO);
    let d = FenceDecl { kind: F::INFO.name, target: F::TARGET.0, counter: F::COUNTER.name, fence: F::FENCE.name, queued: <F::Queued as Kind>::INFO.name };
    crate::registry::active_registry().declare_fence(d);
}

#[allow(missing_docs)]
pub fn fences() -> Vec<FenceDecl> {
    crate::registry::active_registry().fences()
}

/// The queued record's key: the target, and the number in its other key field.
fn queued_key<F: FenceRelay>(target: &Expr, number: &Expr) -> Vec<(String, Expr)> {
    let key = <F::Queued as Kind>::INFO.key;
    assert!(key.len() == 2 && key.contains(&F::TARGET.0), "a fencing relay's queued kind is keyed by its target and a number");
    key.iter().map(|c| (c.to_string(), if *c == F::TARGET.0 { target.clone() } else { number.clone() })).collect()
}

/// The model declares the kinds that can carry a mark (kernel `mark::marked_kind`).
pub fn declare_marked(kinds: &[&'static str]) {
    crate::registry::active_registry().declare_marked(kinds);
}

#[allow(missing_docs)]
pub fn is_marked(kind: &str) -> bool {
    crate::registry::active_registry().is_marked(kind)
}

#[diagnostic::on_unimplemented(
    message = "`{Self}` carries no mark",
    label = "no outbox entry names `{Self}` its mark",
    note = "a mark policy reads a kind that can carry a mark; declare the outbox entry whose `type Mark = {Self}`"
)]
/// A kind whose records can carry a mark: the outbox entry declared with `type Mark = Self`.
pub trait Marked: Kind {}

/// A kind that can carry a mark (`CatalogBuilder::marked`).
#[doc(hidden)]
pub const fn __marked<K: Marked>() -> &'static str {
    K::INFO.name
}

/// A token relay's queue (), declared on its kind: the field holding the
/// queuing request's token (`TokenRelay { queue: "..", token: ".." }` before).
pub trait TokenQueue: Kind {
    /// Instant field holding the queuing request's token.
    const TOKEN: Field<Self, Instant>;
}

/// What guards a kind's writes: nothing beyond the deed's preconditions (`Free`), or a staged lock
/// through the record it references (`Through<T>`). `#[kind]` gives every kind its guard:
/// `Through<T>` where a field says `#[locked_through]`, else `Free`.
pub trait Guard {}
#[allow(missing_docs)]
pub struct Free;
#[allow(missing_docs)]
pub struct Through<T>(PhantomData<T>);
impl Guard for Free {}
impl<T> Guard for Through<T> {}

/// A write of a kind guarded only by the preconditions. A staged kind's write not made through
/// its lock`) does not compile (study probe m02).
#[diagnostic::on_unimplemented(
    message = "a write of a kind guarded `{Self}` needs its lock",
    label = "written without the lock",
    note = "the kind is staged: write it through its lock, `world.lock(T::of(&granule, key)).ok_or(CODE)?` or `world.lock(T::all_of(&granule))`, e.g. `world.write(order.lines().delete_all())`"
)]
pub trait NeedsNoLock {}
impl NeedsNoLock for Free {}

#[allow(missing_docs)]
pub trait HasGranule: Kind {
    type Granule;
    const GRANULE: Field<Self, Self::Granule>;
}

#[allow(missing_docs)]
pub trait LockedThrough: Kind {
    type Through: HasGranule;
    const FIELD: Field<Self, Key<Self::Through>>;
}

#[doc(hidden)]
pub const fn __same_field(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be passed to `world.lock(..)`",
    label = "expected a key (`K::key(..)`), a group (`K::group(..)`), or a whole kind (`K::all()`)",
    note = "lock a key (`K::key(..)`), group (`K::group(..)`), or whole kind (`K::all()`), then call `.filter(..)` on the returned handle if needed"
)]
/// What [`World::lock`] takes: `K::by_key(..)`, `K::by_key(..).exclusive()`, `K::whole()`,
/// `K::all_of(..)` and `K::of(..)`. Its table says what each holds.
pub trait Lockable {
    /// What the lock answers: nothing for a key, a [`Lock`] for `all_of`, the record for `of`.
    type Held;
    #[doc(hidden)]
    fn take(self, at: String, loc: &'static Location<'static>) -> Self::Held;
}
impl<K: Kind> Lockable for ByKey<K> {
    type Held = ();
    fn take(self, at: String, _: &'static Location<'static>) {
        push_claim(LockRef { kind: K::INFO.name.into(), key: self.key, shared: true, group: false, at });
    }
}
/// `K::by_key(..).exclusive()`: the record held exclusively (`FOR UPDATE`) until the
/// commit, deciding nothing on it (`claim_exclusive` before).
pub struct Exclusive<K: Kind>(ByKey<K>);
impl<K: Kind> ByKey<K> {
    /// Upgrades this key lock to an exclusive lock without reading a record.
    pub fn exclusive(self) -> Exclusive<K> {
        Exclusive(self)
    }
}
impl<K: Kind> Lockable for Exclusive<K> {
    type Held = ();
    fn take(self, at: String, _: &'static Location<'static>) {
        push_claim(LockRef { kind: K::INFO.name.into(), key: self.0.key, shared: false, group: false, at });
    }
}
/// `world.lock(mithaq::whole::<K>)`: every record of `K`, one whole-kind lock (a claim with no key;
/// shared, `.exclusive` for exclusive), the store's advisory key with no value.
pub fn whole<K: Kind>() -> ByKey<K> {
    register(K::INFO);
    ByKey { key: Vec::new(), written: false, _p: PhantomData }
}

/// `K::all_of(&owner)`: every record of `K` whose `#[granule]` field is `owner`. Lock it with
/// `world.lock(K::all_of(&owner))`, which answers a [`Lock`].
///
/// The lock is the one the commit takes, keyed by the `T` each guarded record names
/// (`through::taken_at_the_landing`): nothing is sent before the reads, so no statement changes.
#[allow(dead_code)]
pub struct AllOf<T>(Expr, PhantomData<T>);
/// `T::of(&owner, key)`: the record of `T` at `key`, if `owner` owns it. Lock it with
/// `world.lock(T::of(..)).ok_or(CODE)?`.
pub struct Of<T: Kind>(Expr, ByKey<T>);
#[allow(dead_code)]
impl<T: HasGranule> AllOf<T> {
    #[doc(hidden)]
    pub fn new(owner: Expr) -> Self {
        AllOf(owner, PhantomData)
    }
}
impl<T: HasGranule> Of<T> {
    #[doc(hidden)]
    pub fn new(owner: Expr, key: impl IntoKey<T>) -> Self {
        Of(owner, by_key(key))
    }
}
impl<T: HasGranule> Lockable for AllOf<T> {
    type Held = Lock<T>;
    fn take(self, _: String, _: &'static Location<'static>) -> Lock<T> {
        Lock(self.0, PhantomData)
    }
}
impl<T: HasGranule> Lockable for Of<T> {
    type Held = Option<Locked<T>>;
    fn take(self, _: String, loc: &'static Location<'static>) -> Option<Locked<T>> {
        here(loc);
        let rec = self.1.run()?;
        let owner = rec.rec_ref().field(T::GRANULE.name);
        if owner == self.0 || crate::values::cmp_ask_at(owner, CmpOp::Eq, self.0, loc) {
            Some(Locked(rec, PhantomData))
        } else {
            None
        }
    }
}

/// The lock on everything one owner owns of a staged kind. It gives the reads over the owner's
/// records (`select`, `find`), a record written for the owner (`insert`), and the staged records
/// below them.
#[allow(dead_code)]
pub struct Lock<T>(Expr, PhantomData<T>);
#[allow(dead_code)]
impl<T: HasGranule> Lock<T> {
    /// The owner's records the predicate accepts.
    #[track_caller]
    pub fn select(&self, pred: impl Fn(&T::Rec) -> bool) -> LockedSel<T> {
        let loc = Location::caller();
        here(loc);
        let owner = self.0.clone();
        // the lock is the owner's whole group, as taken: `pred` narrows the records read only
        LockedSel(select::<T>(|s| crate::values::cmp_ask_at(s.rec_ref().field(T::GRANULE.name), CmpOp::Eq, owner.clone(), loc) && pred(s)).locked_by(&[T::GRANULE.name]).run())
    }
    /// The one record of the owner's the predicate accepts, if any.
    #[track_caller]
    pub fn find(&self, pred: impl Fn(&T::Rec) -> bool) -> Option<Locked<T>> {
        self.select(pred).one()
    }
    /// A record written for the owner. Its owner field is the locked key: it is filled where the
    /// record leaves it to `..Default::default()`, and another owner is refused while tracing.
    #[track_caller]
    pub fn insert(&self, rec: T) -> NewLocked<T> {
        let mut values = rec.values();
        for (f, e) in values.iter_mut() {
            if f == T::GRANULE.name {
                if matches!(e, Expr::Input(s) if s.starts_with(UNSET)) {
                    *e = self.0.clone();
                } else if mode() == Mode::Trace && *e != self.0 {
                    panic!("{}: a new {} whose owner ({}) is not the claimed key", loc_text(Location::caller()), T::INFO.name, T::GRANULE.name);
                }
            }
        }
        register(T::INFO);
        let key = T::INFO.key.iter().map(|c| (c.to_string(), values.iter().find(|(f, _)| f == c).map(|(_, e)| e.clone()).unwrap_or(Expr::Lit(Value::Null)))).collect();
        NewLocked(Spec { ws: vec![Write::Insert { kind: T::INFO.name.into(), fields: values, same: false, on: vec![] }] }, key, PhantomData)
    }
}

/// Its staged records are written through it; it reads as the record it is.
pub struct Locked<T: Kind>(T::Rec, PhantomData<T>);
impl<T: Kind> std::ops::Deref for Locked<T> {
    type Target = T::Rec;
    fn deref(&self) -> &T::Rec {
        &self.0
    }
}
impl<'a, T: Kind> IntoKey<T> for &'a Locked<T>
where
    &'a T::Rec: IntoKey<T>,
{
    fn key(self) -> Vec<(String, Expr)> {
        (&self.0).key()
    }
}
/// A staged record read through its parent: its fields set through the lock.
impl<C: LockedThrough> Locked<C> {
    /// Sets field `f` on this locked staged record to `v`.
    pub fn set<V: Stored>(&self, f: Field<C, V>, v: impl Into<Val<V>>) -> UnderSet<C> {
        register(C::INFO);
        UnderSet(SetSpec { key: key_of_rec(C::INFO, self.0.rec_ref()), sets: vec![], if_absent: None, _p: PhantomData }.set(f, v))
    }
}

/// A record `Lock::insert` writes for the owner: pass it to `world.write(&new)`, then write the
/// staged records below it through it.
#[allow(dead_code)]
pub struct NewLocked<T>(Spec, Vec<(String, Expr)>, PhantomData<T>);
impl<'a, A, R, T: Kind + CommitsIn<A>> Commits<A, R> for &'a NewLocked<T> {
    fn spec(self) -> Spec {
        Spec { ws: self.0.ws.clone() }
    }
}

/// The records it gives are `Locked`; it reads as a `Sel`.
pub struct LockedSel<T: Kind>(Sel<T>);
impl<T: Kind> std::ops::Deref for LockedSel<T> {
    type Target = Sel<T>;
    fn deref(&self) -> &Sel<T> {
        &self.0
    }
}
impl<T: Kind> LockedSel<T> {
    /// Restricts this locked selection to records matching `pred`.
    #[track_caller]
    pub fn filter(&self, pred: impl Fn(&T::Rec) -> bool) -> LockedSel<T> {
        LockedSel(self.0.filter(pred))
    }
    /// Returns the single matching locked record, if any.
    #[track_caller]
    pub fn one(&self) -> Option<Locked<T>> {
        self.0.one().map(|r| Locked(r, PhantomData))
    }
    /// Returns the last locked record when ordered ascending by field `f`.
    #[track_caller]
    pub fn last_by<V>(&self, f: Field<T, V>) -> Option<Locked<T>> {
        self.0.last_by(f).map(|r| Locked(r, PhantomData))
    }
    /// Returns the first locked record when ordered ascending by field `f`.
    #[track_caller]
    pub fn first_by<V>(&self, f: Field<T, V>) -> Option<Locked<T>> {
        self.0.first_by(f).map(|r| Locked(r, PhantomData))
    }
    /// Calls `f` for each locked record in this selection.
    #[track_caller]
    pub fn each(&self, mut f: impl FnMut(&Locked<T>)) {
        self.0.each(|r| f(&Locked(T::Rec::from_ref(r.rec_ref().clone()), PhantomData)))
    }
}

#[doc(hidden)]
pub enum Parent {
    One(Vec<(String, Expr)>),
    Owner(Expr),
}
/// A handle the staged records of `T` are written through.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not hold a lock on `{T}`",
    label = "staged records under `{T}` must be written through a lock handle",
    note = "acquire a lock on `{T}` first via `world.lock({T}::all_of(..))` or `world.lock({T}::of(..))`"
)]
#[allow(dead_code)]
pub trait Holds<T> {
    #[doc(hidden)]
    fn parent(&self) -> Parent;
}
impl<T: Kind> Holds<T> for Locked<T> {
    fn parent(&self) -> Parent {
        Parent::One(T::INFO.key.iter().map(|c| (c.to_string(), self.0.rec_ref().field(c))).collect())
    }
}
impl<T> Holds<T> for NewLocked<T> {
    fn parent(&self) -> Parent {
        Parent::One(self.1.clone())
    }
}
impl<T> Holds<T> for Lock<T> {
    fn parent(&self) -> Parent {
        Parent::Owner(self.0.clone())
    }
}

/// The records of staged kind `C` under a holder: the only way a write of `C` compiles (every
/// writer takes the lock).
pub struct Children<C>(Parent, PhantomData<C>);
impl<C: LockedThrough> Children<C> {
    #[doc(hidden)]
    pub fn new(p: Parent) -> Self {
        Children(p, PhantomData)
    }
    fn under(&self, c: &C::Rec, loc: &'static Location<'static>) -> bool {
        let through = <C::Through as Kind>::INFO;
        let field = c.rec_ref().field(C::FIELD.name);
        match &self.0 {
            Parent::One(key) => crate::values::cmp_ask_at(field, CmpOp::Eq, key[0].1.clone(), loc),
            Parent::Owner(owner) => {
                here(loc);
                let parent = present(ByKey::<C::Through> { key: vec![(through.key[0].to_string(), field)], written: false, _p: PhantomData }, &format!("a reference to {} dangles", through.name));
                crate::values::cmp_ask_at(parent.rec_ref().field(<C::Through as HasGranule>::GRANULE.name), CmpOp::Eq, owner.clone(), loc)
            }
        }
    }
    /// The parent's records of `C` the predicate accepts (the parent's condition first).
    #[track_caller]
    pub fn select(&self, pred: impl Fn(&C::Rec) -> bool) -> LockedSel<C> {
        let loc = Location::caller();
        here(loc);
        LockedSel(select::<C>(|c| self.under(c, loc) && pred(c)).run())
    }
    /// Every record of `C` under the parent.
    #[track_caller]
    pub fn all(&self) -> LockedSel<C> {
        let loc = Location::caller();
        here(loc);
        LockedSel(select::<C>(|c| self.under(c, loc)).run())
    }
    /// Delete every record of `C` under the parent (the kernel's `DeleteWhere`; it reads nothing).
    #[track_caller]
    pub fn delete_all(&self) -> Under<C> {
        let loc = Location::caller();
        here(loc);
        Under(delete_all(&select::<C>(|c| self.under(c, loc)).run()), PhantomData)
    }
    /// Records of `C` for the parent, one per element of `src`: each must name the parent.
    #[track_caller]
    pub fn insert_all<S: Source>(&self, src: &S, f: impl Fn(&S::Elem) -> C) -> Under<C> {
        let at = Location::caller();
        Under(insert_all(src, |e| {
            let r = f(e);
            self.names_parent(r.values().into_iter().find(|(n, _)| n == C::FIELD.name).map(|(_, e)| e), at);
            r
        }), PhantomData)
    }
    /// For each item of a request list, the upsert `f` builds: each must name the parent.
    #[track_caller]
    pub fn set_or_insert_all<I: Item>(&self, list: &List<I>, f: impl Fn(&I) -> SetSpec<C>) -> Under<C> {
        let at = Location::caller();
        Under(set_or_insert_all(list, |i| {
            let s = f(i);
            self.names_parent(s.key.iter().find(|(n, _)| n == C::FIELD.name).map(|(_, e)| e.clone()), at);
            s
        }), PhantomData)
    }
    /// While tracing, a record written through a parent names it.
    fn names_parent(&self, e: Option<Expr>, at: &'static Location<'static>) {
        if mode() != Mode::Trace {
            return;
        }
        let ok = match &self.0 {
            Parent::One(key) => e.as_ref() == Some(&key[0].1),
            Parent::Owner(_) => false,
        };
        if !ok {
            panic!("{}: a {} written through its claim that does not name the claimed {} ({})", loc_text(at), C::INFO.name, <C::Through as Kind>::INFO.name, C::FIELD.name);
        }
    }
}

/// A staged kind's write, through the lock (`Children`, `Locked::set`).
pub struct Under<K>(Spec, PhantomData<K>);
impl<A, R, K: Kind + CommitsIn<A>> Commits<A, R> for Under<K> {
    fn spec(self) -> Spec {
        self.0
    }
}
/// A `Set` of a staged record read through its lock.
pub struct UnderSet<K: Kind>(SetSpec<K>);
impl<K: Kind> UnderSet<K> {
    pub fn set<V: Stored>(self, f: Field<K, V>, v: impl Into<Val<V>>) -> Self {
        UnderSet(self.0.set(f, v))
    }
}
impl<A, R, K: Kind + CommitsIn<A>> Commits<A, R> for UnderSet<K> {
    fn spec(self) -> Spec {
        self.0.into()
    }
}

/// Register the declarations the checker reads (`is_marked`, `relays`, `staged`).
pub fn marked<K: Marked>() {
    declare_marked(&[K::INFO.name]);
}
#[allow(missing_docs)]
pub fn token_queue<K: TokenQueue>() {
    declare_relays(&[TokenRelay { queue: K::INFO.name, token: K::TOKEN.name }]);
}
#[allow(missing_docs)]
pub fn dependent_through<K: LockedThrough>() {
    declare_dependent(&[Dependent { kind: K::INFO.name, field: K::FIELD.name, target: K::Through::INFO.name, tfield: <K::Through as HasGranule>::GRANULE.name }]);
}

/// The writes one `world.write(..)` made, for naming their step.
pub struct Written {
    first: usize,
    n: usize,
    site: Option<&'static Site>,
}

impl Written {
    fn each(&self, f: impl Fn(&mut W)) {
        for i in self.first..self.first + self.n {
            with_write(i, &f);
        }
    }

    /// These writes land after a mark, written with the deciding message: they are owed.
    #[track_caller]
    pub fn after_mark(self, mark: impl Into<Spec>) -> Self {
        self.after_mark_at(mark, site_text(Location::caller()))
    }

    fn after_mark_at(self, mark: impl Into<Spec>, at: String) -> Self {
        let mut idx = None;
        for w in mark.into().ws {
            check_site(self.site, &w, true, &at);
            idx = Some(push_write(W { write: w, site: self.site.map(|s| s.id.to_string()), at: at.clone(), step: Step::Deciding, mark_of: Some(self.first) }));
        }
        self.each(|w| w.step = Step::Outbox { mark: idx, endings: vec![], party: Party::default() });
        self
    }

    fn party(&self, f: impl Fn(&mut Party)) {
        self.each(|w| match &mut w.step {
            Step::Outbox { party, .. } => f(party),
            other => {
                let mut p = Party::default();
                f(&mut p);
                *other = Step::Outbox { mark: None, endings: vec![], party: p };
            }
        });
    }

    /// The mark is a lease of this length (kernel `observed::only_the_lease_holder_writes`):
    /// while it holds, only its holder writes the home record; a later request's precondition over it
    /// refuses or waits (its mark policy).
    pub fn leased(self, d: Duration) -> Self {
        let us = d.constant_us();
        self.party(|p| p.lease_us = Some(us));
        self
    }

    /// The party acts at most once per key (kernel `Assumption::AtMostOncePerKey`).
    pub fn at_most_once(self) -> Self {
        self.party(|p| p.at_most_once = true);
        self
    }

    /// The absent form (kernel `observed::AbsentForm`), declared, no default.
    pub fn absent(self, a: Absent) -> Self {
        self.party(|p| p.absent = Some(a.clone()));
        self
    }

    fn ending(&self, e: Ending) {
        self.each(|w| match &mut w.step {
            Step::Outbox { endings, .. } => endings.push(e.clone()),
            other => *other = Step::Outbox { mark: None, endings: vec![e.clone()], party: Party::default() },
        });
    }

    /// The outbox entry is ended by deed `D` commit it (a completion).
    pub fn ended_by<D: Named>(self, c: Completion<D>) -> Self {
        self.ending(Ending { completion: true, deed: D::NAME.into(), within_us: c.0, observed: c.1 });
        self
    }

    /// Where the step cannot be completed, what committed is undone by deed `D` (a compensation).
    pub fn compensated_by<D: Named>(self, c: Compensation<D>) -> Self {
        self.ending(Ending { completion: false, deed: D::NAME.into(), within_us: c.0, observed: c.1 });
        self
    }

    /// These writes go in a message sent before the deciding message.
    pub fn compensatable(self) -> Self {
        self.each(|w| w.step = Step::Before);
        self
    }
}

fn check_site(site: Option<&'static Site>, w: &Write, mark: bool, at: &str) {
    let why = match site {
        None => Some("written outside every site the deed's macros list".to_string()),
        Some(s) => site_admits(s, w, mark).map(|r| format!("site {}: {r}", s.at())),
    };
    if let Some(why) = why {
        match mode() {
            Mode::Real | Mode::Concrete => panic!("fault: the write at {at} is not in the index ({why}); nothing landed"),
            Mode::Trace => UNINDEXED.with(|u| u.borrow_mut().push((at.to_string(), why))),
        }
    }
}

impl<D> World<D> {
    pub(crate) fn new() -> Self {
        World { _p: PhantomData }
    }

    /// Executes a read query (`ByKey`, `Sel`, `AllOf`, etc.) against the world.
    #[track_caller]
    pub fn read<Q: Query>(&self, q: Q) -> Q::Out {
        let at = Location::caller();
        here(at);
        q.run_at(at)
    }

    pub(crate) fn read_at<Q: Query>(&self, q: Q, at: &'static Location<'static>) -> Q::Out {
        here(at);
        q.run_at(at)
    }

    /// The record a declared reference names. Its key is a `Key<K, Present>`, which only a
    /// `#[reference(to = K)]` field's accessor gives, so no existence question is asked: the
    /// reference keeps the record present, and an absent record at request time is a fault.
    #[track_caller]
    pub fn follow<K: Kind>(&self, k: impl Followable<K>) -> K::Rec {
        here(Location::caller());
        let name = K::INFO.name;
        present(by_key::<K>(Referenced(k.present())), &format!("a reference to {name} dangles"))
    }

    /// The record the schema says is there: no existence question. Absent at request time, a fault,
    /// never a rejection path.
    ///
    /// *Example.* A booking's user has a wallet:
    /// `let wallet = world.expect(Wallet::by_key(&booking.user_id()), "a booking's user has a wallet");`
    ///
    /// It is not `Option::expect`: `world.read(..).expect("..")` panics while the deed is traced,
    /// because the tracer walks the path where the record is absent too.
    ///
    /// It takes no lock of its own. Where another deed decides on the record, read it
    /// ([`World::read`]) or lock it ([`World::lock`]) before writing it; through a field that may
    /// be absent, inside that field's `if let Some(..)`.
    #[track_caller]
    pub fn expect<K: Kind>(&self, q: ByKey<K>, why: &str) -> K::Rec {
        here(Location::caller());
        crate::trace::note_defect(why, Location::caller());
        present(q, why)
    }

    /// Takes a lock without reading, held until the commit. What it takes (a `Lockable`):
    ///
    /// | argument | what is held |
    /// |---|---|
    /// | `K::by_key(&key)` | the record at `key`, shared; sent before the reads it protects |
    /// | `K::by_key(&key).exclusive()` | the same record, exclusively (`FOR UPDATE`) |
    /// | `K::whole()`, `K::whole().exclusive()` | every record of `K` |
    /// | `K::all_of(&owner)` | every record of `K` whose `#[group]` field is `owner`; answers a `Lock` to read and insert through |
    /// | `K::of(&owner, key)` | the record at `key` if its `#[group]` field is `owner`; answers `Option<Locked<K>>` |
    ///
    /// `all_of` and `of` are generated for a kind with a `#[granule]` field: the one field a lock
    /// on its records is keyed by. A selection is not locked here: pin it with `==` in a
    /// `world.read(K::select(..))` and its group lock is derived.
    #[track_caller]
    pub fn lock<C: Lockable>(&self, c: C) -> C::Held {
        let at = if cc::concrete() { String::new() } else { loc_text(Location::caller()) };
        c.take(at, Location::caller())
    }

    /// A part of the deed begins (the macros insert this).
    #[doc(hidden)]
    pub fn __enter(&self, part: &str) {
        if mode() == Mode::Trace {
            ENTERED.with(|e| e.borrow_mut().insert(part.to_string()));
        }
    }
}

impl<D: Deed> World<D> {
    /// The fencing relay's queuing: the target's counter lifted by one (an upsert:
    /// inserted at 1, fence 0, where absent), and the record `make` builds queued under the new
    /// number, in one write; the number is the answer. Outside every listed site: refused.
    #[deprecated(note = "this write is not indexed: call it as `world.queue(..)` inside `#[deed]` or `#[deed_part]`")]
    #[track_caller]
    pub fn queue<F: FenceRelay + CommitsIn<D::In>>(&self, target: &impl FieldValue, make: impl FnOnce(Int) -> F::Queued) -> Int
    where
        F::Queued: CommitsIn<D::In>,
    {
        self.queue_in::<F>(None, target, make, Location::caller())
    }
    #[doc(hidden)]
    #[track_caller]
    pub fn queue_at<F: FenceRelay + CommitsIn<D::In>>(&self, site: &'static Site, target: &impl FieldValue, make: impl FnOnce(Int) -> F::Queued) -> Int
    where
        F::Queued: CommitsIn<D::In>,
    {
        if mode() == Mode::Trace {
            REACHED.with(|r| r.borrow_mut().insert(site.id.to_string()));
        }
        self.queue_in::<F>(Some(site), target, make, Location::caller())
    }
    fn queue_in<F: FenceRelay>(&self, site: Option<&'static Site>, target: &impl FieldValue, make: impl FnOnce(Int) -> F::Queued, loc: &'static Location<'static>) -> Int {
        here(loc);
        register(F::INFO);
        let t = target.expr();
        let key = vec![(F::TARGET.0.to_string(), t.clone())];
        let number = match (ByKey::<F> { key: key.clone(), written: false, _p: PhantomData }).run() {
            Some(f) => f.rec_ref().read::<Int>(F::COUNTER.name) + 1,
            None => Int::lit(1),
        };
        assert!(F::INFO.fields.len() == 3, "a fencing relay's fence kind holds its target, counter and fence");
        let n = number.expr();
        let lift = Write::Set { kind: F::INFO.name.into(), key: key.clone(), sets: vec![(F::COUNTER.name.into(), n.clone())], if_absent: Some(vec![(F::TARGET.0.into(), t), (F::COUNTER.name.into(), n), (F::FENCE.name.into(), Expr::Lit(Value::Int(0)))]) };
        register(<F::Queued as Kind>::INFO);
        let queued = Write::Insert { kind: <F::Queued as Kind>::INFO.name.into(), fields: make(number.clone()).values(), same: false, on: vec![] };
        self.write_in(site, Spec { ws: vec![lift, queued] }, loc);
        number
    }

    /// The fencing relay's delivery of record `number`: above the fence (the
    /// precondition `p`, held to the commit) the fence is lifted to it and the record removed
    /// (`Landed`); at or below it the record is removed if still queued (`Overtaken`), else nothing
    /// is written (`Late`). The fence record exists for every queued record (a defect otherwise).
    #[deprecated(note = "this write is not indexed: call it as `world.lift(..)` inside `#[deed]` or `#[deed_part]`")]
    #[track_caller]
    pub fn lift<F: FenceRelay + CommitsIn<D::In>>(&self, p: impl Into<D::Precondition>, target: &impl FieldValue, number: &Int) -> Lift
    where
        F::Queued: CommitsIn<D::In>,
    {
        self.lift_in::<F>(None, p.into(), target, number, Location::caller())
    }
    #[doc(hidden)]
    #[track_caller]
    pub fn lift_at<F: FenceRelay + CommitsIn<D::In>>(&self, site: &'static Site, p: impl Into<D::Precondition>, target: &impl FieldValue, number: &Int) -> Lift
    where
        F::Queued: CommitsIn<D::In>,
    {
        if mode() == Mode::Trace {
            REACHED.with(|r| r.borrow_mut().insert(site.id.to_string()));
        }
        self.lift_in::<F>(Some(site), p.into(), target, number, Location::caller())
    }
    fn lift_in<F: FenceRelay>(&self, site: Option<&'static Site>, p: D::Precondition, target: &impl FieldValue, number: &Int, loc: &'static Location<'static>) -> Lift {
        here(loc);
        let why = format!("a queued {}'s target has its fence (the queuing writes it)", <F::Queued as Kind>::INFO.name);
        crate::trace::note_defect(&why, loc);
        let t = target.expr();
        let key = vec![(F::TARGET.0.to_string(), t.clone())];
        let fence = present(ByKey::<F> { key: key.clone(), written: false, _p: PhantomData }, &why);
        register(<F::Queued as Kind>::INFO);
        let qkey = queued_key::<F>(&t, &number.expr());
        here(loc);
        let queued = (ByKey::<F::Queued> { key: qkey.clone(), written: false, _p: PhantomData }).run();
        let remove = || Write::Delete { kind: <F::Queued as Kind>::INFO.name.into(), key: qkey.clone(), if_present: false };
        if self.precondition(p, || crate::values::cmp_ask_at(fence.rec_ref().field(F::FENCE.name), CmpOp::Lt, number.expr(), loc)) {
            let mut ws = vec![Write::Set { kind: F::INFO.name.into(), key, sets: vec![(F::FENCE.name.into(), number.expr())], if_absent: None }];
            if queued.is_some() {
                ws.push(remove());
            }
            self.write_in(site, Spec { ws }, loc);
            return Lift::Committed;
        }
        if queued.is_none() {
            return Lift::Late;
        }
        self.write_in(site, Spec { ws: vec![remove()] }, loc);
        Lift::Overtaken
    }

    /// A precondition of this deed: `world.precondition(P::Payer, || ..)`. Only the deed's own
    /// precondition list, or a shared part's nested in it (`From`), compiles (study probe m12).
    pub fn precondition<R>(&self, p: impl Into<D::Precondition>, f: impl FnOnce() -> R) -> R {
        crate::trace::precondition(p.into().name(), f)
    }

    /// `world.ensure(P::MayEnter, || cond, Code)?`: the precondition asked, refused with the code
    /// when it does not hold. The deed's `?` takes only its own rejection type, or one it converts
    /// from (a shared part's).
    pub fn ensure<E>(&self, p: impl Into<D::Precondition>, cond: impl FnOnce() -> bool, err: E) -> Result<(), E> {
        crate::trace::ensure(p.into().name(), cond, err)
    }

    /// A write made outside every site a macro listed: refused at request time. Only a
    /// write of a kind kept in the arena the deed decides in (`Commits<D::In>`).
    #[deprecated(note = "this write is not indexed: call it as `world.write(..)` inside `#[deed]` or `#[deed_part]`")]
    #[track_caller]
    pub fn write(&self, s: impl Commits<D::In, D::Rejection>) -> Written {
        self.write_in(None, s.spec(), Location::caller())
    }

    /// A listed site's write (the macros rewrite `world.write(..)` to this).
    #[doc(hidden)]
    #[track_caller]
    pub fn write_at(&self, site: &'static Site, s: impl Commits<D::In, D::Rejection>) -> Written {
        if mode() == Mode::Trace {
            REACHED.with(|r| r.borrow_mut().insert(site.id.to_string()));
        }
        self.write_in(Some(site), s.spec(), Location::caller())
    }

    /// A step owed after its mark, declared once by `O` (`crate::outbox`). Outside every
    /// listed site: refused at request time, as `write`.
    #[deprecated(note = "declare an `Effect` and call `world.send(effect, step, mark)` inside `#[deed]` or `#[deed_part]`")]
    #[allow(deprecated)]
    #[track_caller]
    pub fn outbox<O: OutboxEntry>(&self, step: impl StepWrite<O::Step>, mark: impl MarkWrite<O::Mark>) -> Written {
        self.effect_in(None, step.spec(), mark.spec(), outbox_lowered::<O>(), Location::caller())
    }

    /// A listed site's outbox entry (the macros rewrite `world.outbox::<O>(..)` to this).
    /// Its mark is named by the call, `<file:line:col>/mark`: a write of its own wherever it is written.
    #[doc(hidden)]
    #[allow(deprecated)]
    #[track_caller]
    pub fn outbox_at<O: OutboxEntry>(&self, site: &'static Site, step: impl StepWrite<O::Step>, mark: impl MarkWrite<O::Mark>) -> Written {
        self.effect_in(Some(site), step.spec(), mark.spec(), outbox_lowered::<O>(), Location::caller())
    }

    /// A step owed with no mark (`type Mark = NoMark`): the checker reports it.
    #[deprecated(note = "declare an `Effect` with `type Mark = NoMark` and call `world.send(effect, step, NoMark)` inside `#[deed]` or `#[deed_part]`")]
    #[allow(deprecated)]
    #[track_caller]
    pub fn outbox_unmarked<O: OutboxEntry<Mark = NoMark>>(&self, step: impl StepWrite<O::Step>) -> Written {
        self.effect_in(None, step.spec(), None, outbox_lowered::<O>(), Location::caller())
    }

    #[doc(hidden)]
    #[allow(deprecated)]
    #[track_caller]
    pub fn outbox_unmarked_at<O: OutboxEntry<Mark = NoMark>>(&self, site: &'static Site, step: impl StepWrite<O::Step>) -> Written {
        self.effect_in(Some(site), step.spec(), None, outbox_lowered::<O>(), Location::caller())
    }

    /// Sends `effect`: `step` is recorded with this commit and sent to the other store afterwards,
    /// and `mark` (the in-flight record, or `NoMark`) is written with the commit. Both writes are
    /// spelled here; `send` adds none. Call it inside `#[deed]` or `#[deed_part]`, which index it.
    ///
    /// ```rust,ignore
    /// world.send(
    ///     PayForBooking,
    ///     Charge::insert(Charge::new().id(req.payment).amount(req.price)),
    ///     Payment::insert(Payment::new().id(req.payment).booking(req.booking).amount(req.price)),
    /// );
    /// ```
    #[deprecated(note = "this write is not indexed: call it as `world.send(..)` inside `#[deed]` or `#[deed_part]`")]
    #[track_caller]
    pub fn send<E: Effect>(&self, effect: E, step: impl StepWrite<E::Step>, mark: impl MarkWrite<E::Mark>) {
        let _ = effect;
        self.effect_in(None, step.spec(), mark.spec(), crate::effect::lowered::<E>(), Location::caller());
    }

    /// A listed site's effect (the macros rewrite `world.send(..)` to this).
    #[doc(hidden)]
    #[track_caller]
    pub fn send_at<E: Effect>(&self, site: &'static Site, effect: E, step: impl StepWrite<E::Step>, mark: impl MarkWrite<E::Mark>) {
        let _ = effect;
        self.effect_in(Some(site), step.spec(), mark.spec(), crate::effect::lowered::<E>(), Location::caller());
    }

    /// The builder chain an effect expands to: the write, its mark, the party's lease, at-most-once
    /// and absent form, then the endings and the undo, in their order.
    fn effect_in(&self, site: Option<&'static Site>, step: Spec, mark: Option<Spec>, l: &'static Lowered, loc: &'static Location<'static>) -> Written {
        if let (Some(s), Mode::Trace) = (site, mode()) {
            REACHED.with(|r| r.borrow_mut().insert(s.id.to_string()));
        }
        let mut w = self.write_in(site, step, loc);
        if let Some(m) = mark {
            w = w.after_mark_at(m, format!("{}/mark", site_text(loc)));
        }
        // the declaration the step is written under: the export's saga (IR)
        w.party(|p| {
            p.lease_us = l.lease_us;
            p.at_most_once = l.at_most_once;
            p.absent = l.absent.clone();
            p.saga = l.saga;
            p.open = l.open;
            p.undetermined = l.undetermined;
        });
        for e in &l.endings {
            w.ending(e.clone());
        }
        w
    }

    fn write_in(&self, site: Option<&'static Site>, s: Spec, loc: &'static Location<'static>) -> Written {
        let at = if cc::concrete() { String::new() } else { site_text(loc) };
        let ws = s.ws;
        let n = ws.len();
        let mut first = usize::MAX;
        for w in ws {
            refuse_unset(&w, &at);
            check_site(site, &w, false, &at);
            let i = push_write(W { write: w, site: site.map(|s| s.id.to_string()), at: at.clone(), step: Step::Deciding, mark_of: None });
            first = first.min(i);
        }
        Written { first, n, site }
    }
}

/// A verb write, at the verbs' one site (`handles::V2_SITE`).
pub(crate) fn write_v2(site: &'static Site, s: Spec, loc: &'static Location<'static>) {
    if mode() == Mode::Trace {
        REACHED.with(|r| r.borrow_mut().insert(site.id.to_string()));
    }
    let at = if cc::concrete() { String::new() } else { site_text(loc) };
    for w in s.ws {
        refuse_unset(&w, &at);
        crate::snapshot::note_write(&w);
        check_site(Some(site), &w, false, &at);
        push_write(W { write: w, site: Some(site.id.to_string()), at: at.clone(), step: Step::Deciding, mark_of: None });
    }
}

/// The stand-in `..Default::default()` puts in a field that is not an `Option`.
pub const UNSET: &str = "unset ";

/// A write holding a field left to `..Default::default()` that has no value of its own
/// (not an `Option`): refused while tracing, naming the write's line.
fn refuse_unset(w: &Write, at: &str) {
    if mode() != Mode::Trace {
        return;
    }
    let fields: Vec<&(String, Expr)> = match w {
        Write::Insert { fields, .. } | Write::InsertAll { fields, .. } | Write::ReplaceAll { fields, .. } | Write::Message { fields, .. } | Write::Take { fields, .. } => fields.iter().collect(),
        Write::Set { sets, if_absent, .. } => sets.iter().chain(if_absent.iter().flatten()).collect(),
        _ => vec![],
    };
    if let Some(f) = fields.iter().find_map(|(_, e)| if let Expr::Input(n) = e { n.strip_prefix(UNSET) } else { None }) {
        panic!("{at}: {f} is left to `..Default::default()`, which gives only an `Option` field a value (nothing): write it");
    }
}

/// The record `q` names, asked nothing: absent at request time, a fault.
pub(crate) fn present<K: Kind>(q: ByKey<K>, why: &str) -> K::Rec {
    let name = K::INFO.name;
    if cc::concrete() {
        let k = known_key(&q.key).unwrap_or_else(|| panic!("fault: a key unknown at request time ({name})"));
        let kv = CSnap::key_vals(K::INFO, &k);
        return match cc::snap(|s| s.recs.get(&(name, kv)).cloned()) {
            Some(Some(v)) => K::Rec::from_ref(if q.written { as_written_rec(K::INFO, &q.key, cc::rec(v)) } else { cc::rec(v) }),
            Some(None) => panic!("fault: a defect: {why}"),
            None => {
                miss(Miss::Rec { kind: name.into(), key: k });
                K::Rec::from_ref(cc::empty_rec())
            }
        };
    }
    if mode() == Mode::Trace {
        note_read(ReadRef::Key { kind: name.into(), key: q.key.clone() });
    }
    let mut vals = None;
    if let (Mode::Real, Some(k)) = (mode(), known_key(&q.key)) {
        match SNAP.with(|s| s.borrow().recs.get(&(name.to_string(), key_text(&k))).cloned()) {
            Some(Some(v)) => vals = Some(v),
            Some(None) => panic!("fault: a defect: {why}"),
            None => miss(Miss::Rec { kind: name.into(), key: k }),
        }
    } else if mode() == Mode::Real {
        derived_miss(name, &q.key);
    }
    let rr = RecRef { src: Src::Rec { kind: name.into(), key: q.key.clone() }, vals, over: None };
    K::Rec::from_ref(if q.written { as_written_rec(K::INFO, &q.key, rr) } else { rr })
}

