//! A sharded hard cap through the 0.2 `hooks::Pool`: a coupon's uses split over `PARTS` parts,
//! each part's `used <= share` declared on the kind. Shared by `lock_grid.rs` (Cell 12) and the
//! live Postgres test `crates/mithaq-pg/tests/pool_cap.rs`.

use mithaq::hooks::Pool;
use mithaq::prelude::*;
#[allow(unused_imports)]
use mithaq_pg::prelude::*;

/// How many parts each coupon's cap is split over.
pub const PARTS: i64 = 4;

#[store(keeper = postgres)]
pub struct Desk;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct CouponId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct CouponUseId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct TallyId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
    Exhausted,
    BelowUsed,
}

#[kind(in = Desk, stored_as = "coupons", ids = natural)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub active: bool,
}

/// One part of a coupon's cap: at most `share` uses, `used` of them taken.
#[kind(in = Desk, stored_as = "parts", ids = natural)]
#[check(used <= share, refuses = Refuse::BelowUsed)]
pub struct Part {
    #[key]
    #[group]
    pub coupon_id: CouponId,
    #[key]
    pub part: i64,
    pub used: i64,
    pub share: i64,
}

/// One use of a coupon, taken from part `part`.
#[kind(in = Desk, stored_as = "coupon_uses", ids = natural)]
pub struct CouponUse {
    #[key]
    pub id: CouponUseId,
    #[group]
    pub coupon_id: CouponId,
    pub part: i64,
}

/// A count written by the audits.
#[kind(in = Desk, stored_as = "tallies", ids = natural)]
pub struct Tally {
    #[key]
    pub id: TallyId,
    pub value: i64,
}

#[derive(Request)]
pub struct UseCoupon {
    pub id: CouponUseId,
    pub coupon: CouponId,
}

/// Takes one use from a part with room; every part full: `Exhausted`.
#[deed]
pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    world.ensure(coupon.active, Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    world.write(pool.take(Part::part, Refuse::Exhausted, |part| CouponUse::new().id(req.id).coupon_id(coupon.id).part(part)));
    Ok(())
}

#[derive(Request)]
pub struct Refund {
    pub id: CouponUseId,
}

/// Gives the use back to the part it was taken from, and drops the use.
#[deed]
pub fn refund(world: &World<Desk>, req: Refund) -> Result<(), Refuse> {
    let r = world.require(CouponUse::key(req.id), Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, r.coupon_id);
    world.write(pool.give_back(Part::key(r.coupon_id, r.part)));
    world.delete(r);
    Ok(())
}

#[derive(Request)]
pub struct SetCap {
    pub coupon: CouponId,
    pub cap: i64,
}

/// Splits `cap` over the coupon's `PARTS` parts (creating absent ones); a part already past its
/// new share: `BelowUsed`.
#[deed]
pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
    let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
    world.write(pool.set_total_cap(req.cap, PARTS, |i, share| Part::new().coupon_id(coupon.id).part(i).used(0).share(share)));
    Ok(())
}

#[derive(Request)]
pub struct Audit {
    pub tally: TallyId,
    pub coupon: CouponId,
}

/// A group holder on the coupon_uses: a coupon's uses counted under its group lock.
#[deed]
pub fn count_uses(world: &World<Desk>, req: Audit) -> Result<(), Refuse> {
    let uses = world.lock(CouponUse::group(req.coupon));
    world.insert(Tally::new().id(req.tally).value(uses.len()));
    Ok(())
}

/// A group holder on the parts: a coupon's taken uses summed under its group lock.
#[deed]
pub fn sum_used(world: &World<Desk>, req: Audit) -> Result<(), Refuse> {
    let parts = world.lock(Part::group(req.coupon));
    world.insert(Tally::new().id(req.tally).value(parts.sum(Part::used)));
    Ok(())
}

app! {
    pub Desk {
        kinds: [Coupon, Part, CouponUse, Tally],
        deeds: [use_coupon, refund, set_cap, count_uses, sum_used],
    }
}

/// The tables, for a private Postgres cluster (a `Stored` id is a `uuid` there).
#[allow(dead_code)]
pub const SCHEMA: &str = "
CREATE TABLE coupons (id uuid PRIMARY KEY, active boolean NOT NULL);
CREATE TABLE parts (coupon_id uuid NOT NULL, part int8 NOT NULL, used int8 NOT NULL, share int8 NOT NULL, PRIMARY KEY (coupon_id, part));
CREATE TABLE coupon_uses (id uuid PRIMARY KEY, coupon_id uuid NOT NULL, part int8 NOT NULL);
CREATE TABLE tallies (id uuid PRIMARY KEY, value int8 NOT NULL);
";
