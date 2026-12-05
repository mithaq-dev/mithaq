//! A desk kept by SQLite: coupons with a cap, rooms booked once a day, wallets charged and topped
//! up, members with a unique email, notes naming a room through an enforced reference.
//!
//! 1. The deeds pass `mithaq-check` against SQLite's own offer, and their broken controls do not.
//! 2. They run on a real SQLite file, in order and racing from many threads, and every invariant
//!    holds.

use mithaq::prelude::*;
use mithaq_runtime::Fault;
use mithaq_sqlite::SqliteStore as _;

#[store(keeper = sqlite)]
pub struct Desk;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponId(pub i64);
#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomId(pub i64);
#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct BookingId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct NoteId(pub String);
#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[stored(arithmetic)]
pub struct Cents(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoCoupon,
    CouponSpent,
    NoRoom,
    RoomClosed,
    Taken,
    NoWallet,
    Insufficient,
    EmailTaken,
    BelowUsed,
}
use Refuse::*;

#[kind(in = Desk, stored_as = "coupons")]
#[check(used <= cap, refuses = Refuse::BelowUsed)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coupon {
    #[key]
    pub id: CouponId,
    pub cap: i64,
    pub used: i64,
}

#[kind(in = Desk, stored_as = "wallets")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wallet {
    #[key]
    pub user_id: UserId,
    pub balance: Cents,
}

#[kind(in = Desk, stored_as = "rooms")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    #[key]
    pub id: RoomId,
    pub price: Cents,
    pub open: bool,
}

#[kind(in = Desk, stored_as = "bookings", ids = fresh)]
#[index(room_id, day)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booking {
    #[key]
    pub id: BookingId,
    #[reference(to = Room, enforced)]
    pub room_id: RoomId,
    pub day: i64,
    #[reference(to = Wallet, enforced)]
    pub user_id: UserId,
}

#[kind(in = Desk, stored_as = "members", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    #[key]
    pub id: UserId,
    #[unique]
    #[group]
    pub email: String,
}

#[kind(in = Desk, stored_as = "notes", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    #[key]
    pub id: NoteId,
    #[reference(to = Room, enforced)]
    pub room_id: RoomId,
    pub text: String,
}

#[derive(Request)]
pub struct UseCoupon {
    pub coupon: CouponId,
}

#[deed]
pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), NoCoupon)?;
    world.ensure(c.used < c.cap, CouponSpent)?;
    world.update(c, |c| c.used += 1);
    Ok(())
}

#[derive(Request)]
pub struct TopUp {
    pub user: UserId,
    pub amount: Cents,
}

#[deed]
pub fn top_up(world: &World<Desk>, req: TopUp) -> Result<(), Refuse> {
    let w = world.require(Wallet::key(req.user), NoWallet)?;
    world.update(w, |w| w.balance += req.amount);
    Ok(())
}

#[derive(Request)]
pub struct Charge {
    pub user: UserId,
    pub amount: Cents,
}

#[deed]
pub fn charge(world: &World<Desk>, req: Charge) -> Result<(), Refuse> {
    let w = world.require(Wallet::key(req.user), NoWallet)?;
    world.ensure(w.balance >= req.amount, Insufficient)?;
    world.update(w, |w| w.balance -= req.amount);
    Ok(())
}

#[derive(Request)]
pub struct BookRoom {
    pub booking: BookingId,
    pub room: RoomId,
    pub day: i64,
    pub user: UserId,
}

#[deed]
pub fn book_room(world: &World<Desk>, req: BookRoom) -> Result<(), Refuse> {
    let room = world.require(Room::key(req.room), NoRoom)?;
    world.ensure(room.open, RoomClosed)?;
    let same_day = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
    world.ensure(same_day.is_empty(), Taken)?;
    let w = world.require(Wallet::key(req.user), NoWallet)?;
    world.ensure(w.balance >= room.price, Insufficient)?;
    world.update(w, |w| w.balance -= room.price);
    world.insert(Booking::new().id(req.booking).room_id(req.room).day(req.day).user_id(req.user));
    Ok(())
}

