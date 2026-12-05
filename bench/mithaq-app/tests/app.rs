//! Phase 2 end-to-end integration suite:
//! - Unified `#[mithaq::store]`, `#[mithaq::kind]`, `#[check(..)]`, `#[reference(.., enforced)]`,
//!   typestate `K::new()` builders, `rec!`, and `mithaq::app!`.
//! - Plain caller API (`Venue::in_memory().with(seed)`, `venue.run(...)`, `venue.run_with_stats(...)`,
//!   `Venue::connect(pool)`, `Venue::for_test(pool, strategy)`).
//! - `.miq` parity against 0.1 `venue_desk::catalog()` + `venue_desk::deployment()`.
//! - F7 auto-emitted deployment FK + IR `ReferenceDecl` (`keeperRule`) without per-deed `#[tolerate]`.
//! - SSI isolation mix guard (valid all-serializable vs refused mixed `serializable` + `planned`).
//! - Live PostgreSQL startup constraint verification (`verify_schema` / `Venue::connect`).

use mithaq::prelude::*;
use mithaq_cli::assert_miq_parity_with_controls;
use mithaq_pg::prelude::*;

// ---------------------------------------------------------------------------
// 1. Venue Desk on Mithaq 0.2 unified schema + app!
// ---------------------------------------------------------------------------

#[store(keeper = postgres)]
pub struct Venue;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]
pub struct Cents(pub i64);

/// Every refusal of Venue Desk (plain enum, no `#[enforces(..)]` boilerplate).
#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    WalletExists,
    NoUser,
    NoWallet,
    NoRoom,
    RoomClosed,
    Taken,
    Insufficient,
    NoCoupon,
    CouponSpent,
    NoBooking,
    BelowUsed,
}

#[kind(in = Venue, stored_as = "users")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    #[key]
    pub id: UserId,
    pub name: String,
}

#[kind(in = Venue, stored_as = "wallets", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wallet {
    #[key]
    pub user_id: UserId,
    pub balance: Cents,
}

#[kind(in = Venue, stored_as = "rooms")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    #[key]
    pub id: RoomId,
    pub name: String,
    pub price: Cents,
    pub open: bool,
}

#[kind(in = Venue, stored_as = "coupons")]
#[check(used <= cap, refuses = Refuse::BelowUsed)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
    pub amount_off: Cents,
}

#[kind(in = Venue, stored_as = "bookings", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    #[reference(to = Room, enforced)]
    pub room_id: RoomId,
    pub day: i64,
    #[reference(to = Wallet, enforced)]
    pub user_id: UserId,
    pub paid: Cents,
    #[reference(to = Coupon, enforced)]
    pub coupon_id: Option<CouponId>,
}

// ---------------------------------------------------------------------------
// Seven Venue Desk deeds on 0.2 unified schema + typestate builders
// ---------------------------------------------------------------------------

#[derive(Request)]
pub struct OpenWallet {
    pub user: UserId,
}

#[deed]
pub fn open_wallet(world: &World<Venue>, req: OpenWallet) -> Result<(), Refuse> {
    world.require(User::key(req.user), Refuse::NoUser)?;
    world.ensure(world.read(Wallet::key(req.user)).is_none(), Refuse::WalletExists)?;
    world.write(Wallet::insert(
        Wallet::new().user_id(req.user).balance(Cents(0)),
    ));
    Ok(())
}

#[derive(Request)]
pub struct TopUpWallet {
    pub user: UserId,
    pub amount: Cents,
}

#[deed]
pub fn top_up_wallet(world: &World<Venue>, req: TopUpWallet) -> Result<Cents, Refuse> {
    let wallet = world.read(Wallet::key(req.user)).ok_or(Refuse::NoWallet)?;
    world.write(wallet.set_with(Wallet::balance, |b| b + req.amount));
    Ok(wallet.balance + req.amount)
}

