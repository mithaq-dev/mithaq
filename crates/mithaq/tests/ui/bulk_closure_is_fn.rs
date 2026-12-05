// A bulk closure is `Fn`: setting a captured flag inside it does not compile (it would see one
// stand-in record while tracing); the aggregate is `sel.any(|r| ..)`.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Store;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListingId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    LastOnShelf,
}

#[kind(in = Store, stored_as = "listings")]
pub struct Listing {
    #[key]
    pub id: ListingId,
    pub shelf: i64,
}

#[derive(Request)]
pub struct Check {
    pub shelf: i64,
}

#[deed]
pub fn check(world: &World<Store>, req: Check) -> Result<(), Refuse> {
    let listings = world.get(Listing::filter(|l| l.shelf == req.shelf));
    let mut any_last = false;
    listings.any(|_| {
        any_last = true;
        true
    });
    world.ensure(!any_last, Refuse::LastOnShelf)?;
    Ok(())
}

fn main() {}
