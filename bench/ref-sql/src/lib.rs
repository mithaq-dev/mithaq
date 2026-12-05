//! The venue desk, written the traditional way: one hand-written SQL transaction per command.
//!
//! Seven commands over five tables (`schema.sql`). Each command runs in one of three [`Mode`]s,
//! which differ only in concurrency control:
//!
//! - [`Mode::Naive`]: `READ COMMITTED`, check then act, no locks. This is what most handlers look
//!   like before their first incident. It breaks invariants I1 to I4 under contention.
//! - [`Mode::ForUpdate`]: `READ COMMITTED` with a hand-placed `SELECT … FOR UPDATE` on every row a
//!   decision depends on. Correct, at the price of a reviewer checking every lock by hand.
//! - [`Mode::Serializable`]: `SERIALIZABLE` with no explicit locks; the caller retries a
//!   transaction Postgres aborts (SQLSTATE 40001 or 40P01).
//!
//! A command returns `Ok(outcome)` when its transaction committed, where the outcome is either the
//! command's answer or a business refusal, and `Err` for a database error (retryable ones
//! included: see [`retryable`]).

use tokio_postgres::{Client, Error, Transaction};

pub mod promo;

/// The tables.
pub const SCHEMA: &str = include_str!("../schema.sql");

/// The four invariants, each as a query that returns the number of violations. I4 takes the total
/// ever paid in (seeded balances plus committed top-ups) as `$1`.
pub const INVARIANTS: &[(&str, &str)] = &[
    ("I1 no double booking", "SELECT count(*) FROM (SELECT 1 FROM bookings GROUP BY room_id, day HAVING count(*) > 1) x"),
    ("I2 coupon uses within cap and counted", "SELECT count(*) FROM coupons c WHERE c.used > c.cap OR c.used <> (SELECT count(*) FROM bookings b WHERE b.coupon_id = c.id)"),
    ("I3 no negative balance", "SELECT count(*) FROM wallets WHERE balance < 0"),
    ("I4 money conserved", "SELECT CASE WHEN (SELECT coalesce(sum(balance), 0) FROM wallets) + (SELECT coalesce(sum(paid), 0) FROM bookings) = $1::int8 THEN 0 ELSE 1 END::int8"),
];

/// How a command protects itself against the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `READ COMMITTED`, no locks.
    Naive,
    /// `READ COMMITTED`, `FOR UPDATE` on every row a decision reads.
    ForUpdate,
    /// `SERIALIZABLE`, the caller retries.
    Serializable,
}

impl Mode {
    /// The mode's name on the command line and in reports.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Naive => "ref-naive",
            Mode::ForUpdate => "ref-for-update",
            Mode::Serializable => "ref-serializable",
        }
    }
    fn lock(self) -> &'static str {
        if self == Mode::ForUpdate { " FOR UPDATE" } else { "" }
    }
}

/// Why a command did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `open_wallet`: the user has a wallet.
    WalletExists,
    /// No such user.
    NoUser,
    /// The user has no wallet.
    NoWallet,
    /// No such room.
    NoRoom,
    /// The room is closed.
    RoomClosed,
    /// The room is booked that day.
    Taken,
    /// The wallet holds less than the price.
    Insufficient,
    /// No such coupon.
    NoCoupon,
    /// Every use of the coupon is taken.
    CouponSpent,
    /// No such booking.
    NoBooking,
    /// `set_coupon_cap`: the new cap is below the uses already taken.
    BelowUsed,
}

/// A committed command's result: its answer, or the refusal that made it change nothing.
pub type Outcome<T> = Result<T, Refusal>;

/// Whether the transaction may be run again as it is (a serialization failure or a deadlock).
pub fn retryable(e: &Error) -> bool {
    matches!(e.code().map(|c| c.code()), Some("40001") | Some("40P01"))
}

