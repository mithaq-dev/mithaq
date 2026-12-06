//! The catalogue of `docs/DESIGNING-FOR-MITHAQ.md`: each redesign as a pair of modules, the deed as
//! ported one to one (`ported`) and the same deed redesigned (`redesigned`), with the other deeds
//! that make its protection matter.
//!
//! For each pair, the tests assert:
//! - the protection the exported design gives the deed, before and after (`miq show` prints its
//!   locks, `miq inspect` its `protections:` line, which these tests read);
//! - where `mithaq-check` is built, that both designs pass;
//! - for a change that keeps the behaviour, a **twin test**: both deeds run on the same generated
//!   states and requests, one at a time, in memory, and every answer and the final state must be
//!   equal. `top_up_twin` is the example the guide quotes.
//!
//! The exports are written to `$CARGO_TARGET_TMPDIR/designing-<name>` (`target/tmp/`), so
//! `miq show target/tmp/designing-e1-ported top_up` prints what the guide quotes.

use std::collections::BTreeMap;

use mithaq::inspect::Catalog;
use mithaq_runtime::{InMemoryStore as _, Memory, Seed};

/// 1. Read-then-set becomes a delta.
pub mod e1 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct UserId(pub String);

        #[kind(in = Shop, stored_as = "wallets", ids = natural)]
        pub struct Wallet {
            #[key]
            pub user: UserId,
            pub balance: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoWallet,
        }

        #[derive(Request)]
        pub struct TopUp {
            pub user: UserId,
            pub amount: i64,
        }

        // as ported: the handler read the balance, added, and wrote the sum back
        #[deed]
        pub fn top_up(world: &World<Shop>, req: TopUp) -> Result<(), Refuse> {
            let w = world.require(Wallet::key(req.user), Refuse::NoWallet)?;
            world.update(w, |x| x.balance.set(w.balance + req.amount));
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [Wallet],
                deeds: [top_up],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct UserId(pub String);

        #[kind(in = Shop, stored_as = "wallets", ids = natural)]
        pub struct Wallet {
            #[key]
            pub user: UserId,
            pub balance: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoWallet,
        }

        #[derive(Request)]
        pub struct TopUp {
            pub user: UserId,
            pub amount: i64,
        }

        #[derive(Answer, Debug, PartialEq, Eq)]
        pub struct Balance {
            pub balance: i64,
        }

        // redesigned: the sum is a delta, applied at the commit
        #[deed]
        pub fn top_up(world: &World<Shop>, req: TopUp) -> Result<(), Refuse> {
            world.require(Wallet::key(req.user), Refuse::NoWallet)?;
            world.update(Wallet::key(req.user), |w| w.balance += req.amount);
            Ok(())
        }

        // the trap: answering the new balance reads it back, and the read is protected again
        #[deed]
        pub fn top_up_answering(world: &World<Shop>, req: TopUp) -> Result<Balance, Refuse> {
            let w = world.require(Wallet::key(req.user), Refuse::NoWallet)?;
            world.update(Wallet::key(req.user), |x| x.balance += req.amount);
            Ok(rec!(Balance { balance: w.balance + req.amount }))
        }

        app! {
            pub Shop {
                kinds: [Wallet],
                deeds: [top_up, top_up_answering],
            }
        }
    }
}

/// 2. A bound read before every write becomes a `#[check]` the store keeps.
pub mod e2 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Desk;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponId(pub String);

        #[kind(in = Desk, stored_as = "coupons", ids = natural)]
        pub struct Coupon {
            #[key]
            pub id: CouponId,
            pub used: i64,
            pub cap: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoCoupon,
            Spent,
            BelowUsed,
        }

        #[derive(Request)]
        pub struct UseCoupon {
            pub coupon: CouponId,
        }

        #[derive(Request)]
        pub struct SetCap {
            pub coupon: CouponId,
            pub cap: i64,
        }

        #[deed]
        pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
            let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            world.ensure(c.used < c.cap, Refuse::Spent)?;
            world.update(c, |c| c.used += 1);
            Ok(())
        }

        // as ported: the bound `used <= cap` is read and tested before the write
        #[deed]
        pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
            let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            world.ensure(c.used <= req.cap, Refuse::BelowUsed)?;
            world.update(c, |c| c.cap.set(req.cap));
            Ok(())
        }

        app! {
            pub Desk {
                kinds: [Coupon],
                deeds: [use_coupon, set_cap],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Desk;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponId(pub String);

        // the bound, declared once: the store refuses any commit that breaks it, with `BelowUsed`
        #[kind(in = Desk, stored_as = "coupons", ids = natural)]
        #[check(used <= cap, refuses = Refuse::BelowUsed)]
        pub struct Coupon {
            #[key]
            pub id: CouponId,
            pub used: i64,
            pub cap: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoCoupon,
            Spent,
            BelowUsed,
        }

        #[derive(Request)]
        pub struct UseCoupon {
            pub coupon: CouponId,
        }

        #[derive(Request)]
        pub struct SetCap {
            pub coupon: CouponId,
            pub cap: i64,
        }

        #[deed]
        pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
            let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            world.ensure(c.used < c.cap, Refuse::Spent)?;
            world.update(c, |c| c.used += 1);
            Ok(())
        }

        // redesigned: no read of `used`; the store's check answers `BelowUsed`
        #[deed]
        pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
            world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            world.update(Coupon::key(req.coupon), |c| c.cap.set(req.cap));
            Ok(())
        }

        app! {
            pub Desk {
                kinds: [Coupon],
                deeds: [use_coupon, set_cap],
            }
        }
    }
}

