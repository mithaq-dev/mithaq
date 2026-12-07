//! Keyed read-modify-write example: a coupon with a cap (referenced in the README's Verified PGO section).
//!
//! ```sh
//! cargo run -q -p mithaq-cli --example use_coupon -- --out target/use-coupon
//! cargo run -q -p mithaq-cli -- check target/use-coupon --controls --all
//! ```
//!
//! The first `check` lines are the deed as written (`ok`). The rest are the controls: the same
//! deed with its derived protection taken away, which is how a check-then-act SQL handler runs.

use mithaq::prelude::*;
use mithaq_pg::PostgresStore as _;

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

#[kind(in = Shop, stored_as = "coupons")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoCoupon,
    CouponSpent,
}

#[derive(Request)]
pub struct UseCoupon {
    pub coupon: CouponId,
}

#[deed] // a command Mithaq traces, protects and checks
pub fn use_coupon(world: &World<Shop>, req: UseCoupon) -> Result<(), Refuse> {
    // world: the data, as this command sees it. req: the request's fields.

    // require: read the coupon by its key; if there is none, refuse with NoCoupon
    let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;

    // ensure: the decision; unless a use is left, refuse with CouponSpent
    world.ensure(c.used < c.cap, Refuse::CouponSpent)?;

    // update: the write; it lands at commit, together with the protection Mithaq chose
    world.update(c, |c| c.used += 1);
    Ok(())
}

app! {
    pub Shop {
        kinds: [Coupon],
        deeds: [use_coupon],
    }
}

fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&Shop::catalog(), &Shop::deployment())
}
