//! Phase 3: the 0.2 handles and verbs (`world.get` / `lock` / `hold` / `insert` / `update` /
//! `delete`), `#[owner]` groups, and the Section 5 rewrites of `KIT-DX-REWRITE-PROPOSAL.md`, each
//! exported by the real planner and checked by the real `mithaq-check`.

use mithaq::prelude::*;
use mithaq_cli::assert_miq_parity_with_controls;
use mithaq_pg::prelude::*;

/// Every item of a batch the checker accepts; else the refusals, printed.
fn checker_accepts(what: &str, batch: &str) -> usize {
    let checker = mithaq_cli::checker_path().expect("mithaq-check (lean/.lake/build/bin)");
    let verdicts = mithaq_cli::check_batch(&checker, batch).expect("mithaq-check runs");
    let bad: Vec<_> = verdicts.iter().filter(|v| v.get("ok").and_then(|b| b.as_bool()) != Some(true)).collect();
    let refusals: Vec<String> = bad.iter().flat_map(|v| v.get("refusals").and_then(|r| r.as_array()).cloned().unwrap_or_default()).map(|r| r.to_string()).collect();
    if let Ok(dir) = std::env::var("MIQ_DUMP") {
        let _ = std::fs::write(format!("{dir}/{}.miq", what.replace(' ', "_")), batch);
    }
    assert!(bad.is_empty(), "{what}: mithaq-check refused {} of {}:\n{}", bad.len(), verdicts.len(), refusals.join("\n"));
    verdicts.len()
}

