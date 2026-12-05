//! The feature case `booking_refund`: two optional reads in one deed, and a lock on a record the
//! deed itself writes.
//!
//! 1. `cancel_booking` (two `if let Some(..) = world.read(..)`, line by line) and
//!    `refund_booking` (`world.lock`, then `world.expect`) pass in the whole design,
//!    beside `open_wallet`, `book_room` and a `set_coupon_cap` that decides on `used`.
//! 2. Two controls, each one change to the exported text: the coupon written by the nullable
//!    field is refused; the wallet lock left shared still passes (the insert's exclusive row lock).
//! 3. The run on Postgres, one request at a time, under each strategy: a booking with a coupon,
//!    one with none, and (for `cancel_booking`) one whose user has no wallet.
//!
//! The checker part is skipped with a note where `mithaq-check` is not built; the Postgres part
//! where `initdb` is not on `PATH`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mithaq::{Out, Req};
use mithaq_features::booking_refund::{
    book_room, cancel_booking, catalog, open_wallet, refund_booking, set_coupon_cap, BookRoom,
    BookingId, CancelBooking, OpenWallet, Refuse, RefundBooking, SetCouponCap,
};
use mithaq_features::nullable_lock::api::part_id as id;
use mithaq_features::{SCHEMA, TABLES};
use mithaq_pg::pg::{execute, Conn, Pg, Strategy};

/// The coupon's `used` (kind 3, field 2) lowered by the carried input.
const WRITE_BY_INPUT: &str = "set k3[in2].2 -= 1";
/// The same write by the booking's own nullable field (read 0, field 3).
const WRITE_BY_FIELD: &str = "set k3[r0.3].2 -= 1";

fn exported() -> mithaq_cli::Exported {
    mithaq_cli::export(&catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("the case must export: {e:?}"))
}

