//! The ported desk answers like the reference: the scenario of `bench/ref-sql/tests/behaviour.rs`
//! (same schema, same seed, same requests in the same order, same answers and refusals, same final
//! invariants), run through `venue_desk::api` on a private Postgres cluster with `Strategy::Planned`.
//!
//! Needs `initdb`, `pg_ctl` and `psql` on `PATH`; skipped with a note when `initdb` is missing.

use std::net::TcpListener;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mithaq_pg::pg::{Conn, Pg, Strategy};
use venue_desk::api::*;
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Refusal, INVARIANTS, SCHEMA};

/// The seed every behaviour test starts from (the reference's).
pub const SEED: &str = "
INSERT INTO users VALUES (1, 'tariq'), (2, 'layla'), (3, 'zayd');
INSERT INTO wallets VALUES (1, 100), (2, 30);
INSERT INTO rooms VALUES (10, 'hall', 40, true), (11, 'studio', 25, false);
INSERT INTO coupons VALUES (7, 1, 0, 15);
";

struct TempPg {
    pg: Pg,
    root: PathBuf,
}

impl Deref for TempPg {
    type Target = Pg;
    fn deref(&self) -> &Pg {
        &self.pg
    }
}

impl Drop for TempPg {
    fn drop(&mut self) {
        self.pg.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn cluster() -> Option<TempPg> {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return None;
    }
    let port = TcpListener::bind("127.0.0.1:0").expect("free local TCP port").local_addr().unwrap().port();
    let root = std::env::temp_dir().join(format!("miq-pg-vd-beh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let canonical = root.canonicalize().unwrap();
    let pg = Pg::start(&canonical, port, false);
    Some(TempPg { pg, root: canonical })
}

async fn plain(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(conn);
    client
}

/// `answer` must be `Some(expected)`: a fault shows its cause.
macro_rules! is {
    ($call:expr, $want:expr) => {{
        let (stats, out) = $call.await;
        assert_eq!(out, Some($want), "fault: {:?}", stats.fault);
    }};
}

#[test]
fn the_port_answers_like_the_reference_one_request_at_a_time() {
    let Some(pg) = cluster() else { return };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    pg.fresh_db("behaviour", &format!("{SCHEMA}\n{SEED}"));
    let cx = Arc::new(mithaq_pg::context(&venue_desk::catalog(), venue_desk::deployment()));
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async {
        let mut conn = Conn::connect(&pg.url("behaviour"), Duration::ZERO).await;
        let (cx, conn, p) = (&*cx, &mut conn, Strategy::Planned);
        let b = Id::from_u128;
        // wallets
        is!(open_wallet(cx, conn, p, 3), Ok(()));
        is!(open_wallet(cx, conn, p, 3), Err(Refusal::WalletExists));
        is!(open_wallet(cx, conn, p, 99), Err(Refusal::NoUser));
        is!(top_up_wallet(cx, conn, p, 3, 20), Ok(20));
        is!(top_up_wallet(cx, conn, p, 99, 20), Err(Refusal::NoWallet));
        // booking: the refusals, in the order the command checks them
        is!(book_room(cx, conn, p, &b(1), 99, 1, 1, None), Err(Refusal::NoRoom));
        is!(book_room(cx, conn, p, &b(1), 11, 1, 1, None), Err(Refusal::RoomClosed));
        is!(book_room(cx, conn, p, &b(1), 10, 1, 1, Some(99)), Err(Refusal::NoCoupon));
        is!(book_room(cx, conn, p, &b(1), 10, 1, 2, None), Err(Refusal::Insufficient));
        // tariq books the hall on day 1 with the coupon: 40 - 15 = 25 paid
        is!(book_room(cx, conn, p, &b(1), 10, 1, 1, Some(7)), Ok(25));
        is!(book_room(cx, conn, p, &b(2), 10, 1, 2, None), Err(Refusal::Taken));
        // the coupon's one use is taken: layla cannot use it on day 2
        is!(book_room(cx, conn, p, &b(2), 10, 2, 2, Some(7)), Err(Refusal::CouponSpent));
        is!(room_schedule(cx, conn, p, 10, 1), Ok(Some(1)));
        is!(room_schedule(cx, conn, p, 10, 2), Ok(None));
        is!(room_schedule(cx, conn, p, 99, 1), Err(Refusal::NoRoom));
        // the cap cannot go below the uses taken; it can be raised
        is!(set_coupon_cap(cx, conn, p, 7, 0), Err(Refusal::BelowUsed));
        is!(set_coupon_cap(cx, conn, p, 7, 2), Ok(()));
        is!(set_coupon_cap(cx, conn, p, 99, 2), Err(Refusal::NoCoupon));
        // a closed room takes no new booking and keeps the old ones
        is!(set_room_open(cx, conn, p, 10, false), Ok(()));
        is!(book_room(cx, conn, p, &b(3), 10, 3, 1, None), Err(Refusal::RoomClosed));
        is!(set_room_open(cx, conn, p, 10, true), Ok(()));
        is!(set_room_open(cx, conn, p, 99, true), Err(Refusal::NoRoom));
        // cancelling refunds the 25 and gives the coupon use back
        is!(cancel_booking(cx, conn, p, &b(1)), Ok(25));
        is!(cancel_booking(cx, conn, p, &b(1)), Err(Refusal::NoBooking));
        let db = plain(&pg.url("behaviour")).await;
        let balance: i64 = db.query_one("SELECT balance FROM wallets WHERE user_id = 1", &[]).await.unwrap().get(0);
        let used: i64 = db.query_one("SELECT used FROM coupons WHERE id = 7", &[]).await.unwrap().get(0);
        assert_eq!((balance, used), (100, 0));
        // 100 + 30 seeded, 20 topped up
        for (name, sql) in INVARIANTS {
            let broken: i64 = if sql.contains("$1") { db.query_one(*sql, &[&150i64]).await } else { db.query_one(*sql, &[]).await }.unwrap().get(0);
            assert_eq!(broken, 0, "{name}");
        }
    });
}
