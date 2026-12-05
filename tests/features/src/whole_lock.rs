//! A lock on every record of a kind excludes a writer that locks one record of it.
//!
//! `raise` gives one entry to every guest with a code and copies the guest's count into it, under
//! `Guest::whole().exclusive()`; `move_guest` sets one guest's count under its own by-key lock.
//! Every writer of a kind some deed locks whole takes the kind's name shared with its own lock (an
//! intent lock), in the design and in the store (the advisory key `hashtext('Guest')`, taken shared
//! in the writer's commit), so the raise's lock and the writer's meet. Before, the writer took no
//! such lock and the raise was refused (`writerNotLocked`), alone and whole.
//!
//! *Example.* Guest 1 has count 3. The raise is inside its commit, its lock held; `move_guest`
//! (count 4) waits; the entry of guest 1 holds 3, and the guest then has 4.
//!
//! Only the exclusive form excludes writers: `Guest::whole()` (shared) and a writer's share do not
//! conflict.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct Id(pub String);

/// `guests`.
#[kind(in = Records, stored_as = "guests")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    #[key]
    pub id: Id,
    pub code: String,
    pub count: i64,
}

/// `entries`: a guest's count, as it stood at the raise.
#[kind(in = Records, stored_as = "entries", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    #[key]
    pub id: Id,
    pub guest: Id,
    pub count: i64,
}

/// The case's deeds refuse nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

/// One entry per guest with `code`.
#[derive(Request)]
pub struct Raise {
    pub code: String,
}

#[deed]
pub fn raise(world: &World<Records>, req: Raise) -> Result<(), Refuse> {
    let guests = world.lock(Guest::all()).filter(|m| m.code == req.code);
    world.insert_each(guests, |m| Entry::new().id(m.id).guest(m.id).count(m.count));
    Ok(())
}

/// Sets one guest's count.
#[derive(Request)]
pub struct MoveGuest {
    pub guest: Id,
    pub count: i64,
}

#[deed]
pub fn move_guest(world: &World<Records>, req: MoveGuest) -> Result<(), Refuse> {
    let _ = world.hold(Guest::key(req.guest));
    let _ = world.expect(Guest::by_key(req.guest), "exists");
    world.update(Guest::key(req.guest), |g| g.count.set(req.count));
    Ok(())
}

app! {
    pub Records {
        kinds: [Guest, Entry],
        deeds: [raise, move_guest],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
