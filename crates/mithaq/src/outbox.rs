//! An outbox entry, declared once by type: what a deed owes after its request (a step at another
//! party, its mark, its lease, how it ends, how it is undone) is an `impl OutboxEntry`, and every
//! site writes it with `world.outbox::<Step>(write, mark)` (`world.outbox_unmarked::<Step>(write)`
//! for a step with no mark). The `Written` builder (`.after_mark(..).ended_by(..)`) stays
//! underneath: `outbox` calls it with what the type says, so the trace and the checker see what
//! they saw. Invalid combinations are compile errors: a compensation on a bound while driving
//! forward, an ending by observation of a step that is not driven forward, a mark of another kind,
//! or a missing absent form (there is no default).

use crate::model::{Absent, Ending};
use crate::values::{Duration, Instant};
use crate::world::{Kind, Named, SetSpec, Spec};
use std::marker::PhantomData;

/// What an observer does on finding no act at the party: declared,
/// with no default.
pub trait AbsentForm {
    /// The absent form descriptor, or `None` if undeclared.
    const FORM: Option<Absent>;
}
/// Asked again after the lease, never compensated on absent.
pub struct ForwardRecovery;
/// The first of the call and its tombstone to land refuses the other.
pub struct Tombstone;
/// No first commit after the request's deadline, in seconds.
pub struct Deadline<const SECONDS: i64>;
/// Written out where a design has not chosen its form: the checker refuses such a step where it
/// can be compensated (kernel `observed::an_undeclared_absent_form_is_refused`), as it refused the
/// chain without `.absent(..)`. Never a default: it is spelled at the declaration.
pub struct Undeclared;
impl AbsentForm for ForwardRecovery {
    const FORM: Option<Absent> = Some(Absent::DriveForward);
}
impl AbsentForm for Tombstone {
    const FORM: Option<Absent> = Some(Absent::Tombstone);
}
impl<const S: i64> AbsentForm for Deadline<S> {
    const FORM: Option<Absent> = Some(Absent::Deadline(S * 1_000_000));
}
impl AbsentForm for Undeclared {
    const FORM: Option<Absent> = None;
}

/// Completed by deed `D` observing the party (no bound: only a step driven forward waits for it).
pub struct Observed<D>(PhantomData<D>);
/// Completed by deed `D` within `SECONDS`.
pub struct Within<D, const SECONDS: i64>(PhantomData<D>);
/// Compensated by deed `D` only on the party's definite rejection or a partial outcome.
pub struct OnRejection<D>(PhantomData<D>);
/// Compensated by deed `D` within `SECONDS` (so also on absent).
pub struct Compensated<D, const SECONDS: i64>(PhantomData<D>);
/// Never compensated.
pub struct NotCompensated;
/// No undetermined ending declared for an outbox entry.
///
/// ```rust,ignore
/// # use mithaq::prelude::*;
/// # fn check() {
/// fn require_none<U: UndeterminedUnder<ForwardRecovery>>() {}
/// require_none::<NotUndetermined>();
/// # }
/// ```
pub struct NotUndetermined;

/// The undetermined ending permitted for an outbox entry whose absent form is `A`.
///
/// Implemented by [`NotUndetermined`] and [`Within<D, SECONDS>`].
///
/// ```rust,ignore
/// # use mithaq::prelude::*;
/// # struct MarkTimeout;
/// # impl mithaq::Named for MarkTimeout { const NAME: &'static str = "mark_timeout"; }
/// # fn check() {
/// fn require_within<U: UndeterminedUnder<ForwardRecovery>>() {}
/// require_within::<Within<MarkTimeout, 86400>>();
/// # }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid undetermined ending under absent form `{A}`",
    note = "use `NotUndetermined` or `Within<Deed, SECONDS>`"
)]
pub trait UndeterminedUnder<A> {
    /// Returns the undetermined deed name and bound in seconds, if declared.
    fn undetermined() -> Option<(&'static str, i64)>;
}
impl<A> UndeterminedUnder<A> for NotUndetermined {
    fn undetermined() -> Option<(&'static str, i64)> {
        None
    }
}
impl<A, D: Named, const S: i64> UndeterminedUnder<A> for Within<D, S> {
    fn undetermined() -> Option<(&'static str, i64)> {
        Some((D::NAME, S))
    }
}

/// An ending valid under absent form `A`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no ending of a step whose absent form is `{A}`",
    note = "an ending observed carries no bound, so it ends only a step driven forward; otherwise name its bound: `Within<D, SECONDS>`"
)]
pub trait EndingUnder<A> {
    /// Returns the ending descriptor.
    fn ending() -> Ending;
}
impl<D: Named> EndingUnder<ForwardRecovery> for Observed<D> {
    fn ending() -> Ending {
        Ending { completion: true, deed: D::NAME.into(), within_us: 0, observed: true }
    }
}
impl<A, D: Named, const S: i64> EndingUnder<A> for Within<D, S> {
    fn ending() -> Ending {
        Ending { completion: true, deed: D::NAME.into(), within_us: S * 1_000_000, observed: false }
    }
}

