//! The compiled sources of the recipes in `docs/PORTING-AND-GAP-REPORT.md` ("Effects in another
//! store: recipes") that no other test holds, and the shapes those recipes say are refused.
//!
//! 1. **A payment that must not land after a deadline** (`give_up_after`): `reserve_seat` holds a
//!    seat and owes a charge by payment link under a 60 s deadline. The link store declares
//!    `honours_deadline`; its adapter (`LinkGateway`) passes the deadline to the service as the
//!    request's expiry, so the service itself refuses a first charge from it on. One completion,
//!    `close_reservation`, ends it either way: run on the charge landing (paid), or at 120 s,
//!    after the deadline, with no charge made (the seat released). A decline runs `release_seat`.
//! 2. **A cancel that wins** (`cancel_first`): `place_order` owes an order at a provider declared
//!    `cancel_wins`. The plan passes; the relay sends no cancel (see the porting guide's gaps).
//! 3. **An approval and its stamped PDF** (`world.snapshot`, a replace at the version read):
//!    `approve_invoice` decides in the database and replaces the invoice's PDF with the stamped
//!    copy only at the version it read; a changed PDF runs `stamp_refused`, which undoes the
//!    approval. The checker keeps the version where the step lands (`keptAtLanding`).
//! 4. **Refused shapes** the recipes name:
//!    - `hold_seat`: an undo at a bound alone (`undone_within`, no `undone_on_rejection_by`):
//!      `Sagas / endingKind` at its undo `release_held`;
//!    - `void_order`: an ending deed that sends the next effect (a chain): `Sagas / opensAndEnds`.
//!
//! The adapter is run alone; the design goes through the checker where `mithaq-check` is built.
//! With `RECIPES_DIR=<dir>` the tests also write each export there, for `miq check <dir>/recipes`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mithaq::hooks::{Effect, Ended, EndedAs, FromEnded, NoMark, Planned, Unplanned};
use mithaq::inspect::Value;
use mithaq::prelude::*;
use mithaq_runtime::outside::{Answer, Landing, OutsideStore};

#[store(keeper = postgres)]
pub struct Records;

/// A payment-link service: a second request with the same key does nothing new, and a request
/// names an expiry from which the service makes no first charge.
#[store(keeper = gateway, once_per_key, honours_deadline)]
pub struct Links;

/// An order provider: a cancel by the order's key refuses a later create with that key.
#[store(keeper = gateway, once_per_key, cancel_wins)]
pub struct Orders;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct SeatId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct OrderId(pub String);

/// A seat, held by at most one reservation.
#[kind(in = Records, stored_as = "seats", ids = natural)]
pub struct Seat {
    #[key]
    pub id: SeatId,
    pub held: bool,
}

/// The mark of a payment by link: open while neither `paid_at` nor `released_at` is set.
#[kind(in = Records, stored_as = "reservations", ids = natural)]
pub struct Reservation {
    #[key]
    pub id: OrderId,
    pub seat: SeatId,
    pub paid_at: Option<Instant>,
    pub released_at: Option<Instant>,
}

/// The step: a charge by payment link, keyed by the reservation (its idempotency key).
#[kind(in = Links, ids = natural)]
pub struct LinkCharge {
    #[key]
    pub id: OrderId,
    pub amount: i64,
}

/// The mark of an order at the provider.
#[kind(in = Records, stored_as = "orders", ids = natural)]
pub struct Order {
    #[key]
    pub id: OrderId,
    pub placed_at: Option<Instant>,
    pub refused_at: Option<Instant>,
}

/// The step of the order effects: an order at the provider.
#[kind(in = Orders, ids = natural)]
pub struct ProviderOrder {
    #[key]
    pub id: OrderId,
    pub quantity: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Taken,
    NoSeat,
    NotOpen,
    NoInvoice,
    NoPdf,
}

// ---------------------------------------------------------------- 1. a deadline