/// Each item's verdict: its id, and the lacks of its refusals (none: it passes).
/// `text` with no shared block: every design whole (`mithaq-check text-ir --flat`).
fn flat(text: &str) -> Option<String> {
    use std::io::Write as _;
    let checker = mithaq_cli::checker_path()?;
    let mut child = std::process::Command::new(checker).args(["text-ir", "--flat"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().expect("mithaq-check runs");
    child.stdin.take()?.write_all(text.as_bytes()).expect("the text is written");
    Some(String::from_utf8(child.wait_with_output().expect("mithaq-check answers").stdout).expect("utf-8"))
}

fn verdicts(text: &str) -> Option<Vec<(String, Vec<String>)>> {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return None;
    };
    let answers = mithaq_cli::check_batch(&checker, text).expect("mithaq-check answers");
    Some(
        answers
            .iter()
            .map(|a| {
                let lacks = a["refusals"].as_array().into_iter().flatten().map(|r| r["lack"]["name"].as_str().unwrap_or("?").to_string()).collect();
                (a["id"].as_str().unwrap_or("?").to_string(), lacks)
            })
            .collect(),
    )
}

#[test]
fn both_ways_of_writing_the_refund_pass_in_the_whole_design() {
    let e = exported();
    // nowhere is the coupon written by the nullable field itself
    assert!(e.whole.contains(WRITE_BY_INPUT) && !e.whole.contains("k3[r0.3]"));
    assert_eq!(e.deeds, ["open_wallet", "book_room", "cancel_booking", "refund_booking", "set_coupon_cap"]);
    let Some(whole) = verdicts(&e.whole) else { return };
    assert_eq!(whole, vec![("whole".to_string(), vec![])]);
}

/// `cancel_booking`'s coupon write on the path "no wallet, a coupon" is a fallback write: what
/// guards it is that none of the three cases holds. Keyed by the field itself it is refused.
#[test]
fn the_coupon_write_by_the_nullable_field_is_refused() {
    let whole = exported().whole;
    let Some(v) = verdicts(&whole.replace(WRITE_BY_INPUT, WRITE_BY_FIELD)) else { return };
    assert!(v[0].1.contains(&"unguardedRead".to_string()), "{v:?}");
}

/// `refund_booking`, its lock on the wallet it writes left shared: the whole design passes. The store's
/// landing takes the wallet's `Kind#row` exclusively at every write of it, `open_wallet`'s insert
/// included (before, an insert took only the shared writer key, and this control was refused
/// `writerNotLocked`), so the shared lock no longer lets `open_wallet` in.
#[test]
fn the_lock_on_a_written_record_left_shared_passes_beside_the_inserts_row_lock() {
    let e = exported();
    // `refund_booking`'s lock on the wallet it writes (by the request's user): exclusive
    let wallet = e.names.lines().find_map(|l| l.split_once(" = Wallet:").map(|(k, _)| k.to_string())).expect("the wallet's kind");
    let own_lock = format!("     lock a0 {wallet} g0 [in1]\n");
    let Some(whole) = flat(&e.whole) else { return };
    // the deeds of the whole design, in catalog order: `refund_booking` is deed 3
    let mut deeds: Vec<String> = whole.split("\n  deed {\n").map(str::to_string).collect();
    assert!(deeds[4].contains(&own_lock), "the control edits these lines:\n{}", deeds[4]);
    deeds[4] = deeds[4].replacen(&own_lock, &format!("     lock a0 {wallet} g0 [in1] shared\n"), 1);
    let Some(v) = verdicts(&deeds.join("\n  deed {\n")) else { return };
    assert_eq!(v, vec![("whole".to_string(), vec![])]);
}

async fn numbers(db: &tokio_postgres::Client, sql: &str) -> Vec<i64> {
    let row = db.query_one(sql, &[]).await.expect("the query");
    (0..row.len()).map(|i| row.get(i)).collect()
}

/// `answer` must be `Some(expected)`: a fault shows its cause.
macro_rules! is {
    ($call:expr, $want:expr) => {{
        let (stats, out): (_, Option<Result<Out<()>, Refuse>>) = $call.await;
        assert_eq!(out.map(|r| r.map(|o| o.plain())), Some($want), "fault: {:?}", stats.fault);
    }};
}

#[test]
fn a_refund_with_and_without_a_coupon_runs_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/features-refund-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55446, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // `natural`: cancel_booking (two optional reads); else refund_booking (lock, then expect)
        for (natural, s) in [true, false].into_iter().flat_map(|n| [Strategy::Planned, Strategy::Locking, Strategy::Serializable].map(|s| (n, s))) {
            // user 5 has 100; coupon 9 has two uses; booking 4 is of user 77, who has no wallet
            pg.fresh_db("refund", &format!("{SCHEMA}\nINSERT INTO wallets VALUES (5, 100); INSERT INTO coupons VALUES (9, 2, 0); INSERT INTO bookings VALUES ('{}', 77, 30, NULL);", id(4)));
            let cx = Arc::new(mithaq_pg::context(&catalog(), mithaq_pg::deployment(TABLES, &[])));
            tokio::task::LocalSet::new().block_on(&rt, async {
                let url = pg.url("refund");
                let mut conn = Conn::connect(&url, Duration::ZERO).await;
                let (cx, conn) = (&*cx, &mut conn);
                let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
                tokio::spawn(driver);
                let state = "SELECT (SELECT balance FROM wallets WHERE user_id = 5), (SELECT used FROM coupons WHERE id = 9), (SELECT count(*) FROM bookings), (SELECT count(*) FROM wallets)";
                let book = |n: u128, price: i64, coupon: Option<i64>| Req::new(BookRoom { booking: BookingId(id(n)), user: 5, price, coupon });
                let cap = |cap: i64| Req::new(SetCouponCap { coupon: 9, cap });
                macro_rules! cancel {
                    ($n:expr, $want:expr) => {
                        if natural {
                            is!(execute::<cancel_booking>(cx, conn, &Req::new(CancelBooking { booking: BookingId(id($n)) }), s), $want)
                        } else {
                            is!(execute::<refund_booking>(cx, conn, &Req::new(RefundBooking { booking: BookingId(id($n)) }), s), $want)
                        }
                    };
                }

                is!(execute::<open_wallet>(cx, conn, &Req::new(OpenWallet { user: 5 }), s), Err(Refuse::WalletExists));
                is!(execute::<open_wallet>(cx, conn, &Req::new(OpenWallet { user: 6 }), s), Ok(()));
                // booking 1 takes coupon 9, booking 2 takes none; a third is too dear
                is!(execute::<book_room>(cx, conn, &book(1, 80, Some(9)), s), Ok(()));
                is!(execute::<book_room>(cx, conn, &book(2, 10, None), s), Ok(()));
                is!(execute::<book_room>(cx, conn, &book(3, 50, None), s), Err(Refuse::LowBalance));
                assert_eq!(numbers(&db, state).await, [10, 1, 3, 2], "{natural} {s:?}");
                is!(execute::<set_coupon_cap>(cx, conn, &cap(0), s), Err(Refuse::BelowUsed));

                // with a coupon: the price comes back and the coupon's use is given back
                cancel!(1, Ok(()));
                assert_eq!(numbers(&db, state).await, [90, 0, 2, 2], "{natural} {s:?}: booking 1 refunds 80 and gives coupon 9 its use back");
                is!(execute::<set_coupon_cap>(cx, conn, &cap(0), s), Ok(()));
                // with none: the price comes back, no coupon is touched
                cancel!(2, Ok(()));
                assert_eq!(numbers(&db, state).await, [100, 0, 1, 2], "{natural} {s:?}: booking 2 refunds 10");
                cancel!(2, Err(Refuse::NoBooking));
                // no wallet: the line-by-line form writes none; the other takes the wallet as present
                if natural {
                    cancel!(4, Ok(()));
                    assert_eq!(numbers(&db, state).await, [100, 0, 0, 2], "{s:?}: booking 4 goes, no wallet is made");
                }
            });
        }
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
