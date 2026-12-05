// `#[reference(to = Room)]` must fail to compile when the field's type does not match `Room`'s key.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Venue;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);

#[kind(in = Venue, stored_as = "rooms")]
pub struct Room {
    #[key]
    pub id: RoomId,
    pub price: i64,
}

#[kind(in = Venue, stored_as = "bookings", ids = fresh)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    #[reference(to = Room, enforced)]
    pub room_id: UserId,
}

fn main() {}