/// The charge by link: the service makes no first charge from 60 s after the reservation commits.
pub struct PayByLink;
impl Effect for PayByLink {
    type Step = LinkCharge;
    type Mark = Reservation;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.give_up_after(Duration::from_secs(60)) // the service makes no first charge from 60 s on
            .open_while_absent(Reservation::paid_at)
            .open_while_absent(Reservation::released_at)
            .done_within(Duration::from_secs(120), close_reservation) // on landing, or at 120 s
            .undone_on_rejection_by(release_seat) // the service declined
    }
}

#[derive(Request)]
pub struct ReserveSeat {
    pub order: OrderId,
    pub seat: SeatId,
    pub price: i64,
}

#[deed]
pub fn reserve_seat(world: &World<Records>, req: ReserveSeat) -> Result<(), Refuse> {
    let seat = world.require(Seat::key(req.seat), Refuse::NoSeat)?;
    world.ensure(!seat.held, Refuse::Taken)?;
    world.update(seat, |s| s.held.set(true));
    world.send(
        PayByLink,
        LinkCharge::insert(LinkCharge::new().id(req.order).amount(req.price)),
        Reservation::insert(Reservation::new().id(req.order).seat(req.seat)),
    );
    Ok(())
}

/// How a reservation's charge ended: `paid` where the service made it.
#[derive(Request)]
pub struct Close {
    pub order: OrderId,
    pub paid: bool,
    pub at: Instant,
}

/// The relay runs the completion on landing (paid) and at its bound (120 s, after the deadline:
/// the service made no charge).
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

/// The request of the other ending deeds: the mark's key, and when the relay ended it.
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

// ---------------------------------------------------------------- 2. a cancel that wins

/// The order at the provider: a cancel by its key, landed first, refuses it.
pub struct PlaceOrder;
impl Effect for PlaceOrder {
    type Step = ProviderOrder;
    type Mark = Order;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.cancel_first()
            .open_while_absent(Order::placed_at)
            .open_while_absent(Order::refused_at)
            .done_within(Duration::from_secs(3600), order_placed)
            .undone_on_rejection_by(order_refused)
    }
}

#[derive(Request)]
pub struct PlaceOrderReq {
    pub order: OrderId,
    pub quantity: i64,
}

#[deed]
pub fn place_order(world: &World<Records>, req: PlaceOrderReq) -> Result<(), Refuse> {
    world.send(PlaceOrder, ProviderOrder::insert(ProviderOrder::new().id(req.order).quantity(req.quantity)), Order::insert(Order::new().id(req.order)));
    Ok(())
}

