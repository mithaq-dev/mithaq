//! The README's first example: booking a room for a day, written the obvious way.
//!
//! ```sh
//! cargo run -q -p mithaq-cli --example book_room -- --out target/book-room
//! cargo run -q -p mithaq-cli -- check target/book-room --controls
//! ```
//!
//! The first `check` lines are the deed as written (`ok`, protected by a derived `(room_id, day)`
//! advisory group lock). The control strips that single lock and is refused immediately.

use mithaq::prelude::*;
use mithaq_pg::PostgresStore as _;

#[store(keeper = postgres)]
pub struct Hotel;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
#[stored(fresh)] // fresh, never-reused id (`int8` for `i64`, or `uuid` for a `String` newtype)
pub struct BookingId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Day(pub i64);

#[kind(in = Hotel, stored_as = "bookings", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    pub room_id: RoomId,
    pub day: Day,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    AlreadyBooked,
}

#[derive(Request)]
pub struct BookRoom {
    pub id: BookingId,
    pub room_id: RoomId,
    pub day: Day,
}

#[deed] // marks a state-changing handler that Mithaq traces, protects, and verifies
pub fn book_room(world: &World<Hotel>, req: BookRoom) -> Result<(), Refuse> {
    let taken = world.get(Booking::filter(|b| b.room_id == req.room_id && b.day == req.day));
    world.ensure(taken.is_empty(), Refuse::AlreadyBooked)?;
    world.insert(Booking::new().id(req.id).room_id(req.room_id).day(req.day));
    Ok(())
}

app! {
    pub Hotel {
        kinds: [Booking],
        deeds: [book_room],
    }
}

fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&Hotel::catalog(), &Hotel::deployment())
}
