//! A `#[check]` on a kind of an outside store is kept by that store's keeper: the runtime tests it
//! on the record about to land, before the adapter is called, never in the deciding store's commit.
//!
//! `Charge { id, amount }` is kept by the payment gateway (`Payments`) with
//! `#[check(amount > 0, refuses = Refuse::BadAmount)]`. `book_paid_room` decides in Postgres and
//! sends `Charge { amount: price - discount }`.
//!
//! 1. Price 100, discount 100: the decision commits; the relay tests the check on the charge, it
//!    fails, the step is `Rejected("BadAmount")` with no call to the gateway, and the effect's
//!    rejection ending (`cancel_unpaid_booking`) runs.
//! 2. Price 100, discount 20: the charge of 80 lands, `confirm_payment` runs.
//! 3. `charge_directly` decides in the gateway itself: a charge of 0 is refused with `BadAmount`,
//!    and nothing lands.
//! 4. The planner's report says who keeps the check; a check that reads other records is not kept
//!    (`M0010`, the deed left out of the export).
//!
//! The Postgres part is skipped with a note where `initdb` is not on `PATH`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
use mithaq::prelude::*;
use mithaq_pg::pg::{Pg, Pool};
use mithaq_pg::PostgresStore;
use mithaq_runtime::fakes::{Fake, Gateway, GatewayFaults};
use mithaq_runtime::outside::{Answer, Landing, OutsideStore};
use mithaq_runtime::Memory;

#[store(keeper = postgres)]
pub struct Records;

/// The payment gateway: a second charge with the same key does nothing new.
#[store(keeper = gateway, once_per_key)]
pub struct Payments;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PaymentId(pub String);

#[kind(in = Records, stored_as = "bookings", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    pub room: i64,
    pub price: i64,
}

/// The mark: a payment in flight while `settled_at` is not set.
#[kind(in = Records, stored_as = "payments", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    #[key]
    pub id: PaymentId,
    #[reference(to = Booking)]
    pub booking: BookingId,
    pub amount: i64,
    pub settled_at: Option<Instant>,
}

/// The step, with a check its own keeper keeps.
#[kind(in = Payments, ids = natural)]
#[check(amount > 0, refuses = Refuse::BadAmount)]
pub struct Charge {
    #[key]
    pub id: PaymentId,
    pub amount: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoPayment,
    NotOpen,
    BadAmount,
}

pub struct PayForBooking;
impl Effect for PayForBooking {
    type Step = Charge;
    type Mark = Payment;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30)).open_while_absent(Payment::settled_at).done_by(confirm_payment).undone_on_rejection_by(cancel_unpaid_booking)
    }
}

#[derive(Request)]
pub struct BookPaidRoom {
    pub booking: BookingId,
    pub payment: PaymentId,
    pub room: i64,
    pub price: i64,
    pub discount: i64,
}

#[deed]
pub fn book_paid_room(world: &World<Records>, req: BookPaidRoom) -> Result<(), Refuse> {
    world.insert(Booking::new().id(req.booking).room(req.room).price(req.price));
    world.send(
        PayForBooking,
        Charge::insert(Charge::new().id(req.payment).amount(req.price - req.discount)),
        Payment::insert(Payment::new().id(req.payment).booking(req.booking).amount(req.price - req.discount)),
    );
    Ok(())
}

#[derive(Request)]
pub struct Settle {
    pub payment: PaymentId,
    pub at: Instant,
}

impl FromEnded for Settle {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(Settle { payment: e.key::<PaymentId>()?, at: e.at() })
    }
}

#[deed]
pub fn confirm_payment(world: &World<Records>, req: Settle) -> Result<(), Refuse> {
    let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.ensure(payment.settled_at.is_none(), Refuse::NotOpen)?;
    world.update(payment, |p| p.settled_at.set(req.at));
    Ok(())
}

#[deed]
pub fn cancel_unpaid_booking(world: &World<Records>, req: Settle) -> Result<(), Refuse> {
    let payment = world.require(Payment::key(req.payment), Refuse::NoPayment)?;
    world.ensure(payment.settled_at.is_none(), Refuse::NotOpen)?;
    world.delete(Booking::key(payment.booking));
    world.update(payment, |p| p.settled_at.set(req.at));
    Ok(())
}

