//! `pay_for_booking` written with the effect API (`impl Effect`, `world.send`): the same charge
//! at the payment gateway, the same mark and the same three endings. Its export is byte for byte
//! `golden/pay_for_booking.miq`, the export of the case written with the deprecated
//! `OutboxEntry` (`tests/pay_for_booking.rs`), and the relay runs on it (`tests/pay_for_booking_relay.rs`).
//!
//! Exported in `src/bin/export.rs` as the `pay_for_booking` case; `pay_for_booking.rs` remains
//! only to pin parity with the deprecated `OutboxEntry` API (`tests/pay_for_booking.rs`).

use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
use mithaq::prelude::*;
use std::time::Duration;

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
impl Effect for PayForBooking {
    type Step = Charge;
    type Mark = Payment;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30)) // the relay asks again after 30 s without an answer
            .open_while_absent(Payment::settled_at)
            .open_while_absent(Payment::flagged_at)
            .done_by(confirm_payment)
            .undone_on_rejection_by(cancel_unpaid_booking)
            .stuck_after(Duration::from_secs(86_400), flag_stuck)
    }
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
    world.send(
        PayForBooking,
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