#[derive(Request)]
pub struct Join {
    pub user: UserId,
    pub email: String,
}

/// No read: the unique index on `email` refuses a second member with the same one.
#[deed]
pub fn join(world: &World<Desk>, req: Join) -> Result<(), Refuse> {
    world.insert(Member::new().id(req.user).email(req.email));
    Ok(())
}

#[derive(Request)]
pub struct AddNote {
    pub note: NoteId,
    pub room: RoomId,
    pub text: String,
}

/// No read of the room: the enforced reference refuses a note naming none.
#[deed]
pub fn add_note(world: &World<Desk>, req: AddNote) -> Result<(), Refuse> {
    world.insert(Note::new().id(req.note).room_id(req.room).text(req.text));
    Ok(())
}

/// A member's email checked free first, under the lock of that email's group: a second one is
/// refused `EmailTaken`, typed.
#[deed]
pub fn join_checked(world: &World<Desk>, req: Join) -> Result<(), Refuse> {
    let held = world.lock(Member::group(req.email));
    world.ensure(held.filter(|_| true).is_empty(), EmailTaken)?;
    held.insert(Member::new().id(req.user).email(req.email));
    Ok(())
}

/// A member, or nothing where the email is a member's already.
#[deed]
pub fn join_once(world: &World<Desk>, req: Join) -> Result<(), Refuse> {
    world.insert_or_skip(Member::new().id(req.user).email(req.email));
    Ok(())
}

#[derive(Request)]
pub struct SetCap {
    pub coupon: CouponId,
    pub cap: i64,
}

/// Refused `BelowUsed` by the coupon's `#[check]` where the cap would fall below its uses.
#[deed]
pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
    let c = world.require(Coupon::key(req.coupon), NoCoupon)?;
    world.update(c, |c| c.cap.set(req.cap));
    Ok(())
}

app! {
    pub Desk {
        kinds: [Coupon, Wallet, Room, Booking, Member, Note],
        deeds: [use_coupon, top_up, charge, book_room, join, add_note, join_checked, join_once, set_cap],
    }
}

// ---------------------------------------------------------------- 1. the checker

#[test]
fn the_desk_passes_on_sqlites_offer() {
    let dep = Desk::deployment_sqlite();
    let x = mithaq_cli::export(&Desk::catalog(), &dep).expect("the desk exports");
    assert!(x.left_out.is_empty(), "{:?}", x.left_out);

    // SQLite's offer exactly as it declares it: no mechanism Postgres runs and SQLite does not
    // (`parentVersionCas`, `versionCas`, `raises`, `rises`, a schema evolution)
    let at = x.whole.find("name: \"Records (sqlite)\"").unwrap_or_else(|| panic!("an arena kept by sqlite:\n{}", x.whole));
    let offer: Vec<&str> = x.whole[at..].lines().skip(1).take(4).map(str::trim).collect();
    assert_eq!(
        offer,
        [
            r#"pessimistic: [lockFormOffer("key"), lockFormOffer("tuple"), lockFormOffer("wholeKind"), lockFormOffer("fieldScoped"), lockFormOffer("listPerItem")]"#,
            r#"optimistic: ["readValidation", "preconditionValidation", "readSetValidation", "granuleValidation"]"#,
            r#"structural: ["unique", "referenceOnWrite", "referenceIntegrity"]"#,
            "schemaEvolutions: []",
        ]
    );

    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (set MITHAQ_CHECK)");
        return;
    };
    let whole = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check runs");
    assert_eq!(whole.len(), 1);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&whole[0], x.deeds.len());
    assert!(rest.is_empty(), "{rest:?}");
    for (d, rs) in x.deeds.iter().zip(&by_deed) {
        assert!(rs.is_empty(), "{d} is refused on sqlite: {rs:#?}");
    }
    assert_eq!(whole[0]["ok"], true, "{}", whole[0]);

    let controls: Vec<(String, bool)> = mithaq_cli::check_batch(&checker, &x.controls)
        .expect("mithaq-check runs")
        .iter()
        .map(|a| (a["id"].as_str().unwrap_or("?").to_string(), a["ok"] == true))
        .collect();
    for d in ["use_coupon", "charge", "book_room"] {
        let id = format!("{d}: without its locks and its validation");
        assert_eq!(controls.iter().find(|(c, _)| *c == id).map(|c| c.1), Some(false), "{id} is refused: {controls:#?}");
    }
}