/// The step's endings, in their order.
pub trait EndingsUnder<A> {
    /// Returns the list of ending descriptors.
    fn endings() -> Vec<Ending>;
}
impl<A, E1: EndingUnder<A>> EndingsUnder<A> for (E1,) {
    fn endings() -> Vec<Ending> {
        vec![E1::ending()]
    }
}
impl<A, E1: EndingUnder<A>, E2: EndingUnder<A>> EndingsUnder<A> for (E1, E2) {
    fn endings() -> Vec<Ending> {
        vec![E1::ending(), E2::ending()]
    }
}
impl<A, E1: EndingUnder<A>, E2: EndingUnder<A>, E3: EndingUnder<A>> EndingsUnder<A> for (E1, E2, E3) {
    fn endings() -> Vec<Ending> {
        vec![E1::ending(), E2::ending(), E3::ending()]
    }
}

/// A compensation valid under absent form `A`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no compensation of a step whose absent form is `{A}`",
    note = "a step driven forward is compensated only on the party's definite rejection (`OnRejection<D>`); compensating on absent needs `Tombstone` or `Deadline`"
)]
pub trait CompensationUnder<A> {
    /// Returns the compensation descriptor, if any.
    fn compensation() -> Option<Ending>;
}
impl<A> CompensationUnder<A> for NotCompensated {
    fn compensation() -> Option<Ending> {
        None
    }
}
impl<A: AbsentForm, D: Named> CompensationUnder<A> for OnRejection<D> {
    fn compensation() -> Option<Ending> {
        Some(Ending { completion: false, deed: D::NAME.into(), within_us: 0, observed: true })
    }
}
fn undone<D: Named>(s: i64) -> Option<Ending> {
    Some(Ending { completion: false, deed: D::NAME.into(), within_us: s * 1_000_000, observed: false })
}
impl<D: Named, const S: i64> CompensationUnder<Tombstone> for Compensated<D, S> {
    fn compensation() -> Option<Ending> {
        undone::<D>(S)
    }
}
impl<D: Named, const S: i64, const T: i64> CompensationUnder<Deadline<T>> for Compensated<D, S> {
    fn compensation() -> Option<Ending> {
        undone::<D>(S)
    }
}
impl<D: Named, const S: i64> CompensationUnder<Undeclared> for Compensated<D, S> {
    fn compensation() -> Option<Ending> {
        undone::<D>(S)
    }
}

pub use crate::effect::NoMark;

