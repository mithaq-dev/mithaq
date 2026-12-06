// `#[logged]` on a request's fields, a struct's and an enum variant's: accepted; only the marked
// fields are told to the service's observer.
use mithaq::inspect::{RawRequest, Value};
use mithaq::prelude::*;

#[derive(Request)]
pub enum Pay {
    Card { #[logged] last4: i64, token: String },
    Voucher { code: String },
}

#[derive(Request)]
pub struct Checkout {
    #[logged]
    pub order: i64,
    pub card_token: String,
    pub pay: Pay,
}

fn main() {
    let r: Req<Checkout> = Checkout { order: 7, card_token: "secret".into(), pay: Pay::Card { last4: 4242, token: "t".into() } }.into();
    assert_eq!(RawRequest::logged(&r), vec![("order", Value::Int(7)), ("pay.card.last4", Value::Int(4242))]);
}