// ---------------------------------------------------------------- 2. a real database

fn temp_db(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("mithaq-sqlite");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{name}-{}.db", std::process::id()));
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", p.display()));
    }
    p
}

fn int(r: &std::collections::HashMap<String, mithaq::inspect::Value>, f: &str) -> i64 {
    r[f].as_int().unwrap_or_else(|| panic!("{f}: {r:?}"))
}

#[tokio::test]
async fn in_order_refusals_uniques_and_references() {
    let app = Desk::sqlite(temp_db("in-order")).unwrap();
    app.put(Coupon { id: CouponId(1), cap: 1, used: 0 }).unwrap();
    app.put(Room { id: RoomId(1), price: Cents(30), open: true }).unwrap();
    app.put(Room { id: RoomId(2), price: Cents(30), open: false }).unwrap();
    app.put(Wallet { user_id: UserId(1), balance: Cents(0) }).unwrap();

    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(1) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(1) }).await.unwrap(), Err(CouponSpent));
    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(9) }).await.unwrap(), Err(NoCoupon));

    let book = |id: &str, room: i64| BookRoom { booking: BookingId(id.into()), room: RoomId(room), day: 1, user: UserId(1) };
    assert_eq!(app.run(book_room, book("a", 1)).await.unwrap(), Err(Insufficient));
    assert_eq!(app.run(top_up, TopUp { user: UserId(1), amount: Cents(50) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(book_room, book("a", 2)).await.unwrap(), Err(RoomClosed));
    assert_eq!(app.run(book_room, book("a", 1)).await.unwrap(), Ok(()));
    assert_eq!(app.run(book_room, book("b", 1)).await.unwrap(), Err(Taken));
    assert_eq!(app.run(book_room, book("c", 3)).await.unwrap(), Err(NoRoom));
    assert_eq!(int(&app.records::<Wallet>().unwrap()[0], "balance"), 20);
    assert_eq!(app.run(charge, Charge { user: UserId(1), amount: Cents(21) }).await.unwrap(), Err(Insufficient));

    // the unique index refuses a second member with the same email, and keeps nothing of it
    assert_eq!(app.run(join, Join { user: UserId(1), email: "a@x".into() }).await.unwrap(), Ok(()));
    let dup = app.run(join, Join { user: UserId(2), email: "a@x".into() }).await;
    assert!(matches!(&dup, Err(Fault::Runtime(m)) if m.contains("UNIQUE")), "{dup:?}");
    assert_eq!(app.records::<Member>().unwrap().len(), 1);

    // a refusal the deed declares is typed: the email checked free first
    assert_eq!(app.run(join_checked, Join { user: UserId(3), email: "a@x".into() }).await.unwrap(), Err(EmailTaken));
    assert_eq!(app.run(join_checked, Join { user: UserId(3), email: "c@x".into() }).await.unwrap(), Ok(()));
    // insert_or_skip: nothing where the email is a member's already, and no fault
    assert_eq!(app.run(join_once, Join { user: UserId(4), email: "a@x".into() }).await.unwrap(), Ok(()));
    assert_eq!(app.records::<Member>().unwrap().len(), 2);
    assert_eq!(app.run(join_once, Join { user: UserId(4), email: "d@x".into() }).await.unwrap(), Ok(()));
    assert_eq!(app.records::<Member>().unwrap().len(), 3);
    // the coupon's #[check(used <= cap)] refuses a cap below its uses, typed
    assert_eq!(app.run(set_cap, SetCap { coupon: CouponId(1), cap: 0 }).await.unwrap(), Err(BelowUsed));
    assert_eq!(app.run(set_cap, SetCap { coupon: CouponId(1), cap: 3 }).await.unwrap(), Ok(()));

    // the foreign key refuses a note naming no room
    assert_eq!(app.run(add_note, AddNote { note: NoteId("n1".into()), room: RoomId(1), text: "ok".into() }).await.unwrap(), Ok(()));
    let dangling = app.run(add_note, AddNote { note: NoteId("n2".into()), room: RoomId(7), text: "no".into() }).await;
    assert!(matches!(&dangling, Err(Fault::Runtime(m)) if m.contains("FOREIGN KEY")), "{dangling:?}");
    assert_eq!(app.records::<Note>().unwrap().len(), 1);

    // reopened, the file holds what was committed
    drop(app);
    let again = Desk::sqlite(temp_db_keep("in-order")).unwrap();
    assert_eq!(again.records::<Booking>().unwrap().len(), 1);
}

fn temp_db_keep(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("mithaq-sqlite").join(format!("{name}-{}.db", std::process::id()))
}

#[test]
fn racing_threads_keep_every_invariant() {
    const THREADS: usize = 16;
    let app = Desk::sqlite(temp_db("racing")).unwrap();
    app.put(Coupon { id: CouponId(1), cap: 5, used: 0 }).unwrap();
    app.put(Room { id: RoomId(1), price: Cents(10), open: true }).unwrap();
    app.put(Wallet { user_id: UserId(1), balance: Cents(50) }).unwrap();
    app.put(Wallet { user_id: UserId(2), balance: Cents(0) }).unwrap();
    for u in 10..10 + THREADS as i64 {
        app.put(Wallet { user_id: UserId(u), balance: Cents(100) }).unwrap();
    }

    let (mut coupons, mut charges, mut bookings, mut members) = (0, 0, 0, 0);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..THREADS)
            .map(|i| {
                let app = &app;
                s.spawn(move || {
                    let c = app.run_sync(use_coupon, UseCoupon { coupon: CouponId(1) }).unwrap();
                    let w = app.run_sync(charge, Charge { user: UserId(1), amount: Cents(10) }).unwrap();
                    app.run_sync(top_up, TopUp { user: UserId(2), amount: Cents(1) }).unwrap().unwrap();
                    let m = app.run_sync(join_checked, Join { user: UserId(100 + i as i64), email: "same@x".into() }).unwrap();
                    assert!(matches!(m, Ok(()) | Err(EmailTaken)), "{m:?}");
                    let b = app
                        .run_sync(book_room, BookRoom { booking: BookingId(format!("b{i}")), room: RoomId(1), day: 7, user: UserId(10 + i as i64) })
                        .unwrap();
                    assert!(matches!(c, Ok(()) | Err(CouponSpent)) && matches!(w, Ok(()) | Err(Insufficient)) && matches!(b, Ok(()) | Err(Taken)));
                    (c.is_ok() as usize, w.is_ok() as usize, b.is_ok() as usize, m.is_ok() as usize)
                })
            })
            .collect();
        for h in hs {
            let (c, w, b, m) = h.join().unwrap();
            members += m;
            coupons += c;
            charges += w;
            bookings += b;
        }
    });

    let coupon = &app.records::<Coupon>().unwrap()[0];
    assert_eq!((coupons, int(coupon, "used")), (5, 5), "exactly the cap is used");
    let wallets = app.records::<Wallet>().unwrap();
    let bal = |u: i64| int(wallets.iter().find(|w| int(w, "user_id") == u).unwrap(), "balance");
    assert_eq!((charges, bal(1)), (5, 0), "50 charged 10 at a time: five charges, never below zero");
    assert_eq!(bal(2), THREADS as i64, "no top-up lost");
    assert!(wallets.iter().all(|w| int(w, "balance") >= 0));
    assert_eq!((bookings, app.records::<Booking>().unwrap().len()), (1, 1), "one booking of the room that day");
    assert_eq!((members, app.records::<Member>().unwrap().len()), (1, 1), "one member per email, the others refused EmailTaken");
    let paid: i64 = (10..10 + THREADS as i64).map(|u| 100 - bal(u)).sum();
    assert_eq!(paid, 10, "only the one booking was paid for");
}