/// One outbox entry, declared once. Deprecated: declare an [`Effect`](crate::hooks::Effect) and
/// send it with `world.send(effect, step, mark)`; kept for one release.
#[deprecated(note = "declare an `Effect` (`impl Effect for X { type Step; type Mark; fn plan(..) }`) and send it with `world.send(X, step, mark)`")]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a declared `OutboxEntry`",
    label = "implement `OutboxEntry` for `{Self}` with `Step`, `Mark`, `Absent`, `EndedBy`, `CompensatedBy`, and `UndeterminedBy`"
)]
pub trait OutboxEntry: 'static {
    /// The kind written at the party (in another arena).
    type Step: Kind;
    /// The kind of the mark written with the deciding message, or `NoMark`.
    type Mark;
    /// How an observer handles an absent remote act.
    type Absent: AbsentForm;
    /// Tuple of endings that may complete this outbox entry.
    type EndedBy: EndingsUnder<Self::Absent>;
    /// Compensation deed for this outbox entry, or `NotCompensated`.
    type CompensatedBy: CompensationUnder<Self::Absent>;
    /// The scheduled deed that ends an instance still open
    /// after the bound as **undetermined** (needs an operator; no effect at the party), and the
    /// bound in seconds, or [`NotUndetermined`]. A later completion or compensation is still permitted.
    type UndeterminedBy: UndeterminedUnder<Self::Absent>;
    /// The mark is a lease of this length, if it is one.
    const LEASE: Option<Duration> = None;
    /// The party acts at most once per key.
    const AT_MOST_ONCE: bool = false;
    /// The mark's fields whose absence keeps an instance open (every one absent: open); empty: the
    /// mark form. Each an optional field of `Mark`.
    ///
    /// ```rust,ignore
    /// # use mithaq::prelude::*;
    /// # pub struct Records; impl mithaq::Arena for Records { const NAME: &'static str = "Records"; }
    /// # #[kind(arena = Records, ids = caller_supplied)]
    /// # pub struct MarkRec { #[key] pub id: Key<MarkRec>, pub completed_at: Option<Instant> }
    /// const OPEN_WHILE_ABSENT: &'static [FieldName<MarkRec>] = &[
    /// MarkRec::completed_at.erase(),
    /// ];
    /// # fn main() {}
    /// ```
    const OPEN_WHILE_ABSENT: &'static [crate::values::FieldName<Self::Mark>] = &[];

    /// When the lease taken at `at` runs out.
    fn lease_ends(at: Instant) -> Instant {
        at + Self::LEASE.expect("the outbox entry declares no lease")
    }
}

/// What an `OutboxEntry` lowers to, once per type: the values `world.send` takes from a plan.
#[allow(deprecated)]
pub(crate) fn outbox_lowered<O: OutboxEntry>() -> &'static crate::effect::Lowered {
    crate::effect::Lowered::cached(std::any::TypeId::of::<O>(), || crate::effect::Lowered {
        saga: std::any::type_name::<O>().rsplit("::").next().unwrap_or(""),
        lease_us: O::LEASE.map(|l| l.constant_us()),
        at_most_once: O::AT_MOST_ONCE,
        absent: <O::Absent as AbsentForm>::FORM,
        open: if O::OPEN_WHILE_ABSENT.is_empty() { &[] } else { Box::leak(O::OPEN_WHILE_ABSENT.iter().map(|f| f.0).collect::<Vec<_>>().into_boxed_slice()) },
        undetermined: <O::UndeterminedBy as UndeterminedUnder<O::Absent>>::undetermined(),
        endings: <O::EndedBy as EndingsUnder<O::Absent>>::endings().into_iter().chain(<O::CompensatedBy as CompensationUnder<O::Absent>>::compensation()).collect(),
    })
}

/// A write of kind `K`, as the kind's constructors make it (`K::insert(..)`, `K::delete_if_present(..)`).
pub struct SpecOf<K>(pub(crate) Spec, PhantomData<K>);
impl<K> SpecOf<K> {
    /// Wraps a raw `Spec` as a typed `SpecOf<K>`.
    pub fn new(s: Spec) -> Self {
        SpecOf(s, PhantomData)
    }
}
impl<K> From<SpecOf<K>> for Spec {
    fn from(s: SpecOf<K>) -> Spec {
        s.0
    }
}

/// The step as written: a write of the step's kind.
#[diagnostic::on_unimplemented(
    message = "the effect sends a write of `{K}`, not `{Self}`",
    label = "not a write of the step's kind `{K}`",
    note = "the effect declares the kind written at the other store (`type Step = {K}`)"
)]
pub trait StepWrite<K> {
    /// Extracts the underlying write specification.
    fn spec(self) -> Spec;
}
/// The mark as written: an insert or a change of a record of the mark's kind, or `NoMark`.
#[diagnostic::on_unimplemented(
    message = "the effect's in-flight record is a write of `{K}`, not `{Self}`",
    label = "not a write of the mark's kind `{K}`",
    note = "the effect declares its mark's kind (`type Mark = {K}`); an effect with no in-flight record takes `NoMark`"
)]
pub trait MarkWrite<K> {
    /// Extracts the underlying write specification; `None` for `NoMark`.
    fn spec(self) -> Option<Spec>;
}
impl<K: Kind> StepWrite<K> for SpecOf<K> {
    fn spec(self) -> Spec {
        self.0
    }
}
impl<K: Kind> StepWrite<K> for SetSpec<K> {
    fn spec(self) -> Spec {
        self.into()
    }
}
/// A replace of a record at another store (`File::put(..)`, `File::at(k).set(..)`): the step
/// overwrites the record at its key (an object store's `PUT`).
impl<K: Kind> StepWrite<K> for crate::schema::SetSpec<K> {
    fn spec(self) -> Spec {
        self.into()
    }
}
impl<K: Kind> MarkWrite<K> for SpecOf<K> {
    fn spec(self) -> Option<Spec> {
        Some(self.0)
    }
}
impl<K: Kind> MarkWrite<K> for SetSpec<K> {
    fn spec(self) -> Option<Spec> {
        Some(self.into())
    }
}
impl MarkWrite<NoMark> for NoMark {
    fn spec(self) -> Option<Spec> {
        None
    }
}

