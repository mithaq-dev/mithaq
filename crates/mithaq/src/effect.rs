//! An effect in another store, declared once by type: `impl Effect for PayForBooking` names the
//! write sent there (`Step`), the record here that says it is in flight (`Mark`), and a short
//! plan: what to do when the other store gives no answer, and which deeds end it. A deed sends it
//! with `world.send(PayForBooking, step, mark)`.
//!
//! ```rust,ignore
//! pub struct PayForBooking;
//! impl Effect for PayForBooking {
//!     type Step = Charge;   // a kind kept in the other store
//!     type Mark = Payment;  // the in-flight record here, or `NoMark`
//!     fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
//!         e.keep_asking(Duration::from_secs(30))
//!             .open_while_absent(Payment::settled_at)
//!             .done_by(confirm_payment)
//!             .undone_on_rejection_by(cancel_unpaid_booking)
//!             .stuck_after(Duration::from_secs(86_400), flag_stuck)
//!     }
//! }
//! ```
//!
//! The plan is a chain and nothing else: it runs with no request, once per effect. Invalid plans
//! are compile errors with a plain message: asking again at a store not declared `once_per_key`,
//! a plan with no ending, an undo after `nothing_to_undo()`, an undo on silence while keeping
//! asking, an ending that is not a deed. It lowers to what the `Written` builder took before
//! (`.after_mark(..).leased(..).absent(..)`), so the export is unchanged.

use crate::model::{Absent, Ending};
use crate::world::{Arena, Deed, Kind};
use std::any::TypeId;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Mutex;
use std::time::Duration;

/// One effect in another store, declared once: what is sent, what marks it in flight, and its
/// plan. A deed sends it with `world.send(effect, step, mark)`.
///
/// ```rust
/// use std::time::Duration;
/// use mithaq::hooks::{Effect, Planned, Unplanned};
/// use mithaq::prelude::*;
///
/// #[store(keeper = postgres)]
/// pub struct Records;
/// #[store(keeper = gateway, once_per_key)]
/// pub struct Payments;
///
/// # #[derive(Stored, Clone, Debug, PartialEq, Eq)]
/// # pub struct PaymentId(pub String);
/// #[kind(in = Records, stored_as = "payments", ids = natural)]
/// pub struct Payment { #[key] pub id: PaymentId, pub amount: i64, pub settled_at: Option<Instant> }
/// #[kind(in = Payments, ids = natural)]
/// pub struct Charge { #[key] pub id: PaymentId, pub amount: i64 }
///
/// pub struct PayForBooking;
/// impl Effect for PayForBooking {
///     type Step = Charge;
///     type Mark = Payment;
///     fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
///         e.keep_asking(Duration::from_secs(30))
///             .open_while_absent(Payment::settled_at)
///             .done_by(confirm_payment)
///     }
/// }
///
/// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
/// # pub enum Refuse { NoPayment }
/// # #[derive(Request)]
/// # pub struct Pay { pub payment: PaymentId, pub amount: i64 }
/// #[deed]
/// pub fn pay(world: &World<Records>, req: Pay) -> Result<(), Refuse> {
///     world.send(
///         PayForBooking,
///         Charge::insert(Charge::new().id(req.payment).amount(req.amount)),
///         Payment::insert(Payment::new().id(req.payment).amount(req.amount)),
///     );
///     Ok(())
/// }
/// # #[derive(Request)]
/// # pub struct Confirm { pub payment: PaymentId, pub at: Instant }
/// #[deed]
/// pub fn confirm_payment(world: &World<Records>, req: Confirm) -> Result<(), Refuse> {
///     let p = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
///     world.update(p, |p| p.settled_at.set(req.at));
///     Ok(())
/// }
/// # app! { pub Records { kinds: [Payment, Charge], deeds: [pay, confirm_payment] } }
/// # fn main() { let _ = Records::catalog(); }
/// ```
pub trait Effect: Sized + 'static {
    /// The kind written at the other store (`Charge`, kept at `Payments`).
    type Step: Kind;
    /// The record here written with the decision, that says the effect is in flight; or
    /// [`NoMark`].
    type Mark: 'static;
    /// What happens when the other store gives no answer, and the deeds that end it: a chain
    /// starting from `e`, and nothing else.
    fn plan(e: Unplanned<Self>) -> impl Planned<Self>;
}

