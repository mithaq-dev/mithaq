// `nothing_to_undo()` declares no answer to silence, so it takes no undo.
use mithaq::hooks::{Effect, Planned, Unplanned};
use mithaq::prelude::*;
use std::time::Duration;

#[store(keeper = postgres)]
pub struct Records;

#[store(keeper = gateway, once_per_key)]
pub struct Payments;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct PaymentId(pub String);

#[kind(in = Records, stored_as = "payments", ids = natural)]
pub struct Payment {
    #[key]
    pub id: PaymentId,
    pub settled_at: Option<Instant>,
}

#[kind(in = Payments, ids = natural)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoPayment,
}

#[derive(Request)]
pub struct ConfirmPayment {
    pub payment: PaymentId,
    pub at: Instant,
}

#[deed]
pub fn confirm_payment(world: &World<Records>, req: ConfirmPayment) -> Result<(), Refuse> {
    let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.update(payment, |p| p.settled_at.set(req.at));
    Ok(())
}

pub struct PayForBooking;
impl Effect for PayForBooking {
    type Step = Charge;
    type Mark = Payment;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.nothing_to_undo().done_within(Duration::from_secs(3600), confirm_payment).undone_on_rejection_by(confirm_payment)
    }
}

fn main() {}