static ROUND_TRIP_MICROS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Simulates a network: from now on every statement (`BEGIN` and `COMMIT` included) first waits
/// `d`, once, as a round trip to a distant database would. Zero, the default, waits for nothing.
pub fn set_round_trip(d: std::time::Duration) {
    ROUND_TRIP_MICROS.store(d.as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// One round trip's wait.
async fn trip() {
    let us = ROUND_TRIP_MICROS.load(std::sync::atomic::Ordering::Relaxed);
    if us > 0 {
        tokio::time::sleep(std::time::Duration::from_micros(us)).await;
    }
}

/// A transaction whose every statement first waits one simulated round trip.
struct Tx<'a>(Transaction<'a>);

type Params<'p> = &'p [&'p (dyn tokio_postgres::types::ToSql + Sync)];

impl Tx<'_> {
    async fn query_opt(&self, sql: &str, params: Params<'_>) -> Result<Option<tokio_postgres::Row>, Error> {
        trip().await;
        self.0.query_opt(sql, params).await
    }
    async fn query_one(&self, sql: &str, params: Params<'_>) -> Result<tokio_postgres::Row, Error> {
        trip().await;
        self.0.query_one(sql, params).await
    }
    async fn execute(&self, sql: &str, params: Params<'_>) -> Result<u64, Error> {
        trip().await;
        self.0.execute(sql, params).await
    }
}

async fn begin(db: &mut Client, mode: Mode) -> Result<Tx<'_>, Error> {
    trip().await;
    let level = if mode == Mode::Serializable { tokio_postgres::IsolationLevel::Serializable } else { tokio_postgres::IsolationLevel::ReadCommitted };
    Ok(Tx(db.build_transaction().isolation_level(level).start().await?))
}

/// Commits when the command answered, rolls back when it refused (it wrote nothing by then).
async fn finish<T>(tx: Tx<'_>, out: Outcome<T>) -> Result<Outcome<T>, Error> {
    trip().await;
    match out {
        Ok(_) => tx.0.commit().await?,
        Err(_) => tx.0.rollback().await?,
    }
    Ok(out)
}

/// Opens a wallet with a zero balance for `user`; one wallet per user.
pub async fn open_wallet(db: &mut Client, mode: Mode, user: i64) -> Result<Outcome<()>, Error> {
    let tx = begin(db, mode).await?;
    let out = async {
        if tx.query_opt("SELECT 1 FROM users WHERE id = $1", &[&user]).await?.is_none() {
            return Ok(Err(Refusal::NoUser));
        }
        let n = tx.execute("INSERT INTO wallets (user_id, balance) VALUES ($1, 0) ON CONFLICT DO NOTHING", &[&user]).await?;
        Ok(if n == 1 { Ok(()) } else { Err(Refusal::WalletExists) })
    }
    .await?;
    finish(tx, out).await
}

/// Adds `amount` to the user's wallet. Answers the new balance.
pub async fn top_up_wallet(db: &mut Client, mode: Mode, user: i64, amount: i64) -> Result<Outcome<i64>, Error> {
    let tx = begin(db, mode).await?;
    let out = async {
        // one statement: the row lock of the UPDATE makes the increment atomic in every mode
        let row = tx.query_opt("UPDATE wallets SET balance = balance + $2 WHERE user_id = $1 RETURNING balance", &[&user, &amount]).await?;
        Ok(row.map(|r| r.get::<_, i64>(0)).ok_or(Refusal::NoWallet))
    }
    .await?;
    finish(tx, out).await
}

/// Books `room` on `day` for `user`, paying from the wallet, optionally taking one use of `coupon`
/// (its `amount_off` comes off the price, never below zero). Answers the amount paid.
pub async fn book_room(db: &mut Client, mode: Mode, booking: uuid_text::Id, room: i64, day: i64, user: i64, coupon: Option<i64>) -> Result<Outcome<i64>, Error> {
    let tx = begin(db, mode).await?;
    let lock = mode.lock();
    let out = async {
        // the room row is also the lock for "this room's bookings" in the FOR UPDATE mode
        let Some(r) = tx.query_opt(&format!("SELECT price, open FROM rooms WHERE id = $1{lock}"), &[&room]).await? else { return Ok(Err(Refusal::NoRoom)) };
        let (price, open): (i64, bool) = (r.get(0), r.get(1));
        if !open {
            return Ok(Err(Refusal::RoomClosed));
        }
        let taken: i64 = tx.query_one("SELECT count(*) FROM bookings WHERE room_id = $1 AND day = $2", &[&room, &day]).await?.get(0);
        if taken > 0 {
            return Ok(Err(Refusal::Taken));
        }
        let mut paid = price;
        if let Some(c) = coupon {
            let Some(r) = tx.query_opt(&format!("SELECT cap, used, amount_off FROM coupons WHERE id = $1{lock}"), &[&c]).await? else { return Ok(Err(Refusal::NoCoupon)) };
            let (cap, used, off): (i64, i64, i64) = (r.get(0), r.get(1), r.get(2));
            if used >= cap {
                return Ok(Err(Refusal::CouponSpent));
            }
            paid = (price - off).max(0);
        }
        let Some(r) = tx.query_opt(&format!("SELECT balance FROM wallets WHERE user_id = $1{lock}"), &[&user]).await? else { return Ok(Err(Refusal::NoWallet)) };
        let balance: i64 = r.get(0);
        if balance < paid {
            return Ok(Err(Refusal::Insufficient));
        }
        // every check passed: only now the writes
        if let Some(c) = coupon {
            tx.execute("UPDATE coupons SET used = used + 1 WHERE id = $1", &[&c]).await?;
        }
        tx.execute("UPDATE wallets SET balance = balance - $2 WHERE user_id = $1", &[&user, &paid]).await?;
        tx.execute("INSERT INTO bookings (id, room_id, day, user_id, paid, coupon_id) VALUES ($1::text::uuid, $2, $3, $4, $5, $6)", &[&booking.0, &room, &day, &user, &paid, &coupon]).await?;
        Ok(Ok(paid))
    }
    .await?;
    finish(tx, out).await
}

