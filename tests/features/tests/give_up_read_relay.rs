//! The relay on Postgres at a `give_up_after` deadline, at a store that is `readable` but not
//! `once_per_key`: from the deadline it reads the step's record by key instead of sending it again
//! (a resend there could act twice).
//!
//! `reserve_seat` holds a seat and owes a charge at `Ledger` (declared `honours_deadline,
//! readable`) under a 60 s deadline; `close_reservation` ends it on landing, `release_seat` on a
//! rejection. The fake ledger makes the charge (or not) and loses the answer:
//!
//! 1. Made before the deadline: the read at 60 s finds it, `close_reservation` runs as paid.
//! 2. Not made: the read finds nothing, the step is taken as not made, `release_seat` runs.
//! 3. The read itself answers nothing: no ending; asked again a row hold (30 s) later.
//!
//! In each, the ledger is sent the charge once: from the deadline on it is only read.
//!
//! 4. The relay refuses to start where a `give_up_after` effect's store has an adapter offering
//!    neither `once_per_key` nor `readable` (`Relay::check`). Only a store that lies to the
//!    compiler reaches it: `#[store]` implements `TellsAfterDeadline` only for a store declaring
//!    one of the two, and startup (`.with(..)`) refuses an adapter giving less than its store
//!    declares; `Mailer` below implements the bound by hand.
//!
//! Skipped with a note where `initdb` is not on `PATH`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mithaq::hooks::{Effect, Ended, EndedAs, FromEnded, Planned, Unplanned};
use mithaq::inspect::Value;
use mithaq::prelude::*;
use mithaq_pg::pg::{Pg, Pool};
use mithaq_pg::PostgresStore;
use mithaq_runtime::outside::{Answer, Fields, Landing, OutsideStore};

#[store(keeper = postgres)]
pub struct Records;

/// A ledger whose records can be read by key, which makes no first commit from a request's
/// deadline on, and which is NOT declared `once_per_key`: a second send could charge twice.
#[store(keeper = gateway, honours_deadline, readable)]
pub struct Ledger;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(key)]
pub struct SeatId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(key)]
pub struct OrderId(pub String);

#[kind(in = Records, stored_as = "seats", ids = natural)]
pub struct Seat {
    #[key]
    pub id: SeatId,
    pub held: bool,
}

/// The mark: open while neither `paid_at` nor `released_at` is set.
#[kind(in = Records, stored_as = "reservations", ids = natural)]
pub struct Reservation {
    #[key]
    pub id: OrderId,
    pub seat: SeatId,
    pub paid_at: Option<Instant>,
    pub released_at: Option<Instant>,
}

/// The step: a charge at the ledger, keyed by the reservation.
#[kind(in = Ledger, ids = natural)]
pub struct Charge {
    #[key]
    pub id: OrderId,
    pub amount: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Taken,
    NoSeat,
    NotOpen,
}

pub struct PayAtLedger;
impl Effect for PayAtLedger {
    type Step = Charge;
    type Mark = Reservation;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.give_up_after(Duration::from_secs(60))
            .open_while_absent(Reservation::paid_at)
            .open_while_absent(Reservation::released_at)
            .done_within(Duration::from_secs(120), close_reservation)
            .undone_on_rejection_by(release_seat)
    }
}

#[derive(Request)]
pub struct ReserveSeat {
    pub order: OrderId,
    pub seat: SeatId,
}

#[deed]
pub fn reserve_seat(world: &World<Records>, req: ReserveSeat) -> Result<(), Refuse> {
    let seat = world.require(Seat::key(req.seat), Refuse::NoSeat)?;
    world.ensure(!seat.held, Refuse::Taken)?;
    world.update(seat, |s| s.held.set(true));
    world.send(PayAtLedger, Charge::insert(Charge::new().id(req.order).amount(80)), Reservation::insert(Reservation::new().id(req.order).seat(req.seat)));
    Ok(())
}

#[derive(Request)]
pub struct Close {
    pub order: OrderId,
    pub paid: bool,
    pub at: Instant,
}

