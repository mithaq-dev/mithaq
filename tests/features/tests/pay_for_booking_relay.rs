//! The relay on Postgres, on the feature case `pay_for_booking` written with the effect API
//! (`pay_for_booking_send`) with the gateway fake: every run counts the gateway's charges. The
//! relay finds its three ending deeds itself: the plan names them, and their requests implement
//! `FromEnded`.
//!
//! 1. The happy path: a booking's charge is sent, lands, and the relay runs `confirm_payment`.
//! 2. A decline: the relay runs `cancel_unpaid_booking`, the booking goes.
//! 3. Silence three times, then landed: sent four times under one key, charged once.
//! 4. A relay dies mid-send: another takes the row once its claim's lease passed; charged once.
//! 5. Two relays over 40 rows at once: no step is in flight twice, every row ends, 40 charges.
//! 6. Stuck: no answer for a day; the relay runs `flag_stuck` at the bound and sends no more.
//! 7. No unowed sends: a request that rolls back leaves no row, and nothing is sent for it.
//! 8. A send that hangs is cut at the send timeout (the hold minus 5 s) as silence, and its row is
//!    recorded before its hold ends; asked again, it is charged once.
//! 9. The relay refuses to start where an effect's bound leaves no room for its hold, or the hold
//!    no room for a send.
//!
//! Skipped with a note where `initdb` is not on `PATH`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mithaq_features::pay_for_booking_send::{book_paid_room, BookPaidRoom, BookingId, PaymentId, Payments, Records};
use mithaq_pg::pg::{Pg, Pool};
use mithaq_pg::relay::Relay;
use mithaq_pg::PostgresStore;
use mithaq_runtime::fakes::{Fake, Gateway, GatewayFaults};
use mithaq_runtime::outside::{Answer, Landing, OutsideStore};
use mithaq_runtime::Memory;

const SCHEMA: &str = "CREATE TABLE bookings (id uuid PRIMARY KEY, room int8 NOT NULL, price int8 NOT NULL);
CREATE TABLE payments (id uuid PRIMARY KEY, booking uuid NOT NULL, amount int8 NOT NULL, settled_at timestamptz, flagged_at timestamptz);";

const SEC: i64 = 1_000_000;

/// The gateway fake, with faults a test turns on: the next `silences` answers lost after the charge,
/// the first send left hanging after the charge (a relay that dies mid-send), and a watch on steps
/// in flight at once.
#[derive(Clone)]
struct Gate {
    fake: Fake<Payments, Gateway>,
    silences: Arc<AtomicU32>,
    hang_once: Arc<AtomicBool>,
    sends: Arc<AtomicU32>,
    in_flight: Arc<Mutex<BTreeSet<String>>>,
    overlaps: Arc<AtomicU32>,
}

impl Gate {
    fn new(decline: f64) -> Gate {
        let faults = GatewayFaults { lose_response: 0.0, dup_callback: 0.0, late_callback: 0.0, pending: 0.0, decline, lose_refund_response: 0.0 };
        Gate { fake: Fake::new(Gateway::new(7, faults)), silences: Default::default(), hang_once: Default::default(), sends: Default::default(), in_flight: Default::default(), overlaps: Default::default() }
    }
    fn charges(&self) -> u32 {
        self.fake.store.lock().unwrap().n.charges
    }
}