/// How the relay saw an effect end: what it gives an ending deed's request ([`FromEnded`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndedAs {
    /// The other store made the step (or had made it, under the same key).
    Landed,
    /// The other store definitely refused the step, and why.
    Rejected(String),
    /// A bounded ending's bound came (`Within`, `Compensated`) with the step unanswered: only
    /// after `nothing_to_undo()`. After another answer to silence the relay asks the store first,
    /// and an ending at a bound on an answered step is given that answer (`Landed`, `Rejected`).
    AtBound,
    /// The undetermined ending's bound came with the instance still open (`UndeterminedBy`).
    Stuck,
}

/// What the relay knows when it runs an ending deed: the instance's mark key, how it ended, and
/// the relay's clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    /// How it ended.
    pub outcome: EndedAs,
    /// The mark's key as recorded with the step (one pair per key field).
    pub mark: Vec<(String, crate::Value)>,
    /// The relay's clock when it ended, in microseconds since the Unix epoch.
    pub at_us: i64,
}

impl Ended {
    /// The mark's key, where it is one field, as `T` (a payment's `PaymentId`). `None` where the key
    /// has several fields or is not a `T`.
    pub fn key<T: crate::Stored>(&self) -> Option<T::Owned> {
        match &self.mark[..] {
            [(_, v)] => T::from_value(v),
            _ => None,
        }
    }

    /// The relay's clock when it ended.
    pub fn at(&self) -> crate::Instant {
        crate::Instant(self.at_us)
    }
}

/// A request the relay can build for an ending deed: implement it on the deed's request type, and
/// the relay (`app.relay()`) runs the deed where an effect's plan names it. An ending deed whose request
/// does not implement it is left to the application (a webhook handler calls
/// `app.run(confirm_payment, req)`).
///
/// ```rust,ignore
/// impl FromEnded for ConfirmPayment {
///     fn from_ended(e: &Ended) -> Option<Self> {
///         Some(ConfirmPayment { payment: e.key::<PaymentId>()?, at: e.at() })
///     }
/// }
/// ```
pub trait FromEnded: Sized {
    /// The request, or `None` where this ending cannot be built from `e` (the relay then leaves it
    /// to the application).
    fn from_ended(e: &Ended) -> Option<Self>;
}

/// `#[deed]`'s probe for [`FromEnded`] on a request type: `(&&EndedProbe::<R>::NEW).from_ended_fn()`
/// picks [`ViaFromEnded`] where `R: FromEnded` and [`NotFromEnded`] otherwise (method lookup
/// tries `&&EndedProbe` before `&EndedProbe`). Rust has no specialization; this needs a concrete `R`.
#[doc(hidden)]
pub struct EndedProbe<R>(PhantomData<R>);
impl<R> EndedProbe<R> {
    pub const NEW: Self = EndedProbe(PhantomData);
}
#[doc(hidden)]
pub trait ViaFromEnded<R> {
    fn from_ended_fn(&self) -> Option<fn(&Ended) -> Option<crate::Req<R>>>;
}
impl<R: FromEnded + crate::Request + 'static> ViaFromEnded<R> for &EndedProbe<R> {
    fn from_ended_fn(&self) -> Option<fn(&Ended) -> Option<crate::Req<R>>> {
        Some(|e| R::from_ended(e).map(crate::Req::new))
    }
}
#[doc(hidden)]
pub trait NotFromEnded<R> {
    fn from_ended_fn(&self) -> Option<fn(&Ended) -> Option<crate::Req<R>>>;
}
impl<R> NotFromEnded<R> for EndedProbe<R> {
    fn from_ended_fn(&self) -> Option<fn(&Ended) -> Option<crate::Req<R>>> {
        None
    }
}