/// No in-flight record: `type Mark = NoMark`, sent as `world.send(RemoveFile, step, NoMark)`.
/// The instance ends when the step lands.
///
/// ```rust,ignore
/// world.send(RemoveFile, File::delete_if_present(key), NoMark);
/// ```
pub struct NoMark;

/// The plan before its first word: what to do when the other store gives no answer. There is no
/// default.
///
/// ```rust,ignore
/// fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
///     e.keep_asking(Duration::from_secs(30)).done_by(confirm_payment)
/// }
/// ```
pub struct Unplanned<E>(PhantomData<E>);

/// A plan under way: `E` the effect, `S` its answer to silence, `N` whether it names an ending
/// yet. Made by [`Unplanned`]'s four words.
///
/// ```rust,ignore
/// e.give_up_after(Duration::from_secs(900))
///     .done_within(Duration::from_secs(3600), payment_seen)
///     .undone_within(Duration::from_secs(3600), release_seat)
/// ```
pub struct Plan<E, S, N> {
    lowered: Lowered,
    open: Vec<&'static str>,
    undo: Option<Ending>,
    _p: PhantomData<fn() -> (E, S, N)>,
}

/// Answer to silence: ask again (`keep_asking`).
pub struct KeepAsking;
/// Answer to silence: no first commit after a deadline (`give_up_after`).
pub struct GiveUp;
/// Answer to silence: a cancel races the step (`cancel_first`).
pub struct CancelFirst;
/// Answer to silence: none, nothing is undone (`nothing_to_undo`).
pub struct NothingToUndo;
/// A plan that names no ending yet.
pub struct NoEnding;
/// A plan that names an ending.
pub struct Ends;

/// A store that acts at most once per key: generated by `#[store(.., once_per_key)]`.
///
/// ```rust,ignore
/// #[store(keeper = gateway, once_per_key)]
/// pub struct Payments;
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared to act at most once per key, so asking it again could act twice",
    label = "`.keep_asking(..)` re-sends the step until the store answers",
    note = "if the store deduplicates by key, declare it: `#[store(.., once_per_key)]`; otherwise choose `.give_up_after(..)` or `.cancel_first()`"
)]
pub trait OncePerKey: Arena {}

/// A store that makes no first commit after a request's deadline: generated by
/// `#[store(.., honours_deadline)]`.
///
/// ```rust,ignore
/// #[store(keeper = gateway, honours_deadline)]
/// pub struct PaymentLinks;
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared to honour a deadline, so giving up could undo what it still does",
    label = "`.give_up_after(..)` treats the step as not done once the deadline passed",
    note = "if the store makes no first commit after a request's deadline, declare it: `#[store(.., honours_deadline)]`; otherwise choose `.keep_asking(..)` or `.cancel_first()`"
)]
pub trait HonoursDeadline: Arena {}

/// A store where a cancel by the key refuses a later create with that key: generated by
/// `#[store(.., cancel_wins)]`.
///
/// ```rust,ignore
/// #[store(keeper = gateway, cancel_wins)]
/// pub struct Payments;
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared to let a cancel win, so a cancel could land after the step",
    label = "`.cancel_first()` relies on the cancel refusing a later step with the same key",
    note = "if a cancel by the key refuses a later create, declare it: `#[store(.., cancel_wins)]`; otherwise choose `.keep_asking(..)` or `.give_up_after(..)`"
)]
pub trait CancelWins: Arena {}

/// An answer to silence that may undo (every one but `nothing_to_undo`).
#[diagnostic::on_unimplemented(
    message = "this effect was declared with `.nothing_to_undo()`, and names an undo",
    label = "an undo needs to know what happens when the store gives no answer",
    note = "start the plan with `.keep_asking(..)`, `.give_up_after(..)` or `.cancel_first()` instead"
)]
pub trait MayUndo {}
impl MayUndo for KeepAsking {}
impl MayUndo for GiveUp {}
impl MayUndo for CancelFirst {}

