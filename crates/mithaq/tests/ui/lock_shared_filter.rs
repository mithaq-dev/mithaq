// `world.lock_shared(Item::filter(..))` must fail with an actionable message pointing to
// `K::key(..)`, `K::group(..)`, or `K::all()`, then `.filter(..)` on the returned handle.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct App;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Empty,
}

#[kind(in = App, stored_as = "items", ids = natural)]
pub struct Item {
    #[key]
    pub id: ItemId,
    pub active: bool,
}

#[derive(Request)]
pub struct CheckReq {
    pub id: ItemId,
}

#[deed]
pub fn bad_lock_shared(world: &World<App>, _req: CheckReq) -> Result<(), Refuse> {
    let _sel = world.lock_shared(Item::filter(|i| i.active));
    Ok(())
}

fn main() {}