impl OutsideStore for Gate {
    type Arena = Payments;
    fn offer(&self) -> mithaq_planner::Offer {
        self.fake.offer()
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        let key = write.key_text().unwrap_or_default();
        self.sends.fetch_add(1, Ordering::SeqCst);
        if !self.in_flight.lock().unwrap().insert(key.clone()) {
            self.overlaps.fetch_add(1, Ordering::SeqCst);
        }
        // a send takes a moment: another relay's pass runs meanwhile
        tokio::time::sleep(Duration::from_millis(2)).await;
        let answer = self.fake.land(write, now).await;
        if self.hang_once.swap(false, Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        self.in_flight.lock().unwrap().remove(&key);
        if self.silences.load(Ordering::SeqCst) > 0 {
            self.silences.fetch_sub(1, Ordering::SeqCst);
            return Answer::Silence;
        }
        answer
    }
    async fn records(&self, now: i64) -> Result<Memory, String> {
        self.fake.records(now).await
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i64
}

/// Booking `n`'s id (a fresh id is a uuid); its payment's is `pay(n)`.
fn bid(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}
fn pay(n: u32) -> String {
    format!("00000000-0000-0000-0001-{n:012}")
}

fn book(n: u32) -> BookPaidRoom {
    BookPaidRoom { booking: BookingId(bid(n)), payment: PaymentId(pay(n)), room: n as i64, price: 80 }
}

/// One query's first row, as text.
async fn one(db: &tokio_postgres::Client, sql: &str) -> Vec<Option<String>> {
    let row = db.query_one(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..row.len()).map(|i| row.get::<_, Option<String>>(i)).collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

/// Every relay test, on its own database each.
#[test]
fn the_relay_sends_each_owed_charge_once_and_runs_its_ending() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/features-relay-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55452, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            // a fresh database, the application over it with `gate`, a client to look, a relay
            let start = |name: &'static str, gate: Gate| {
                let pg = &pg;
                async move {
                    pg.fresh_db(name, SCHEMA);
                    let url = pg.url(name);
                    let app = Records::connect(Pool::new(&url, Duration::ZERO)).with(gate).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
                    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
                    tokio::task::spawn_local(driver);
                    (app, db)
                }
            };
            let relay = |app: &mithaq_pg::PgApp<Records>| -> Relay { app.relay() };
            let row = "SELECT state, attempts::text, last, mark_kind, mark_key, saga FROM mithaq_outbox";
            let payment = "SELECT (settled_at IS NOT NULL)::text, (flagged_at IS NOT NULL)::text, (SELECT count(*) FROM bookings)::text FROM payments";

            // 1. the happy path
            let gate = Gate::new(0.0);
            let (app, db) = start("relay_happy", gate.clone()).await;
            // every ending the plan names is run by the relay: none is left to the application
            assert_eq!(relay(&app).left_to_app(), Vec::<&str>::new());
            assert_eq!(app.run(book_paid_room, book(1)).await.unwrap(), Ok(()));
            let mark = format!(r#"[["id",{{"Text":"{}"}}]]"#, pay(1));
            assert_eq!(one(&db, row).await, [s("owed"), s("0"), None, s("Payment"), s(&mark), s("PayForBooking")]);
            let st = relay(&app).step(now()).await.unwrap();
            assert_eq!((st.claimed, st.sent, st.ran, st.ended, st.faults.len()), (1, 1, 1, 1, 0), "{st:?}");
            assert_eq!(one(&db, row).await, [s("ended"), s("1"), s("confirm_payment ran"), s("Payment"), s(&mark), s("PayForBooking")]);
            assert_eq!(one(&db, payment).await, [s("true"), s("false"), s("1")]);
            assert_eq!(gate.charges(), 1);
            // an ended row is not claimed again
            assert_eq!(relay(&app).step(now() + 100 * SEC).await.unwrap().claimed, 0);
            println!("happy path: charges {}, sends {}", gate.charges(), gate.sends.load(Ordering::SeqCst));

            // 2. a decline
            let gate = Gate::new(1.0);
            let (app, db) = start("relay_decline", gate.clone()).await;
            app.run(book_paid_room, book(2)).await.unwrap().unwrap();
            let st = relay(&app).step(now()).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, row).await[..3], [s("ended"), s("1"), s("cancel_unpaid_booking ran")]);
            assert_eq!(one(&db, payment).await, [s("true"), s("false"), s("0")], "the booking is deleted, the payment settled");
            println!("decline: charges {} (declined {})", gate.charges(), gate.fake.store.lock().unwrap().n.declines);

