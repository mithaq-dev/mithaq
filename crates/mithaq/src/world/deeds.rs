use super::*;
// ---------------------------------------------------------------- deeds

/// A deed's name, as its type: endings name deeds by type.
pub trait Named {
    /// The declared snake-case name of this deed.
    const NAME: &'static str;
}

/// A deed's rejections: a plain enum, `#[derive(Rejection)]`.
pub trait Rejection: Sized {
    /// All rejection variant names in declaration order.
    const VARIANTS: &'static [&'static str];
    /// Returns the variant's string code.
    fn code(&self) -> &'static str;
    /// Parses a rejection variant from its string code.
    fn from_code(c: &str) -> Option<Self>;
    /// The variant `#[enforces(G)]` names for the guarantee named `g` (`G::NAME`).
    fn of_constraint(_g: &str) -> Option<Self> {
        None
    }
}

/// The rejection of a deed that refuses nothing: `type Rejection = Never`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Never {}
impl Rejection for Never {
    const VARIANTS: &'static [&'static str] = &[];
    fn code(&self) -> &'static str {
        match *self {}
    }
    fn from_code(_: &str) -> Option<Self> {
        None
    }
}

/// A request struct passed to a deed (`#[request]`).
pub trait Request: Sized {
    /// Constructs a symbolic stand-in request for static tracing.
    fn stand_in() -> Self;
    /// The request's values, by the names their stand-ins have.
    fn inputs(&self) -> Vec<(&'static str, Expr)> {
        vec![]
    }
    /// Their types.
    fn input_tys() -> Vec<(&'static str, Ty)> {
        vec![]
    }
    /// Its lists' values per item (`FieldValue::items`).
    fn items(&self) -> Vec<(String, Value)> {
        vec![]
    }
    /// The request with each value replaced by `f(label, type, value)`, labelled by the names their
    /// stand-ins have: the differential test's generator, from the field types.
    fn remap(&self, f: &mut crate::values::Remap) -> Self;
    /// Each few-valued request value's values (an enum's variants, a flag's two, an
    /// optional one's null too), by its stand-in's name; nothing for the others (`FieldValue::domain`).
    fn domains() -> Vec<(&'static str, Vec<Value>)> {
        vec![]
    }
    /// Why this request is outside its type: a value its field's type does not
    /// have, or the contract the type declares (`#[request(contract = f)]`) broken. The runtime
    /// refuses it at the boundary, by this name, before any decision.
    fn outside_type(&self) -> Option<String> {
        None
    }
    /// The fields marked `#[logged]`, by name, with their values: all of the request a
    /// service's observer is told (`mithaq_runtime::observe`). None unless marked.
    fn logged(&self) -> Vec<(&'static str, Value)> {
        vec![]
    }
}

/// A request value outside its type's values (a few-valued type: an enum's variants, a
/// flag's two, an optional one's null too): why, by its name. `None` where it is one of them, or
/// where the type is not few-valued (an optional text's domain is its null alone: not few-valued)
/// or the value is not known.
pub fn outside_domain<C: FieldValue>(label: &str, v: &C) -> Option<String> {
    let d = C::domain();
    let x = v.expr().val()?;
    (few_valued(&d) && !d.contains(&x)).then(|| format!("{label}: {x:?} is not a value of its type"))
}

/// A domain that names a value besides null: a few-valued type's.
pub fn few_valued(d: &[Value]) -> bool {
    d.iter().any(|v| *v != Value::Null)
}

/// What a deed's type asks: the request it is (`type Req = Self`, `#[request]`), or a
/// request of another deed's or crate's, as a type of its own (`#[request(of = Req)] pub struct
/// Name(pub Req);`, transparent).
#[allow(missing_docs)]
pub trait DeedRequest: Sized + 'static {
    type Req: Request;
    fn of(req: &Self::Req) -> &Self;
}

/// A deed's preconditions: `#[derive(Clone, Copy, Preconditions)] enum <Deed>Precondition {.. }`,
/// in the spec's order. A variant's name is the precondition's in CamelCase (the report prints it
/// back in snake case); a variant holding another precondition list is a shared part's
/// preconditions, nested by `From`. `#[tolerate(..)]` and `#[on_mark(..)]` sit on the variants (on
/// the enum itself: the questions outside every precondition, `cases`).
pub trait Preconditions: Copy + 'static {
    /// Returns the snake-case name of this precondition.
    fn name(self) -> &'static str;
    /// Its preconditions' accepted gaps, in the declaration's order.
    fn anomalies() -> Vec<ToleratedAnomaly> {
        vec![]
    }
    /// Its preconditions' mark policies.
    fn policies() -> Vec<MarkPolicy> {
        vec![]
    }
}

