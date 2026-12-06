// `#[check]` needs a store that enforces it: an outside store has none.
use mithaq::prelude::*;

#[store(keeper = gateway, once_per_key)]
pub struct Payments;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct ChargeId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NegativeAmount,
}

#[kind(in = Payments, ids = natural)]
#[check(amount >= 0, refuses = Refuse::NegativeAmount)]
pub struct Charge {
    #[key]
    pub id: ChargeId,
    pub amount: i64,
}

fn main() {}