            // 3. silence three times, then landed: one charge
            let gate = Gate::new(0.0);
            gate.silences.store(3, Ordering::SeqCst);
            let (app, db) = start("relay_silence", gate.clone()).await;
            app.run(book_paid_room, book(3)).await.unwrap().unwrap();
            let r = relay(&app);
            let t0 = now();
            for i in 0..3 {
                let t = t0 + i * 30 * SEC;
                // not before the lease
                if i > 0 {
                    assert_eq!(r.step(t - SEC).await.unwrap().claimed, 0, "pass {i} early");
                }
                let st = r.step(t).await.unwrap();
                assert_eq!((st.sent, st.ran), (1, 0), "pass {i}: {st:?}");
                assert_eq!(one(&db, row).await[..3], [s("owed"), Some((i + 1).to_string()), s("silence")]);
            }
            let st = r.step(t0 + 90 * SEC).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, row).await[..3], [s("ended"), s("4"), s("confirm_payment ran")]);
            assert_eq!((gate.sends.load(Ordering::SeqCst), gate.charges()), (4, 1), "four sends, one charge");
            println!("silence x3: sends {}, charges {}", gate.sends.load(Ordering::SeqCst), gate.charges());

            // 4. a relay dies mid-send: the gateway charged, no answer recorded
            let gate = Gate::new(0.0);
            gate.hang_once.store(true, Ordering::SeqCst);
            let (app, db) = start("relay_crash", gate.clone()).await;
            app.run(book_paid_room, book(4)).await.unwrap().unwrap();
            let t0 = now();
            let dead = relay(&app).holding(Duration::from_secs(10));
            assert!(tokio::time::timeout(Duration::from_millis(200), dead.step(t0)).await.is_err(), "the first send hangs");
            drop(dead);
            assert_eq!(one(&db, "SELECT state, (claimed_by IS NOT NULL)::text FROM mithaq_outbox").await, [s("owed"), s("true")]);
            let other = relay(&app);
            // within the dead relay's lease the row is not taken
            assert_eq!(other.step(t0 + 9 * SEC).await.unwrap().claimed, 0);
            let st = other.step(t0 + 10 * SEC).await.unwrap();
            assert_eq!((st.claimed, st.sent, st.ran), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, row).await[..3], [s("ended"), s("1"), s("confirm_payment ran")]);
            assert_eq!((gate.sends.load(Ordering::SeqCst), gate.charges()), (2, 1), "sent by both, charged once");
            println!("crash mid-send: sends {}, charges {}", gate.sends.load(Ordering::SeqCst), gate.charges());

            // 5. two relays at once over 40 rows
            let gate = Gate::new(0.0);
            let (app, db) = start("relay_two", gate.clone()).await;
            for n in 100..140 {
                app.run(book_paid_room, book(n)).await.unwrap().unwrap();
            }
            let (a, b) = (relay(&app).claiming(5), relay(&app).claiming(5));
            let t = now();
            let (mut claimed, mut passes) = ((0, 0), 0);
            while one(&db, "SELECT count(*)::text FROM mithaq_outbox WHERE state <> 'ended'").await != [s("0")] {
                passes += 1;
                assert!(passes < 50, "the rows end");
                let (x, y) = tokio::join!(a.step(t), b.step(t));
                claimed.0 += x.unwrap().claimed;
                claimed.1 += y.unwrap().claimed;
            }
            assert_eq!(gate.overlaps.load(Ordering::SeqCst), 0, "no step in flight twice");
            assert_eq!((claimed.0 + claimed.1, gate.sends.load(Ordering::SeqCst), gate.charges()), (40, 40, 40));
            assert!(claimed.0 > 0 && claimed.1 > 0, "both relays worked: {claimed:?}");
            assert_eq!(one(&db, "SELECT count(*)::text FROM payments WHERE settled_at IS NOT NULL").await, [s("40")]);
            println!("two relays: claimed {claimed:?} in {passes} passes, sends {}, charges {}", gate.sends.load(Ordering::SeqCst), gate.charges());

            // 6. stuck: no answer ever; flagged at the bound
            let gate = Gate::new(0.0);
            gate.silences.store(u32::MAX, Ordering::SeqCst);
            let (app, db) = start("relay_stuck", gate.clone()).await;
            app.run(book_paid_room, book(6)).await.unwrap().unwrap();
            let r = relay(&app);
            let t0 = now();
            for i in 0..3 {
                assert_eq!(r.step(t0 + i * 30 * SEC).await.unwrap().sent, 1);
            }
            let day = t0 + 86_400 * SEC + 60 * SEC;
            let st = r.step(day).await.unwrap();
            assert_eq!((st.claimed, st.sent, st.ran, st.ended), (1, 0, 1, 1), "{st:?}");
            assert_eq!(one(&db, row).await[..3], [s("ended"), s("3"), s("flag_stuck ran")]);
            assert_eq!(one(&db, payment).await, [s("false"), s("true"), s("1")]);
            assert_eq!(r.step(day + 3600 * SEC).await.unwrap().claimed, 0, "no more sends");
            println!("stuck: sends {}, charges {}", gate.sends.load(Ordering::SeqCst), gate.charges());

            // 7. no unowed sends: the second booking 7 rolls back (its id is taken)
            let gate = Gate::new(0.0);
            let (app, db) = start("relay_owed", gate.clone()).await;
            app.run(book_paid_room, book(7)).await.unwrap().unwrap();
            let again = BookPaidRoom { payment: PaymentId(pay(8)), ..book(7) };
            assert!(app.run(book_paid_room, again).await.is_err(), "booking 7 is taken: the request rolls back");
            assert_eq!(one(&db, "SELECT count(*)::text, string_agg(mark_key, ',') FROM mithaq_outbox").await, [s("1"), s(&format!(r#"[["id",{{"Text":"{}"}}]]"#, pay(7)))]);
            let st = relay(&app).step(now()).await.unwrap();
            assert_eq!(st.sent, 1);
            let charged: Vec<String> = gate.fake.store.lock().unwrap().charges.keys().cloned().collect();
            assert_eq!(charged, [pay(7)], "nothing sent for payment 8");
            println!("no unowed sends: charged {charged:?}");

            // 8. a send that hangs: silence at the send timeout, recorded while the row is held
            let gate = Gate::new(0.0);
            gate.hang_once.store(true, Ordering::SeqCst);
            let (app, db) = start("relay_hang", gate.clone()).await;
            app.run(book_paid_room, book(10)).await.unwrap().unwrap();
            let r = relay(&app).holding(Duration::from_secs(6));
            assert_eq!(r.send_timeout(), Duration::from_secs(1));
            let started = std::time::Instant::now();
            let t0 = now();
            let st = r.step(t0).await.unwrap();
            let took = started.elapsed();
            assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(6), "cut at the send timeout, inside the hold: {took:?}");
            assert_eq!((st.sent, st.ran, st.faults.len()), (1, 0, 0), "{st:?}");
            assert_eq!(one(&db, "SELECT state, attempts::text, last, (claimed_by IS NULL)::text FROM mithaq_outbox").await, [s("owed"), s("1"), s("silence"), s("true")]);
            let st = r.step(t0 + 30 * SEC).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(gate.charges(), 1, "asked again under the same key: charged once");
            println!("hung send: cut after {took:?}, charges {}", gate.charges());

            // 9. the relay refuses to start: a day's bound under a day's hold plus the lease, and a
            // hold that leaves no time for a send
            let e = relay(&app).holding(Duration::from_secs(86_400)).step(now()).await.unwrap_err();
            assert!(e.contains("bounds stuck_after `flag_stuck` at 86400 s, under the relay's row hold of 86400 s plus its lease of 30 s"), "{e}");
            let e = relay(&app).holding(Duration::from_secs(5)).step(now()).await.unwrap_err();
            assert!(e.contains("not more than its 5 s margin"), "{e}");
            let refused = relay(&app).holding(Duration::from_secs(86_400)).spawn().join().expect("the thread ends");
            assert!(refused.is_err(), "run refuses to start");

            // the relay runs on its own thread and stops
            let gate = Gate::new(0.0);
            let (app, db) = start("relay_thread", gate.clone()).await;
            app.run(book_paid_room, book(9)).await.unwrap().unwrap();
            let r = relay(&app).every(Duration::from_millis(20));
            let stop = r.stopper();
            let thread = r.spawn();
            let mut waited = 0;
            while one(&db, "SELECT state FROM mithaq_outbox").await != [s("ended")] {
                waited += 1;
                assert!(waited < 250, "the spawned relay ends the row");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            stop.stop();
            thread.join().expect("the relay's thread stops").expect("the relay starts");
            assert_eq!(gate.charges(), 1);
        });
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