/// The precondition list of a deed that asks none.
#[derive(Clone, Copy, Debug)]
pub enum NoPrecondition {}
impl Preconditions for NoPrecondition {
    fn name(self) -> &'static str {
        match self {}
    }
}

/// Transaction isolation level declared for a deed (`#[mithaq::deed(isolation = ..)]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Isolation {
    /// Default: Mithaq's verified `Planned` strategy (derived locks and commit-time validations).
    #[default]
    Planned,
    /// Store-level `SERIALIZABLE` isolation (SSI). Must not mix with `Planned` writers of any
    /// kind this deed reads.
    Serializable,
}

/// A deed: its request type, `#[deed] impl Deed for Req { type In; type Answer; type
/// Rejection; type Precondition; fn decide(&self, world: &World<Self>) }`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a deed",
    label = "not a `#[deed]`",
    note = "a deed is a function marked `#[deed]`, named by that function: `.done_by(confirm_payment)`, `app.run(confirm_payment, req)`"
)]
pub trait Deed: Named + DeedRequest {
    /// The arena it decides in: its world writes only kinds kept there.
    type In: Arena;
    /// Traced: `#[derive(Answer)]` on a struct or enum, or a kit value, a list, a tuple, `()`.
    type Answer: crate::answer::AnswerValue;
    /// Rejection enum returned on refusal (`#[derive(Rejection)]` or `Never`).
    type Rejection: Rejection;
    /// Precondition enum declared for this deed (`#[derive(Preconditions)]` or `NoPrecondition`).
    type Precondition: Preconditions;
    /// Tracing metadata for this deed.
    const TRACING: Tracing;
    /// `#[deed(.., idempotency_key)]`: a call may carry the client's idempotency key; its answer,
    /// or refusal, is stored under (caller, key).
    const IDEMPOTENCY_KEY: bool = false;
    /// Transaction isolation level declared for this deed (`Planned` by default).
    const ISOLATION: Isolation = Isolation::Planned;
    /// Source file path where this deed is defined.
    const FILE: &'static str;
    /// 1-based source line where this deed is declared (`0` if unknown).
    const LINE: u32 = 0;
    /// The preconditions this deed lets go stale inside their window (`#[tolerate]`).
    const ANOMALIES: &'static [ToleratedAnomaly] = &[];
    /// Its preconditions' mark policies (`#[mark_policy]`).
    fn policies() -> Vec<MarkPolicy> {
        vec![]
    }
    /// Write sites recorded by `#[deed]` / `#[deed_part]`.
    fn sites() -> Vec<&'static Site>;
    /// Executes the deed's decision logic against `world`.
    fn decide(&self, world: &World<Self>) -> Result<Self::Answer, Self::Rejection>;
    /// Every accepted gap: its preconditions' (`Self::Precondition`), then the deed's own (written
    /// values, references), made once per deed.
    fn all_anomalies() -> &'static [ToleratedAnomaly] {
        use std::any::TypeId;
        use std::collections::HashMap;
        use std::sync::Mutex;
        static ALL: Mutex<Option<HashMap<TypeId, &'static [ToleratedAnomaly]>>> = Mutex::new(None);
        let mut m = ALL.lock().unwrap();
        *m.get_or_insert_with(HashMap::new).entry(TypeId::of::<Self>()).or_insert_with(|| {
            let mut v = Self::Precondition::anomalies();
            v.extend(Self::ANOMALIES.iter().cloned());
            Box::leak(v.into_boxed_slice())
        })
    }
    /// Every mark policy: its preconditions', then the deed's own.
    fn all_policies() -> Vec<MarkPolicy> {
        let mut v = Self::Precondition::policies();
        v.extend(Self::policies());
        v
    }
    /// How the relay builds this deed's request when an effect it ends ends: `Some` where the
    /// request implements [`FromEnded`](crate::hooks::FromEnded) (`#[deed]` finds it), else `None`.
    #[doc(hidden)]
    fn from_ended() -> Option<fn(&crate::hooks::Ended) -> Option<Self::Req>> {
        None
    }
    /// The decision over the request as the caller holds it.
    /// On a path that writes, the reads its answer's fields come from are noted.
    fn decide_req(req: &Self::Req) -> Result<Self::Answer, Self::Rejection> {
        let r = Self::of(req).decide(&World::new());
        if let Ok(a) = &r {
            let f = Self::FILE.rsplit_once("src/").map(|(_, r)| r).unwrap_or(Self::FILE);
            crate::answer::note_answer(a, f);
        }
        r
    }
}