#[derive(Request)]
pub struct BookRoom {
    pub booking: BookingId,
    pub room: RoomId,
    pub day: i64,
    pub user: UserId,
    pub coupon: Option<CouponId>,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Booked {
    pub paid: Cents,
}

/// A wallet verified to hold at least `amount`.
pub struct Funded {
    wallet: Rec<Wallet>,
    amount: Val<Cents>,
}

#[deed_fn]
pub fn funded(world: &World<Venue>, user: Val<UserId>, amount: Val<Cents>) -> Result<Funded, Refuse> {
    let wallet = world.require(Wallet::key(user), Refuse::NoWallet)?;
    world.ensure(wallet.balance >= amount, Refuse::Insufficient)?;
    Ok(Funded { wallet, amount })
}

impl Funded {
    #[deed_fn]
    pub fn charge(self, world: &World<Venue>) {
        world.write(self.wallet.set_with(Wallet::balance, |b| b - self.amount));
    }
}

#[deed]
pub fn book_room(world: &World<Venue>, req: BookRoom) -> Result<Booked, Refuse> {
    let room = world.require(Room::key(req.room), Refuse::NoRoom)?;
    world.ensure(room.open, Refuse::RoomClosed)?;
    world.ensure(
        world
            .read(Booking::filter(|b| b.room_id == req.room && b.day == req.day))
            .is_empty(),
        Refuse::Taken,
    )?;
    let mut paid = room.price;
    let mut coupon = None;
    if let Some(id) = req.coupon {
        let c = world.require(Coupon::key(id), Refuse::NoCoupon)?;
        world.ensure(c.used < c.cap, Refuse::CouponSpent)?;
        paid = (room.price - c.amount_off).max(Cents(0));
        coupon = Some(c);
    }
    let wallet = funded(world, req.user, paid)?;
    if let Some(c) = coupon {
        world.write(c.set_with(Coupon::used, |u| u + 1));
    }
    wallet.charge(world);
    world.write(Booking::insert(rec!(Booking {
        id: req.booking,
        room_id: req.room,
        day: req.day,
        user_id: req.user,
        paid,
        coupon_id: req.coupon,
    })));
    Ok(rec!(Booked { paid }))
}

#[derive(Request)]
pub struct CancelBooking {
    pub booking: BookingId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Refunded {
    pub amount: Cents,
}

#[deed]
pub fn cancel_booking(world: &World<Venue>, req: CancelBooking) -> Result<Refunded, Refuse> {
    let b = world.read(Booking::key(req.booking)).ok_or(Refuse::NoBooking)?;
    world.write(Booking::delete(req.booking));
    world.write(Wallet::at(b.user_id).set_with(Wallet::balance, |x| x + b.paid));
    if let Some(id) = b.coupon_id {
        world.write(Coupon::at(id).set_with(Coupon::used, |u| u - 1));
    }
    Ok(rec!(Refunded { amount: b.paid }))
}

#[derive(Request)]
pub struct SetCouponCap {
    pub coupon: CouponId,
    pub cap: i64,
}

#[deed]
pub fn set_coupon_cap(world: &World<Venue>, req: SetCouponCap) -> Result<(), Refuse> {
    let c = world.read(Coupon::key(req.coupon)).ok_or(Refuse::NoCoupon)?;
    world.write(c.set(Coupon::cap, req.cap));
    Ok(())
}

#[derive(Request)]
pub struct SetRoomOpen {
    pub room: RoomId,
    pub open: bool,
}

#[deed]
pub fn set_room_open(world: &World<Venue>, req: SetRoomOpen) -> Result<(), Refuse> {
    let room = world.read(Room::key(req.room)).ok_or(Refuse::NoRoom)?;
    world.write(room.set(Room::open, req.open));
    Ok(())
}

#[derive(Request)]
pub struct RoomSchedule {
    pub room: RoomId,
    pub day: i64,
}

#[deed]
pub fn room_schedule(world: &World<Venue>, req: RoomSchedule) -> Result<Option<UserId>, Refuse> {
    world.read(Room::key(req.room)).ok_or(Refuse::NoRoom)?;
    let held = world.read(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
    Ok(held.one().map(|b| b.user_id).into_val())
}

app! {
    pub Venue {
        kinds: [User, Wallet, Room, Coupon, Booking],
        deeds: [
            open_wallet,
            top_up_wallet,
            book_room,
            cancel_booking,
            set_coupon_cap,
            set_room_open,
            room_schedule,
        ],
    }
}

fn seed_venue() -> Seed {
    Seed::new()
        .put(User { id: UserId(1), name: "tariq".into() })
        .put(User { id: UserId(2), name: "layla".into() })
        .put(User { id: UserId(3), name: "zayd".into() })
        .put(Wallet { user_id: UserId(1), balance: Cents(100) })
        .put(Wallet { user_id: UserId(2), balance: Cents(30) })
        .put(Room { id: RoomId(10), name: "hall".into(), price: Cents(40), open: true })
        .put(Room { id: RoomId(11), name: "studio".into(), price: Cents(25), open: false })
        .put(Coupon { id: CouponId(7), cap: 1, used: 0, amount_off: Cents(15) })
}

// ---------------------------------------------------------------------------
// Test 1: Plain `Venue::in_memory().with(seed)` + `venue.run(...)` across all 7 deeds
// ---------------------------------------------------------------------------

#[tokio::test]
async fn venue_in_memory_runs_all_seven_deeds_with_plain_types() -> Result<(), Fault> {
    let venue = Venue::in_memory().with(seed_venue());

    // open_wallet
    assert_eq!(venue.run(open_wallet, OpenWallet { user: UserId(3) }).await?, Ok(()));
    assert_eq!(
        venue.run(open_wallet, OpenWallet { user: UserId(3) }).await?,
        Err(Refuse::WalletExists)
    );
    assert_eq!(
        venue.run(open_wallet, OpenWallet { user: UserId(99) }).await?,
        Err(Refuse::NoUser)
    );

    // top_up_wallet
    assert_eq!(
        venue.run(top_up_wallet, TopUpWallet { user: UserId(3), amount: Cents(20) }).await?,
        Ok(Cents(20))
    );
    assert_eq!(
        venue.run(top_up_wallet, TopUpWallet { user: UserId(99), amount: Cents(20) }).await?,
        Err(Refuse::NoWallet)
    );

    // book_room: full-price booking (no coupon) + discounted booking + all refusals
    let (stats, full_price) = venue
        .run_with_stats(
            book_room,
            BookRoom {
                booking: BookingId("b0".into()),
                room: RoomId(10),
                day: 5,
                user: UserId(1),
                coupon: None,
            },
        )
        .await?;
    assert_eq!(full_price, Ok(Booked { paid: Cents(40) }));
    assert_eq!(stats.outcome, "done");

    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b1".into()),
                    room: RoomId(99),
                    day: 1,
                    user: UserId(1),
                    coupon: None,
                },
            )
            .await?,
        Err(Refuse::NoRoom)
    );
    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b1".into()),
                    room: RoomId(11),
                    day: 1,
                    user: UserId(1),
                    coupon: None,
                },
            )
            .await?,
        Err(Refuse::RoomClosed)
    );
    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b1".into()),
                    room: RoomId(10),
                    day: 1,
                    user: UserId(1),
                    coupon: Some(CouponId(99)),
                },
            )
            .await?,
        Err(Refuse::NoCoupon)
    );
    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b1".into()),
                    room: RoomId(10),
                    day: 1,
                    user: UserId(2),
                    coupon: None,
                },
            )
            .await?,
        Err(Refuse::Insufficient)
    );
    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b1".into()),
                    room: RoomId(10),
                    day: 1,
                    user: UserId(1),
                    coupon: Some(CouponId(7)),
                },
            )
            .await?,
        Ok(Booked { paid: Cents(25) })
    );
    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b2".into()),
                    room: RoomId(10),
                    day: 1,
                    user: UserId(2),
                    coupon: None,
                },
            )
            .await?,
        Err(Refuse::Taken)
    );
    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("b2".into()),
                    room: RoomId(10),
                    day: 2,
                    user: UserId(2),
                    coupon: Some(CouponId(7)),
                },
            )
            .await?,
        Err(Refuse::CouponSpent)
    );

    // room_schedule
    assert_eq!(
        venue.run(room_schedule, RoomSchedule { room: RoomId(10), day: 1 }).await?,
        Ok(Some(UserId(1)))
    );
    assert_eq!(
        venue.run(room_schedule, RoomSchedule { room: RoomId(10), day: 2 }).await?,
        Ok(None)
    );
    assert_eq!(
        venue.run(room_schedule, RoomSchedule { room: RoomId(99), day: 1 }).await?,
        Err(Refuse::NoRoom)
    );

    // set_coupon_cap: `#[check(used <= cap, refuses = Refuse::BelowUsed)]` enforced at commit
    assert_eq!(
        venue.run(set_coupon_cap, SetCouponCap { coupon: CouponId(7), cap: 0 }).await?,
        Err(Refuse::BelowUsed)
    );
    assert_eq!(
        venue.run(set_coupon_cap, SetCouponCap { coupon: CouponId(7), cap: 2 }).await?,
        Ok(())
    );
    assert_eq!(
        venue.run(set_coupon_cap, SetCouponCap { coupon: CouponId(99), cap: 2 }).await?,
        Err(Refuse::NoCoupon)
    );

    // set_room_open
    assert_eq!(
        venue.run(set_room_open, SetRoomOpen { room: RoomId(10), open: false }).await?,
        Ok(())
    );
    assert_eq!(
        venue.run(set_room_open, SetRoomOpen { room: RoomId(10), open: true }).await?,
        Ok(())
    );
    assert_eq!(
        venue.run(set_room_open, SetRoomOpen { room: RoomId(99), open: true }).await?,
        Err(Refuse::NoRoom)
    );

    // cancel_booking
    assert_eq!(
        venue.run(cancel_booking, CancelBooking { booking: BookingId("b1".into()) }).await?,
        Ok(Refunded { amount: Cents(25) })
    );
    assert_eq!(
        venue.run(cancel_booking, CancelBooking { booking: BookingId("b1".into()) }).await?,
        Err(Refuse::NoBooking)
    );
    assert_eq!(
        venue.run(cancel_booking, CancelBooking { booking: BookingId("b0".into()) }).await?,
        Ok(Refunded { amount: Cents(40) })
    );

    // Wallet 1 is back to 100 after both cancellations.
    let mem = venue.memory();
    let w1 = Venue::catalog().with_registry(|| {
        mem.find("Wallet", &[("user_id".into(), mithaq::Value::Int(1))])
            .unwrap()
    });
    assert_eq!(w1.get("balance"), Some(&mithaq::Value::Int(100)));
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 2: Derived deployment & byte-identical `.miq` parity with 0.1 Venue Desk
// ---------------------------------------------------------------------------

