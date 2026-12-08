//! A value copied from another record into a new one: re-checked at the commit, or kept as read
//! where the deed declares it.
//!
//! `take_venue` copies a venue's price into a new order, and `set_price` changes the price. The
//! deed takes no lock: the store re-reads the venue at the commit and, where the price moved since
//! the read, decides again, so the order holds the price as it stands at its commit.
//!
//! *Example.* Venue V costs 10. `take_venue` reads 10 and is held before its commit; `set_price`
//! makes it 12 and commits; the order then lands with 1200 cents, not 1000.
//!
//! `hold_price` and `hold_by_name` are the same copy **declared tolerated** via `world.snapshot`:
//! the owner accepts that an order keeps the price it read. Nothing is locked and nothing is
//! re-checked; the checker asks nothing of the value written to the declared field. In the example
//! above these two land the order with 1000. `hold_price` finds the venue by key, `hold_by_name`
//! by a selection on its name: both pass beside `set_price`, alone and whole. Without `snapshot`
//! each is refused with `Isolation / readsFact` at its insert.
//!
//! `hold_locked` is the same copy in a deed that also takes a lock: it holds a customer, counts
//! the customer's orders and inserts the order at the price read. The declared field is asked
//! nothing; everything else is as strict as in any locked deed: the count is read under the
//! lock, so two requests of one customer count one after the other, and the order's key and the
//! answer may not rest on the venue. Without `snapshot` the deed is refused with
//! `Isolation / readNotLocked` at the insert.
//!
//! *Example.* Customer C has 0 orders, venue V costs 10. `hold_locked` reads 0 and 10 and is held
//! before its commit; `set_price` makes V 12 and a second `hold_locked` of C commits (C has 1
//! order). The first then commits: its order holds 1000, the price it read, and C has 2 orders,
//! because the count is decided again under the lock.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct VenueId(pub String);

/// `venues`.
#[kind(in = Records, stored_as = "venues")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Venue {
    #[key]
    pub id: VenueId,
    pub name: String,
    pub price: i64,
}

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct OrderId(pub String);

/// `orders`: the amount is the venue's price, in cents, at the order's commit.
#[kind(in = Records, stored_as = "orders", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    #[key]
    pub id: OrderId,
    pub amount: i64,
}

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct CustomerId(pub String);

/// `customers`: `orders` is the number of orders taken for the customer.
#[kind(in = Records, stored_as = "customers")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Customer {
    #[key]
    pub id: CustomerId,
    pub orders: i64,
}

/// A price in cents.
#[opaque]
pub fn cents(price: i64) -> i64 {
    price * 100
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

/// Orders the venue at its price.
#[derive(Request)]
pub struct TakeVenue {
    pub id: OrderId,
    pub venue: VenueId,
}

#[deed]
pub fn take_venue(world: &World<Records>, req: TakeVenue) -> Result<(), Refuse> {
    let venue = world.require(Venue::key(req.venue), Refuse::Gone)?;
    world.insert(Order::new().id(req.id).amount(cents(venue.price)));
    Ok(())
}

/// Sets a venue's price.
#[derive(Request)]
pub struct SetPrice {
    pub venue: VenueId,
    pub price: i64,
}

#[deed]
pub fn set_price(world: &World<Records>, req: SetPrice) -> Result<(), Refuse> {
    let venue = world.require(Venue::key(req.venue), Refuse::Gone)?;
    world.update(venue, |v| v.price.set(req.price));
    Ok(())
}

/// Orders the venue at the price read, found by key.
#[derive(Request)]
pub struct HoldPrice {
    pub id: OrderId,
    pub venue: VenueId,
}

#[deed]
pub fn hold_price(world: &World<Records>, req: HoldPrice) -> Result<(), Refuse> {
    let venue = world.snapshot(Venue::key(req.venue), "an old price is read, no lock is held").ok_or(Refuse::Gone)?;
    world.insert(Order::new().id(req.id).amount(cents(venue.price)));
    Ok(())
}

/// Orders the venue at the price read, found by its name.
#[derive(Request)]
pub struct HoldByName {
    pub id: OrderId,
    pub name: String,
}

#[deed]
pub fn hold_by_name(world: &World<Records>, req: HoldByName) -> Result<(), Refuse> {
    let venue = world.snapshot(Venue::filter(|v| v.name == req.name).first(), "an old price is read, no lock is held").ok_or(Refuse::Gone)?;
    world.insert(Order::new().id(req.id).amount(cents(venue.price)));
    Ok(())
}

/// Orders the venue for a customer at the price read, holding the customer.
#[derive(Request)]
pub struct HoldLocked {
    pub id: OrderId,
    pub customer: CustomerId,
    pub venue: VenueId,
}

#[deed]
pub fn hold_locked(world: &World<Records>, req: HoldLocked) -> Result<(), Refuse> {
    let _ = world.hold(Customer::key(req.customer));
    let customer = world.require(Customer::key(req.customer), Refuse::Gone)?;
    let venue = world.snapshot(Venue::key(req.venue), "an old price is read, the venue is not held").ok_or(Refuse::Gone)?;
    world.insert(Order::new().id(req.id).amount(cents(venue.price)));
    world.update(customer, |c| c.orders.set(customer.orders + 1));
    Ok(())
}

app! {
    pub Records {
        kinds: [Venue, Order, Customer],
        deeds: [take_venue, set_price, hold_price, hold_by_name, hold_locked],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
