//! The reference's behaviour, command by command, on a private Postgres cluster: the specification
//! a port must match. Every mode gives the same answers when requests run one at a time.
//!
//! Needs `initdb`, `pg_ctl` and `psql` on `PATH`; skipped with a note when `initdb` is missing.

use std::path::PathBuf;

use mithaq_pg::pg::Pg;
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::*;

/// The seed every behaviour test starts from.
pub const SEED: &str = "
INSERT INTO users VALUES (1, 'tariq'), (2, 'layla'), (3, 'zayd');
INSERT INTO wallets VALUES (1, 100), (2, 30);
INSERT INTO rooms VALUES (10, 'hall', 40, true), (11, 'studio', 25, false);
INSERT INTO coupons VALUES (7, 1, 0, 15);
";

fn cluster() -> Option<Pg> {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return None;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ref-sql-pg");
    std::fs::create_dir_all(&root).unwrap();
    Some(Pg::start(&root.canonicalize().unwrap(), 55440, false))
}

async fn connect(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(conn);
    client
}

#[test]
fn every_mode_answers_alike_one_request_at_a_time() {
    let Some(pg) = cluster() else { return };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (n, mode) in [Mode::Naive, Mode::ForUpdate, Mode::Serializable].into_iter().enumerate() {
            let db_name = format!("behaviour_{n}");
            pg.fresh_db(&db_name, &format!("{SCHEMA}\n{SEED}"));
            rt.block_on(async {
                let mut db = connect(&pg.url(&db_name)).await;
                let db = &mut db;
                let b = Id::from_u128;
                // wallets
                assert_eq!(open_wallet(db, mode, 3).await.unwrap(), Ok(()));
                assert_eq!(open_wallet(db, mode, 3).await.unwrap(), Err(Refusal::WalletExists));
                assert_eq!(open_wallet(db, mode, 99).await.unwrap(), Err(Refusal::NoUser));
                assert_eq!(top_up_wallet(db, mode, 3, 20).await.unwrap(), Ok(20));
                assert_eq!(top_up_wallet(db, mode, 99, 20).await.unwrap(), Err(Refusal::NoWallet));
                // booking: the refusals, in the order the command checks them
                assert_eq!(book_room(db, mode, b(1), 99, 1, 1, None).await.unwrap(), Err(Refusal::NoRoom));
                assert_eq!(book_room(db, mode, b(1), 11, 1, 1, None).await.unwrap(), Err(Refusal::RoomClosed));
                assert_eq!(book_room(db, mode, b(1), 10, 1, 1, Some(99)).await.unwrap(), Err(Refusal::NoCoupon));
                assert_eq!(book_room(db, mode, b(1), 10, 1, 2, None).await.unwrap(), Err(Refusal::Insufficient));
                // tariq books the hall on day 1 with the coupon: 40 - 15 = 25 paid
                assert_eq!(book_room(db, mode, b(1), 10, 1, 1, Some(7)).await.unwrap(), Ok(25));
                assert_eq!(book_room(db, mode, b(2), 10, 1, 2, None).await.unwrap(), Err(Refusal::Taken));
                // the coupon's one use is taken: layla cannot use it on day 2
                assert_eq!(book_room(db, mode, b(2), 10, 2, 2, Some(7)).await.unwrap(), Err(Refusal::CouponSpent));
                assert_eq!(room_schedule(db, mode, 10, 1).await.unwrap(), Ok(Some(1)));
                assert_eq!(room_schedule(db, mode, 10, 2).await.unwrap(), Ok(None));
                assert_eq!(room_schedule(db, mode, 99, 1).await.unwrap(), Err(Refusal::NoRoom));
                // the cap cannot go below the uses taken; it can be raised
                assert_eq!(set_coupon_cap(db, mode, 7, 0).await.unwrap(), Err(Refusal::BelowUsed));
                assert_eq!(set_coupon_cap(db, mode, 7, 2).await.unwrap(), Ok(()));
                assert_eq!(set_coupon_cap(db, mode, 99, 2).await.unwrap(), Err(Refusal::NoCoupon));
                // a closed room takes no new booking and keeps the old ones
                assert_eq!(set_room_open(db, mode, 10, false).await.unwrap(), Ok(()));
                assert_eq!(book_room(db, mode, b(3), 10, 3, 1, None).await.unwrap(), Err(Refusal::RoomClosed));
                assert_eq!(set_room_open(db, mode, 10, true).await.unwrap(), Ok(()));
                assert_eq!(set_room_open(db, mode, 99, true).await.unwrap(), Err(Refusal::NoRoom));
                // cancelling refunds the 25 and gives the coupon use back
                assert_eq!(cancel_booking(db, mode, b(1)).await.unwrap(), Ok(25));
                assert_eq!(cancel_booking(db, mode, b(1)).await.unwrap(), Err(Refusal::NoBooking));
                let balance: i64 = db.query_one("SELECT balance FROM wallets WHERE user_id = 1", &[]).await.unwrap().get(0);
                let used: i64 = db.query_one("SELECT used FROM coupons WHERE id = 7", &[]).await.unwrap().get(0);
                assert_eq!((balance, used), (100, 0));
                // 100 + 30 seeded, 20 topped up
                for (name, sql) in INVARIANTS {
                    let broken: i64 = if sql.contains("$1") { db.query_one(*sql, &[&150i64]).await } else { db.query_one(*sql, &[]).await }.unwrap().get(0);
                    assert_eq!(broken, 0, "{name} ({})", mode.name());
                }
            });
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
