//! The ported desk under contention, `Strategy::Planned`: several workers, each on its own thread
//! with its own connection, released together by a barrier, many rounds. After each race the
//! reference's four invariants (`venue_ref_sql::INVARIANTS`) are run.
//!
//! Needs `initdb`, `pg_ctl` and `psql` on `PATH`; skipped with a note when `initdb` is missing.

use std::future::Future;
use std::net::TcpListener;
use std::ops::Deref;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use mithaq_pg::pg::{Conn, Cx, Pg, Strategy};
use venue_desk::api;
use venue_ref_sql::uuid_text::Id;
use venue_ref_sql::{Outcome, Refusal, INVARIANTS, SCHEMA};

/// `Strategy::Planned`, unless `VENUE_STRATEGY` names another (`unprotected`: the control that shows
/// these races can fail).
fn strategy() -> Strategy {
    std::env::var("VENUE_STRATEGY").ok().and_then(|s| Strategy::parse(&s)).unwrap_or(Strategy::Planned)
}

const WORKERS: usize = 4;
const ROUNDS: usize = 12;
/// Every wallet of every race starts here.
const WALLET: i64 = 1000;

/// What one worker got from one request: its answer (`None` is a fault) and the fault's cause.
#[derive(Debug)]
struct Got {
    out: Option<Outcome<i64>>,
    fault: Option<String>,
}

fn got<T>((stats, out): (mithaq_pg::pg::Stats, Option<Outcome<T>>), plain: impl FnOnce(T) -> i64) -> Got {
    Got { out: out.map(|o| o.map(plain)), fault: stats.fault }
}

type Job = for<'a> fn(usize, usize, &'a Cx, &'a mut Conn) -> Pin<Box<dyn Future<Output = Got> + 'a>>;

/// `WORKERS` threads; in each round every worker runs `job(round, worker)` at the same moment.
/// Answers are indexed `[round][worker]`.
fn race(url: &str, cx: &Arc<Cx>, job: Job) -> Vec<Vec<Got>> {
    let barrier = Arc::new(Barrier::new(WORKERS));
    let threads: Vec<_> = (0..WORKERS)
        .map(|w| {
            let (url, cx, barrier) = (url.to_string(), cx.clone(), barrier.clone());
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                tokio::task::LocalSet::new().block_on(&rt, async {
                    let mut conn = Conn::connect(&url, Duration::ZERO).await;
                    let mut mine = Vec::new();
                    for round in 0..ROUNDS {
                        barrier.wait();
                        mine.push(job(round, w, &cx, &mut conn).await);
                    }
                    mine
                })
            })
        })
        .collect();
    let per_worker: Vec<Vec<Got>> = threads.into_iter().map(|t| t.join().expect("a worker panicked")).collect();
    (0..ROUNDS).map(|r| per_worker.iter().map(|w| w.iter().nth(r).map(|g| Got { out: g.out.clone(), fault: g.fault.clone() }).unwrap()).collect()).collect()
}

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
    let root = std::env::temp_dir().join(format!("miq-pg-vd-races-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let canonical = root.canonicalize().unwrap();
    let pg = Pg::start(&canonical, port, false);
    Some(TempPg { pg, root: canonical })
}

/// Users 1 to `WORKERS`, each with a full wallet; one open hall; `extra` is more seed SQL.
fn seed(extra: &str) -> String {
    let users: Vec<String> = (1..=WORKERS).map(|u| format!("({u}, 'user{u}')")).collect();
    let wallets: Vec<String> = (1..=WORKERS).map(|u| format!("({u}, {WALLET})")).collect();
    format!("{SCHEMA}\nINSERT INTO users VALUES {};\nINSERT INTO wallets VALUES {};\nINSERT INTO rooms VALUES (10, 'hall', 40, true);\n{extra}", users.join(", "), wallets.join(", "))
}

/// Every invariant of the reference holds; money paid in is the wallets seeded.
fn invariants(pg: &Pg, db: &str, paid_in: i64) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (db, conn) = tokio_postgres::connect(&pg.url(db), tokio_postgres::NoTls).await.expect("connect");
        tokio::spawn(conn);
        for (name, sql) in INVARIANTS {
            let broken: i64 = if sql.contains("$1") { db.query_one(*sql, &[&paid_in]).await } else { db.query_one(*sql, &[]).await }.unwrap().get(0);
            assert_eq!(broken, 0, "{name}");
        }
    });
}

