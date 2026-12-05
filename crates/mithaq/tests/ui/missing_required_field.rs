// Omitting a required field on `K::new()` fails to compile and names the missing field.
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

#[kind(in = Venue, stored_as = "bookings", ids = fresh)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    pub room_id: RoomId,
    pub day: i64,
    pub user_id: UserId,
    pub paid: i64,
    pub coupon_id: Option<i64>,
}

fn build_missing_paid() {
    let b = Booking::new().id(BookingId("b1".into())).room_id(RoomId(10)).day(1).user_id(UserId(1));
    let _ = Booking::insert(b);
}

fn main() {
    build_missing_paid();
}