/// 3. "Check none exists, then insert" becomes `#[unique]` and `insert_or_skip`.
pub mod e3 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Social;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct FollowId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct UserId(pub String);

        #[kind(in = Social, stored_as = "follows", ids = natural)]
        pub struct Follow {
            #[key]
            pub id: FollowId,
            pub follower: UserId,
            pub followee: UserId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {}

        #[derive(Request)]
        pub struct FollowUser {
            pub id: FollowId,
            pub follower: UserId,
            pub followee: UserId,
        }

        // as ported: look for the pair, insert it where there is none; following twice is fine
        #[deed]
        pub fn follow(world: &World<Social>, req: FollowUser) -> Result<(), Refuse> {
            let same = world.get(Follow::filter(|f| f.follower == req.follower && f.followee == req.followee));
            if same.is_empty() {
                world.insert(Follow::new().id(req.id).follower(req.follower).followee(req.followee));
            }
            Ok(())
        }

        app! {
            pub Social {
                kinds: [Follow],
                deeds: [follow],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Social;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct FollowId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct UserId(pub String);

        // "at most one follow per pair" is now a unique index the store keeps
        #[kind(in = Social, stored_as = "follows", ids = natural)]
        #[unique(follower, followee)]
        pub struct Follow {
            #[key]
            pub id: FollowId,
            pub follower: UserId,
            pub followee: UserId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {}

        #[derive(Request)]
        pub struct FollowUser {
            pub id: FollowId,
            pub follower: UserId,
            pub followee: UserId,
        }

        // redesigned: the store's unique index decides; nothing where the pair is taken
        #[deed]
        pub fn follow(world: &World<Social>, req: FollowUser) -> Result<(), Refuse> {
            world.insert_or_skip(Follow::new().id(req.id).follower(req.follower).followee(req.followee));
            Ok(())
        }

        app! {
            pub Social {
                kinds: [Follow],
                deeds: [follow],
            }
        }
    }
}

/// 4. Edited reference data becomes insert-only versions.
pub mod e4 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct ProductId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct OrderId(pub String);

        #[kind(in = Shop, stored_as = "prices", ids = natural)]
        pub struct Price {
            #[key]
            pub product: ProductId,
            pub amount: i64,
        }

        #[kind(in = Shop, stored_as = "order_lines", ids = natural)]
        pub struct OrderLine {
            #[key]
            pub order: OrderId,
            #[key]
            pub product: ProductId,
            pub amount: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoPrice,
        }

        #[derive(Item)]
        pub struct Pick {
            pub product: ProductId,
        }

        #[derive(Request)]
        pub struct PlaceOrder {
            pub id: OrderId,
            pub lines: Vec<Pick>,
        }

        #[derive(Request)]
        pub struct SetPrice {
            pub product: ProductId,
            pub amount: i64,
        }

        #[deed]
        pub fn place_order(world: &World<Shop>, req: PlaceOrder) -> Result<(), Refuse> {
            for line in req.lines {
                let p = world.require(Price::key(line.product), Refuse::NoPrice)?;
                world.insert(OrderLine::new().order(req.id).product(line.product).amount(p.amount));
            }
            Ok(())
        }

        // as ported: a new price overwrites the old one
        #[deed]
        pub fn set_price(world: &World<Shop>, req: SetPrice) -> Result<(), Refuse> {
            world.require(Price::key(req.product), Refuse::NoPrice)?;
            world.update(Price::key(req.product), |p| p.amount.set(req.amount));
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [Price, OrderLine],
                deeds: [place_order, set_price],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct ProductId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct OrderId(pub String);

        // one record per price ever set; none is updated or deleted
        #[kind(in = Shop, stored_as = "price_versions", ids = natural)]
        pub struct PriceVersion {
            #[key]
            pub product: ProductId,
            #[key]
            pub version: i64,
            pub amount: i64,
        }

        #[kind(in = Shop, stored_as = "order_lines", ids = natural)]
        pub struct OrderLine {
            #[key]
            pub order: OrderId,
            #[key]
            pub product: ProductId,
            pub amount: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoPrice,
        }

        // each line names the version of the price the client was shown
        #[derive(Item)]
        pub struct Pick {
            pub product: ProductId,
            pub version: i64,
        }

        #[derive(Request)]
        pub struct PlaceOrder {
            pub id: OrderId,
            pub lines: Vec<Pick>,
        }

        #[derive(Request)]
        pub struct AddPrice {
            pub product: ProductId,
            pub version: i64,
            pub amount: i64,
        }

        #[deed]
        pub fn place_order(world: &World<Shop>, req: PlaceOrder) -> Result<(), Refuse> {
            for line in req.lines {
                let p = world.require(PriceVersion::key(line.product, line.version), Refuse::NoPrice)?;
                world.insert(OrderLine::new().order(req.id).product(line.product).amount(p.amount));
            }
            Ok(())
        }

        // a new price is a new version
        #[deed]
        pub fn add_price(world: &World<Shop>, req: AddPrice) -> Result<(), Refuse> {
            world.insert(PriceVersion::new().product(req.product).version(req.version).amount(req.amount));
            Ok(())
        }

        #[derive(Request)]
        pub struct PlaceOne {
            pub id: OrderId,
            pub product: ProductId,
            pub version: i64,
        }

        // the trap: the same lookup outside a request list is refused today (M0402)
        #[deed]
        pub fn place_one(world: &World<Shop>, req: PlaceOne) -> Result<(), Refuse> {
            let p = world.require(PriceVersion::key(req.product, req.version), Refuse::NoPrice)?;
            world.insert(OrderLine::new().order(req.id).product(req.product).amount(p.amount));
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [PriceVersion, OrderLine],
                deeds: [place_order, add_price, place_one],
            }
        }
    }
}