/// An answer to silence that may undo on silence too (not `keep_asking`).
#[diagnostic::on_unimplemented(
    message = "an effect that keeps asking is never undone on silence",
    label = "`undone_within` would also undo where the store only gave no answer",
    note = "the store may have acted: undo only on its definite rejection, `.undone_on_rejection_by(deed)`; or choose `.give_up_after(..)` / `.cancel_first()`"
)]
pub trait UndoesOnSilence {}
impl UndoesOnSilence for GiveUp {}
impl UndoesOnSilence for CancelFirst {}

/// An answer to silence under which an ending may wait with no bound (only `keep_asking`).
#[diagnostic::on_unimplemented(
    message = "an ending with no bound needs `.keep_asking(..)`",
    label = "`done_by` waits for the store's answer however long it takes",
    note = "name a bound: `.done_within(duration, deed)`"
)]
pub trait WaitsUnbounded {}
impl WaitsUnbounded for KeepAsking {}

/// An ending deed decides in the store that keeps the effect's in-flight record (it writes it).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not kept where this ending deed decides",
    note = "an ending writes the in-flight record, so it is a deed of that record's store"
)]
pub trait MarkedIn<A> {}
impl<K: Kind> MarkedIn<K::Arena> for K {}
impl<A> MarkedIn<A> for NoMark {}

/// The values a plan lowers to: what `world.send` gives the `Written` builder.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lowered {
    pub saga: &'static str,
    pub lease_us: Option<i64>,
    pub at_most_once: bool,
    pub absent: Option<Absent>,
    pub open: &'static [&'static str],
    pub undetermined: Option<(&'static str, i64)>,
    /// The completions in call order, then the undo.
    pub endings: Vec<Ending>,
}

impl Lowered {
    /// `make()` once per declaration type: its open fields are leaked once, not per request.
    pub(crate) fn cached(t: TypeId, make: impl FnOnce() -> Lowered) -> &'static Lowered {
        static ALL: Mutex<Option<HashMap<TypeId, &'static Lowered>>> = Mutex::new(None);
        let mut m = ALL.lock().unwrap_or_else(|e| e.into_inner());
        m.get_or_insert_with(HashMap::new).entry(t).or_insert_with(|| Box::leak(Box::new(make())))
    }
}

/// A finished plan: one that names an ending.
#[diagnostic::on_unimplemented(
    message = "this effect names no ending",
    label = "nothing completes it",
    note = "add `.done_by(deed)` (after `.keep_asking(..)`) or `.done_within(duration, deed)`"
)]
pub trait Planned<E> {
    #[doc(hidden)]
    fn lowered(self) -> Lowered;
}
impl<E: Effect, S> Planned<E> for Plan<E, S, Ends> {
    fn lowered(mut self) -> Lowered {
        self.lowered.endings.extend(self.undo);
        // a bound after `keep_asking(lease)` leaves room for at least one ask again: `B > lease`
        // (the relay checks the rest as it starts, `B >= hold + lease`, the hold being its own)
        if let Some(lease) = self.lowered.lease_us {
            let bounds = self.lowered.endings.iter().filter(|e| !e.observed && e.within_us > 0).map(|e| (if e.completion { "done_within" } else { "undone_within" }, e.within_us));
            for (word, b) in bounds.chain(self.lowered.undetermined.map(|(_, s)| ("stuck_after", s * 1_000_000))) {
                assert!(b > lease, "`.{word}({}s)` is not longer than the lease of `.keep_asking({}s)`: the step could not be asked again before the bound", b / 1_000_000, lease / 1_000_000);
            }
        }
        // after `give_up_after(d)` the store may still make the step until the deadline: an undo
        // at a bound comes no sooner (`Absent::Deadline`: wait until the deadline, then undo)
        if let Some(Absent::Deadline(d)) = self.lowered.absent {
            for e in self.lowered.endings.iter().filter(|e| !e.completion && !e.observed && e.within_us > 0) {
                assert!(e.within_us >= d, "`.undone_within({}s)` is shorter than `.give_up_after({}s)`: the store may still make the step until its deadline", e.within_us / 1_000_000, d / 1_000_000);
            }
        }
        self.lowered.open = if self.open.is_empty() { &[] } else { Box::leak(self.open.into_boxed_slice()) };
        self.lowered
    }
}