impl FromEnded for Close {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(Close { order: e.key::<OrderId>()?, paid: e.outcome == EndedAs::Landed, at: e.at() })
    }
}

#[deed]
pub fn close_reservation(world: &World<Records>, req: Close) -> Result<(), Refuse> {
    let r = world.require(Reservation::key(req.order), Refuse::NotOpen)?;
    world.ensure(r.paid_at.is_none() && r.released_at.is_none(), Refuse::NotOpen)?;
    if req.paid {
        world.update(r, |r| r.paid_at.set(req.at));
    } else {
        world.update(Seat::key(r.seat), |s| s.held.set(false));
        world.update(r, |r| r.released_at.set(req.at));
    }
    Ok(())
}

#[derive(Request)]
pub struct Ending {
    pub order: OrderId,
    pub at: Instant,
}

impl FromEnded for Ending {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(Ending { order: e.key::<OrderId>()?, at: e.at() })
    }
}

#[deed]
pub fn release_seat(world: &World<Records>, req: Ending) -> Result<(), Refuse> {
    let r = world.require(Reservation::key(req.order), Refuse::NotOpen)?;
    world.ensure(r.paid_at.is_none() && r.released_at.is_none(), Refuse::NotOpen)?;
    world.update(Seat::key(r.seat), |s| s.held.set(false));
    world.update(r, |r| r.released_at.set(req.at));
    Ok(())
}

app! {
    pub Records {
        kinds: [Seat, Reservation, Charge],
        deeds: [reserve_seat, close_reservation, release_seat],
    }
}

/// A store that lies to the compiler: declared `honours_deadline` alone, with the bound that lets
/// `give_up_after` compile written by hand. Its adapter offers what it declares, so startup takes
/// it; the relay is the one to refuse.
mod untellable {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Records;

    #[store(keeper = gateway, honours_deadline)]
    pub struct Mailer;
    impl mithaq::hooks::TellsAfterDeadline for Mailer {}

    #[kind(in = Mailer, ids = natural)]
    pub struct Letter {
        #[key]
        pub id: OrderId,
        pub amount: i64,
    }

    #[kind(in = Records, stored_as = "reservations", ids = natural)]
    pub struct Sent {
        #[key]
        pub id: OrderId,
        pub seat: SeatId,
        pub paid_at: Option<Instant>,
        pub released_at: Option<Instant>,
    }

    pub struct MailLetter;
    impl Effect for MailLetter {
        type Step = Letter;
        type Mark = Sent;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.give_up_after(Duration::from_secs(60)).open_while_absent(Sent::paid_at).open_while_absent(Sent::released_at).done_within(Duration::from_secs(120), mailed)
        }
    }

    #[deed]
    pub fn mail(world: &World<Records>, req: ReserveSeat) -> Result<(), Refuse> {
        world.send(MailLetter, Letter::insert(Letter::new().id(req.order).amount(1)), Sent::insert(Sent::new().id(req.order).seat(req.seat)));
        Ok(())
    }

    #[deed]
    pub fn mailed(world: &World<Records>, req: Ending) -> Result<(), Refuse> {
        let r = world.require(Sent::key(req.order), Refuse::NotOpen)?;
        world.ensure(r.paid_at.is_none() && r.released_at.is_none(), Refuse::NotOpen)?;
        world.update(r, |r| r.paid_at.set(req.at));
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Letter, Sent],
            deeds: [mail, mailed],
        }
    }

    /// Offers `honours_deadline` only.
    pub struct Post;
    impl OutsideStore for Post {
        type Arena = Mailer;
        fn offer(&self) -> mithaq_planner::Offer {
            mithaq_planner::promised(mithaq::Promises { honours_deadline: true, ..Default::default() })
        }
        async fn land(&self, _write: Landing, _now: i64) -> Answer {
            Answer::Silence
        }
    }
}