/// Exports a catalog and checks `whole`: the deeds that pass in it (every one, where it passes) and
/// the designs accepted.
fn export_and_check(what: &str, cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> (usize, usize, mithaq_cli::Exported) {
    let ex = cat.with_registry(|| mithaq_cli::export(cat, dep)).unwrap_or_else(|e| panic!("{what}: export: {e:#?}"));
    let whole = checker_accepts(&format!("{what} whole"), &ex.whole);
    (ex.deeds.len(), whole, ex)
}

// ===========================================================================
// 5.1 + 5.6: Venue Desk on the verbs, with typestate helpers
// ===========================================================================

mod venue {
    use super::*;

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

    #[derive(Request)]
    pub struct OpenWallet {
        pub user: UserId,
    }

    #[deed]
    pub fn open_wallet(world: &World<Venue>, req: OpenWallet) -> Result<(), Refuse> {
        world.require(User::key(req.user), Refuse::NoUser)?;
        world.ensure(world.get(Wallet::key(req.user)).is_none(), Refuse::WalletExists)?;
        world.insert(Wallet::new().user_id(req.user).balance(Cents(0)));
        Ok(())
    }

    #[derive(Request)]
    pub struct TopUpWallet {
        pub user: UserId,
        pub amount: Cents,
    }

    #[deed]
    pub fn top_up_wallet(world: &World<Venue>, req: TopUpWallet) -> Result<Cents, Refuse> {
        let wallet = world.get(Wallet::key(req.user)).ok_or(Refuse::NoWallet)?;
        world.update(wallet, |w| w.balance += req.amount);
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

    /// 5.6: a wallet checked to hold at least `amount`. Only `funded` makes one.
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
        /// Takes the amount. Consumes the proof, so it cannot be charged twice.
        #[deed_fn]
        pub fn charge(self, world: &World<Venue>) {
            world.update(self.wallet, |w| w.balance -= self.amount);
        }
    }

    #[deed]
    pub fn book_room(world: &World<Venue>, req: BookRoom) -> Result<Booked, Refuse> {
        use Refuse::*;
        let room = world.require(Room::key(req.room), NoRoom)?;
        world.ensure(room.open, RoomClosed)?;
        let same_day = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
        world.ensure(same_day.is_empty(), Taken)?;

        let coupon = match req.coupon {
            Some(id) => {
                let c = world.require(Coupon::key(id), NoCoupon)?;
                world.ensure(c.used < c.cap, CouponSpent)?;
                Some(c)
            }
            None => None,
        };
        let paid = match coupon {
            Some(c) => (room.price - c.amount_off).max(Cents(0)),
            None => room.price,
        };

        let wallet = funded(world, req.user, paid)?;
        if let Some(c) = coupon {
            world.update(c, |c| c.used += 1);
        }
        wallet.charge(world);
        world.insert(Booking::new().id(req.booking).room_id(req.room).day(req.day).user_id(req.user).paid(paid).coupon_id(req.coupon));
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
        let b = world.get(Booking::key(req.booking)).ok_or(Refuse::NoBooking)?;
        world.delete(b);
        world.update(Wallet::key(b.user_id), |w| w.balance += b.paid);
        if let Some(id) = b.coupon_id {
            world.update(Coupon::key(id), |c| c.used -= 1);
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
        let c = world.get(Coupon::key(req.coupon)).ok_or(Refuse::NoCoupon)?;
        world.update(c, |c| c.cap.set(req.cap));
        Ok(())
    }

    #[derive(Request)]
    pub struct SetRoomOpen {
        pub room: RoomId,
        pub open: bool,
    }

    #[deed]
    pub fn set_room_open(world: &World<Venue>, req: SetRoomOpen) -> Result<(), Refuse> {
        let room = world.get(Room::key(req.room)).ok_or(Refuse::NoRoom)?;
        world.update(room, |r| r.open.set(req.open));
        Ok(())
    }

    #[derive(Request)]
    pub struct RoomSchedule {
        pub room: RoomId,
        pub day: i64,
    }

    #[deed]
    pub fn room_schedule(world: &World<Venue>, req: RoomSchedule) -> Result<Option<UserId>, Refuse> {
        world.get(Room::key(req.room)).ok_or(Refuse::NoRoom)?;
        let held = world.get(Booking::filter(|b| b.room_id == req.room && b.day == req.day));
        Ok(IntoVal::into_val(held.one().map(|b| b.user_id)))
    }

    app! {
        pub Venue {
            kinds: [User, Wallet, Room, Coupon, Booking],
            deeds: [open_wallet, top_up_wallet, book_room, cancel_booking, set_coupon_cap, set_room_open, room_schedule],
        }
    }
}

#[test]
fn s5_1_venue_desk_on_the_verbs_exports_byte_identical_miq() {
    let dep = venue::Venue::deployment();
    let report = assert_miq_parity_with_controls(&venue_desk::catalog(), &venue::Venue::catalog(), &dep);
    assert!(report.whole_equal, "whole.miq diverged from 0.1");
    let (deeds, whole, _) = export_and_check("5.1 venue", &venue::Venue::catalog(), &dep);
    eprintln!("5.1 venue desk: mithaq-check deeds {deeds}/7 ok, whole {whole}/1 ok");
}

#[tokio::test]
async fn s5_1_venue_desk_on_the_verbs_runs() -> Result<(), Fault> {
    use venue::*;
    let app = Venue::in_memory().with(
        Seed::new()
            .put(User { id: UserId(1), name: "tariq".into() })
            .put(User { id: UserId(2), name: "layla".into() })
            .put(Wallet { user_id: UserId(1), balance: Cents(100) })
            .put(Room { id: RoomId(10), name: "hall".into(), price: Cents(40), open: true })
            .put(Coupon { id: CouponId(7), cap: 1, used: 0, amount_off: Cents(15) }),
    );
    assert_eq!(app.run(open_wallet, OpenWallet { user: UserId(2) }).await?, Ok(()));
    assert_eq!(app.run(top_up_wallet, TopUpWallet { user: UserId(2), amount: Cents(5) }).await?, Ok(Cents(5)));
    let book = |b: &str, coupon| BookRoom { booking: BookingId(b.into()), room: RoomId(10), day: 1, user: UserId(1), coupon };
    assert_eq!(app.run(book_room, book("b1", Some(CouponId(7)))).await?, Ok(Booked { paid: Cents(25) }));
    assert_eq!(app.run(book_room, book("b2", None)).await?, Err(Refuse::Taken));
    assert_eq!(app.run(book_room, BookRoom { day: 2, ..book("b2", Some(CouponId(7))) }).await?, Err(Refuse::CouponSpent));
    assert_eq!(app.run(book_room, BookRoom { day: 2, user: UserId(2), ..book("b2", None) }).await?, Err(Refuse::Insufficient));
    assert_eq!(app.run(cancel_booking, CancelBooking { booking: BookingId("b1".into()) }).await?, Ok(Refunded { amount: Cents(25) }));
    assert_eq!(app.run(cancel_booking, CancelBooking { booking: BookingId("b1".into()) }).await?, Err(Refuse::NoBooking));
    // the coupon's use came back with the refund: it is spendable again
    assert_eq!(app.run(book_room, BookRoom { day: 3, ..book("b3", Some(CouponId(7))) }).await?, Ok(Booked { paid: Cents(25) }));
    assert_eq!(app.run(set_room_open, SetRoomOpen { room: RoomId(10), open: false }).await?, Ok(()));
    assert_eq!(app.run(book_room, BookRoom { day: 4, ..book("b4", None) }).await?, Err(Refuse::RoomClosed));
    assert_eq!(app.run(room_schedule, RoomSchedule { room: RoomId(10), day: 3 }).await?, Ok(Some(UserId(1))));
    Ok(())
}


// ===========================================================================
// 5.2: records owned by a held owner (`#[owner]`)
// ===========================================================================

mod desk {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HolderId(pub i64);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoteId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Taken,
        Gone,
    }

    #[kind(in = Desk, stored_as = "holders")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Holder {
        #[key]
        pub id: HolderId,
        pub name: String,
    }

    #[kind(in = Desk, stored_as = "notes", ids = fresh)]
    #[unique(holder, title)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        #[owner]
        #[reference(to = Holder, enforced)]
        pub holder: HolderId,
        pub title: String,
    }

    #[derive(Request)]
    pub struct CreateNote {
        pub holder: HolderId,
        pub note: NoteId,
        pub title: String,
    }

    #[deed]
    pub fn create_note(world: &World<Desk>, req: CreateNote) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        world.ensure(notes.filter(|n| n.title == req.title).is_empty(), Refuse::Taken)?;
        notes.insert(Note::new().id(req.note).title(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct RenameNote {
        pub holder: HolderId,
        pub note: NoteId,
        pub title: String,
    }

    #[deed]
    pub fn rename_note(world: &World<Desk>, req: RenameNote) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        let note = notes.get(req.note).ok_or(Refuse::Gone)?;
        world.ensure(notes.filter(|n| n.title == req.title && n.id != req.note).is_empty(), Refuse::Taken)?;
        world.update(note, |n| n.title.set(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteNote {
        pub holder: HolderId,
        pub note: NoteId,
    }

    #[deed]
    pub fn delete_note(world: &World<Desk>, req: DeleteNote) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        world.delete(notes.get(req.note).ok_or(Refuse::Gone)?);
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Holder, Note],
            deeds: [create_note, rename_note, delete_note],
        }
    }
}

