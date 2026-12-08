//! At most one marked room: the deed that marks a room holds every room.
//!
//! `pick_room` marks a room after checking that no other room is marked. That selection is pinned
//! to no value, so its lock is on the whole kind, exclusive; every writer of `marked` takes the
//! kind's name shared (an intent lock: it waits for the reader and for no other writer).
//! `move_room` switches a room on or off, and switching off clears the mark.
//!
//! Alone, a writer holds the kind's name exactly as in the whole design (`lock .. g1 [] shared
//! intent`). Before, the deed alone listed a shared lock on the field it writes instead, which no
//! other writer honours, and it was refused (`writerNotLocked`) though the whole design passed.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct RoomId(pub String);

/// `rooms`: at most one is marked.
#[kind(in = Records, stored_as = "rooms")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    #[key]
    pub id: RoomId,
    pub active: bool,
    pub marked: bool,
}

/// Switches a room on or off; off clears its mark.
#[derive(Request)]
pub struct MoveRoom {
    pub room: RoomId,
    pub active: bool,
}

/// Marks a room, if no other is marked.
#[derive(Request)]
pub struct PickRoom {
    pub room: RoomId,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
    Taken,
}

#[deed]
pub fn move_room(world: &World<Records>, req: MoveRoom) -> Result<(), Refuse> {
    let room = world.require(Room::key(req.room), Refuse::Gone)?;
    world.update(room, |r| {
        r.active.set(req.active);
        r.marked.set((req.active == true).then_else(room.marked, false));
    });
    Ok(())
}

#[deed]
pub fn pick_room(world: &World<Records>, req: PickRoom) -> Result<(), Refuse> {
    let room = world.require(Room::key(req.room), Refuse::Gone)?;
    let other_rooms = world.get(Room::filter(|r| r.marked && r.id != req.room));
    world.ensure(other_rooms.is_empty(), Refuse::Taken)?;
    world.update(room, |r| r.marked.set(true));
    Ok(())
}

app! {
    pub Records {
        kinds: [Room],
        deeds: [move_room, pick_room],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