#[deed]
pub fn order_placed(world: &World<Records>, req: Ending) -> Result<(), Refuse> {
    let o = world.require(Order::key(req.order), Refuse::NotOpen)?;
    world.ensure(o.placed_at.is_none() && o.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(o, |o| o.placed_at.set(req.at));
    Ok(())
}

#[deed]
pub fn order_refused(world: &World<Records>, req: Ending) -> Result<(), Refuse> {
    let o = world.require(Order::key(req.order), Refuse::NotOpen)?;
    world.ensure(o.placed_at.is_none() && o.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(o, |o| o.refused_at.set(req.at));
    Ok(())
}

// ---------------------------------------------------------------- 3. an approval and its stamped PDF

/// The document store: an object store whose replace may name the version it read.
#[store(keeper = objects, once_per_key, written_once, readable, version_match)]
pub struct Documents;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct InvoiceId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BlobId(pub String);

/// An invoice, approved once.
#[kind(in = Records, stored_as = "invoices", ids = natural)]
pub struct Invoice {
    #[key]
    pub id: InvoiceId,
    pub approved: bool,
}

/// The mark of a stamped copy in flight: open while neither `stamped_at` nor `refused_at` is set.
#[kind(in = Records, stored_as = "stamps", ids = natural)]
pub struct Stamp {
    #[key]
    pub id: InvoiceId,
    pub stamped_at: Option<Instant>,
    pub refused_at: Option<Instant>,
}

/// The invoice's PDF in the document store; `version` is the store's (an ETag).
#[kind(in = Documents, ids = natural)]
pub struct Pdf {
    #[key]
    pub id: InvoiceId,
    pub staged: BlobId,
    pub size: i64,
    pub version: String,
}

/// The stamped copy replaces the PDF, only at the version the approval read.
pub struct StampPdf;
impl Effect for StampPdf {
    type Step = Pdf;
    type Mark = Stamp;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(Duration::from_secs(30))
            .open_while_absent(Stamp::stamped_at)
            .open_while_absent(Stamp::refused_at)
            .done_by(pdf_stamped)
            .undone_on_rejection_by(stamp_refused) // the PDF changed since it was read
    }
}

#[derive(Request)]
pub struct ApproveInvoice {
    pub invoice: InvoiceId,
    pub stamped: BlobId,
    pub size: i64,
}

#[deed]
pub fn approve_invoice(world: &World<Records>, req: ApproveInvoice) -> Result<(), Refuse> {
    let invoice = world.require(Invoice::key(req.invoice), Refuse::NoInvoice)?;
    world.ensure(!invoice.approved, Refuse::NotOpen)?;
    let pdf = world.snapshot(Pdf::key(req.invoice), "the stamped copy lands only at the version read").ok_or(Refuse::NoPdf)?;
    world.update(invoice, |i| i.approved.set(true));
    world.send(
        StampPdf,
        Pdf::put(Pdf::new().id(req.invoice).staged(req.stamped).size(req.size).version(pdf.version)),
        Stamp::insert(Stamp::new().id(req.invoice)),
    );
    Ok(())
}

#[derive(Request)]
pub struct StampEnding {
    pub invoice: InvoiceId,
    pub at: Instant,
}

impl FromEnded for StampEnding {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(StampEnding { invoice: e.key::<InvoiceId>()?, at: e.at() })
    }
}

#[deed]
pub fn pdf_stamped(world: &World<Records>, req: StampEnding) -> Result<(), Refuse> {
    let s = world.require(Stamp::key(req.invoice), Refuse::NotOpen)?;
    world.ensure(s.stamped_at.is_none() && s.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(s, |s| s.stamped_at.set(req.at));
    Ok(())
}

/// The PDF changed between the approval's read and the replace: the approval is undone.
#[deed]
pub fn stamp_refused(world: &World<Records>, req: StampEnding) -> Result<(), Refuse> {
    let s = world.require(Stamp::key(req.invoice), Refuse::NotOpen)?;
    world.ensure(s.stamped_at.is_none() && s.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(Invoice::key(req.invoice), |i| i.approved.set(false));
    world.update(s, |s| s.refused_at.set(req.at));
    Ok(())
}

app! {
    pub Records {
        kinds: [Seat, Reservation, LinkCharge, Order, ProviderOrder, Invoice, Stamp, Pdf],
        deeds: [reserve_seat, close_reservation, release_seat, place_order, order_placed, order_refused, approve_invoice, pdf_stamped, stamp_refused],
    }
}

// ---------------------------------------------------------------- 4. refused shapes

/// Shapes the recipes say are refused, in a catalog of their own (an effect's mark kind is the
/// mark of one effect per catalog).
mod refused {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Records;


    /// An undo at a bound alone: the checker asks a compensation of an effect compensated on rejection.
    pub struct HoldBriefly;
    impl Effect for HoldBriefly {
        type Step = LinkCharge;
        type Mark = Reservation;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.give_up_after(Duration::from_secs(60))
                .open_while_absent(Reservation::paid_at)
                .open_while_absent(Reservation::released_at)
                .done_within(Duration::from_secs(3600), close_reservation)
                .undone_within(Duration::from_secs(60), release_held)
        }
    }

    #[deed]
    pub fn hold_seat(world: &World<super::Records>, req: ReserveSeat) -> Result<(), Refuse> {
        world.send(HoldBriefly, LinkCharge::insert(LinkCharge::new().id(req.order).amount(req.price)), Reservation::insert(Reservation::new().id(req.order).seat(req.seat)));
        Ok(())
    }

    #[deed]
    pub fn release_held(world: &World<super::Records>, req: Ending) -> Result<(), Refuse> {
        let r = world.require(Reservation::key(req.order), Refuse::NotOpen)?;
        world.ensure(r.paid_at.is_none() && r.released_at.is_none(), Refuse::NotOpen)?;
        world.update(r, |r| r.released_at.set(req.at));
        Ok(())
    }

    /// A cancel sent as an effect of its own.
    pub struct VoidOrder;
    impl Effect for VoidOrder {
        type Step = ProviderOrder;
        type Mark = NoMark;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.nothing_to_undo().done_within(Duration::from_secs(3600), order_placed)
        }
    }

    /// An ending of `PlaceOrder` that sends the next effect (the cancel): one deed may not end one
    /// effect and start another.
    #[deed]
    pub fn void_order(world: &World<super::Records>, req: Ending) -> Result<(), Refuse> {
        let o = world.require(Order::key(req.order), Refuse::NotOpen)?;
        world.ensure(o.placed_at.is_none() && o.refused_at.is_none(), Refuse::NotOpen)?;
        world.update(o, |o| o.refused_at.set(req.at));
        world.send(VoidOrder, ProviderOrder::delete_if_present(req.order), NoMark);
        Ok(())
    }

    /// `PlaceOrder` again, undone by `void_order`.
    pub struct PlaceThenVoid;
    impl Effect for PlaceThenVoid {
        type Step = ProviderOrder;
        type Mark = Order;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.cancel_first()
                .open_while_absent(Order::placed_at)
                .open_while_absent(Order::refused_at)
                .done_within(Duration::from_secs(3600), order_placed)
                .undone_on_rejection_by(void_order)
        }
    }

    #[deed]
    pub fn place_then_void(world: &World<super::Records>, req: PlaceOrderReq) -> Result<(), Refuse> {
        world.send(PlaceThenVoid, ProviderOrder::insert(ProviderOrder::new().id(req.order).quantity(req.quantity)), Order::insert(Order::new().id(req.order)));
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Seat, Reservation, LinkCharge, Order, ProviderOrder],
            deeds: [hold_seat, release_held, close_reservation, place_then_void, void_order, order_placed],
        }
    }
}