#[derive(Request)]
pub struct ChargeDirectly {
    pub payment: PaymentId,
    pub amount: i64,
}

/// Decides in the gateway itself: its write is the decision.
#[deed]
pub fn charge_directly(world: &World<Payments>, req: ChargeDirectly) -> Result<(), Refuse> {
    world.insert(Charge::new().id(req.payment).amount(req.amount));
    Ok(())
}

app! {
    pub Records {
        kinds: [Booking, Payment, Charge],
        deeds: [book_paid_room, confirm_payment, cancel_unpaid_booking, charge_directly],
    }
}

const SCHEMA: &str = "CREATE TABLE bookings (id uuid PRIMARY KEY, room int8 NOT NULL, price int8 NOT NULL);
CREATE TABLE payments (id uuid PRIMARY KEY, booking uuid NOT NULL, amount int8 NOT NULL, settled_at timestamptz);";

/// The gateway fake, counting the calls it gets.
#[derive(Clone)]
struct Gate {
    fake: Fake<Payments, Gateway>,
    calls: Arc<AtomicU32>,
}

impl Gate {
    fn new() -> Gate {
        let faults = GatewayFaults { lose_response: 0.0, dup_callback: 0.0, late_callback: 0.0, pending: 0.0, decline: 0.0, lose_refund_response: 0.0 };
        Gate { fake: Fake::new(Gateway::new(7, faults)), calls: Default::default() }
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.fake.land(write, now).await
    }
    async fn records(&self, now: i64) -> Result<Memory, String> {
        self.fake.records(now).await
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as i64
}

fn book(n: u32, price: i64, discount: i64) -> BookPaidRoom {
    BookPaidRoom { booking: BookingId(format!("00000000-0000-0000-0000-{n:012}")), payment: PaymentId(format!("00000000-0000-0000-0001-{n:012}")), room: n as i64, price, discount }
}

async fn one(db: &tokio_postgres::Client, sql: &str) -> Vec<Option<String>> {
    let row = db.query_one(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..row.len()).map(|i| row.get::<_, Option<String>>(i)).collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[test]
fn the_keeper_of_payments_keeps_the_charge_check() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/features-outside-check-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55453, false);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            let gate = Gate::new();
            pg.fresh_db("outside_check", SCHEMA);
            let url = pg.url("outside_check");
            let app = Records::connect(Pool::new(&url, Duration::ZERO)).with(gate.clone()).await.unwrap_or_else(|e| panic!("connect: {e:?}"));
            let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
            tokio::task::spawn_local(driver);
            let row = "SELECT state, last FROM mithaq_outbox ORDER BY id DESC LIMIT 1";

            // 1. a charge of 0: the decision commits, the keeper of Payments refuses the charge
            assert_eq!(app.run(book_paid_room, book(1, 100, 100)).await.unwrap(), Ok(()), "the decision commits");
            assert_eq!(one(&db, "SELECT count(*)::text FROM bookings").await, [s("1")]);
            let st = app.relay().step(now()).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended, st.faults.len()), (1, 1, 1, 0), "{st:?}");
            assert_eq!(one(&db, row).await, [s("ended"), s("cancel_unpaid_booking ran")]);
            assert_eq!(gate.calls.load(Ordering::SeqCst), 0, "the gateway is not called");
            assert_eq!(gate.charges(), 0);
            assert_eq!(one(&db, "SELECT count(*)::text FROM bookings").await, [s("0")], "the rejection ending ran");

            // 2. a charge of 80 lands
            app.run(book_paid_room, book(2, 100, 20)).await.unwrap().unwrap();
            let st = app.relay().step(now()).await.unwrap();
            assert_eq!((st.sent, st.ran, st.ended), (1, 1, 1), "{st:?}");
            assert_eq!(one(&db, row).await, [s("ended"), s("confirm_payment ran")]);
            assert_eq!((gate.calls.load(Ordering::SeqCst), gate.charges()), (1, 1));

            // 3. deciding in the gateway: the write is the decision, so the deed is refused
            let direct = |payment: &str, amount: i64| {
                let req = mithaq::Req::new(ChargeDirectly { payment: PaymentId(payment.into()), amount });
                let app = &app;
                async move {
                    let mut conn = app.pool().take().await;
                    let (st, out) = mithaq_pg::pg::execute::<charge_directly>(app.cx(), &mut conn, &req, mithaq_pg::pg::Strategy::Planned).await;
                    out.unwrap_or_else(|| panic!("a fault: {:?}", st.fault)).map(|_| ())
                }
            };
            assert_eq!(direct("p-3", 0).await, Err(Refuse::BadAmount));
            assert_eq!((gate.calls.load(Ordering::SeqCst), gate.charges()), (1, 1), "nothing lands");
            assert_eq!(direct("p-4", 5).await, Ok(()));
            assert_eq!(gate.charges(), 2);
        });
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn deployment() -> mithaq_planner::Deployment {
    let mut dep = mithaq_pg::deployment(&[("Booking", "bookings"), ("Payment", "payments")], &[]);
    dep.declare_outside(&Records::catalog().kinds);
    dep
}

