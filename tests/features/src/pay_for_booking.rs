//! An effect in another store, through the outbox: the first Rust case of family 06 (sagas).
//!
//! `book_paid_room` inserts a `Booking` and, in the same commit, owes a `Charge` at the payment
//! gateway (`world.outbox::<PayForBooking>(..)`). Its mark is a `Payment` here, open while its
//! `settled_at` and its `flagged_at` are both empty. A relay sends the charge later; three deeds
//! end it:
//!
//! - `confirm_payment` completes it, once a webhook or a poll observed the charge (the absent form
//!   is forward recovery: on silence the relay keeps asking, the gateway charges once per key);
//! - `cancel_unpaid_booking` undoes it on the gateway's definite decline: the booking is deleted;
//! - `flag_stuck` ends it as undetermined after a day, for an operator to look at.
//!
//! *Example.* Booking B1 for 80 owes charge P1. The gateway times out: the relay sends P1 again
//! and the gateway returns the first charge. `confirm_payment(P1)` sets P1's `settled_at`. Had the
//! card been declined, `cancel_unpaid_booking(P1)` deletes B1 and settles P1; had nothing come
//! back in a day, `flag_stuck(P1)` sets its `flagged_at`.
//!
//! The relay (`mithaq_pg::relay`) runs all three itself: each request implements `FromEnded`, built
//! from the mark's key (the payment) and the relay's clock. Its run on Postgres, with the gateway
//! fake, is `tests/pay_for_booking_relay.rs`.
//!
//! The charge is written as an insert of `Charge`, a kind kept at the gateway; the export sends it
//! as a message to that store (`send a<Payments> ..`), the step the relay sends. The case's export
//! is pinned byte for byte in `golden/pay_for_booking.miq` (`tests/pay_for_booking.rs`).

use mithaq::hooks::{Duration, Ended, FieldName, ForwardRecovery, FromEnded, Observed, OnRejection, OutboxEntry, Within};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

/// The payment gateway, an outside store (its arena is `Payments`, the type's name): a second
/// charge with the same key does nothing new, and a charge can be read back.
#[store(keeper = gateway, once_per_key, readable)]
pub struct Payments;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PaymentId(pub String);

/// `bookings`: a room booked for a price.
#[kind(in = Records, stored_as = "bookings", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    pub room: i64,
    pub price: i64,
}

/// The mark: a payment in flight while neither `settled_at` nor `flagged_at` is set.
#[kind(in = Records, stored_as = "payments", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    #[key]
    pub id: PaymentId,
    #[reference(to = Booking)]
    pub booking: BookingId,
    pub amount: i64,
    pub settled_at: Option<Instant>,
    pub flagged_at: Option<Instant>,
}

/// The step: a charge at the gateway, keyed by our payment id (its idempotency key).
#[kind(in = Payments, ids = natural)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
    pub amount: i64,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoPayment,
    NotOpen,
}

/// The charge owed by `book_paid_room`, declared once.
pub struct PayForBooking;
impl OutboxEntry for PayForBooking {
    type Step = Charge;
    type Mark = Payment;
    type Absent = ForwardRecovery;
    type EndedBy = (Observed<confirm_payment>,);
    type CompensatedBy = OnRejection<cancel_unpaid_booking>;
    type UndeterminedBy = Within<flag_stuck, 86_400>;
    /// The relay asks again after 30 s without an answer.
    const LEASE: Option<Duration> = Some(Duration::seconds(30));
    const AT_MOST_ONCE: bool = true;
    const OPEN_WHILE_ABSENT: &'static [FieldName<Payment>] = &[Payment::settled_at.erase(), Payment::flagged_at.erase()];
}

/// Books `room` for `price`, owing the charge `payment`.
#[derive(Request)]
pub struct BookPaidRoom {
    pub booking: BookingId,
    pub payment: PaymentId,
    pub room: i64,
    pub price: i64,
}

#[deed]
pub fn book_paid_room(world: &World<Records>, req: BookPaidRoom) -> Result<(), Refuse> {
    world.insert(Booking::new().id(req.booking).room(req.room).price(req.price));
    world.outbox::<PayForBooking>(
        Charge::insert(Charge::new().id(req.payment).amount(req.price)),
        Payment::insert(Payment::new().id(req.payment).booking(req.booking).amount(req.price)),
    );
    Ok(())
}

/// The gateway's charge `payment` was observed: settled at `at`.
#[derive(Request)]
pub struct ConfirmPayment {
    pub payment: PaymentId,
    pub at: Instant,
}

/// The relay confirms a charge it saw land: the mark's key is the payment.
impl FromEnded for ConfirmPayment {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(ConfirmPayment { payment: e.key::<PaymentId>()?, at: e.at() })
    }
}

#[deed]
pub fn confirm_payment(world: &World<Records>, req: ConfirmPayment) -> Result<(), Refuse> {
    let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.ensure(payment.settled_at.is_none() && payment.flagged_at.is_none(), Refuse::NotOpen)?;
    world.update(payment, |p| p.settled_at.set(req.at));
    Ok(())
}

/// The gateway declined charge `payment`: its booking is deleted, the payment settled at `at`.
#[derive(Request)]
pub struct CancelUnpaidBooking {
    pub payment: PaymentId,
    pub at: Instant,
}

/// The relay cancels on the gateway's decline.
impl FromEnded for CancelUnpaidBooking {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(CancelUnpaidBooking { payment: e.key::<PaymentId>()?, at: e.at() })
    }
}

#[deed]
pub fn cancel_unpaid_booking(world: &World<Records>, req: CancelUnpaidBooking) -> Result<(), Refuse> {
    let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.ensure(payment.settled_at.is_none() && payment.flagged_at.is_none(), Refuse::NotOpen)?;
    world.delete(Booking::key(payment.booking));
    world.update(payment, |p| p.settled_at.set(req.at));
    Ok(())
}

/// Charge `payment` has had no answer for a day: flagged at `at` for an operator.
#[derive(Request)]
pub struct FlagStuck {
    pub payment: PaymentId,
    pub at: Instant,
}

/// The relay flags a charge still open at its bound.
impl FromEnded for FlagStuck {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(FlagStuck { payment: e.key::<PaymentId>()?, at: e.at() })
    }
}

#[deed]
pub fn flag_stuck(world: &World<Records>, req: FlagStuck) -> Result<(), Refuse> {
    let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.ensure(payment.settled_at.is_none() && payment.flagged_at.is_none(), Refuse::NotOpen)?;
    world.update(payment, |p| p.flagged_at.set(req.at));
    Ok(())
}

app! {
    pub Records {
        kinds: [Booking, Payment, Charge],
        deeds: [book_paid_room, confirm_payment, cancel_unpaid_booking, flag_stuck],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
