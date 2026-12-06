//! A saga whose step is a declared message (`#[message(arena = ..)]`): sent to the arena it
//! names, and the saga and its endings exported with it.
//!
//! Written with the deprecated `OutboxEntry`, kept for its release (`Effect` replaces it).
#![allow(deprecated)]

use mithaq::hooks::{message, Duration, FieldName, ForwardRecovery, Int, NotUndetermined, Observed, OnRejection, OutboxEntry, Text};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[store(keeper = gateway, once_per_key, readable)]
pub struct Payments;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct RefundId(pub String);

#[kind(in = Records, stored_as = "refunds", ids = fresh)]
pub struct Refund {
    #[key]
    pub id: RefundId,
    pub settled_at: Option<Instant>,
}

#[message(arena = Payments)]
pub struct RefundCall {
    pub id: Text,
    pub amount: Int,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoRefund,
}

pub struct AskRefund;
impl OutboxEntry for AskRefund {
    type Step = RefundCall;
    type Mark = Refund;
    type Absent = ForwardRecovery;
    type EndedBy = (Observed<settle>,);
    type CompensatedBy = OnRejection<void>;
    type UndeterminedBy = NotUndetermined;
    const LEASE: Option<Duration> = Some(Duration::seconds(30));
    const OPEN_WHILE_ABSENT: &'static [FieldName<Refund>] = &[Refund::settled_at.erase()];
}

#[derive(Request)]
pub struct Open {
    pub refund: RefundId,
    pub amount: i64,
}

#[deed]
pub fn open(world: &World<Records>, req: Open) -> Result<(), Refuse> {
    world.outbox::<AskRefund>(RefundCall::send(RefundCall { id: req.refund.into(), amount: req.amount.into() }), Refund::insert(Refund::new().id(req.refund)));
    Ok(())
}

#[derive(Request)]
pub struct End {
    pub refund: RefundId,
    pub at: Instant,
}

#[deed]
pub fn settle(world: &World<Records>, req: End) -> Result<(), Refuse> {
    let r = world.require(Refund::key(req.refund), Refuse::NoRefund)?;
    world.update(r, |r| r.settled_at.set(req.at));
    Ok(())
}

#[deed]
pub fn void(world: &World<Records>, req: End) -> Result<(), Refuse> {
    let r = world.require(Refund::key(req.refund), Refuse::NoRefund)?;
    world.update(r, |r| r.settled_at.set(req.at));
    Ok(())
}

app! {
    pub Records {
        kinds: [Refund],
        deeds: [open, settle, void],
    }
}

#[test]
fn the_message_goes_to_its_arena_and_the_saga_is_exported() {
    let w = mithaq_cli::export(&Records::catalog(), &mithaq_pg::deployment(&[("Refund", "refunds")], &[])).unwrap_or_else(|e| panic!("exports: {e:?}")).whole;
    // the arena the offers name `Payments`
    let at = w.find("name: \"Payments").unwrap_or_else(|| panic!("no Payments offer: {w}"));
    let n = w[..at].rsplit("arena: ").next().and_then(|t| t.split_whitespace().next()).expect("its number");
    assert!(w.contains(&format!("send a{n} k10000 {{.0 = in0, .1 = in1}}")), "the message goes to a{n}: {w}");
    assert!(w.contains("sagas: [") && w.contains("ends(1"), "the saga and its endings: {w}");
}