/// The report line of the check: kept by the keeper of Payments, for the sent step and for the
/// deed deciding in the gateway.
#[test]
fn the_report_names_the_keeper() {
    let cat = Records::catalog();
    let dep = deployment();
    let every: Vec<mithaq::inspect::DeedTrace> = cat.with_registry(|| cat.deeds.iter().map(|d| (d.trace_paths)(20_000)).collect());
    let g = cat.with_registry(|| {
        let ix = mithaq_planner::Index::build(&every, &dep);
        let all: Vec<&mithaq::inspect::DeedTrace> = every.iter().collect();
        mithaq_planner::checks::guarantees(&ix, &dep, &cat, &all)
    });
    let lines = g.lines.join("\n");
    assert!(g.findings.is_empty(), "{:?}\n{lines}", g.findings);
    assert!(lines.contains("book_paid_room insert of Charge") && lines.contains("kept by the keeper of Payments (gateway) when the Charge is written; a refusal reaches PayForBooking's rejection ending"), "{lines}");
    assert!(lines.contains("kept by the keeper of Payments (gateway) when the Charge is written; a refusal refuses charge_directly (code BadAmount)"), "{lines}");
    // the export passes: nothing is left out
    let e = mithaq_cli::export(&cat, &mithaq_pg::deployment(&[("Booking", "bookings"), ("Payment", "payments")], &[])).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(e.left_out.is_empty(), "{:?}", e.left_out);
}

/// A check on `Charge` that reads another record (its booking's payment) is not kept: the keeper
/// of Payments tests a check only on the record it writes. Every deed writing a charge is left out
/// with `M0010`, naming the keeper.
#[test]
fn a_check_reading_other_records_is_not_kept() {
    struct PaidFor;
    impl mithaq::support::ConstraintDef for PaidFor {
        type On = Charge;
        const NAME: &'static str = "charge_paid_for";
        const REFUSES: &'static str = "NoPayment";
        fn holds(r: &<Charge as mithaq::Kind>::Rec, world: &mithaq::support::World) -> bool {
            world.read(Payment::key(r.id.clone())).is_some()
        }
    }
    let mut cat = Records::catalog();
    cat.constraints.push(<PaidFor as mithaq::support::ConstraintDef>::def());
    let e = mithaq_cli::export(&cat, &mithaq_pg::deployment(&[("Booking", "bookings"), ("Payment", "payments")], &[])).unwrap_or_else(|e| panic!("{e:?}"));
    let mut left: Vec<(&str, &str)> = e.left_out.iter().map(|x| (x.code.as_str(), x.deed.as_str())).collect();
    left.sort();
    assert_eq!(left, [("M0010", "book_paid_room"), ("M0010", "charge_directly")], "{:?}", e.left_out);
    assert!(e.left_out.iter().all(|x| x.message == "the keeper of `Payments` cannot check `charge_paid_for` when the record is written"), "{:?}", e.left_out);
}
