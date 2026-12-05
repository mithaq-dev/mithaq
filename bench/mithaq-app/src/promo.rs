//! A hot promotion as Mithaq deeds, twice: [`redeem`] keeps the cap on one record, as the
//! reference (`venue_ref_sql::promo`) does; [`redeem_pooled`] splits the same cap over the parts
//! of a `hooks::Pool`, so concurrent buyers spread over the parts instead of meeting on one row.
//! No lock is written in either; `tests/promo.rs` has both catalogs judged by `mithaq-check`.

use mithaq::hooks::Pool;
use mithaq::prelude::*;
use mithaq::{Out, Req};
use mithaq_pg::pg::{execute, Conn, Cx, Stats, Strategy};
use mithaq_pg::PostgresStore as _;
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Outcome, Refusal};

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromoId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct UseId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoPromo,
    Spent,
    NoUse,
    BelowUsed,
}

#[derive(Request)]
pub struct Redeem {
    pub id: UseId,
    pub promo: PromoId,
}

#[derive(Request)]
pub struct Refund {
    pub id: UseId,
}

// ---------------------------------------------------------------- the cap on one record

/// The promotion kept on one record, as the reference keeps it.
#[store(keeper = postgres)]
pub struct PromoDesk;

#[kind(in = PromoDesk, stored_as = "promos", ids = natural)]
pub struct Promo {
    #[key]
    pub id: PromoId,
    pub cap: i64,
    pub used: i64,
}

#[kind(in = PromoDesk, stored_as = "promo_uses", ids = fresh)]
pub struct PromoUse {
    #[key]
    pub id: UseId,
    pub promo_id: PromoId,
}

#[deed]
pub fn redeem(world: &World<PromoDesk>, req: Redeem) -> Result<(), Refuse> {
    let p = world.require(Promo::key(req.promo), Refuse::NoPromo)?;
    world.ensure(p.used < p.cap, Refuse::Spent)?;
    world.update(p, |p| p.used += 1);
    world.insert(PromoUse::new().id(req.id).promo_id(req.promo));
    Ok(())
}

#[deed]
pub fn refund(world: &World<PromoDesk>, req: Refund) -> Result<(), Refuse> {
    let u = world.require(PromoUse::key(req.id), Refuse::NoUse)?;
    world.delete(u);
    world.update(Promo::key(u.promo_id), |p| p.used -= 1);
    Ok(())
}

app! {
    pub PromoDesk {
        kinds: [Promo, PromoUse],
        deeds: [redeem, refund],
    }
}

// ---------------------------------------------------------------- the cap split over a pool

/// The same promotion with its cap split over parts.
#[store(keeper = postgres)]
pub struct PoolDesk;

/// One part of a promotion's cap: at most `share` uses, `used` of them taken.
#[kind(in = PoolDesk, stored_as = "pool_parts", ids = natural)]
#[check(used <= share, refuses = Refuse::BelowUsed)]
pub struct PoolPart {
    #[key]
    #[group]
    pub promo_id: PromoId,
    #[key]
    pub part: i64,
    pub used: i64,
    pub share: i64,
}

/// One use, taken from part `part`.
#[kind(in = PoolDesk, stored_as = "pool_uses", ids = fresh)]
pub struct PoolUse {
    #[key]
    pub id: UseId,
    pub promo_id: PromoId,
    pub part: i64,
}

/// Takes one use from a part with room; every part full: `Spent`.
#[deed]
pub fn redeem_pooled(world: &World<PoolDesk>, req: Redeem) -> Result<(), Refuse> {
    let pool = Pool::parts(PoolPart::used, PoolPart::share).among(PoolPart::promo_id, req.promo);
    world.write(pool.take(PoolPart::part, Refuse::Spent, |part| PoolUse::new().id(req.id).promo_id(req.promo).part(part)));
    Ok(())
}

/// Gives the use back to the part it was taken from.
#[deed]
pub fn refund_pooled(world: &World<PoolDesk>, req: Refund) -> Result<(), Refuse> {
    let u = world.require(PoolUse::key(req.id), Refuse::NoUse)?;
    let pool = Pool::parts(PoolPart::used, PoolPart::share).among(PoolPart::promo_id, u.promo_id);
    world.write(pool.give_back(PoolPart::key(u.promo_id, u.part)));
    world.delete(u);
    Ok(())
}

app! {
    pub PoolDesk {
        kinds: [PoolPart, PoolUse],
        deeds: [redeem_pooled, refund_pooled],
    }
}

/// The pool's tables (the reference's are `venue_ref_sql::promo::SCHEMA`).
pub const POOL_SCHEMA: &str = "
CREATE TABLE pool_parts (promo_id int8 NOT NULL, part int8 NOT NULL, used int8 NOT NULL, share int8 NOT NULL, PRIMARY KEY (promo_id, part));
CREATE TABLE pool_uses (id uuid PRIMARY KEY, promo_id int8 NOT NULL, part int8 NOT NULL);
";

/// The pool's invariants, each as a query that returns the number of violations: `$1` is the cap.
pub const POOL_INVARIANTS: &[(&str, &str)] = &[
    ("P1 uses past the cap", "SELECT greatest((SELECT count(*) FROM pool_uses) - $1::int8, 0)::int8"),
    ("P2 counter off", "SELECT (SELECT count(*) FROM pool_parts WHERE used > share OR used < 0) + CASE WHEN (SELECT coalesce(sum(used), 0) FROM pool_parts) = (SELECT count(*) FROM pool_uses) THEN 0 ELSE 1 END"),
];

// ---------------------------------------------------------------- called like the reference

/// The runtime context of each catalog: the cap on one record, and the pool.
pub fn contexts() -> (Cx, Cx) {
    (mithaq_pg::context(&PromoDesk::catalog(), PromoDesk::deployment()), mithaq_pg::context(&PoolDesk::catalog(), PoolDesk::deployment()))
}

fn outcome(r: Option<Result<Out<()>, Refuse>>) -> Option<Outcome<()>> {
    r.map(|r| {
        r.map(|_| ()).map_err(|e| match e {
            Refuse::NoPromo => Refusal::NoCoupon,
            Refuse::Spent | Refuse::BelowUsed => Refusal::CouponSpent,
            Refuse::NoUse => Refusal::NoBooking,
        })
    })
}

/// Takes one use of `promo`, on one record (`pooled`: from the pool).
pub async fn redeem_use(cx: &Cx, conn: &mut Conn, strategy: Strategy, pooled: bool, id: &Id, promo: i64) -> (Stats, Option<Outcome<()>>) {
    let req = Req::new(Redeem { id: UseId(id.0.clone()), promo: PromoId(promo) });
    let (stats, r) = if pooled { execute::<redeem_pooled>(cx, conn, &req, strategy).await } else { execute::<redeem>(cx, conn, &req, strategy).await };
    (stats, outcome(r))
}

/// Gives a use back.
pub async fn refund_use(cx: &Cx, conn: &mut Conn, strategy: Strategy, pooled: bool, id: &Id) -> (Stats, Option<Outcome<()>>) {
    let req = Req::new(Refund { id: UseId(id.0.clone()) });
    let (stats, r) = if pooled { execute::<refund_pooled>(cx, conn, &req, strategy).await } else { execute::<refund>(cx, conn, &req, strategy).await };
    (stats, outcome(r))
}