#[test]
fn s5_2_owned_notes_pass_the_checker() {
    let (deeds, whole, ex) = export_and_check("5.2 notes", &desk::Desk::catalog(), &desk::Desk::deployment());
    eprintln!("5.2 notes: mithaq-check deeds {deeds} ok, whole {whole} ok");
    assert_eq!((deeds, whole), (3, 1));
    assert!(ex.whole.contains("region"), "an owner region is declared:\n{}", ex.whole);
}

#[tokio::test]
async fn s5_2_owned_notes_run() -> Result<(), Fault> {
    use desk::*;
    let app = Desk::in_memory().with(Seed::new().put(Holder { id: HolderId(1), name: "ada".into() }).put(Holder { id: HolderId(2), name: "bo".into() }));
    let create = |n: &str, h, t: &str| CreateNote { holder: HolderId(h), note: NoteId(n.into()), title: t.into() };
    assert_eq!(app.run(create_note, create("n1", 1, "a")).await?, Ok(()));
    assert_eq!(app.run(create_note, create("n2", 1, "a")).await?, Err(Refuse::Taken));
    assert_eq!(app.run(create_note, create("n2", 2, "a")).await?, Ok(()));
    assert_eq!(app.run(rename_note, RenameNote { holder: HolderId(2), note: NoteId("n1".into()), title: "b".into() }).await?, Err(Refuse::Gone));
    assert_eq!(app.run(rename_note, RenameNote { holder: HolderId(1), note: NoteId("n1".into()), title: "b".into() }).await?, Ok(()));
    assert_eq!(app.run(delete_note, DeleteNote { holder: HolderId(2), note: NoteId("n1".into()) }).await?, Err(Refuse::Gone));
    assert_eq!(app.run(delete_note, DeleteNote { holder: HolderId(1), note: NoteId("n1".into()) }).await?, Ok(()));
    assert_eq!(app.run(create_note, create("n3", 1, "a")).await?, Ok(()));
    Ok(())
}