#[test]
fn venue_app_derives_deployment_and_matches_miq_bytes() {
    let dep = Venue::deployment();
    let pg = dep.keeper("Records").expect("Records keeper");
    assert_eq!(pg.tables.get("User"), Some(&"users"));
    assert_eq!(pg.tables.get("Wallet"), Some(&"wallets"));
    assert_eq!(pg.tables.get("Room"), Some(&"rooms"));
    assert_eq!(pg.tables.get("Coupon"), Some(&"coupons"));
    assert_eq!(pg.tables.get("Booking"), Some(&"bookings"));
    assert_eq!(
        pg.offer.foreign_keys,
        vec![
            ("Booking", &["room_id"][..], "Room", &["id"][..], false),
            ("Booking", &["user_id"][..], "Wallet", &["user_id"][..], false),
            ("Booking", &["coupon_id"][..], "Coupon", &["id"][..], false),
        ]
    );

    let report = assert_miq_parity_with_controls(&venue_desk::catalog(), &Venue::catalog(), &dep);
    assert!(report.whole_equal, "whole.miq diverged from 0.1");
    assert!(report.controls_equal, "controls.miq diverged from 0.1");
}

// ---------------------------------------------------------------------------
// Test 3: F7 `#[reference(to = K, enforced)]` auto-emits deployment FK + IR ReferenceDecl
// ---------------------------------------------------------------------------