/// The ledger, in memory: it charges a key at each send it makes (it does not dedupe), refuses any
/// charge from the request's deadline on, and can lose answers or fail reads.
#[derive(Clone, Default)]
struct Fake {
    charged: Arc<Mutex<BTreeMap<String, u32>>>,
    /// Make the charge before losing the answer (else the request is lost before the ledger).
    make: Arc<AtomicBool>,
    /// The next reads fail (no answer).
    read_fails: Arc<AtomicU32>,
    sends: Arc<AtomicU32>,
    reads: Arc<AtomicU32>,
}

impl Fake {
    fn charges(&self) -> u32 {
        self.charged.lock().unwrap().values().sum()
    }
}

impl OutsideStore for Fake {
    type Arena = Ledger;
    fn offer(&self) -> mithaq_planner::Offer {
        mithaq_planner::promised(mithaq::Promises { honours_deadline: true, readable: true, ..Default::default() })
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        self.sends.fetch_add(1, Ordering::SeqCst);
        if write.deadline().is_some_and(|d| now >= d) {
            return Answer::Rejected("PastDeadline: no charge from the deadline on".into());
        }
        if self.make.load(Ordering::SeqCst) {
            *self.charged.lock().unwrap().entry(write.key_text().unwrap_or_default()).or_default() += 1;
        }
        Answer::Silence
    }
    async fn read(&self, _kind: &str, key: &[(String, Value)], _now: i64) -> Result<Option<Fields>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.read_fails.load(Ordering::SeqCst) > 0 {
            self.read_fails.fetch_sub(1, Ordering::SeqCst);
            return Err("timed out".into());
        }
        let Some((_, Value::Text(k))) = key.first() else { return Err("not a key".into()) };
        Ok(self.charged.lock().unwrap().contains_key(k).then(|| vec![("id".into(), Value::Text(k.clone())), ("amount".into(), Value::Int(80))]))
    }
}

const SCHEMA: &str = "CREATE TABLE seats (id uuid PRIMARY KEY, held bool NOT NULL);
CREATE TABLE reservations (id uuid PRIMARY KEY, seat uuid NOT NULL, paid_at timestamptz, released_at timestamptz);
INSERT INTO seats VALUES ('00000000-0000-0000-0000-000000000001', false);";

const SEC: i64 = 1_000_000;
const SEAT: &str = "00000000-0000-0000-0000-000000000001";
const ORDER: &str = "00000000-0000-0000-0001-000000000001";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i64
}

async fn one(db: &tokio_postgres::Client, sql: &str) -> Vec<Option<String>> {
    let row = db.query_one(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..row.len()).map(|i| row.get::<_, Option<String>>(i)).collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

const ROW: &str = "SELECT state, attempts::text, last FROM mithaq_outbox";
/// (seat held, reservation paid, reservation released)
const MARK: &str = "SELECT (SELECT held::text FROM seats), (paid_at IS NOT NULL)::text, (released_at IS NOT NULL)::text FROM reservations";

/// Runs `f` on a Postgres cluster of its own at `port` (`None`: `initdb` is not on `PATH`).
fn on_pg(dir: &str, port: u16, f: impl for<'a> FnOnce(&'a Pg) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>) -> Option<()> {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return None;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target").join(dir);
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), port, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tokio::task::LocalSet::new().block_on(&rt, f(&pg))));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
    Some(())
}