/// The plan's values, once per effect type.
pub(crate) fn lowered<E: Effect>() -> &'static Lowered {
    Lowered::cached(TypeId::of::<E>(), || {
        let mut l = E::plan(Unplanned(PhantomData)).lowered();
        l.saga = std::any::type_name::<E>().rsplit("::").next().unwrap_or("");
        l
    })
}

/// A bound in whole seconds: the design stores seconds.
fn seconds(d: Duration, word: &str) -> i64 {
    assert!(d.subsec_nanos() == 0, "`.{word}(..)` takes whole seconds (the design stores seconds), not {d:?}");
    d.as_secs() as i64
}

impl<E: Effect> Unplanned<E> {
    fn start<S>(absent: Option<Absent>, lease_us: Option<i64>) -> Plan<E, S, NoEnding> {
        let at_most_once = <<E::Step as Kind>::Arena as Arena>::OUTSIDE.is_some_and(|o| o.promises.once_per_key);
        Plan { lowered: Lowered { absent, lease_us, at_most_once, ..Default::default() }, open: vec![], undo: None, _p: PhantomData }
    }

    /// Asks again, `lease` after each silence, until the store answers; never undone on silence.
    /// Only for a store declared `once_per_key`, where asking twice acts once. While the lease
    /// holds, only the relay writes the in-flight record.
    ///
    /// ```rust,ignore
    /// e.keep_asking(Duration::from_secs(30)).done_by(confirm_payment)
    /// ```
    pub fn keep_asking(self, lease: Duration) -> Plan<E, KeepAsking, NoEnding>
    where
        <E::Step as Kind>::Arena: OncePerKey,
    {
        Self::start(Some(Absent::DriveForward), Some(seconds(lease, "keep_asking") * 1_000_000))
    }

    /// The store makes no first commit after `deadline`; after it, the step is known not done and
    /// may be undone. Only for a store declared `honours_deadline`.
    ///
    /// ```rust,ignore
    /// e.give_up_after(Duration::from_secs(900)).done_within(Duration::from_secs(3600), link_paid)
    /// ```
    pub fn give_up_after(self, deadline: Duration) -> Plan<E, GiveUp, NoEnding>
    where
        <E::Step as Kind>::Arena: HonoursDeadline,
    {
        Self::start(Some(Absent::Deadline(seconds(deadline, "give_up_after") * 1_000_000)), None)
    }

    /// A cancel by the key races the step at the store; the first to land refuses the other. Only
    /// for a store declared `cancel_wins`.
    ///
    /// ```rust,ignore
    /// e.cancel_first().done_within(Duration::from_secs(3600), charge_seen)
    /// ```
    pub fn cancel_first(self) -> Plan<E, CancelFirst, NoEnding>
    where
        <E::Step as Kind>::Arena: CancelWins,
    {
        Self::start(Some(Absent::Tombstone), None)
    }

    /// Nothing of this store is undone, whatever the other store answers; no view on silence.
    ///
    /// ```rust,ignore
    /// e.nothing_to_undo().done_within(Duration::from_secs(3600), sweep_files)
    /// ```
    pub fn nothing_to_undo(self) -> Plan<E, NothingToUndo, NoEnding> {
        Self::start(None, None)
    }
}

impl<E: Effect, S, N> Plan<E, S, N> {
    fn ended(mut self, e: Ending) -> Plan<E, S, Ends> {
        self.lowered.endings.push(e);
        Plan { lowered: self.lowered, open: self.open, undo: self.undo, _p: PhantomData }
    }