/// 5. A record split into its unchanging part and its changing part.
pub mod e5 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct ProductId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct LabelId(pub String);

        // as ported: one table; the title never changes, the stock changes on every sale
        #[kind(in = Shop, stored_as = "products", ids = natural)]
        pub struct Product {
            #[key]
            pub id: ProductId,
            pub title: String,
            pub stock: i64,
        }

        #[kind(in = Shop, stored_as = "labels", ids = natural)]
        pub struct Label {
            #[key]
            pub id: LabelId,
            pub title: String,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoProduct,
            OutOfStock,
        }

        #[derive(Request)]
        pub struct PrintLabel {
            pub id: LabelId,
            pub product: ProductId,
        }

        #[derive(Request)]
        pub struct Sell {
            pub product: ProductId,
        }

        // as ported: the original read the product `FOR SHARE`
        #[deed]
        pub fn print_label(world: &World<Shop>, req: PrintLabel) -> Result<(), Refuse> {
            let p = world.lock_shared(Product::key(req.product)).ok_or(Refuse::NoProduct)?;
            world.insert(Label::new().id(req.id).title(p.title));
            Ok(())
        }

        #[deed]
        pub fn sell(world: &World<Shop>, req: Sell) -> Result<(), Refuse> {
            let p = world.require(Product::key(req.product), Refuse::NoProduct)?;
            world.ensure(p.stock > 0, Refuse::OutOfStock)?;
            world.update(p, |p| p.stock -= 1);
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [Product, Label],
                deeds: [print_label, sell],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct ProductId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct LabelId(pub String);

        // the unchanging part: inserted once, never updated or deleted
        #[kind(in = Shop, stored_as = "products", ids = natural)]
        pub struct Product {
            #[key]
            pub id: ProductId,
            pub title: String,
        }

        // the changing part, under the same key
        #[kind(in = Shop, stored_as = "stocks", ids = natural)]
        pub struct Stock {
            #[key]
            pub product: ProductId,
            pub count: i64,
        }

        #[kind(in = Shop, stored_as = "labels", ids = natural)]
        pub struct Label {
            #[key]
            pub id: LabelId,
            pub title: String,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoProduct,
            OutOfStock,
        }

        #[derive(Request)]
        pub struct PrintLabel {
            pub id: LabelId,
            pub product: ProductId,
        }

        #[derive(Request)]
        pub struct Sell {
            pub product: ProductId,
        }

        #[deed]
        pub fn print_label(world: &World<Shop>, req: PrintLabel) -> Result<(), Refuse> {
            let p = world.require(Product::key(req.product), Refuse::NoProduct)?;
            world.insert(Label::new().id(req.id).title(p.title));
            Ok(())
        }

        #[deed]
        pub fn sell(world: &World<Shop>, req: Sell) -> Result<(), Refuse> {
            let s = world.require(Stock::key(req.product), Refuse::NoProduct)?;
            world.ensure(s.count > 0, Refuse::OutOfStock)?;
            world.update(s, |s| s.count -= 1);
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [Product, Stock, Label],
                deeds: [print_label, sell],
            }
        }
    }
}

/// 6. Deleting what others look up becomes marking it gone.
pub mod e6 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Venue;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct RoomId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct BookingId(pub String);

        #[kind(in = Venue, stored_as = "rooms", ids = natural)]
        pub struct Room {
            #[key]
            pub id: RoomId,
            pub price: i64,
        }

        #[kind(in = Venue, stored_as = "bookings", ids = natural)]
        pub struct Booking {
            #[key]
            pub id: BookingId,
            pub room: RoomId,
            pub price: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoRoom,
        }

        #[derive(Request)]
        pub struct Book {
            pub id: BookingId,
            pub room: RoomId,
        }

        #[derive(Request)]
        pub struct CloseRoom {
            pub room: RoomId,
        }

        #[deed]
        pub fn book(world: &World<Venue>, req: Book) -> Result<(), Refuse> {
            let r = world.require(Room::key(req.room), Refuse::NoRoom)?;
            world.insert(Booking::new().id(req.id).room(req.room).price(r.price));
            Ok(())
        }

        // as ported: a closed room is deleted
        #[deed]
        pub fn close_room(world: &World<Venue>, req: CloseRoom) -> Result<(), Refuse> {
            world.require(Room::key(req.room), Refuse::NoRoom)?;
            world.delete(Room::key(req.room));
            Ok(())
        }

        app! {
            pub Venue {
                kinds: [Room, Booking],
                deeds: [book, close_room],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Venue;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct RoomId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct BookingId(pub String);

        #[kind(in = Venue, stored_as = "rooms", ids = natural)]
        pub struct Room {
            #[key]
            pub id: RoomId,
            pub price: i64,
            // the mark: a closed room stays, so what was found by its key is still found
            pub closed: bool,
        }

        #[kind(in = Venue, stored_as = "bookings", ids = natural)]
        pub struct Booking {
            #[key]
            pub id: BookingId,
            pub room: RoomId,
            pub price: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoRoom,
        }

        #[derive(Request)]
        pub struct Book {
            pub id: BookingId,
            pub room: RoomId,
        }

        #[derive(Request)]
        pub struct CloseRoom {
            pub room: RoomId,
        }

        // every reader checks the mark, and answers as if the room were gone
        #[deed]
        pub fn book(world: &World<Venue>, req: Book) -> Result<(), Refuse> {
            let r = world.require(Room::key(req.room), Refuse::NoRoom)?;
            world.ensure(!r.closed, Refuse::NoRoom)?;
            world.insert(Booking::new().id(req.id).room(req.room).price(r.price));
            Ok(())
        }

        // redesigned: a closed room is marked
        #[deed]
        pub fn close_room(world: &World<Venue>, req: CloseRoom) -> Result<(), Refuse> {
            let r = world.require(Room::key(req.room), Refuse::NoRoom)?;
            world.ensure(!r.closed, Refuse::NoRoom)?;
            world.update(r, |r| r.closed.set(true));
            Ok(())
        }

        app! {
            pub Venue {
                kinds: [Room, Booking],
                deeds: [book, close_room],
            }
        }
    }
}

/// 7. One hot counter becomes a pool of parts (`hooks::Pool`).
pub mod e7 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Desk;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponUseId(pub String);

        #[kind(in = Desk, stored_as = "coupons", ids = natural)]
        pub struct Coupon {
            #[key]
            pub id: CouponId,
            pub used: i64,
            pub cap: i64,
        }

        #[kind(in = Desk, stored_as = "coupon_uses", ids = natural)]
        pub struct CouponUse {
            #[key]
            pub id: CouponUseId,
            pub coupon_id: CouponId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            Gone,
            Exhausted,
        }

        #[derive(Request)]
        pub struct UseCoupon {
            pub id: CouponUseId,
            pub coupon: CouponId,
        }

        // as ported: one counter per coupon, held by every use of that coupon
        #[deed]
        pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
            let c = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
            world.ensure(c.used < c.cap, Refuse::Exhausted)?;
            world.update(c, |c| c.used += 1);
            world.insert(CouponUse::new().id(req.id).coupon_id(req.coupon));
            Ok(())
        }

        app! {
            pub Desk {
                kinds: [Coupon, CouponUse],
                deeds: [use_coupon],
            }
        }
    }

    pub mod redesigned {
        use mithaq::hooks::Pool;
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Desk;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponUseId(pub String);

        #[kind(in = Desk, stored_as = "coupons", ids = natural)]
        pub struct Coupon {
            #[key]
            pub id: CouponId,
        }

        // the cap split over parts, each with its own bound
        #[kind(in = Desk, stored_as = "parts", ids = natural)]
        #[check(used <= share, refuses = Refuse::BelowUsed)]
        pub struct Part {
            #[key]
            #[group]
            pub coupon_id: CouponId,
            #[key]
            pub part: i64,
            pub used: i64,
            pub share: i64,
        }

        #[kind(in = Desk, stored_as = "coupon_uses", ids = natural)]
        pub struct CouponUse {
            #[key]
            pub id: CouponUseId,
            #[group]
            pub coupon_id: CouponId,
            pub part: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            Gone,
            Exhausted,
            BelowUsed,
        }

        #[derive(Request)]
        pub struct UseCoupon {
            pub id: CouponUseId,
            pub coupon: CouponId,
        }

        // redesigned: one use from any part with room; none: `Exhausted`, as before
        #[deed]
        pub fn use_coupon(world: &World<Desk>, req: UseCoupon) -> Result<(), Refuse> {
            let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
            let pool = Pool::parts(Part::used, Part::share).among(Part::coupon_id, coupon.id);
            world.write(pool.take(Part::part, Refuse::Exhausted, |part| CouponUse::new().id(req.id).coupon_id(req.coupon).part(part)));
            Ok(())
        }

        app! {
            pub Desk {
                kinds: [Coupon, Part, CouponUse],
                deeds: [use_coupon],
            }
        }
    }
}