mod f7_refs {
    use mithaq::prelude::Rejection;
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct Shop;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct PlanId(pub i64);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct QuoteId(pub i64);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OrderId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoQuote,
        NoPlan,
    }

    #[kind(in = Shop, stored_as = "plans")]
    pub struct Plan {
        #[key]
        pub id: PlanId,
        pub price: i64,
    }

    #[kind(in = Shop, stored_as = "quotes")]
    pub struct Quote {
        #[key]
        pub id: QuoteId,
        #[reference(to = Plan, enforced)]
        pub plan_id: PlanId,
    }

    #[kind(in = Shop, stored_as = "orders", ids = fresh)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        #[reference(to = Plan, enforced)]
        pub plan_id: PlanId,
    }

    #[derive(Request)]
    pub struct PlaceOrder {
        pub order: OrderId,
        pub quote: QuoteId,
    }

    // Notice: NO per-deed `#[tolerate(reference = Order::plan_id, stored_by = store, ..)]`!
    #[deed]
    pub fn place_order(world: &World<Shop>, req: PlaceOrder) -> Result<(), Refuse> {
        let q = world.require(Quote::key(req.quote), Refuse::NoQuote)?;
        let plan = world.require(Plan::key(q.plan_id), Refuse::NoPlan)?;
        world.write(Order::insert(
            Order::new().id(req.order).plan_id(plan.id),
        ));
        Ok(())
    }

    app! {
        pub Shop {
            kinds: [Plan, Quote, Order],
            deeds: [place_order],
        }
    }
}

