//! The ported commands, called like the reference's (`venue_ref_sql`): one async function per
//! command, taking the runtime context, a connection and a strategy where the reference takes a
//! client and a mode. Each answers the run's statistics and, where the request was decided at all,
//! the reference's own `Outcome`; `None` is a fault (a database error, a retry budget spent), not
//! an answer.

use mithaq::{Out, Req};
use mithaq_pg::pg::{execute, Conn, Cx, Stats, Strategy};
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Outcome, Refusal};

use crate::*;

fn refusal(r: Refuse) -> Refusal {
    match r {
        Refuse::WalletExists => Refusal::WalletExists,
        Refuse::NoUser => Refusal::NoUser,
        Refuse::NoWallet => Refusal::NoWallet,
        Refuse::NoRoom => Refusal::NoRoom,
        Refuse::RoomClosed => Refusal::RoomClosed,
        Refuse::Taken => Refusal::Taken,
        Refuse::Insufficient => Refusal::Insufficient,
        Refuse::NoCoupon => Refusal::NoCoupon,
        Refuse::CouponSpent => Refusal::CouponSpent,
        Refuse::NoBooking => Refusal::NoBooking,
        Refuse::BelowUsed => Refusal::BelowUsed,
    }
}

fn run<A: mithaq::Answer, T>(r: Option<Result<Out<A>, Refuse>>, answer: impl FnOnce(A) -> T) -> Option<Outcome<T>> {
    r.map(|r| r.map(|a| answer(a.plain())).map_err(refusal))
}

/// Opens a wallet with a zero balance for `user`; one wallet per user.
pub async fn open_wallet(cx: &Cx, conn: &mut Conn, strategy: Strategy, user: i64) -> (Stats, Option<Outcome<()>>) {
    let (stats, r) = execute::<crate::open_wallet>(cx, conn, &Req::new(OpenWallet { user: UserId(user) }), strategy).await;
    (stats, run(r, |()| ()))
}

/// Adds `amount` to the user's wallet. Answers the new balance.
pub async fn top_up_wallet(cx: &Cx, conn: &mut Conn, strategy: Strategy, user: i64, amount: i64) -> (Stats, Option<Outcome<i64>>) {
    let (stats, r) = execute::<crate::top_up_wallet>(cx, conn, &Req::new(TopUpWallet { user: UserId(user), amount: Cents(amount) }), strategy).await;
    (stats, run(r, |c| c.0))
}

/// Books `room` on `day` for `user`, paying from the wallet, optionally taking one use of `coupon`.
/// Answers the amount paid.
pub async fn book_room(cx: &Cx, conn: &mut Conn, strategy: Strategy, booking: &Id, room: i64, day: i64, user: i64, coupon: Option<i64>) -> (Stats, Option<Outcome<i64>>) {
    let req = BookRoom {
        booking: BookingId(booking.0.clone()),
        room: RoomId(room),
        day,
        user: UserId(user),
        coupon: coupon.map(CouponId),
    };
    let (stats, r) = execute::<crate::book_room>(cx, conn, &Req::new(req), strategy).await;
    (stats, run(r, |b| b.paid.0))
}

/// Cancels a booking: deletes it, refunds what was paid, gives the coupon use back. Answers the
/// refund.
pub async fn cancel_booking(cx: &Cx, conn: &mut Conn, strategy: Strategy, booking: &Id) -> (Stats, Option<Outcome<i64>>) {
    let (stats, r) = execute::<crate::cancel_booking>(cx, conn, &Req::new(CancelBooking { booking: BookingId(booking.0.clone()) }), strategy).await;
    (stats, run(r, |r| r.amount.0))
}

/// Sets a coupon's cap, never below the uses already taken.
pub async fn set_coupon_cap(cx: &Cx, conn: &mut Conn, strategy: Strategy, coupon: i64, cap: i64) -> (Stats, Option<Outcome<()>>) {
    let (stats, r) = execute::<crate::set_coupon_cap>(cx, conn, &Req::new(SetCouponCap { coupon: CouponId(coupon), cap }), strategy).await;
    (stats, run(r, |()| ()))
}

/// Opens or closes a room for new bookings. Existing bookings stay.
pub async fn set_room_open(cx: &Cx, conn: &mut Conn, strategy: Strategy, room: i64, open: bool) -> (Stats, Option<Outcome<()>>) {
    let (stats, r) = execute::<crate::set_room_open>(cx, conn, &Req::new(SetRoomOpen { room: RoomId(room), open }), strategy).await;
    (stats, run(r, |()| ()))
}

/// Who holds `room` on `day`, if anyone: the booking's user. Reads only.
pub async fn room_schedule(cx: &Cx, conn: &mut Conn, strategy: Strategy, room: i64, day: i64) -> (Stats, Option<Outcome<Option<i64>>>) {
    let (stats, r) = execute::<crate::room_schedule>(cx, conn, &Req::new(RoomSchedule { room: RoomId(room), day }), strategy).await;
    (stats, run(r, |who| who.map(|u| u.0)))
}