/// 8. A whole-kind lock becomes a group lock.
pub mod e8 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Notes;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct NoteId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct HolderId(pub String);

        #[kind(in = Notes, stored_as = "notes", ids = natural)]
        pub struct Note {
            #[key]
            pub id: NoteId,
            #[group]
            pub holder: HolderId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            TooMany,
        }

        #[derive(Request)]
        pub struct AddNote {
            pub id: NoteId,
            pub holder: HolderId,
        }

        // as ported: the original locked the whole table before counting one holder's notes
        #[deed]
        pub fn add_note(world: &World<Notes>, req: AddNote) -> Result<(), Refuse> {
            let all = world.lock(Note::all());
            let mine = all.filter(|n| n.holder == req.holder).len();
            world.ensure(mine < 3, Refuse::TooMany)?;
            world.insert(Note::new().id(req.id).holder(req.holder));
            Ok(())
        }

        app! {
            pub Notes {
                kinds: [Note],
                deeds: [add_note],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Notes;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct NoteId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct HolderId(pub String);

        #[kind(in = Notes, stored_as = "notes", ids = natural)]
        pub struct Note {
            #[key]
            pub id: NoteId,
            #[group]
            pub holder: HolderId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            TooMany,
        }

        #[derive(Request)]
        pub struct AddNote {
            pub id: NoteId,
            pub holder: HolderId,
        }

        // redesigned: a selection pinned to the holder; its group is what is held
        #[deed]
        pub fn add_note(world: &World<Notes>, req: AddNote) -> Result<(), Refuse> {
            let mine = world.get(Note::filter(|n| n.holder == req.holder)).len();
            world.ensure(mine < 3, Refuse::TooMany)?;
            world.insert(Note::new().id(req.id).holder(req.holder));
            Ok(())
        }

        app! {
            pub Notes {
                kinds: [Note],
                deeds: [add_note],
            }
        }
    }
}