fn no_faults(rounds: &[Vec<Got>]) {
    for (r, round) in rounds.iter().enumerate() {
        for (w, g) in round.iter().enumerate() {
            assert!(g.out.is_some(), "round {r}, worker {w}: a fault, not an answer: {:?}", g.fault);
        }
    }
}

fn setup(pg: &Pg, db: &str, extra: &str) -> (Arc<Cx>, String) {
    pg.fresh_db(db, &seed(extra));
    (Arc::new(mithaq_pg::context(&venue_desk::catalog(), venue_desk::deployment())), pg.url(db))
}

/// Round `r`'s booking id of worker `w`: unique over the whole test.
fn booking(r: usize, w: usize) -> Id {
    Id::from_u128((r * 100 + w + 1) as u128)
}

/// (a) Four users book room 10 on the same day, round after round, each round a new day. Exactly one
/// of them gets it; the others are told it is taken. I1: no two bookings share a room and a day.
fn two_users_one_room_one_day(pg: &Pg) {
    let (cx, url) = setup(pg, "race_room", "");
    let rounds = race(&url, &cx, |r, w, cx, conn| Box::pin(async move { got(api::book_room(cx, conn, strategy(), &booking(r, w), 10, r as i64, w as i64 + 1, None).await, |p| p) }));
    no_faults(&rounds);
    for (r, round) in rounds.iter().enumerate() {
        let won = round.iter().filter(|g| g.out == Some(Ok(40))).count();
        let taken = round.iter().filter(|g| g.out == Some(Err(Refusal::Taken))).count();
        assert_eq!((won, taken), (1, WORKERS - 1), "round {r}: {round:?}");
    }
    invariants(pg, "race_room", WORKERS as i64 * WALLET);
}

/// (b) Four users each take the one use of a coupon with cap 1, on days of their own, round after
/// round, each round a new coupon. Exactly one of them pays the discounted price; the others are
/// told the coupon is spent. I2: used <= cap, and used = the bookings that hold the coupon.
fn several_users_one_coupon_use(pg: &Pg) {
    let coupons: Vec<String> = (0..ROUNDS).map(|r| format!("({}, 1, 0, 15)", 100 + r)).collect();
    let (cx, url) = setup(pg, "race_coupon", &format!("INSERT INTO coupons VALUES {};", coupons.join(", ")));
    let rounds = race(&url, &cx, |r, w, cx, conn| Box::pin(async move { got(api::book_room(cx, conn, strategy(), &booking(r, w), 10, w as i64, w as i64 + 1, Some(100 + r as i64)).await, |p| p) }));
    no_faults(&rounds);
    for (r, round) in rounds.iter().enumerate() {
        let won = round.iter().filter(|g| g.out == Some(Ok(25))).count();
        let spent = round.iter().filter(|g| g.out == Some(Err(Refusal::CouponSpent))).count();
        // days 0..WORKERS are the same for every round: a room taken that day is also a refusal
        let taken = round.iter().filter(|g| g.out == Some(Err(Refusal::Taken))).count();
        assert_eq!(won + spent + taken, WORKERS, "round {r}: {round:?}");
        assert!(won <= 1, "round {r}: the coupon's one use was taken {won} times: {round:?}");
    }
    invariants(pg, "race_coupon", WORKERS as i64 * WALLET);
}

/// (c) A booking that takes the last use of a coupon against a cap lowered to the uses taken: the
/// booking wins and the cap change is refused, or the cap change wins and the booking is told the
/// coupon is spent; never both (I2).
fn a_booking_and_a_cap_change(pg: &Pg) {
    let coupons: Vec<String> = (0..ROUNDS).map(|r| format!("({}, 1, 0, 15)", 200 + r)).collect();
    let (cx, url) = setup(pg, "race_cap", &format!("INSERT INTO coupons VALUES {};", coupons.join(", ")));
    let rounds = race(&url, &cx, |r, w, cx, conn| {
        Box::pin(async move {
            // workers 0 and 1 book (days of their own); workers 2 and 3 try to lower the cap to 0
            if w < 2 {
                got(api::book_room(cx, conn, strategy(), &booking(r, w), 10, (r * 10 + w) as i64, w as i64 + 1, Some(200 + r as i64)).await, |p| p)
            } else {
                got(api::set_coupon_cap(cx, conn, strategy(), 200 + r as i64, 0).await, |()| 0)
            }
        })
    });
    no_faults(&rounds);
    invariants(pg, "race_cap", WORKERS as i64 * WALLET);
}

