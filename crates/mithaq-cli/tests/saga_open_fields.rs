//! An outbox entry open while fields of its mark are absent (`OutboxEntry::OPEN_WHILE_ABSENT`),
//! declared from Rust: the kind's fields name themselves (`Payment::settled_at.erase()`) and the
//! export gives the saga its open fields.
//!
//! Written with the deprecated `OutboxEntry`, kept for its release (`Effect` replaces it).
#![allow(deprecated)]

use mithaq::hooks::{Duration, FieldName, ForwardRecovery, NotUndetermined, Observed, OnRejection, OutboxEntry};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[store(keeper = gateway, once_per_key, readable)]
pub struct Payments;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PaymentId(pub String);

#[kind(in = Records, stored_as = "payments", ids = fresh)]
pub struct Payment {
    #[key]
    pub id: PaymentId,
    pub settled_at: Option<Instant>,
}

/// The step: a charge at the gateway, keyed by our payment id (its idempotency key).
#[kind(in = Payments, ids = natural)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
    pub amount: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoPayment,
}

pub struct Pay;
impl OutboxEntry for Pay {
    type Step = Charge;
    type Mark = Payment;
    type Absent = ForwardRecovery;
    type EndedBy = (Observed<settle>,);
    type CompensatedBy = OnRejection<void>;
    type UndeterminedBy = NotUndetermined;
    const LEASE: Option<Duration> = Some(Duration::seconds(30));
    const OPEN_WHILE_ABSENT: &'static [FieldName<Payment>] = &[Payment::settled_at.erase()];
}

#[derive(Request)]
pub struct Open {
    pub payment: PaymentId,
    pub amount: i64,
}

#[deed]
pub fn open(world: &World<Records>, req: Open) -> Result<(), Refuse> {
    world.outbox::<Pay>(Charge::insert(Charge::new().id(req.payment).amount(req.amount)), Payment::insert(Payment::new().id(req.payment)));
    Ok(())
}

#[derive(Request)]
pub struct End {
    pub payment: PaymentId,
    pub at: Instant,
}

#[deed]
pub fn settle(world: &World<Records>, req: End) -> Result<(), Refuse> {
    let p = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.update(p, |p| p.settled_at.set(req.at));
    Ok(())
}

#[deed]
pub fn void(world: &World<Records>, req: End) -> Result<(), Refuse> {
    let p = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.update(p, |p| p.settled_at.set(req.at));
    Ok(())
}

app! {
    pub Records {
        kinds: [Payment, Charge],
        deeds: [open, settle, void],
    }
}

fn whole() -> String {
    mithaq_cli::export(&Records::catalog(), &mithaq_pg::deployment(&[("Payment", "payments")], &[])).unwrap_or_else(|e| panic!("exports: {e:?}")).whole
}

#[test]
fn the_saga_is_open_while_its_named_field_is_absent() {
    let w = whole();
    assert!(w.contains("open: sagaOpen([1])"), "{w}");
}

/// The compensation (`void`, on the gateway's rejection) fills the open field from its call's
/// `at`, as the completion does: the export holds that input in both, so the value is present.
#[test]
fn a_compensation_filling_an_open_field_holds_its_input() {
    let w = whole();
    let deeds: Vec<&str> = w.split("  deed {").skip(1).collect();
    let ending = |as_: &str| deeds.iter().find(|d| d.contains(&format!(", {as_})"))).unwrap_or_else(|| panic!("no {as_} ending: {w}"));
    for as_ in ["completion", "compensation"] {
        assert!(ending(as_).contains("require ?in1"), "{as_}: {}", ending(as_));
    }
}