/// Cancels a booking: deletes it, refunds what was paid, gives the coupon use back. Answers the
/// refund.
pub async fn cancel_booking(db: &mut Client, mode: Mode, booking: uuid_text::Id) -> Result<Outcome<i64>, Error> {
    let tx = begin(db, mode).await?;
    let out = async {
        // DELETE … RETURNING decides the race between two cancellations in every mode: one of them
        // deletes the row and the other finds none
        let Some(r) = tx.query_opt("DELETE FROM bookings WHERE id = $1::text::uuid RETURNING user_id, paid, coupon_id", &[&booking.0]).await? else { return Ok(Err(Refusal::NoBooking)) };
        let (user, paid, coupon): (i64, i64, Option<i64>) = (r.get(0), r.get(1), r.get(2));
        tx.execute("UPDATE wallets SET balance = balance + $2 WHERE user_id = $1", &[&user, &paid]).await?;
        if let Some(c) = coupon {
            tx.execute("UPDATE coupons SET used = used - 1 WHERE id = $1", &[&c]).await?;
        }
        Ok(Ok(paid))
    }
    .await?;
    finish(tx, out).await
}

/// Sets a coupon's cap, never below the uses already taken.
pub async fn set_coupon_cap(db: &mut Client, mode: Mode, coupon: i64, cap: i64) -> Result<Outcome<()>, Error> {
    let tx = begin(db, mode).await?;
    let lock = mode.lock();
    let out = async {
        let Some(r) = tx.query_opt(&format!("SELECT used FROM coupons WHERE id = $1{lock}"), &[&coupon]).await? else { return Ok(Err(Refusal::NoCoupon)) };
        let used: i64 = r.get(0);
        if cap < used {
            return Ok(Err(Refusal::BelowUsed));
        }
        tx.execute("UPDATE coupons SET cap = $2 WHERE id = $1", &[&coupon, &cap]).await?;
        Ok(Ok(()))
    }
    .await?;
    finish(tx, out).await
}

/// Opens or closes a room for new bookings. Existing bookings stay.
pub async fn set_room_open(db: &mut Client, mode: Mode, room: i64, open: bool) -> Result<Outcome<()>, Error> {
    let tx = begin(db, mode).await?;
    let out = async {
        let n = tx.execute("UPDATE rooms SET open = $2 WHERE id = $1", &[&room, &open]).await?;
        Ok(if n == 1 { Ok(()) } else { Err(Refusal::NoRoom) })
    }
    .await?;
    finish(tx, out).await
}

/// Who holds `room` on `day`, if anyone: the booking's user. Reads only.
pub async fn room_schedule(db: &mut Client, mode: Mode, room: i64, day: i64) -> Result<Outcome<Option<i64>>, Error> {
    let tx = begin(db, mode).await?;
    let out = async {
        if tx.query_opt("SELECT 1 FROM rooms WHERE id = $1", &[&room]).await?.is_none() {
            return Ok(Err(Refusal::NoRoom));
        }
        let row = tx.query_opt("SELECT user_id FROM bookings WHERE room_id = $1 AND day = $2 LIMIT 1", &[&room, &day]).await?;
        Ok(Ok(row.map(|r| r.get::<_, i64>(0))))
    }
    .await?;
    finish(tx, out).await
}

/// Booking ids travel as text (`xxxxxxxx-xxxx-…`), so the crate needs no uuid dependency.
pub mod uuid_text {
    /// A booking id, in the canonical 36-character form.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Id(pub String);

    impl Id {
        /// The id whose 128 bits are `n` (enough for tests and load generators).
        pub fn from_u128(n: u128) -> Id {
            let h = format!("{n:032x}");
            Id(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
        }
    }
}