/// A deed named by an ending and not ported to mithaq.
#[macro_export]
macro_rules! named_deed {
    ($($ty:ident = $name:literal),* $(,)?) => {$(
        pub struct $ty;
        impl $crate::Named for $ty { const NAME: &'static str = $name; }
    )*};
}

/// `#[tolerate(precondition = coupon_has_a_use_left, rule = "", because = "..")]` on a deed. With
/// `kinds`, only what writes of those kinds do to the precondition is let go.
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct ToleratedAnomaly {
    pub precondition: &'static str,
    /// Empty: the whole precondition. Otherwise only these kinds' writes are let go.
    pub kinds: &'static [&'static str],
    /// The world rule the gap belongs to (a guarantee with this rule is then tolerated, not kept).
    pub rule: Option<&'static str>,
    pub because: &'static str,
    /// `None` for a precondition or a written value.
    pub reference: Option<RefAnomaly>,
}

/// Kernel the `ReferenceGap`: `#[tolerate]`. The field's value is declared as the written values
/// are; its target is declared, with no default.
#[derive(Debug, Clone, Copy)]
#[allow(missing_docs)]
pub struct RefAnomaly {
    /// The kind the field names (from the field's type, `Key<K>` or `Option<Key<K>>`).
    pub to: &'static str,
    pub keep: StoredBy,
}

/// What a deed promises of the record a tolerated reference names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredBy {
    /// `MayBeGone`: nothing is promised of it at the commit.
    MayBeGone,
    /// `Kept(KeeperRule)`: the store refuses a write naming a record it does not hold (a foreign
    /// key); the checker finds that rule in the deciding keeper's offer, or refuses the deed.
    Store,
}

/// Schema-level reference policy declared once on a kind's field (`#[reference(to = K, enforced)]`
/// or `#[reference(to = K, may_be_gone)]`), eliminating per-deed `#[tolerate(reference = ..)]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefPolicy {
    /// The kind declaring the reference field.
    pub kind: &'static str,
    /// The field holding the referenced key.
    pub field: &'static str,
    /// The referenced target kind.
    pub target: &'static str,
    /// Whether the store enforces the reference (`StoredBy::Store`) or the target may be gone.
    pub keep: StoredBy,
}

#[diagnostic::on_unimplemented(
    message = "`{Self}` holds no key, so its field is no reference",
    label = "not a field holding a key",
    note = "`#[tolerate(reference = Kind::field, ..)]` names a field of type `Key<K>` or `Option<Key<K>>`; a plain written value is `written = Kind, fields = [..]`"
)]
pub trait RefTo {
    const TO: &'static str;
}
impl<K: Kind, P> RefTo for Key<K, P> {
    const TO: &'static str = K::INFO.name;
}
impl<T: RefTo> RefTo for Option<T> {
    const TO: &'static str = T::TO;
}
/// The name of the kind a reference field points to (`reference = Order::room_id` names `Room`).
/// A field that holds no key does not compile.
pub const fn reference_to<K, T: RefTo>(_: Field<K, T>) -> &'static str {
    T::TO
}