#[test]
fn enforced_reference_auto_populates_deployment_fk_and_ir_keeper_rule() {
    let dep = f7_refs::Shop::deployment();
    let fks = &dep.keeper("Records").unwrap().offer.foreign_keys;
    assert!(fks.contains(&("Order", &["plan_id"][..], "Plan", &["id"][..], false)));
    assert!(fks.contains(&("Quote", &["plan_id"][..], "Plan", &["id"][..], false)));

    let cat = f7_refs::Shop::catalog();
    let exported = cat
        .with_registry(|| mithaq_cli::export(&cat, &dep))
        .expect("export with enforced reference");
    assert!(
        exported.whole.contains("stored: keeperRule("),
        "expected auto-emitted ReferenceDecl with keeperRule in whole.miq:\n{}",
        exported.whole
    );
    assert!(
        exported.whole.contains("referenceOnWrite("),
        "expected auto-emitted structural referenceOnWrite clause in whole.miq:\n{}",
        exported.whole
    );
    if let Some(checker) = mithaq_cli::checker_path() {
        let verdicts = mithaq_cli::check_batch(&checker, &exported.whole).expect("mithaq-check");
        assert!(
            verdicts.iter().all(|v| v.get("ok").and_then(|b| b.as_bool()) == Some(true)),
            "expected Lean checker to accept auto-emitted F7 design: {verdicts:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Test 4: SSI Isolation Mix Guard (valid all-serializable vs refused mixed)
// ---------------------------------------------------------------------------

mod ssi_shared {
    use mithaq::prelude::Rejection;
    use mithaq::prelude::*;

    #[store(keeper = postgres)]
    pub struct LedgerValid;

    #[store(keeper = postgres)]
    pub struct LedgerMixed;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct EntryId(pub i64);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
    }

    #[kind(in = LedgerValid, stored_as = "entries", ids = natural)]
    pub struct EntryV {
        #[key]
        pub id: EntryId,
        pub amount: i64,
    }

    #[kind(in = LedgerMixed, stored_as = "entries", ids = natural)]
    pub struct EntryM {
        #[key]
        pub id: EntryId,
        pub amount: i64,
    }

    #[derive(Request)]
    pub struct ReadEntry {
        pub id: EntryId,
    }

    #[derive(Request)]
    pub struct WriteEntry {
        pub id: EntryId,
        pub amount: i64,
    }

    #[deed(isolation = serializable)]
    pub fn read_valid(world: &World<LedgerValid>, req: ReadEntry) -> Result<i64, Refuse> {
        let e = world.read(EntryV::key(req.id)).ok_or(Refuse::Missing)?;
        Ok(e.amount)
    }

    #[deed(isolation = serializable)]
    pub fn write_valid(world: &World<LedgerValid>, req: WriteEntry) -> Result<(), Refuse> {
        world.write(EntryV::insert(EntryV::new().id(req.id).amount(req.amount)));
        Ok(())
    }

    app! {
        pub LedgerValid {
            kinds: [EntryV],
            deeds: [read_valid, write_valid],
        }
    }

    #[deed(isolation = serializable)]
    pub fn read_mixed(world: &World<LedgerMixed>, req: ReadEntry) -> Result<i64, Refuse> {
        let e = world.read(EntryM::key(req.id)).ok_or(Refuse::Missing)?;
        Ok(e.amount)
    }

    // Offending writer runs under default `planned` isolation while `read_mixed` is `serializable`.
    #[deed]
    pub fn write_planned(world: &World<LedgerMixed>, req: WriteEntry) -> Result<(), Refuse> {
        world.write(EntryM::insert(EntryM::new().id(req.id).amount(req.amount)));
        Ok(())
    }

    app! {
        pub LedgerMixed {
            kinds: [EntryM],
            deeds: [read_mixed, write_planned],
        }
    }
}

#[tokio::test]
async fn ssi_isolation_guard_accepts_all_serializable_and_refuses_mixed_writer() {
    // 1. Valid all-serializable group passes catalog validation, CLI export, and in-memory run.
    assert!(ssi_shared::LedgerValid::validate_isolation().is_ok());
    let valid_cat = ssi_shared::LedgerValid::catalog();
    let valid_dep = ssi_shared::LedgerValid::deployment();
    assert!(valid_cat.with_registry(|| mithaq_cli::export(&valid_cat, &valid_dep)).is_ok());

    let app = ssi_shared::LedgerValid::in_memory();
    assert_eq!(
        app.run(
            ssi_shared::write_valid,
            ssi_shared::WriteEntry {
                id: ssi_shared::EntryId(1),
                amount: 42,
            },
        )
        .await
        .unwrap(),
        Ok(())
    );
    assert_eq!(
        app.run(
            ssi_shared::read_valid,
            ssi_shared::ReadEntry {
                id: ssi_shared::EntryId(1),
            },
        )
        .await
        .unwrap(),
        Ok(42)
    );

    // 2. Mixed serializable reader + planned writer is refused everywhere with exact names.
    let err = ssi_shared::LedgerMixed::validate_isolation().unwrap_err();
    assert_eq!(err.violations.len(), 1);
    assert_eq!(err.violations[0].serializable_deed, "read_mixed");
    assert_eq!(err.violations[0].kind, "EntryM");
    assert_eq!(err.violations[0].offending_writer, "write_planned");
    let msg = err.to_string();
    assert!(msg.contains("read_mixed") && msg.contains("EntryM") && msg.contains("write_planned"), "{msg}");

    let mixed_cat = ssi_shared::LedgerMixed::catalog();
    let mixed_dep = ssi_shared::LedgerMixed::deployment();
    let export_errs = mixed_cat
        .with_registry(|| mithaq_cli::export(&mixed_cat, &mixed_dep))
        .err()
        .expect("mixed serializable+planned catalog must fail export");
    assert!(
        export_errs.iter().any(|e| e.contains("read_mixed") && e.contains("EntryM") && e.contains("write_planned")),
        "{export_errs:?}"
    );

    let mixed_app = ssi_shared::LedgerMixed::in_memory();
    let run_err = mixed_app
        .run(
            ssi_shared::read_mixed,
            ssi_shared::ReadEntry {
                id: ssi_shared::EntryId(1),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(run_err, Fault::Isolation(_)), "expected Fault::Isolation, got {run_err:?}");
}

// ---------------------------------------------------------------------------
// Test 5: Live PostgreSQL `Venue::connect` schema check + plain `app.run` + `for_test`
// ---------------------------------------------------------------------------

struct TempPg {
    pg: mithaq_pg::pg_process::Pg,
    dir: std::path::PathBuf,
}

impl Drop for TempPg {
    fn drop(&mut self) {
        self.pg.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const VENUE_SCHEMA_WITH_FKS: &str = "
CREATE TABLE users    (id int8 PRIMARY KEY, name text NOT NULL);
CREATE TABLE wallets  (user_id int8 PRIMARY KEY, balance int8 NOT NULL);
CREATE TABLE rooms    (id int8 PRIMARY KEY, name text NOT NULL, price int8 NOT NULL, open boolean NOT NULL);
CREATE TABLE coupons  (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL, amount_off int8 NOT NULL);
CREATE TABLE bookings (
    id uuid PRIMARY KEY,
    room_id int8 NOT NULL REFERENCES rooms(id),
    day int8 NOT NULL,
    user_id int8 NOT NULL REFERENCES wallets(user_id),
    paid int8 NOT NULL,
    coupon_id int8 REFERENCES coupons(id)
);
CREATE INDEX bookings_room_day ON bookings (room_id, day);
CREATE INDEX bookings_coupon ON bookings (coupon_id);
";

const VENUE_SCHEMA_MISSING_OR_NOT_VALID_FK: &str = "
CREATE TABLE users    (id int8 PRIMARY KEY, name text NOT NULL);
CREATE TABLE wallets  (user_id int8 PRIMARY KEY, balance int8 NOT NULL);
CREATE TABLE rooms    (id int8 PRIMARY KEY, name text NOT NULL, price int8 NOT NULL, open boolean NOT NULL);
CREATE TABLE coupons  (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL, amount_off int8 NOT NULL);
CREATE TABLE bookings (
    id uuid PRIMARY KEY,
    room_id int8 NOT NULL REFERENCES rooms(id),
    day int8 NOT NULL,
    user_id int8 NOT NULL,
    paid int8 NOT NULL,
    coupon_id int8
);
ALTER TABLE bookings ADD CONSTRAINT bookings_coupon_fk
    FOREIGN KEY (coupon_id) REFERENCES coupons(id) NOT VALID;
";

const VENUE_SEED_SQL: &str = "
INSERT INTO users VALUES (1, 'tariq'), (2, 'layla'), (3, 'zayd');
INSERT INTO wallets VALUES (1, 100), (2, 30);
INSERT INTO rooms VALUES (10, 'hall', 40, true), (11, 'studio', 25, false);
INSERT INTO coupons VALUES (7, 1, 0, 15);
";

#[tokio::test]
async fn venue_connect_verifies_postgres_constraints_and_runs_deeds() -> Result<(), Fault> {
    let dir = std::env::temp_dir().join(format!("mithaq-pg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pg = mithaq_pg::pg_process::Pg::start(&dir, 55489, false);
    let temp = TempPg { pg, dir };

    // 1. Schema missing `user_id` FK and having a `NOT VALID` `coupon_id` FK is rejected at startup.
    temp.pg.fresh_db("venue_bad", VENUE_SCHEMA_MISSING_OR_NOT_VALID_FK);
    let bad_pool = Pool::new(&temp.pg.url("venue_bad"), std::time::Duration::ZERO);
    let err = match Venue::connect(bad_pool).await {
        Ok(_) => panic!("expected schema verification failure"),
        Err(e) => e,
    };
    let Fault::Schema(msg) = err else {
        panic!("expected Fault::Schema, got {err:?}");
    };
    assert!(msg.contains("user_id") && msg.contains("NOT VALID"), "{msg}");

    // 2. Valid schema passes `Venue::connect(pool)` and executes deeds cleanly with plain types.
    temp.pg.fresh_db("venue_ok", VENUE_SCHEMA_WITH_FKS);
    temp.pg.psql("venue_ok", VENUE_SEED_SQL);
    let pool = Pool::new(&temp.pg.url("venue_ok"), std::time::Duration::ZERO);
    let venue = Venue::connect(pool).await?;

    let b_id = BookingId("00000001-0000-4000-8000-000000000001".into());
    let (stats, booked) = venue
        .run_with_stats(
            book_room,
            BookRoom {
                booking: b_id.clone(),
                room: RoomId(10),
                day: 1,
                user: UserId(1),
                coupon: Some(CouponId(7)),
            },
        )
        .await?;
    assert_eq!(booked, Ok(Booked { paid: Cents(25) }));
    assert!(stats.trips >= 1);

    assert_eq!(
        venue
            .run(
                book_room,
                BookRoom {
                    booking: BookingId("00000001-0000-4000-8000-000000000002".into()),
                    room: RoomId(10),
                    day: 1,
                    user: UserId(2),
                    coupon: None,
                },
            )
            .await?,
        Err(Refuse::Taken)
    );
    assert_eq!(
        venue.run(set_coupon_cap, SetCouponCap { coupon: CouponId(7), cap: 0 }).await?,
        Err(Refuse::BelowUsed)
    );
    assert_eq!(
        venue.run(cancel_booking, CancelBooking { booking: b_id }).await?,
        Ok(Refunded { amount: Cents(25) })
    );

    // 3. `Venue::for_test(pool, Strategy::Unprotected)` runs without needing `connect`.
    let test_pool = Pool::new(&temp.pg.url("venue_ok"), std::time::Duration::ZERO);
    let unprotected = Venue::for_test(test_pool, Strategy::Unprotected);
    assert_eq!(
        unprotected.run(room_schedule, RoomSchedule { room: RoomId(10), day: 1 }).await?,
        Ok(None)
    );

    Ok(())
}