// ===========================================================================
// 5.3: lookup by a secondary key, then write (B1: plain and nullable unique)
// ===========================================================================

macro_rules! accounts {
    ($m:ident, $handle_ty:ty, $nullable:tt) => {
        mod $m {
            use super::*;

            #[store(keeper = postgres)]
            pub struct Accounts;

            #[derive(Stored, Clone, Debug, PartialEq, Eq)]
            #[stored(fresh)]
            pub struct AccountId(pub String);
            #[derive(Stored, Clone, Debug, PartialEq, Eq)]
            pub struct Handle(pub String);

            #[derive(Debug, PartialEq, Eq, Rejection)]
            pub enum Refuse {
                NoAccount,
                Taken,
                Short,
            }

            #[kind(in = Accounts, stored_as = "accounts", ids = fresh)]
            #[derive(Debug, Clone, PartialEq, Eq)]
            pub struct Account {
                #[key]
                pub id: AccountId,
                #[unique]
                pub handle: $handle_ty,
                pub days: i64,
            }

            #[derive(Request)]
            pub struct GrantDays {
                pub handle: Handle,
                pub days: i64,
            }

            #[deed]
            pub fn grant_days(world: &World<Accounts>, req: GrantDays) -> Result<(), Refuse> {
                let acct = world.require(Account::by_handle(req.handle), Refuse::NoAccount)?;
                world.update(acct, |a| a.days += req.days);
                Ok(())
            }

            #[derive(Request)]
            pub struct ChangeHandle {
                pub from: Handle,
                pub to: Handle,
            }

            #[deed]
            pub fn change_handle(world: &World<Accounts>, req: ChangeHandle) -> Result<(), Refuse> {
                let acct = world.require(Account::by_handle(req.from), Refuse::NoAccount)?;
                world.ensure(world.get(Account::by_handle(req.to)).is_none(), Refuse::Taken)?;
                world.update(acct, |a| a.handle.set(req.to));
                Ok(())
            }

            #[derive(Request)]
            pub struct SpendDays {
                pub account: AccountId,
                pub days: i64,
            }

            #[deed]
            pub fn spend_days(world: &World<Accounts>, req: SpendDays) -> Result<(), Refuse> {
                let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
                world.ensure(acct.days >= req.days, Refuse::Short)?;
                world.update(acct, |a| a.days -= req.days);
                Ok(())
            }

            #[derive(Request)]
            pub struct CreateAccount {
                pub account: AccountId,
                pub handle: Handle,
            }

            #[deed]
            pub fn create_account(world: &World<Accounts>, req: CreateAccount) -> Result<(), Refuse> {
                world.ensure(world.get(Account::by_handle(req.handle)).is_none(), Refuse::Taken)?;
                world.insert(Account::new().id(req.account).handle(req.handle).days(0));
                Ok(())
            }

            accounts!(@clear $nullable);
        }
    };
    (@clear plain) => {
        app! {
            pub Accounts {
                kinds: [Account],
                deeds: [grant_days, change_handle, spend_days, create_account],
            }
        }
    };
    (@clear nullable) => {
        #[derive(Request)]
        pub struct ClearHandle {
            pub account: AccountId,
        }

        #[deed]
        pub fn clear_handle(world: &World<Accounts>, req: ClearHandle) -> Result<(), Refuse> {
            let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
            world.update(acct, |a| a.handle.set(None::<Handle>));
            Ok(())
        }

        app! {
            pub Accounts {
                kinds: [Account],
                deeds: [grant_days, change_handle, spend_days, create_account, clear_handle],
            }
        }
    };
}

accounts!(plain_unique, Handle, plain);
accounts!(nullable_unique, Option<Handle>, nullable);

#[test]
fn s5_3_b1_plain_unique_lookup_then_write_passes() {
    let (deeds, whole, _) = export_and_check("5.3 B1 plain", &plain_unique::Accounts::catalog(), &plain_unique::Accounts::deployment());
    eprintln!("5.3 B1 plain: mithaq-check deeds {deeds} ok, whole {whole} ok");
}

#[test]
fn s5_3_b1_nullable_unique_lookup_then_write_passes() {
    let (deeds, whole, _) = export_and_check("5.3 B1 nullable", &nullable_unique::Accounts::catalog(), &nullable_unique::Accounts::deployment());
    eprintln!("5.3 B1 nullable: mithaq-check deeds {deeds} ok, whole {whole} ok");
}