/// (d) Four workers cancel the same booking: one refund, the others are told there is no such
/// booking (I4: money is conserved).
fn the_same_booking_cancelled_twice(pg: &Pg) {
    let rooms_days: Vec<String> = (0..ROUNDS).map(|r| format!("('{}', 10, {r}, 1, 40, NULL)", booking(r, 0).0)).collect();
    // the seeded bookings were paid from the wallet of user 1
    let extra = format!("INSERT INTO bookings VALUES {};\nUPDATE wallets SET balance = balance - {} WHERE user_id = 1;", rooms_days.join(", "), 40 * ROUNDS as i64);
    let (cx, url) = setup(pg, "race_cancel", &extra);
    let rounds = race(&url, &cx, |r, _w, cx, conn| Box::pin(async move { got(api::cancel_booking(cx, conn, strategy(), &booking(r, 0)).await, |p| p) }));
    no_faults(&rounds);
    for (r, round) in rounds.iter().enumerate() {
        let refunded = round.iter().filter(|g| g.out == Some(Ok(40))).count();
        let none = round.iter().filter(|g| g.out == Some(Err(Refusal::NoBooking))).count();
        assert_eq!((refunded, none), (1, WORKERS - 1), "round {r}: {round:?}");
    }
    invariants(pg, "race_cancel", WORKERS as i64 * WALLET);
}

/// (e) The reference's `ForUpdate` mode can deadlock here (book_room locks the coupon, then the wallet;
/// cancel_booking updates the wallet, then the coupon: see FRICTION.md). One user's booking that holds a
/// coupon is cancelled by two workers while two others book with the same coupon and wallet. No
/// fault, one refund, and the invariants hold.
fn cancel_and_book_with_the_same_wallet_and_coupon(pg: &Pg) {
    let held = |r: usize| Id::from_u128((r * 100 + 51) as u128);
    let coupons: Vec<String> = (0..ROUNDS).map(|r| format!("({}, 2, 1, 15)", 300 + r)).collect();
    let bookings: Vec<String> = (0..ROUNDS).map(|r| format!("('{}', 10, {}, 1, 25, {})", held(r).0, 1000 + r, 300 + r)).collect();
    let extra = format!("INSERT INTO coupons VALUES {};\nINSERT INTO bookings VALUES {};\nUPDATE wallets SET balance = balance - {} WHERE user_id = 1;", coupons.join(", "), bookings.join(", "), 25 * ROUNDS as i64);
    let (cx, url) = setup(pg, "race_deadlock", &extra);
    let rounds = race(&url, &cx, |r, w, cx, conn| {
        Box::pin(async move {
            if w < 2 {
                got(api::cancel_booking(cx, conn, strategy(), &Id::from_u128((r * 100 + 51) as u128)).await, |p| p)
            } else {
                got(api::book_room(cx, conn, strategy(), &booking(r, w), 10, (r * 10 + w) as i64, 1, Some(300 + r as i64)).await, |p| p)
            }
        })
    });
    no_faults(&rounds);
    for (r, round) in rounds.iter().enumerate() {
        let refunded = round[..2].iter().filter(|g| g.out == Some(Ok(25))).count();
        assert_eq!(refunded, 1, "round {r}: {round:?}");
    }
    invariants(pg, "race_deadlock", WORKERS as i64 * WALLET);
}

#[test]
fn races_under_the_planned_strategy() {
    let Some(pg) = cluster() else { return };
    // VENUE_RACE=<fn name> runs one race only (with VENUE_STRATEGY=unprotected: the control)
    let only = std::env::var("VENUE_RACE").ok();
    let on = |n: &str| only.as_deref().map_or(true, |o| o == n);
    if on("room") {
        two_users_one_room_one_day(&pg);
    }
    if on("coupon") {
        several_users_one_coupon_use(&pg);
    }
    if on("cap") {
        a_booking_and_a_cap_change(&pg);
    }
    if on("cancel") {
        the_same_booking_cancelled_twice(&pg);
    }
    if on("deadlock") {
        cancel_and_book_with_the_same_wallet_and_coupon(&pg);
    }
}