// ---------------------------------------------------------------- the link adapter

/// The payment-link service, in memory: a charge request names its expiry, and the service makes
/// no first charge from it on. It stands for your provider's client.
#[derive(Default)]
pub struct LinkService {
    charged: Mutex<Vec<String>>,
}

impl LinkService {
    /// Charges `key` once; `Err("expired")` for a first charge at or after `expires_at`.
    pub fn charge(&self, key: &str, _amount: i64, expires_at: Option<i64>, now: i64) -> Result<(), &'static str> {
        let mut charged = self.charged.lock().unwrap();
        if charged.iter().any(|k| k == key) {
            return Ok(());
        }
        if expires_at.is_some_and(|e| now >= e) {
            return Err("expired");
        }
        charged.push(key.to_string());
        Ok(())
    }
}

/// The adapter of `Links`. It offers `honours_deadline`, so it passes every landing's deadline to
/// the service as the request's expiry.
#[derive(Clone)]
pub struct LinkGateway {
    pub service: Arc<LinkService>,
}

impl OutsideStore for LinkGateway {
    type Arena = Links;
    fn offer(&self) -> mithaq_planner::Offer {
        mithaq_planner::promised(mithaq::Promises { once_per_key: true, honours_deadline: true, ..Default::default() })
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        let (Landing::Insert { .. }, Some(key), Some(Value::Int(amount))) = (&write, write.key_text(), write.get("amount")) else {
            return Answer::Rejected("not a charge".into());
        };
        match self.service.charge(&key, *amount, write.deadline(), now) {
            Ok(()) => Answer::Landed,
            Err("expired") => Answer::Rejected("PastDeadline: the link expired".into()),
            Err(_) => Answer::Silence,
        }
    }
    fn answers_within(&self) -> Option<Duration> {
        Some(Duration::from_secs(10))
    }
}

const SEC: i64 = 1_000_000;

