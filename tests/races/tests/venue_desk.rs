//! The venue desk's three check-then-act races, each forced into its breaking order (see the crate
//! documentation), under `Planned` (must answer serially) and `Unprotected` (must break).
//!
//! Needs `initdb`, `pg_ctl` and `psql` on `PATH`; skipped with a note when `initdb` is missing.

use std::path::PathBuf;
use std::sync::Arc;

use mithaq_races::{cluster, count, forced, Cx, Pg, Strategy};
use venue_desk::api::book_room;
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Refusal, INVARIANTS, SCHEMA};

/// Tariq can pay for many bookings, Zayd for exactly one; coupon 7 has one use.
const SEED: &str = "
INSERT INTO users VALUES (1, 'tariq'), (2, 'layla'), (3, 'zayd');
INSERT INTO wallets VALUES (1, 1000), (2, 1000), (3, 40);
INSERT INTO rooms VALUES (10, 'hall', 40, true);
INSERT INTO coupons VALUES (7, 1, 0, 15);
";

/// One booking request: `(booking id, room, day, user, coupon)`.
type Ask = (u128, i64, i64, i64, Option<i64>);

/// `first` is held before its commit while `second` runs whole. Answers both outcomes.
fn race(pg: &Pg, db: &str, cx: &Arc<Cx>, s: Strategy, first: Ask, second: Ask) -> (Option<Result<i64, Refusal>>, Option<Result<i64, Refusal>>) {
    pg.fresh_db(db, &format!("{SCHEMA}\n{SEED}"));
    let (cx1, cx2) = (cx.clone(), cx.clone());
    forced(
        &pg.url(db),
        "book_room",
        move |mut c| async move { book_room(&cx1, &mut c, s, &Id::from_u128(first.0), first.1, first.2, first.3, first.4).await.1 },
        move |mut c| async move { book_room(&cx2, &mut c, s, &Id::from_u128(second.0), second.1, second.2, second.3, second.4).await.1 },
    )
}

fn broken(pg: &Pg, db: &str, invariant: usize) -> i64 {
    count(&pg.url(db), INVARIANTS[invariant].1)
}

#[test]
fn forced_orders() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/races-pg");
    let Some(pg) = cluster(&root, 55443) else { return };
    let cx = Arc::new(mithaq_pg::context(&venue_desk::catalog(), venue_desk::deployment()));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // 1. Tariq and Layla ask for the same room on the same day (invariant I1).
        let (tariq, layla): (Ask, Ask) = ((1, 10, 3, 1, None), (2, 10, 3, 2, None));
        let (first, second) = race(&pg, "room", &cx, Strategy::Planned, tariq, layla);
        assert_eq!((first, second), (Some(Err(Refusal::Taken)), Some(Ok(40))), "planned: the held request must see the booking made meanwhile");
        assert_eq!(broken(&pg, "room", 0), 0);
        let (first, second) = race(&pg, "room", &cx, Strategy::Unprotected, tariq, layla);
        assert_eq!((first, second), (Some(Ok(40)), Some(Ok(40))), "unprotected: both are told they hold the room");
        assert_eq!(broken(&pg, "room", 0), 1, "unprotected: the room is booked twice");

        // 2. Two bookings of different days ask for a coupon's last use (invariant I2).
        let (a, b): (Ask, Ask) = ((1, 10, 1, 1, Some(7)), (2, 10, 2, 2, Some(7)));
        let (first, second) = race(&pg, "coupon", &cx, Strategy::Planned, a, b);
        assert_eq!((first, second), (Some(Err(Refusal::CouponSpent)), Some(Ok(25))), "planned: the last use went to the request that committed first");
        assert_eq!(broken(&pg, "coupon", 1), 0);
        let (first, second) = race(&pg, "coupon", &cx, Strategy::Unprotected, a, b);
        assert_eq!((first, second), (Some(Ok(25)), Some(Ok(25))));
        assert_eq!(broken(&pg, "coupon", 1), 1, "unprotected: the coupon is used beyond its cap");

        // 3. Zayd, who can pay for one booking, books two days at once (invariant I3).
        let (a, b): (Ask, Ask) = ((1, 10, 5, 3, None), (2, 10, 6, 3, None));
        let (first, second) = race(&pg, "wallet", &cx, Strategy::Planned, a, b);
        assert_eq!((first, second), (Some(Err(Refusal::Insufficient)), Some(Ok(40))), "planned: the wallet was already spent at the commit");
        assert_eq!(broken(&pg, "wallet", 2), 0);
        let (first, second) = race(&pg, "wallet", &cx, Strategy::Unprotected, a, b);
        assert_eq!((first, second), (Some(Ok(40)), Some(Ok(40))));
        assert_eq!(broken(&pg, "wallet", 2), 1, "unprotected: the wallet is overdrawn");
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
