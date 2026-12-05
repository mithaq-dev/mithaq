//! The venue desk, ported to Mithaq 0.2: the reference's seven commands as seven deeds, over the
//! same five tables (`../ref-sql/schema.sql`). No lock, isolation level or retry loop is written
//! here: the protection is derived from what each deed reads and writes.

use mithaq::prelude::*;
use mithaq_pg::PostgresStore as _;

pub mod api;

/// The application's database: one store, kept by Postgres.
#[store(keeper = postgres)]
pub struct Venue;

/// The catalog of Venue Desk's kinds, constraints, and deeds.
pub fn catalog() -> mithaq::inspect::Catalog {
    Venue::catalog()
}

/// The deployment: Postgres keeps `Venue`.
pub fn deployment() -> mithaq_planner::Deployment {
    Venue::deployment()
}

// ---------------------------------------------------------------- domain types

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]
pub struct Cents(pub i64);

/// Every refusal of every command (the reference's `Refusal`).
#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    WalletExists,
    NoUser,
    NoWallet,
    NoRoom,
    RoomClosed,
    Taken,
    Insufficient,
    NoCoupon,
    CouponSpent,
    NoBooking,
    BelowUsed,
}
use Refuse::*;

// ---------------------------------------------------------------- kinds

/// `users`: only read.
#[kind(in = Venue, stored_as = "users")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    #[key]
    pub id: UserId,
    pub name: String,
}

/// `wallets`: one per user, keyed by the user.
#[kind(in = Venue, stored_as = "wallets", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wallet {
    #[key]
    pub user_id: UserId,
    pub balance: Cents,
}

/// `rooms`.
#[kind(in = Venue, stored_as = "rooms")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    #[key]
    pub id: RoomId,
    pub name: String,
    pub price: Cents,
    pub open: bool,
}

/// `coupons`. A coupon never has more uses than its cap (`used <= cap`).
#[kind(in = Venue, stored_as = "coupons")]
#[check(used <= cap, refuses = Refuse::BelowUsed)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
    pub amount_off: Cents,
}

/// `bookings`.
#[kind(in = Venue, stored_as = "bookings", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    #[reference(to = Room, enforced)]
    pub room_id: RoomId,
    pub day: i64,
    #[reference(to = Wallet, enforced)]
    pub user_id: UserId,
    pub paid: Cents,
    #[reference(to = Coupon, enforced)]
    pub coupon_id: Option<CouponId>,
}

// ---------------------------------------------------------------- open_wallet

#[derive(Request)]
pub struct OpenWallet {
    pub user: UserId,
}

#[deed]
pub fn open_wallet(world: &World<Venue>, req: OpenWallet) -> Result<(), Refuse> {
    world.require(User::key(req.user), NoUser)?;
    world.ensure(world.get(Wallet::key(req.user)).is_none(), WalletExists)?;
    world.insert(Wallet::new().user_id(req.user).balance(Cents(0)));
    Ok(())
}

// ---------------------------------------------------------------- top_up_wallet

#[derive(Request)]
pub struct TopUpWallet {
    pub user: UserId,
    pub amount: Cents,
}

#[deed]
pub fn top_up_wallet(world: &World<Venue>, req: TopUpWallet) -> Result<Cents, Refuse> {
    let wallet = world.get(Wallet::key(req.user)).ok_or(NoWallet)?;
    world.update(wallet, |w| w.balance += req.amount);
    Ok(wallet.balance + req.amount)
}

// ---------------------------------------------------------------- book_room