fn charge(key: &str, deadline: Option<i64>) -> Landing {
    Landing::Insert { kind: "LinkCharge".into(), key: vec![("id".into(), Value::Text(key.into()))], values: vec![("amount".into(), Value::Int(80))], deadline }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
}

/// The adapter passes the deadline: no first charge from it on; a resend of a charge made before
/// it lands.
#[test]
fn the_link_adapter_passes_the_deadline_to_the_service() {
    let gw = LinkGateway { service: Arc::default() };
    assert_eq!(block_on(gw.land(charge("o1", Some(60 * SEC)), 55 * SEC)), Answer::Landed);
    assert_eq!(block_on(gw.land(charge("o1", Some(60 * SEC)), 70 * SEC)), Answer::Landed, "a resend of a charge made before");
    let Answer::Rejected(why) = block_on(gw.land(charge("o2", Some(60 * SEC)), 60 * SEC)) else { panic!("a first charge at the deadline") };
    assert!(why.starts_with("PastDeadline"), "{why}");
    assert_eq!(*gw.service.charged.lock().unwrap(), ["o1"]);
}

fn export(cat: &mithaq::inspect::Catalog) -> mithaq_cli::Exported {
    let tables = [("Seat", "seats"), ("Reservation", "reservations"), ("Order", "orders"), ("Invoice", "invoices"), ("Stamp", "stamps")];
    mithaq_cli::export(cat, &mithaq_pg::deployment(&tables, &[])).unwrap_or_else(|e| panic!("exports: {e:?}"))
}

/// With `RECIPES_DIR` set, writes the export to `$RECIPES_DIR/<name>/` as `miq export` does, for
/// `miq check` to read.
fn dump(x: &mithaq_cli::Exported, name: &str) {
    let Some(dir) = std::env::var_os("RECIPES_DIR") else { return };
    let dir = std::path::Path::new(&dir).join(name);
    std::fs::create_dir_all(&dir).expect("makes the directory");
    for (file, text) in [("whole.miq", &x.whole), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).expect("writes the export");
    }
}

/// Each deed refused by the checker, with its refusals as `rule / lack`; `None` where
/// `mithaq-check` is not built.
fn refused_deeds(x: &mithaq_cli::Exported) -> Option<Vec<(String, Vec<String>)>> {
    let checker = mithaq_cli::checker_path()?;
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    assert!(rest.is_empty(), "{rest:?}");
    Some(x.deeds.iter().zip(&by_deed).filter(|(_, r)| !r.is_empty()).map(|(d, r)| (d.clone(), r.iter().map(|r| format!("{} / {}", r["rule"].as_str().unwrap_or("?"), r["lack"]["name"].as_str().unwrap_or("?"))).collect())).collect())
}

/// The deadline and cancel recipes pass the checker.
#[test]
fn the_recipes_pass_the_checker() {
    let x = export(&Records::catalog());
    assert!(x.whole.contains("ifVersion: "), "the stamped copy is conditioned on the version read");
    assert_eq!(x.deeds.len(), 9, "none left out: {:?}", x.left_out);
    dump(&x, "recipes");
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    assert_eq!(refused_deeds(&x), Some(vec![]));
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let kept = &answer["keptAtLanding"][0];
    assert_eq!((kept["deed"].as_u64(), kept["outbox"].as_u64(), kept["read"].as_u64()), (Some(6), Some(0), Some(1)), "approve_invoice's version, kept at landing: {answer}");
}

/// An undo at a bound alone, and an ending that sends the next effect, are refused.
#[test]
fn an_undo_at_a_bound_alone_and_a_chain_are_refused() {
    let x = export(&refused::Records::catalog());
    assert_eq!(x.deeds.len(), 6, "none left out: {:?}", x.left_out);
    dump(&x, "refused");
    let Some(refused) = refused_deeds(&x) else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let one = |d: &str, l: &str| (d.to_string(), vec![l.to_string()]);
    assert_eq!(refused, [one("release_held", "Sagas / endingKind"), one("void_order", "Sagas / opensAndEnds")]);
}
