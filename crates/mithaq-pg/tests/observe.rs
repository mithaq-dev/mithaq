//! An application's observer, attached from the app API (`Shop::connect(pool).observed_by(o)`,
//! `Shop::for_test(..).observed_by(o)`), and `#[logged]` request fields.
//!
//! 1. Only the fields marked `#[logged]` reach `Outcome::logged`, by name, in order: the card's
//!    token never does.
//! 2. On a live Postgres, a recording observer receives one `Outcome` per request: the deed's name,
//!    its decision, its locks.
//!
//! The Postgres part is skipped with a note where `initdb` is not on `PATH`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mithaq::inspect::{RawRequest, Value};
use mithaq::prelude::*;
use mithaq_pg::observe::{line, Observer, Outcome};
use mithaq_pg::pg::TempPg;
use mithaq_pg::{Pool, PostgresStore, Strategy};

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(key)]
pub struct CouponId(pub String);

#[kind(in = Shop, stored_as = "coupons", ids = natural)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
    Exhausted,
}

#[derive(Request)]
pub struct Redeem {
    #[logged]
    pub coupon: CouponId,
    pub card_token: String,
    #[logged]
    pub amount: i64,
}

/// One use of a coupon under its cap.
#[deed]
pub fn redeem(world: &World<Shop>, req: Redeem) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
    world.ensure(c.used < c.cap, Refuse::Exhausted)?;
    world.update(c, |c| c.used += 1);
    Ok(())
}

app! {
    pub Shop {
        kinds: [Coupon],
        deeds: [redeem],
    }
}

const SCHEMA: &str = "CREATE TABLE coupons (id uuid PRIMARY KEY, cap bigint NOT NULL, used bigint NOT NULL);";
const C1: &str = "00000000-0000-0000-0000-0000000000c1";

fn req() -> Redeem {
    Redeem { coupon: CouponId(C1.into()), card_token: "tok_secret".into(), amount: 300 }
}

#[test]
fn only_logged_fields_are_told() {
    let r: Req<Redeem> = req().into();
    assert_eq!(RawRequest::logged(&r), vec![("coupon", Value::Text(C1.into())), ("amount", Value::Int(300))]);
    assert!(RawRequest::logged(&r).iter().all(|(n, _)| *n != "card_token"), "an unmarked field is never told");
}

/// Each request's outcome, as the observer is told it: the `Log` observer's line.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl Observer for Recorder {
    fn decided(&self, o: &Outcome<'_>) {
        self.0.lock().unwrap().push(line(o));
    }
    fn wants_lock_waits(&self) -> bool {
        true
    }
}

#[test]
fn an_observer_attached_from_the_app_is_told_each_request() {
    let Some(pg) = TempPg::try_start("observe") else {
        return;
    };
    pg.fresh_db("observe", &format!("{SCHEMA}\nINSERT INTO coupons VALUES ('{C1}', 1, 0);"));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let url = pg.url("observe");
        let seen = Recorder::default();
        let app = Shop::connect(Pool::new(&url, Duration::ZERO)).observed_by(seen.clone()).await.expect("the schema matches");
        assert_eq!(app.run(redeem, req()).await.unwrap(), Ok(()));
        assert_eq!(app.run(redeem, req()).await.unwrap(), Err(Refuse::Exhausted));
        let told = seen.0.lock().unwrap().clone();
        println!("{told:#?}");
        assert_eq!(told.len(), 2, "one outcome per request");
        assert!(told[0].starts_with("deed=redeem decided=case:ok "), "{}", told[0]);
        assert!(told[0].contains(&format!(" locks=[Coupon#row|{C1}[x]:")), "the coupon's lock: {}", told[0]);
        assert!(told[1].starts_with("deed=redeem decided=refused:Exhausted "), "{}", told[1]);
        assert!(told.iter().all(|t| t.ends_with(&format!(" logged=[coupon:{C1},amount:300]"))), "{told:?}");
        assert!(told.iter().all(|t| !t.contains("tok_secret")), "an unmarked field is never told");

        // the same on a test handle
        let seen = Recorder::default();
        let app = Shop::for_test(Pool::new(&url, Duration::ZERO), Strategy::Locking).observed_by(seen.clone());
        assert_eq!(app.run(redeem, req()).await.unwrap(), Err(Refuse::Exhausted));
        let told = seen.0.lock().unwrap().clone();
        println!("{told:#?}");
        assert_eq!(told.len(), 1);
        assert!(told[0].starts_with("deed=redeem decided=refused:Exhausted "), "{}", told[0]);
    });
}