#[derive(Request)]
pub struct BookRoom {
    pub booking: BookingId,
    pub room: RoomId,
    pub day: i64,
    pub user: UserId,
    pub coupon: Option<CouponId>,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Booked {
    pub paid: Cents,
}

/// A wallet checked to hold at least `amount`. Only `funded` makes one; `charge` consumes it,
/// so an unchecked wallet cannot be charged and a checked one cannot be charged twice.
pub struct Funded {
    wallet: Rec<Wallet>,
    amount: Val<Cents>,
}

#[deed_fn]
pub fn funded(world: &World<Venue>, user: Val<UserId>, amount: Val<Cents>) -> Result<Funded, Refuse> {
    let wallet = world.require(Wallet::key(user), NoWallet)?;
    world.ensure(wallet.balance >= amount, Insufficient)?;
    Ok(Funded { wallet, amount })
}

impl Funded {
    /// Takes the amount. Consumes the proof, so it cannot be charged twice.
    #[deed_fn]
    pub fn charge(self, world: &World<Venue>) {
        world.update(self.wallet, |w| w.balance -= self.amount);
    }
}

#[deed]
pub fn book_room(world: &World<Venue>, req: BookRoom) -> Result<Booked, Refuse> {
    let room = world.require(Room::key(req.room), NoRoom)?;
    world.ensure(room.open, RoomClosed)?;
    let same_day = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
    world.ensure(same_day.is_empty(), Taken)?;

    let coupon = match req.coupon {
        Some(id) => {
            let c = world.require(Coupon::key(id), NoCoupon)?;
            world.ensure(c.used < c.cap, CouponSpent)?;
            Some(c)
        }
        None => None,
    };
    let paid = match coupon {
        Some(c) => (room.price - c.amount_off).max(Cents(0)),
        None => room.price,
    };

    let wallet = funded(world, req.user, paid)?;
    if let Some(c) = coupon {
        world.update(c, |c| c.used += 1);
    }
    wallet.charge(world);
    world.insert(
        Booking::new()
            .id(req.booking)
            .room_id(req.room)
            .day(req.day)
            .user_id(req.user)
            .paid(paid)
            .coupon_id(req.coupon),
    );
    Ok(rec!(Booked { paid }))
}

// ---------------------------------------------------------------- cancel_booking

#[derive(Request)]
pub struct CancelBooking {
    pub booking: BookingId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Refunded {
    pub amount: Cents,
}

#[deed]
pub fn cancel_booking(world: &World<Venue>, req: CancelBooking) -> Result<Refunded, Refuse> {
    let b = world.get(Booking::key(req.booking)).ok_or(NoBooking)?;
    world.delete(b);
    world.update(Wallet::key(b.user_id), |w| w.balance += b.paid);
    if let Some(id) = b.coupon_id {
        world.update(Coupon::key(id), |c| c.used -= 1);
    }
    Ok(rec!(Refunded { amount: b.paid }))
}

// ---------------------------------------------------------------- set_coupon_cap

#[derive(Request)]
pub struct SetCouponCap {
    pub coupon: CouponId,
    pub cap: i64,
}

#[deed]
pub fn set_coupon_cap(world: &World<Venue>, req: SetCouponCap) -> Result<(), Refuse> {
    let c = world.get(Coupon::key(req.coupon)).ok_or(NoCoupon)?;
    world.update(c, |c| c.cap.set(req.cap));
    Ok(())
}

// ---------------------------------------------------------------- set_room_open

#[derive(Request)]
pub struct SetRoomOpen {
    pub room: RoomId,
    pub open: bool,
}

#[deed]
pub fn set_room_open(world: &World<Venue>, req: SetRoomOpen) -> Result<(), Refuse> {
    let room = world.get(Room::key(req.room)).ok_or(NoRoom)?;
    world.update(room, |r| r.open.set(req.open));
    Ok(())
}

// ---------------------------------------------------------------- room_schedule

#[derive(Request)]
pub struct RoomSchedule {
    pub room: RoomId,
    pub day: i64,
}

#[deed]
pub fn room_schedule(world: &World<Venue>, req: RoomSchedule) -> Result<Option<UserId>, Refuse> {
    world.get(Room::key(req.room)).ok_or(NoRoom)?;
    let held = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
    Ok(IntoVal::into_val(held.one().map(|b| b.user_id)))
}

app! {
    pub Venue {
        kinds: [User, Wallet, Room, Coupon, Booking],
        deeds: [open_wallet, top_up_wallet, book_room, cancel_booking, set_coupon_cap, set_room_open, room_schedule],
    }
}

// The hot promotion of the benchmark's `hot-cap` scenario: two stores of its own. Declared here, at
// the end, so the venue desk's lines above stay where the frozen lock snapshots record them.
pub mod promo;