#[test]
fn at_the_deadline_the_relay_reads_a_store_that_is_not_once_per_key() {
    on_pg("features-give-up-read-pg", 55461, |pg| {
        Box::pin(async move {
            // a fresh database with `fake`, the reservation made, the charge sent and its answer
            // lost: (app, client, t0)
            let start = |name: &'static str, fake: Fake| {
                async move {
                    pg.fresh_db(name, SCHEMA);
                    let url = pg.url(name);
                    let app = Records::connect(Pool::new(&url, Duration::ZERO)).with(fake.clone()).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
                    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
                    tokio::task::spawn_local(driver);
                    app.run(reserve_seat, ReserveSeat { order: OrderId(ORDER.into()), seat: SeatId(SEAT.into()) }).await.unwrap().unwrap();
                    let t0 = now();
                    let st = app.relay().step(t0).await.unwrap();
                    assert_eq!((st.sent, st.ran, st.faults.len()), (1, 0, 0), "{st:?}");
                    assert_eq!(one(&db, ROW).await, [s("silent"), s("1"), s("silence")]);
                    // nothing before the deadline
                    assert_eq!(app.relay().step(t0 + 59 * SEC).await.unwrap().claimed, 0);
                    (app, db, t0)
                }
            };

            // 1. made before the deadline: the read finds it
            let fake = Fake::default();
            fake.make.store(true, Ordering::SeqCst);
            let (app, db, t0) = start("give_up_read_made", fake.clone()).await;
            let st = app.relay().step(t0 + 60 * SEC).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, ROW).await, [s("ended"), s("2"), s("close_reservation ran")]);
            assert_eq!(one(&db, MARK).await, [s("true"), s("true"), s("false")], "paid, the seat kept");
            assert_eq!((fake.sends.load(Ordering::SeqCst), fake.reads.load(Ordering::SeqCst), fake.charges()), (1, 1, 1), "sent once, read once, charged once");
            println!("1. made: read at the deadline, close_reservation ran as paid");

            // 2. not made: the read finds nothing
            let fake = Fake::default();
            let (app, db, t0) = start("give_up_read_not_made", fake.clone()).await;
            let st = app.relay().step(t0 + 60 * SEC).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, ROW).await, [s("ended"), s("2"), s("release_seat ran")]);
            assert_eq!(one(&db, MARK).await, [s("false"), s("false"), s("true")], "released");
            assert_eq!((fake.sends.load(Ordering::SeqCst), fake.reads.load(Ordering::SeqCst), fake.charges()), (1, 1, 0));
            println!("2. not made: read at the deadline, release_seat ran");

            // 3. the read answers nothing: no ending; asked again a row hold later
            let fake = Fake::default();
            fake.make.store(true, Ordering::SeqCst);
            fake.read_fails.store(1, Ordering::SeqCst);
            let (app, db, t0) = start("give_up_read_silent", fake.clone()).await;
            let r = app.relay();
            let st = r.step(t0 + 60 * SEC).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 0, 0), "{st:?}");
            assert_eq!(one(&db, ROW).await, [s("silent"), s("2"), s("silence")]);
            assert_eq!(one(&db, MARK).await, [s("true"), s("false"), s("false")], "no ending ran");
            assert_eq!(r.step(t0 + 89 * SEC).await.unwrap().claimed, 0, "not before the row hold");
            let st = r.step(t0 + 90 * SEC).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, ROW).await, [s("ended"), s("3"), s("close_reservation ran")]);
            assert_eq!((fake.sends.load(Ordering::SeqCst), fake.reads.load(Ordering::SeqCst), fake.charges()), (1, 2, 1), "sent once, read twice");
            println!("3. the read silent: no ending; read again 30 s later, close_reservation ran");
        })
    });
}

/// 4. A `give_up_after` effect whose store's adapter offers neither `once_per_key` nor `readable`.
#[test]
fn the_relay_refuses_an_adapter_that_cannot_tell_after_the_deadline() {
    on_pg("features-give-up-untellable-pg", 55462, |pg| {
        Box::pin(async move {
            // an adapter that cannot tell after the deadline: startup takes it, the relay refuses
            pg.fresh_db("give_up_untellable", SCHEMA);
            let app = untellable::Records::connect(Pool::new(&pg.url("give_up_untellable"), Duration::ZERO)).with(untellable::Post).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
            let e = app.relay().step(now()).await.unwrap_err();
            assert!(e.contains("the effect `MailLetter` gives up after a deadline at `Mailer`, whose adapter offers neither `once_per_key` nor `readable`"), "{e}");
            assert!(app.relay().spawn().join().expect("the thread ends").is_err(), "run refuses to start");
            println!("4. refused: {e}");
        })
    });
}