/// 9. Get, branch, insert becomes `insert_or_skip` then `update`.
pub mod e9 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Stats;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct Day(pub String);

        #[kind(in = Stats, stored_as = "totals", ids = natural)]
        pub struct Total {
            #[key]
            pub day: Day,
            pub count: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {}

        #[derive(Request)]
        pub struct Count {
            pub day: Day,
        }

        // as ported: two paths
        #[deed]
        pub fn count(world: &World<Stats>, req: Count) -> Result<(), Refuse> {
            if let Some(t) = world.get(Total::key(req.day)) {
                world.update(t, |t| t.count += 1);
            } else {
                world.insert(Total::new().day(req.day).count(1));
            }
            Ok(())
        }

        app! {
            pub Stats {
                kinds: [Total],
                deeds: [count],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Stats;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct Day(pub String);

        #[kind(in = Stats, stored_as = "totals", ids = natural)]
        pub struct Total {
            #[key]
            pub day: Day,
            pub count: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {}

        #[derive(Request)]
        pub struct Count {
            pub day: Day,
        }

        // redesigned: one path
        #[deed]
        pub fn count(world: &World<Stats>, req: Count) -> Result<(), Refuse> {
            world.insert_or_skip(Total::new().day(req.day).count(0));
            world.update(Total::key(req.day), |t| t.count += 1);
            Ok(())
        }

        app! {
            pub Stats {
                kinds: [Total],
                deeds: [count],
            }
        }
    }
}

/// 10. A helper inlined into the deed becomes an `#[opaque]` call.
pub mod e10 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct ItemId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct LineId(pub String);

        #[kind(in = Shop, stored_as = "items", ids = natural)]
        pub struct Item {
            #[key]
            pub id: ItemId,
            pub price: i64,
        }

        #[kind(in = Shop, stored_as = "lines", ids = natural)]
        pub struct Line {
            #[key]
            pub id: LineId,
            pub total: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoItem,
        }

        #[derive(Request)]
        pub struct AddLine {
            pub id: LineId,
            pub item: ItemId,
            pub qty: i64,
        }

        #[derive(Request)]
        pub struct Reprice {
            pub item: ItemId,
            pub price: i64,
        }

        // as ported: the original's pricing helper, rewritten inline as deed arithmetic
        #[deed]
        pub fn add_line(world: &World<Shop>, req: AddLine) -> Result<(), Refuse> {
            let it = world.require(Item::key(req.item), Refuse::NoItem)?;
            world.insert(Line::new().id(req.id).total(it.price * req.qty + 50));
            Ok(())
        }

        #[deed]
        pub fn reprice(world: &World<Shop>, req: Reprice) -> Result<(), Refuse> {
            world.require(Item::key(req.item), Refuse::NoItem)?;
            world.update(Item::key(req.item), |i| i.price.set(req.price));
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [Item, Line],
                deeds: [add_line, reprice],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Shop;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct ItemId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct LineId(pub String);

        #[kind(in = Shop, stored_as = "items", ids = natural)]
        pub struct Item {
            #[key]
            pub id: ItemId,
            pub price: i64,
        }

        #[kind(in = Shop, stored_as = "lines", ids = natural)]
        pub struct Line {
            #[key]
            pub id: LineId,
            pub total: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoItem,
        }

        #[derive(Request)]
        pub struct AddLine {
            pub id: LineId,
            pub item: ItemId,
            pub qty: i64,
        }

        #[derive(Request)]
        pub struct Reprice {
            pub item: ItemId,
            pub price: i64,
        }

        /// The original's pricing rule, as it was: pure, every input an argument.
        #[opaque]
        pub fn line_total(price: i64, qty: i64) -> i64 {
            price * qty + 50
        }

        // redesigned: the helper is called by name; its inputs are protected as reads
        #[deed]
        pub fn add_line(world: &World<Shop>, req: AddLine) -> Result<(), Refuse> {
            let it = world.require(Item::key(req.item), Refuse::NoItem)?;
            world.insert(Line::new().id(req.id).total(line_total(it.price, req.qty)));
            Ok(())
        }

        #[deed]
        pub fn reprice(world: &World<Shop>, req: Reprice) -> Result<(), Refuse> {
            world.require(Item::key(req.item), Refuse::NoItem)?;
            world.update(Item::key(req.item), |i| i.price.set(req.price));
            Ok(())
        }

        app! {
            pub Shop {
                kinds: [Item, Line],
                deeds: [add_line, reprice],
            }
        }
    }
}

/// 12. An exact cap becomes a soft cap (`world.snapshot`): a product decision.
pub mod e12 {
    pub mod ported {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Desk;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct OrderId(pub String);

        #[kind(in = Desk, stored_as = "coupons", ids = natural)]
        pub struct Coupon {
            #[key]
            pub id: CouponId,
            pub cap: i64,
        }

        #[kind(in = Desk, stored_as = "orders", ids = natural)]
        pub struct Order {
            #[key]
            pub id: OrderId,
            #[group]
            pub coupon: CouponId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoCoupon,
            Spent,
        }

        #[derive(Request)]
        pub struct Redeem {
            pub id: OrderId,
            pub coupon: CouponId,
        }

        // as ported: an exact count of the coupon's orders, the coupon held to the commit
        #[deed]
        pub fn redeem(world: &World<Desk>, req: Redeem) -> Result<(), Refuse> {
            let c = world.lock(Coupon::key(req.coupon)).ok_or(Refuse::NoCoupon)?;
            let uses = world.get(Order::filter(|o| o.coupon == req.coupon)).len();
            world.ensure(uses < c.cap, Refuse::Spent)?;
            world.insert(Order::new().id(req.id).coupon(req.coupon));
            Ok(())
        }

        #[derive(Request)]
        pub struct SetCap {
            pub coupon: CouponId,
            pub cap: i64,
        }

        #[deed]
        pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
            world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            world.update(Coupon::key(req.coupon), |c| c.cap.set(req.cap));
            Ok(())
        }

        app! {
            pub Desk {
                kinds: [Coupon, Order],
                deeds: [redeem, set_cap],
            }
        }
    }

    pub mod redesigned {
        use mithaq::prelude::*;

        #[store(keeper = postgres)]
        pub struct Desk;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct CouponId(pub String);
        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct OrderId(pub String);

        #[kind(in = Desk, stored_as = "coupons", ids = natural)]
        pub struct Coupon {
            #[key]
            pub id: CouponId,
            pub cap: i64,
        }

        #[kind(in = Desk, stored_as = "orders", ids = natural)]
        pub struct Order {
            #[key]
            pub id: OrderId,
            #[group]
            pub coupon: CouponId,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            NoCoupon,
            Spent,
        }

        #[derive(Request)]
        pub struct Redeem {
            pub id: OrderId,
            pub coupon: CouponId,
        }

        // redesigned, only on the product owner's word: a stale count, a few uses past the cap
        #[deed]
        pub fn redeem(world: &World<Desk>, req: Redeem) -> Result<(), Refuse> {
            let c = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            let uses = world.snapshot(Order::filter(|o| o.coupon == req.coupon), "soft cap: a few uses past the cap are accepted").len();
            world.ensure(uses < c.cap, Refuse::Spent)?;
            world.insert(Order::new().id(req.id).coupon(req.coupon));
            Ok(())
        }

        #[derive(Request)]
        pub struct SetCap {
            pub coupon: CouponId,
            pub cap: i64,
        }

        #[deed]
        pub fn set_cap(world: &World<Desk>, req: SetCap) -> Result<(), Refuse> {
            world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;
            world.update(Coupon::key(req.coupon), |c| c.cap.set(req.cap));
            Ok(())
        }

        app! {
            pub Desk {
                kinds: [Coupon, Order],
                deeds: [redeem, set_cap],
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Measuring: the protection of one deed, as the exported design holds it.

/// Every kind's table, for the Postgres deployment the designs are exported on.
const TABLES: &[(&str, &str)] = &[
    ("Wallet", "wallets"),
    ("Coupon", "coupons"),
    ("Follow", "follows"),
    ("Price", "prices"),
    ("PriceVersion", "price_versions"),
    ("Order", "orders"),
    ("OrderLine", "order_lines"),
    ("Product", "products"),
    ("Stock", "stocks"),
    ("Label", "labels"),
    ("Room", "rooms"),
    ("Booking", "bookings"),
    ("Part", "parts"),
    ("CouponUse", "coupon_uses"),
    ("Note", "notes"),
    ("Total", "totals"),
    ("Item", "items"),
    ("Line", "lines"),
];

/// Exports `cat` to `target/tmp/designing-<name>` and returns, per deed, its protection in words:
/// each lock (`record Wallet`, `group Note`, `per item Price shared`, `whole kind Note`), then
/// `validation` where the commit re-checks a read, or `none`. Where `mithaq-check` is built, the
/// design's verdict is returned too (`Some(true)`: it passes).
fn measure(name: &str, cat: &Catalog) -> (Option<bool>, BTreeMap<String, String>) {
    let x = mithaq_cli::export(cat, &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out);
    // kept for `miq show target/tmp/designing-<name> <deed>` and `miq check target/tmp/designing-<name>`
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("designing-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans), ("contention.txt", &x.contention)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let passes = mithaq_cli::checker_path().map(|checker| {
        let whole = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check runs");
        whole[0]["ok"] == true
    });
    // `k12 = Room: ..` in names.txt
    let kinds: BTreeMap<String, String> = x.names.lines().filter_map(|l| {
        let (k, rest) = l.split_once(" = ")?;
        Some((k.to_string(), rest.split(':').next()?.to_string()))
    }).collect();
    // shared definitions: `%id: Type = body`, up to the next top-level line
    let mut defs = BTreeMap::new();
    let mut lines = x.whole.lines().peekable();
    while let Some(l) = lines.next() {
        if let Some((id, rest)) = l.strip_prefix('%').and_then(|l| l.split_once(": ")) {
            let mut body = rest.split_once(" = ").map_or(rest, |(_, b)| b).to_string();
            while lines.peek().is_some_and(|n| n.starts_with(' ') || n.starts_with(')') || n.starts_with(']') || n.starts_with('}')) {
                body.push('\n');
                body.push_str(lines.next().unwrap());
            }
            defs.insert(format!("%{id}"), body);
        }
    }
    let blocks: Vec<&str> = x.whole.split("\n  deed {\n").skip(1).collect();
    assert_eq!(blocks.len(), x.deeds.len(), "{name}: one block per deed");
    let words = x.deeds.iter().zip(blocks).map(|(deed, b)| {
        let b = &b[..b.find("\n  }").unwrap_or(b.len())];
        let start = b.find("protections: ").map(|i| i + "protections: ".len()).expect("a protections line");
        let end = ["\n   reads:", "\n   preconditions:", "\n   writes:"].iter().filter_map(|m| b[start..].find(m)).min().map_or(b.len(), |e| start + e);
        let p = b[start..end].trim();
        let p = defs.get(p).cloned().unwrap_or_else(|| p.to_string());
        let mut out: Vec<String> = p.lines().filter_map(|l| {
            let l = l.trim().strip_prefix("lock ")?;
            let mut it = l.split_whitespace();
            let (_arena, kind) = (it.next()?, it.next()?);
            let kind = kinds.get(kind).cloned().unwrap_or_else(|| kind.to_string());
            let what = if l.contains("perItem(") { "per item" } else if l.contains(" []") { "whole kind" } else if l.contains(" g0 ") { "record" } else { "group" };
            Some(format!("{what} {kind}{}", if l.ends_with(" shared") { " shared" } else { "" }))
        }).collect();
        if p.contains("readSetValidation") {
            out.push("validation".into());
        }
        (deed.clone(), if out.is_empty() { "none".to_string() } else { out.join(", ") })
    }).collect();
    (passes, words)
}

/// `deed`'s protection in `cat` is `want`, and the design passes where the checker is built.
fn protected(name: &str, cat: &Catalog, deed: &str, want: &str) {
    let (passes, words) = measure(name, cat);
    assert_eq!(passes.unwrap_or(true), true, "{name}: the design passes (`miq check target/tmp/designing-{name}` says why not)");
    assert_eq!(words.get(deed).map(String::as_str), Some(want), "{name}: {deed}'s protection; every deed's: {words:#?}");
}

/// The waits `miq contention target/tmp/designing-<name>` predicts: each pair of deeds that can
/// wait on each other, each HOT and each SAME key, as printed.
fn waits(name: &str) -> Vec<String> {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("designing-{name}"));
    let text = std::fs::read_to_string(dir.join("contention.txt")).unwrap();
    text.lines().filter(|l| l.contains(" <-> ") || l.starts_with("HOT ") || l.starts_with("SAME ")).map(String::from).collect()
}

#[test]
fn e1_a_delta_needs_no_validation() {
    use e1::redesigned as r;
    protected("e1-ported", &e1::ported::Shop::catalog(), "top_up", "validation");
    protected("e1-redesigned", &Catalog::builder().kind::<r::Wallet>().deed::<r::top_up>().build(), "top_up", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e1-ported"), ["top_up <-> top_up: Wallet row, Wallet#row", "SAME Wallet row: top_up (user = request.user)", "SAME Wallet#row: top_up (user = request.user)"]);
    assert_eq!(waits("e1-redesigned"), ["top_up <-> top_up: Wallet row", "SAME Wallet row: top_up (user = request.user)"]);
    // the trap: answering the new balance holds the wallet again
    protected("e1-answering", &Catalog::builder().kind::<r::Wallet>().deed::<r::top_up_answering>().build(), "top_up_answering", "record Wallet, validation");
}

#[test]
fn e2_a_check_kept_by_the_store_drops_the_validation() {
    protected("e2-ported", &e2::ported::Desk::catalog(), "set_cap", "record Coupon, validation");
    // the lock stays: `use_coupon` decides on `cap`, so its writer still waits for it
    protected("e2-redesigned", &e2::redesigned::Desk::catalog(), "set_cap", "record Coupon");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e2-ported"), ["set_cap <-> set_cap: Coupon row, Coupon#row", "set_cap <-> use_coupon: Coupon row, Coupon#row", "use_coupon <-> use_coupon: Coupon row, Coupon#row", "SAME Coupon row: set_cap (id = request.coupon)", "SAME Coupon row: use_coupon (id = request.coupon)", "SAME Coupon#row: set_cap (id = request.coupon)", "SAME Coupon#row: use_coupon (id = request.coupon)"]);
    assert_eq!(waits("e2-redesigned"), ["set_cap <-> set_cap: Coupon row, Coupon#row, clause|coupon_below_used", "set_cap <-> use_coupon: Coupon row, Coupon#row, clause|coupon_below_used", "use_coupon <-> use_coupon: Coupon row, Coupon#row, clause|coupon_below_used", "SAME Coupon row: set_cap (id = request.coupon)", "SAME Coupon row: use_coupon (id = request.coupon)", "SAME Coupon#row: set_cap (id = request.coupon)", "SAME Coupon#row: use_coupon (id = request.coupon)"]);
}

#[test]
fn e3_a_unique_index_replaces_the_group_lock() {
    protected("e3-ported", &e3::ported::Social::catalog(), "follow", "group Follow");
    protected("e3-redesigned", &e3::redesigned::Social::catalog(), "follow", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e3-ported"), ["follow <-> follow: Follow(followee,follower)", "SAME Follow(followee,follower): follow (followee = request.followee, follower = request.follower)"]);
    assert_eq!(waits("e3-redesigned"), Vec::<String>::new());
}

#[test]
fn e4_insert_only_versions_need_no_lock() {
    use e4::redesigned as r;
    protected("e4-ported", &e4::ported::Shop::catalog(), "place_order", "per item Price shared, validation");
    protected("e4-redesigned", &Catalog::builder().kind::<r::PriceVersion>().kind::<r::OrderLine>().deed::<r::place_order>().deed::<r::add_price>().build(), "place_order", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e4-ported"), ["place_order <-> set_price: Price#row", "set_price <-> set_price: Price row, Price#row", "SAME Price row: set_price (product = request.product)", "SAME Price#row: set_price (product = request.product)"]);
    assert_eq!(waits("e4-redesigned"), Vec::<String>::new());
    // the trap: one lookup outside a request list holds nothing and is refused (M0402) today
    let (passes, words) = measure("e4-one", &Catalog::builder().kind::<r::PriceVersion>().kind::<r::OrderLine>().deed::<r::place_one>().deed::<r::add_price>().build());
    assert_eq!(words["place_one"], "none");
    assert_ne!(passes, Some(true), "a single lookup is refused today; when this passes, update the guide's entry 4");
}

#[test]
fn e5_the_unchanging_part_needs_no_lock() {
    protected("e5-ported", &e5::ported::Shop::catalog(), "print_label", "record Product shared");
    protected("e5-redesigned", &e5::redesigned::Shop::catalog(), "print_label", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e5-ported"), ["print_label <-> sell: Product row", "sell <-> sell: Product row, Product#row", "SAME Product row: sell (id = request.product)", "SAME Product#row: sell (id = request.product)"]);
    assert_eq!(waits("e5-redesigned"), ["sell <-> sell: Stock row, Stock#row", "SAME Stock row: sell (product = request.product)", "SAME Stock#row: sell (product = request.product)"]);
}

#[test]
fn e6_a_mark_keeps_the_protection_of_the_readers_that_check_it() {
    protected("e6-ported", &e6::ported::Venue::catalog(), "book", "record Room shared, validation");
    protected("e6-redesigned", &e6::redesigned::Venue::catalog(), "book", "record Room shared, validation");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e6-ported"), ["close_room <-> close_room: Room row, Room#row", "SAME Room row: close_room (id = request.room)", "SAME Room#row: close_room (id = request.room)"]);
    assert_eq!(waits("e6-redesigned"), ["book <-> close_room: Room#row", "close_room <-> close_room: Room row, Room#row", "SAME Room row: close_room (id = request.room)", "SAME Room#row: close_room (id = request.room)"]);
}

#[test]
fn e7_a_pool_holds_no_coupon() {
    protected("e7-ported", &e7::ported::Desk::catalog(), "use_coupon", "record Coupon, validation");
    protected("e7-redesigned", &e7::redesigned::Desk::catalog(), "use_coupon", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e7-ported"), ["use_coupon <-> use_coupon: Coupon row, Coupon#row", "SAME Coupon row: use_coupon (id = request.coupon)", "SAME Coupon#row: use_coupon (id = request.coupon)"]);
    assert_eq!(waits("e7-redesigned"), ["use_coupon <-> use_coupon: clause|part_below_used"]);
}

#[test]
fn e8_a_pinned_selection_holds_one_group() {
    protected("e8-ported", &e8::ported::Notes::catalog(), "add_note", "whole kind Note");
    protected("e8-redesigned", &e8::redesigned::Notes::catalog(), "add_note", "group Note");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e8-ported"), ["add_note <-> add_note: Note row, Note(holder)", "HOT Note row: add_note (the kind (no value))", "SAME Note(holder): add_note (holder = request.holder)"]);
    assert_eq!(waits("e8-redesigned"), ["add_note <-> add_note: Note(holder)", "SAME Note(holder): add_note (holder = request.holder)"]);
}

#[test]
fn e9_one_path_and_no_validation() {
    protected("e9-ported", &e9::ported::Stats::catalog(), "count", "validation");
    protected("e9-redesigned", &e9::redesigned::Stats::catalog(), "count", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e9-ported"), ["count <-> count: Total row, Total#row", "SAME Total row: count (day = request.day)", "SAME Total#row: count (day = request.day)"]);
    assert_eq!(waits("e9-redesigned"), ["count <-> count: Total row", "SAME Total row: count (day = request.day)"]);
    let paths = |cat: &Catalog| (cat.deeds[0].trace_paths)(100).paths.len();
    assert_eq!((paths(&e9::ported::Stats::catalog()), paths(&e9::redesigned::Stats::catalog())), (2, 1));
}

#[test]
fn e10_an_opaque_helper_keeps_the_protection() {
    protected("e10-ported", &e10::ported::Shop::catalog(), "add_line", "record Item shared, validation");
    protected("e10-redesigned", &e10::redesigned::Shop::catalog(), "add_line", "record Item shared, validation");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e10-ported"), ["add_line <-> reprice: Item#row", "reprice <-> reprice: Item row, Item#row", "SAME Item row: reprice (id = request.item)", "SAME Item#row: reprice (id = request.item)"]);
    assert_eq!(waits("e10-redesigned"), ["add_line <-> reprice: Item#row", "reprice <-> reprice: Item row, Item#row", "SAME Item row: reprice (id = request.item)", "SAME Item#row: reprice (id = request.item)"]);
}

#[test]
fn e12_a_soft_cap_holds_nothing() {
    protected("e12-ported", &e12::ported::Desk::catalog(), "redeem", "record Coupon, group Order");
    protected("e12-redesigned", &e12::redesigned::Desk::catalog(), "redeem", "none");
    // the contention `miq contention` predicts, before and after
    assert_eq!(waits("e12-ported"), ["redeem <-> redeem: Coupon row, Order(coupon)", "redeem <-> set_cap: Coupon row", "set_cap <-> set_cap: Coupon row, Coupon#row", "SAME Coupon row: redeem (id = request.coupon)", "SAME Coupon row: set_cap (id = request.coupon)", "SAME Coupon#row: set_cap (id = request.coupon)", "SAME Order(coupon): redeem (coupon = request.coupon)"]);
    assert_eq!(waits("e12-redesigned"), ["redeem <-> redeem: Order(coupon)", "set_cap <-> set_cap: Coupon row, Coupon#row", "SAME Coupon row: set_cap (id = request.coupon)", "SAME Coupon#row: set_cap (id = request.coupon)", "SAME Order(coupon): redeem (coupon = request.coupon)"]);
}

// ---------------------------------------------------------------------------------------------
// Twin tests: the ported deed and the redesigned one, on the same states and requests.

/// A small deterministic generator, so a failing case replays from its number.
struct Gen(u64);
impl Gen {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// A store's records, comparable across two catalogs: one line per record, sorted.
fn state(m: &Memory) -> Vec<String> {
    let mut out: Vec<String> = m.recs.iter().flat_map(|(kind, rows)| rows.iter().map(move |r| {
        let mut fields: Vec<String> = r.iter().map(|(f, v)| format!("{f}={v:?}")).collect();
        fields.sort();
        format!("{kind} {{{}}}", fields.join(", "))
    })).collect();
    out.sort();
    out
}

/// The twin test of entry 1: the ported `top_up` and the redesigned one, on 200 generated states,
/// each followed by 6 generated requests run one at a time on both. Every answer and the final
/// state must be equal.
#[tokio::test]
async fn top_up_twin() {
    use e1::{ported as old, redesigned as new};
    let users = ["u1", "u2", "u3"];
    for case in 0..200 {
        let mut g = Gen(case);
        // a generated state: each user has a wallet or not, with a balance
        let (mut was, mut is) = (Seed::new(), Seed::new());
        for u in users {
            if g.below(3) > 0 {
                let balance = g.below(100) as i64;
                was = was.put(old::Wallet { user: old::UserId(u.into()), balance });
                is = is.put(new::Wallet { user: new::UserId(u.into()), balance });
            }
        }
        let (was, is) = (old::Shop::in_memory().with(was), new::Shop::in_memory().with(is));
        for step in 0..6 {
            // a generated request: any user, wallet or not; any amount, negative too
            let user = users[g.below(3) as usize];
            let amount = g.below(200) as i64 - 100;
            let a = was.run(old::top_up, old::TopUp { user: old::UserId(user.into()), amount }).await.expect("no store fault");
            let b = is.run(new::top_up, new::TopUp { user: new::UserId(user.into()), amount }).await.expect("no store fault");
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "case {case}, step {step}: the answers differ");
        }
        assert_eq!(state(&was.memory()), state(&is.memory()), "case {case}: the final states differ");
    }
}

/// Entry 2: the refusal moves from the deed to the store's check, with the same code.
#[tokio::test]
async fn set_cap_twin() {
    use e2::{ported as old, redesigned as new};
    for case in 0..200 {
        let mut g = Gen(case);
        let (used, cap) = (g.below(5) as i64, 5 + g.below(3) as i64);
        let was = old::Desk::in_memory().with(Seed::new().put(old::Coupon { id: old::CouponId("c".into()), used, cap }));
        let is = new::Desk::in_memory().with(Seed::new().put(new::Coupon { id: new::CouponId("c".into()), used, cap }));
        for step in 0..6 {
            let coupon = if g.below(5) == 0 { "x" } else { "c" };
            let (a, b) = if g.below(2) == 0 {
                (format!("{:?}", was.run(old::use_coupon, old::UseCoupon { coupon: old::CouponId(coupon.into()) }).await.expect("no store fault")),
                 format!("{:?}", is.run(new::use_coupon, new::UseCoupon { coupon: new::CouponId(coupon.into()) }).await.expect("no store fault")))
            } else {
                let cap = g.below(8) as i64;
                (format!("{:?}", was.run(old::set_cap, old::SetCap { coupon: old::CouponId(coupon.into()), cap }).await.expect("no store fault")),
                 format!("{:?}", is.run(new::set_cap, new::SetCap { coupon: new::CouponId(coupon.into()), cap }).await.expect("no store fault")))
            };
            assert_eq!(a, b, "case {case}, step {step}: the answers differ");
        }
        assert_eq!(state(&was.memory()), state(&is.memory()), "case {case}: the final states differ");
    }
}

/// Entry 3: following twice is still `Ok`, and leaves one follow.
#[tokio::test]
async fn follow_twin() {
    use e3::{ported as old, redesigned as new};
    let users = ["a", "b", "c"];
    for case in 0..100 {
        let mut g = Gen(case);
        let (was, is) = (old::Social::in_memory(), new::Social::in_memory());
        for step in 0..8 {
            let (f, e) = (users[g.below(3) as usize], users[g.below(3) as usize]);
            let id = format!("f{step}");
            let a = was.run(old::follow, old::FollowUser { id: old::FollowId(id.clone()), follower: old::UserId(f.into()), followee: old::UserId(e.into()) }).await.expect("no store fault");
            let b = is.run(new::follow, new::FollowUser { id: new::FollowId(id), follower: new::UserId(f.into()), followee: new::UserId(e.into()) }).await.expect("no store fault");
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "case {case}, step {step}: the answers differ");
        }
        assert_eq!(state(&was.memory()), state(&is.memory()), "case {case}: the final states differ");
    }
}

/// Entry 8: the cap of 3 notes per holder answers alike with the narrower lock.
#[tokio::test]
async fn add_note_twin() {
    use e8::{ported as old, redesigned as new};
    for case in 0..100 {
        let mut g = Gen(case);
        let (was, is) = (old::Notes::in_memory(), new::Notes::in_memory());
        for step in 0..10 {
            let holder = ["h1", "h2"][g.below(2) as usize];
            let id = format!("n{step}");
            let a = was.run(old::add_note, old::AddNote { id: old::NoteId(id.clone()), holder: old::HolderId(holder.into()) }).await.expect("no store fault");
            let b = is.run(new::add_note, new::AddNote { id: new::NoteId(id), holder: new::HolderId(holder.into()) }).await.expect("no store fault");
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "case {case}, step {step}: the answers differ");
        }
        assert_eq!(state(&was.memory()), state(&is.memory()), "case {case}: the final states differ");
    }
}

/// Entry 9: the first count of a day inserts 1, the next ones add 1, in both spellings.
#[tokio::test]
async fn count_twin() {
    use e9::{ported as old, redesigned as new};
    for case in 0..100 {
        let mut g = Gen(case);
        let (was, is) = (old::Stats::in_memory(), new::Stats::in_memory());
        for step in 0..8 {
            let day = ["mon", "tue", "wed"][g.below(3) as usize];
            let a = was.run(old::count, old::Count { day: old::Day(day.into()) }).await.expect("no store fault");
            let b = is.run(new::count, new::Count { day: new::Day(day.into()) }).await.expect("no store fault");
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "case {case}, step {step}: the answers differ");
        }
        assert_eq!(state(&was.memory()), state(&is.memory()), "case {case}: the final states differ");
    }
}