#[allow(missing_docs)]
impl ToleratedAnomaly {
    /// A written value's gap ( `WrittenGap`): `#[tolerate(written = Kind,
    /// fields = [f, ..], ..)]` names its precondition `value of Kind.f`, and covers the value questions
    /// of that field at every site (`value of Kind.f (file.rs:n)`).
    pub fn written(&self) -> Option<&'static str> {
        self.precondition.strip_prefix("value of ")
    }
    /// A question of this precondition (`None`: asked outside every precondition, the case selection, which
    /// the kit names `cases`, as `#[mark_policy(precondition = cases)]` does).
    pub fn covers_precondition(&self, p: Option<&str>) -> bool {
        match p {
            Some(l) => self.covers(l),
            None => self.precondition == "cases",
        }
    }
    /// Does this gap cover a question of this precondition (or written value) label?
    pub fn covers(&self, label: &str) -> bool {
        label == self.precondition
            || (self.written().is_some() && label.strip_prefix(self.precondition).is_some_and(|r| r.starts_with(" (")))
            // an answer field's gap covers its reads, and a nested answer's fields
            || (self.answer().is_some() && label.strip_prefix(self.precondition).is_some_and(|r| r.starts_with(" (") || r.starts_with('.')))
    }
    /// An answer field's gap ( `PayloadGap`): `#[tolerate(answer =
    /// [Answer::field, ..], ..)]` names its precondition `answer Answer.field`.
    pub fn answer(&self) -> Option<&'static str> {
        self.precondition.strip_prefix(crate::answer::ANSWER)
    }
}

/// The gap a question falls under: every precondition the decision asked it through accepts
/// one (a question asked outside every precondition, or by a precondition without a gap, is guarded). The
/// kinds let go are those every such gap lets go (empty: every kind).
pub fn anomaly_for<'g>(gaps: &'g [ToleratedAnomaly], a: &Asked) -> Option<(Vec<&'g ToleratedAnomaly>, Vec<&'static str>)> {
    let mut found: Vec<&ToleratedAnomaly> = Vec::new();
    // `None`: every kind let go so far
    let mut kinds: Option<Vec<&'static str>> = None;
    for p in a.preconditions() {
        let g = gaps.iter().find(|g| g.covers_precondition(p))?;
        if !g.kinds.is_empty() {
            kinds = Some(match kinds {
                None => g.kinds.to_vec(),
                Some(k) => k.into_iter().filter(|x| g.kinds.contains(x)).collect(),
            });
        }
        if !found.iter().any(|f| std::ptr::eq(*f, g)) {
            found.push(g);
        }
    }
    match kinds {
        None => Some((found, vec![])),
        Some(k) if k.is_empty() => None,
        Some(k) => Some((found, k)),
    }
}

/// A constraint: a property of every record of a kind, kept by every write (`impl ConstraintDef`). The
/// kernel's `Clause { test: After(..), code }` (Lean `Kernel.World.Constraint`).
#[allow(missing_docs)]
pub struct Constraint {
    pub name: &'static str,
    pub on: &'static KindInfo,
    pub refuses: &'static str,
    /// The world rule it states (`rule = ""`): a deed's accepted gap of that rule makes it
    /// tolerated, not kept.
    pub rule: Option<&'static str>,
    pub at: String,
    pub test: fn(RecRef, &World) -> bool,
}

/// Frozen oracle compiles against the old name.
#[doc(hidden)]
pub type Guarantee = Constraint;

/// A declared record-level constraint (`impl ConstraintDef`).
pub trait ConstraintDef {
    /// The record kind this constraint checks.
    type On: Kind;
    /// Its name (snake_case), the constraint's identity.
    const NAME: &'static str;
    /// The rejection code name emitted when this constraint fails.
    const REFUSES: &'static str;
    /// Checks whether record `r` satisfies this constraint in `world`.
    fn holds(r: &<Self::On as Kind>::Rec, world: &World) -> bool;
    /// Returns the runtime constraint descriptor.
    #[track_caller]
    fn def() -> Constraint {
        let loc = core::panic::Location::caller();
        let file = loc.file();
        let rel = file.rsplit_once("src/").map(|(_, r)| r).unwrap_or(file);
        Constraint {
            name: Self::NAME,
            on: <Self::On as Kind>::INFO,
            refuses: Self::REFUSES,
            rule: None,
            at: format!("{rel}:{}", loc.line()),
            test: |r, w| Self::holds(&<<Self::On as Kind>::Rec as crate::__private::FromRef>::from_ref(r), w),
        }
    }
}

/// `#[enforces(G)]` on a rejection's variant: the value this deed answers when constraint
/// `G`'s clause rejects its commit. The runtime builds it from the guarantee (`of_guarantee`),
/// never from the code's text.
pub trait Enforces<G: ConstraintDef>: Rejection {
    /// Returns the rejection variant enforcing constraint `G`.
    fn rejection() -> Self;
}