    /// Completed by `deed` once it observes the store's answer (a webhook, a poll, the relay).
    /// No bound: only after `.keep_asking(..)`.
    ///
    /// ```rust,ignore
    /// e.keep_asking(Duration::from_secs(30)).done_by(confirm_payment)
    /// ```
    pub fn done_by<D: Deed>(self, _deed: D) -> Plan<E, S, Ends>
    where
        S: WaitsUnbounded,
        E::Mark: MarkedIn<D::In>,
    {
        self.ended(Ending { completion: true, deed: D::NAME.into(), within_us: 0, observed: true })
    }

    /// Completed by `deed` within `bound` (whole seconds).
    ///
    /// ```rust,ignore
    /// e.nothing_to_undo().done_within(Duration::from_secs(3600), email_sent)
    /// ```
    pub fn done_within<D: Deed>(self, bound: Duration, _deed: D) -> Plan<E, S, Ends>
    where
        E::Mark: MarkedIn<D::In>,
    {
        self.ended(Ending { completion: true, deed: D::NAME.into(), within_us: seconds(bound, "done_within") * 1_000_000, observed: false })
    }

    /// Undone by `deed`, only on the store's definite rejection (a declined card).
    ///
    /// ```rust,ignore
    /// e.keep_asking(Duration::from_secs(30)).done_by(confirm_payment).undone_on_rejection_by(cancel_booking)
    /// ```
    pub fn undone_on_rejection_by<D: Deed>(mut self, _deed: D) -> Self
    where
        S: MayUndo,
        E::Mark: MarkedIn<D::In>,
    {
        self.undo = Some(Ending { completion: false, deed: D::NAME.into(), within_us: 0, observed: true });
        self
    }

    /// Undone by `deed` within `bound`, also where the store gave no answer. Not after
    /// `.keep_asking(..)`: there the store may still act.
    ///
    /// The checker accepts an undo only for an effect undone on a rejection, and a plan holds one
    /// undo: an undo named here is refused today (`Sagas / endingKind`, `M0700`). Where an effect
    /// must end at a bound without an answer, name one completion, `.done_within(bound, deed)`,
    /// whose request tells the outcomes apart (the `outcome` of `Ended`), and undo on a rejection
    /// (`tests/features/tests/effect_recipes.rs`).
    ///
    /// ```rust,ignore
    /// e.give_up_after(Duration::from_secs(900))
    ///     .done_within(Duration::from_secs(3600), link_paid)
    ///     .undone_within(Duration::from_secs(3600), release_seat)
    /// ```
    pub fn undone_within<D: Deed>(mut self, bound: Duration, _deed: D) -> Self
    where
        S: MayUndo + UndoesOnSilence,
        E::Mark: MarkedIn<D::In>,
    {
        self.undo = Some(Ending { completion: false, deed: D::NAME.into(), within_us: seconds(bound, "undone_within") * 1_000_000, observed: false });
        self
    }

    /// Still open after `bound` (whole seconds): `deed` ends it as stuck, for a person to look at.
    /// A later completion or undo is still allowed.
    ///
    /// ```rust,ignore
    /// e.keep_asking(Duration::from_secs(30)).done_by(confirm_payment)
    ///     .stuck_after(Duration::from_secs(86_400), flag_stuck)
    /// ```
    pub fn stuck_after<D: Deed>(mut self, bound: Duration, _deed: D) -> Self
    where
        E::Mark: MarkedIn<D::In>,
    {
        self.lowered.undetermined = Some((D::NAME, seconds(bound, "stuck_after")));
        self
    }

    /// The instance stays open while this optional field of the in-flight record is empty; with
    /// several calls, while every one is.
    ///
    /// ```rust,ignore
    /// e.keep_asking(Duration::from_secs(30))
    ///     .open_while_absent(Payment::settled_at)
    ///     .open_while_absent(Payment::flagged_at)
    /// ```
    pub fn open_while_absent<T>(mut self, field: crate::Field<E::Mark, Option<T>>) -> Self {
        self.open.push(field.name);
        self
    }
}
