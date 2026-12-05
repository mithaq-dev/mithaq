//! Two optional reads in one deed: a write under the second is still guarded by its own field.
//!
//! `cancel_booking` gives the price back to the user's wallet *if the wallet exists*, and gives
//! the coupon use back *if the booking names a coupon and the coupon exists*: the line-by-line
//! port of two `UPDATE`s that change nothing where the record is absent.
//!
//! The export gives each set of writes a case and makes the last path, "no wallet, a coupon", the
//! deed's *fallback writes* (the writes taken when no case's condition holds). The fallback writes
//! the coupon named by the booking's nullable `coupon_id` (`r0.3`). That the field is present
//! there is said by no single case: the three conditions are `all [found r1, any [not(?r0.3),
//! not(found r2)]]`, `all [?r0.3, found r1, found r2]` and `any [all [not(?r0.3), not(found r1)],
//! all [not(found r1), not(found r2)]]`, and only together do they leave `?r0.3`, `found r2`,
//! `not(found r1)`. The export reads that off them and keys the write by the carried input, `set
//! k3[in2].2 -= 1`. Before, it stayed `set k3[r0.3].2 -= 1` and was refused (`unguardedRead`).
//!
//! *Example.* Booking B1 of user 5 paid 80 with coupon 9. `cancel_booking(B1)` deletes B1, adds 80
//! to wallet 5 and lowers coupon 9's `used` by one, under coupon 9's lock (`set_coupon_cap`
//! decides on `used`). Booking B2 names no coupon: its cancellation writes no coupon. Booking B4
//! is of a user with no wallet: its cancellation writes no wallet.
//!
//! `refund_booking` is the other way to write it: both records locked, then taken as present
//! (`world.lock_shared`, then `world.expect`). It writes the wallet it locked, so alone, as in the
//! whole design, it holds that wallet exclusively (`lock a0 k0 g0 [in1]`, not `.. shared`).
//! `open_wallet` inserts a wallet under the key lock writers share, which a shared lock would not
//! exclude: left shared, the lock is refused (`writerNotLocked`) for the deed alone.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

/// `wallets`: a user's balance, never below zero.
#[kind(in = Records, stored_as = "wallets", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wallet {
    #[key]
    pub user_id: i64,
    pub balance: i64,
}

/// `coupons`: `used` bookings took it, at most `cap`.
#[kind(in = Records, stored_as = "coupons")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    #[key]
    pub id: i64,
    pub cap: i64,
    pub used: i64,
}

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);

/// `bookings`: what a user paid, and the coupon taken, if any.
#[kind(in = Records, stored_as = "bookings", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    #[reference(to = Wallet)]
    pub user_id: i64,
    pub paid: i64,
    #[reference(to = Coupon)]
    pub coupon_id: Option<i64>,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    WalletExists,
    NoWallet,
    LowBalance,
    NoCoupon,
    CouponSpent,
    NoBooking,
    BelowUsed,
}

/// Opens user `user`'s wallet, empty.
#[derive(Request)]
pub struct OpenWallet {
    pub user: i64,
}

#[deed]
pub fn open_wallet(world: &World<Records>, req: OpenWallet) -> Result<(), Refuse> {
    let wallet = world.get(Wallet::key(req.user));
    world.ensure(wallet.is_none(), Refuse::WalletExists)?;
    world.insert(Wallet::new().user_id(req.user).balance(0));
    Ok(())
}

/// Books for `price`, paid from the user's wallet; takes one use of `coupon` if one is named.
#[derive(Request)]
pub struct BookRoom {
    pub booking: BookingId,
    pub user: i64,
    pub price: i64,
    pub coupon: Option<i64>,
}

#[deed]
pub fn book_room(world: &World<Records>, req: BookRoom) -> Result<(), Refuse> {
    if let Some(id) = req.coupon {
        let coupon = world.require(Coupon::key(id), Refuse::NoCoupon)?;
        world.ensure(coupon.used < coupon.cap, Refuse::CouponSpent)?;
        world.update(coupon, |c| c.used += 1);
    }
    let wallet = world.require(Wallet::key(req.user), Refuse::NoWallet)?;
    world.ensure(wallet.balance >= req.price, Refuse::LowBalance)?;
    world.update(wallet, |w| w.balance -= req.price);
    world.insert(Booking::new().id(req.booking).user_id(req.user).paid(req.price).coupon_id(req.coupon));
    Ok(())
}

/// Deletes the booking; refunds the wallet if it exists; gives the coupon use back if the booking
/// names a coupon and it exists. Two optional reads, written line by line.
#[derive(Request)]
pub struct CancelBooking {
    pub booking: BookingId,
}

#[deed]
pub fn cancel_booking(world: &World<Records>, req: CancelBooking) -> Result<(), Refuse> {
    let booking = world.require(Booking::key(req.booking), Refuse::NoBooking)?;
    world.delete(Booking::key(req.booking));
    if let Some(wallet) = world.get(Wallet::key(booking.user_id)) {
        world.update(wallet, |w| w.balance += booking.paid);
    }
    if let Some(id) = booking.coupon_id {
        if let Some(coupon) = world.get(Coupon::key(id)) {
            world.update(coupon, |c| c.used -= 1);
        }
    }
    Ok(())
}

/// `cancel_booking` with both records locked, then taken as present (`world.lock_shared`, then
/// `world.expect`).
#[derive(Request)]
pub struct RefundBooking {
    pub booking: BookingId,
}

#[deed]
pub fn refund_booking(world: &World<Records>, req: RefundBooking) -> Result<(), Refuse> {
    let booking = world.require(Booking::key(req.booking), Refuse::NoBooking)?;
    world.delete(Booking::key(req.booking));
    let _ = world.lock(Wallet::key(booking.user_id));
    let _ = world.expect(Wallet::by_key(booking.user_id), "a booking's user has a wallet");
    world.update(Wallet::key(booking.user_id), |w| w.balance += booking.paid);
    if let Some(id) = booking.coupon_id {
        let _ = world.lock(Coupon::key(id));
        let _ = world.expect(Coupon::by_key(id), "a booking's coupon exists");
        world.update(Coupon::key(id), |c| c.used -= 1);
    }
    Ok(())
}

/// Sets coupon `coupon`'s cap, never under its use.
#[derive(Request)]
pub struct SetCouponCap {
    pub coupon: i64,
    pub cap: i64,
}

#[deed]
pub fn set_coupon_cap(world: &World<Records>, req: SetCouponCap) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
    world.ensure(req.cap >= coupon.used, Refuse::BelowUsed)?;
    world.update(coupon, |c| c.cap.set(req.cap));
    Ok(())
}

app! {
    pub Records {
        kinds: [Wallet, Coupon, Booking],
        deeds: [open_wallet, book_room, cancel_booking, refund_booking, set_coupon_cap],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
