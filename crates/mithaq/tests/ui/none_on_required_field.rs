// Passing bare `None` to a required (non-`Option`) builder field fails cleanly explaining that
// `None` can only be passed to `Option<..>` fields.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Orders;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Denied,
}

#[kind(in = Orders, stored_as = "orders")]
pub struct Order {
    #[key]
    pub id: OrderId,
    pub amount: i64,
    pub note: Option<String>,
}

#[derive(Request)]
pub struct PlaceOrder {
    pub id: OrderId,
}

#[deed]
pub fn place_order(world: &World<Orders>, req: PlaceOrder) -> Result<(), Refuse> {
    world.insert(Order::new().id(req.id).amount(None));
    Ok(())
}

fn main() {}