#[tokio::test]
async fn an_in_memory_database() {
    let app = Desk::sqlite_in_memory().unwrap();
    app.put(Coupon { id: CouponId(1), cap: 1, used: 0 }).unwrap();
    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(1) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(use_coupon, UseCoupon { coupon: CouponId(1) }).await.unwrap(), Err(CouponSpent));
}

/// A request reads the rows it asks for, not the tables: with 5,000 bookings, members and notes
/// stored, a booking reads one room, the bookings of that room and day, one wallet.
#[tokio::test]
async fn a_request_reads_only_its_rows() {
    const N: i64 = 5_000;
    let app = Desk::sqlite(temp_db("targeted")).unwrap();
    app.put_all((1..=10).map(|r| Room { id: RoomId(r), price: Cents(10), open: true })).unwrap();
    app.put_all((1..=N).map(|u| Wallet { user_id: UserId(u), balance: Cents(1_000) })).unwrap();
    app.put_all((1..=N).map(|i| Booking { id: BookingId(format!("old{i}")), room_id: RoomId(1 + i % 10), day: 1_000 + i, user_id: UserId(i) })).unwrap();
    app.put_all((1..=N).map(|i| Member { id: UserId(i), email: format!("m{i}@x") })).unwrap();
    app.put_all((1..=N).map(|i| Note { id: NoteId(format!("n{i}")), room_id: RoomId(1 + i % 10), text: "-".into() })).unwrap();

    let t = std::time::Instant::now();
    let runs = 200;
    for i in 0..runs {
        let req = BookRoom { booking: BookingId(format!("new{i}")), room: RoomId(1 + i % 10), day: i, user: UserId(1 + i) };
        let (stats, out) = app.run_with_stats(book_room, req).await.unwrap();
        assert_eq!(out, Ok(()));
        // the room, the bookings of that room and day, the wallet, and the new booking's key (an
        // insert over a present key is refused): one statement each, one row at most; members,
        // notes and coupons untouched
        assert_eq!(stats.reads.len(), 4, "{:#?}", stats.reads);
        for r in &stats.reads {
            assert!(r.ends_with("-> 1 rows") || r.ends_with("-> 0 rows"), "{r}");
            assert!(!r.contains("\"members\"") && !r.contains("\"notes\"") && !r.contains("\"coupons\""), "{r}");
        }
    }
    let per = t.elapsed() / runs as u32;
    eprintln!("book_room over {N} rows per table: {per:?} a request");
    assert!(per < std::time::Duration::from_millis(50), "{per:?} a request");

    // the bookings of a room and a day are read through the index, not by a scan
    let c = rusqlite::Connection::open(temp_db_keep("targeted")).unwrap();
    let plan: String = c
        .query_row("EXPLAIN QUERY PLAN SELECT * FROM \"bookings\" WHERE (\"room_id\" IS ? AND \"day\" IS ?)", [1, 2], |r| r.get(3))
        .unwrap();
    assert!(plan.contains("USING INDEX") && plan.contains("bookings_room_id_day_idx"), "{plan}");
    assert_eq!(app.records::<Booking>().unwrap().len(), N as usize + runs as usize);
}
