//! Lock shapes the export once wrote ill-formed or under-locked, each checked by `mithaq-check` in
//! `whole.miq`, with the planner's own well-formedness mirror (`wf_violations`).
//!
//! Needs `mithaq-check`; skipped, with a line saying so, where it is not built.

use std::path::{Path, PathBuf};
use std::process::Command;

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

/// An exclusive group lock whose holder updates the first and the last row of the group by position (each a
/// carried key under an exclusive `groupOfTarget`), beside a bulk writer of the kind: the by-key
/// locks the group makes redundant are left out, and no intent `groupOf` is put beside the
/// `groupOfTarget` (`lockModesOverlap`).
mod listings {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct CategoryId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ListingId(pub String);

    #[kind(in = Records, stored_as = "listings", ids = fresh)]
    pub struct Listing {
        #[key]
        pub id: ListingId,
        #[group]
        pub category: CategoryId,
        pub pos: i64,
        pub price: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
    }

    #[derive(Request)]
    pub struct OfCategory {
        pub category: CategoryId,
    }

    /// The first and the last listing of a category by position, raised in price under the category's lock.
    #[deed]
    pub fn bump_top(world: &World<Records>, req: OfCategory) -> Result<(), Refuse> {
        let items = world.lock(Listing::group(req.category));
        let low = items.all().first_by(Listing::pos).ok_or(Refuse::NotFound)?;
        let high = items.all().last_by(Listing::pos).ok_or(Refuse::NotFound)?;
        world.update(low, |l| l.price += 1);
        world.update(high, |l| l.price += 1);
        Ok(())
    }

    #[derive(Request)]
    pub struct Reprice {
        pub min: i64,
    }

    #[deed]
    pub fn reprice(world: &World<Records>, req: Reprice) -> Result<(), Refuse> {
        world.update(Listing::filter(|l| l.price < req.min), |l| l.price.set(req.min));
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder().kind::<Listing>().deed::<bump_top>().deed::<reprice>().build()
    }
}

/// A deed that locks its payer's orders and looks a gift's recipient up by a `#[unique]` handle,
/// read only, beside optimistic writers of the account.
mod orders {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AccountId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct Handle(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OrderId(pub String);

    #[kind(in = Desk, stored_as = "accounts", ids = fresh)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        #[unique]
        pub handle: Option<Handle>,
        pub scope: i64,
        pub days: i64,
    }

    #[kind(in = Desk, stored_as = "orders", ids = fresh)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        #[group]
        pub payer: AccountId,
        pub recipient: AccountId,
        pub pos: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        OtherScope,
        Short,
    }

    #[derive(Request)]
    pub struct PlaceOrder {
        pub payer: AccountId,
        pub order: OrderId,
        pub gift_to: Option<Handle>,
        pub scope: i64,
    }

    #[deed]
    pub fn place_order(world: &World<Desk>, req: PlaceOrder) -> Result<(), Refuse> {
        let own = world.lock(Order::group(req.payer));
        let n = own.len();
        match req.gift_to {
            Some(name) => {
                let recip = world.require(Account::by_handle(name), Refuse::NoAccount)?;
                world.ensure(recip.scope == req.scope, Refuse::OtherScope)?;
                world.insert(Order::new().id(req.order).payer(req.payer).recipient(recip.id).pos(n));
            }
            None => {
                world.insert(Order::new().id(req.order).payer(req.payer).recipient(req.payer).pos(n));
            }
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct SpendDays {
        pub account: AccountId,
        pub days: i64,
    }

    #[deed]
    pub fn spend_days(world: &World<Desk>, req: SpendDays) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.ensure(a.days >= req.days, Refuse::Short)?;
        world.update(a, |a| a.days -= req.days);
        Ok(())
    }

    #[derive(Request)]
    pub struct SetScope {
        pub account: AccountId,
        pub scope: i64,
    }

    #[deed]
    pub fn set_scope(world: &World<Desk>, req: SetScope) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.scope.set(req.scope));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Account, Order],
            deeds: [place_order, spend_days, set_scope],
        }
    }
}

/// A deed that locks one asset by key and, under a branch, marks each listed asset used: per item,
/// a lookup by the item's key and a write of the record found.
mod assets {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Gallery;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AssetId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct CollectionId(pub String);

    #[kind(in = Gallery, stored_as = "assets", ids = natural)]
    pub struct Asset {
        #[key]
        pub id: AssetId,
        pub used_at: Option<i64>,
    }

    #[kind(in = Gallery, stored_as = "collections", ids = natural)]
    pub struct Collection {
        #[key]
        pub id: CollectionId,
        #[reference(to = Asset)]
        pub cover: AssetId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAsset,
        InUse,
    }

    #[derive(Item)]
    pub struct NewItem {
        pub asset: AssetId,
    }

    #[derive(Request)]
    pub struct CreateCollection {
        pub collection: CollectionId,
        pub cover_asset: AssetId,
        pub has_new_items: bool,
        pub new_items: Vec<NewItem>,
        pub at: i64,
    }

    #[deed]
    pub fn create_collection(world: &World<Gallery>, req: CreateCollection) -> Result<(), Refuse> {
        let cover = world.lock(Asset::key(req.cover_asset)).ok_or(Refuse::NoAsset)?;
        world.ensure(cover.used_at.is_none(), Refuse::InUse)?;
        if req.has_new_items {
            for item in req.new_items {
                let a = world.require(Asset::key(item.asset), Refuse::NoAsset)?;
                world.update(a, |r| r.used_at.set(Some(req.at)));
            }
        }
        world.insert(Collection::new().id(req.collection).cover(req.cover_asset));
        Ok(())
    }

    #[derive(Request)]
    pub struct ClearUse {
        pub asset: AssetId,
    }

    #[deed]
    pub fn clear_use(world: &World<Gallery>, req: ClearUse) -> Result<(), Refuse> {
        let a = world.require(Asset::key(req.asset), Refuse::NoAsset)?;
        world.update(a, |r| r.used_at.clear());
        Ok(())
    }

    app! {
        pub Gallery {
            kinds: [Asset, Collection],
            deeds: [create_collection, clear_use],
        }
    }
}

const TABLES: &[(&str, &str)] = &[("Listing", "listings")];

fn no_checker() -> bool {
    let missing = mithaq_cli::checker_path().is_none();
    if missing {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
    }
    missing
}

/// Exports `catalog` into a fresh directory of the test's own, and runs `miq check --raw` on it.
fn check(name: &str, catalog: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> (i32, String) {
    let x = catalog.with_registry(|| mithaq_cli::export(catalog, dep)).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out.iter().map(|e| &e.code).collect::<Vec<_>>());
    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_miq")).args(["check", dir.to_str().unwrap()]).output().expect("miq runs");
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn passes(name: &str, catalog: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment, deeds: &[&str]) {
    if no_checker() {
        return;
    }
    let (code, out) = check(name, catalog, dep);
    assert!(!out.contains("M0100"), "{name}: no WellFormedness refusal:\n{out}");
    for d in deeds.iter().chain(&["whole"]) {
        assert!(out.contains(&format!("ok       {d}\n")), "{d} passes:\n{out}");
    }
    assert_eq!(code, 0, "{out}");
}

/// The group holder's carried writes and the bulk writer's intent lock: one exclusive group lock,
/// no intent lock beside it.
#[test]
fn a_group_holder_beside_a_bulk_writer_is_well_formed() {
    passes("wf-listings", &listings::catalog(), &mithaq_pg::deployment(TABLES, &[]), &["bump_top", "reprice"]);
}

/// A read-only lookup by a `#[unique]` field under another kind's lock owes no lock on the looked-up
/// kind: no optimistic writer of it is refused `writerNotLocked`.
#[test]
fn a_read_only_unique_lookup_takes_no_lock_its_writers_owe() {
    passes("wf-orders", &orders::Desk::catalog(), &orders::Desk::deployment(), &["place_order", "spend_days", "set_scope"]);
}

/// Per-item lookups and writes of a kind the deed also locks by one key, under a branch: each
/// item's record is locked too, so the deed's own writes and another writer's are covered.
#[test]
fn per_item_writes_beside_a_key_lock_are_locked() {
    passes("wf-assets", &assets::Gallery::catalog(), &assets::Gallery::deployment(), &["create_collection", "clear_use"]);
}

/// A refund requested once per payment (`#[group] #[unique] payment_id`, inserted under the
/// payment's group lock) and released by key: the insert names its group by its values, never by a
/// stored group (`groupOfMisplaced`), and a lock on the key column is the key lock.
mod refunds {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Till;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct PaymentId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct RefundId(pub String);

    #[kind(in = Till, stored_as = "refunds", ids = natural)]
    pub struct Refund {
        #[key]
        pub id: RefundId,
        #[group]
        #[unique]
        pub payment_id: PaymentId,
        pub released: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Requested,
        NotFound,
        Released,
    }

    #[derive(Request)]
    pub struct RequestRefund {
        pub refund: RefundId,
        pub payment: PaymentId,
    }

    #[deed]
    pub fn request_refund(world: &World<Till>, req: RequestRefund) -> Result<(), Refuse> {
        world.ensure(world.get(Refund::key(req.refund)).is_none(), Refuse::Requested)?;
        let g = world.lock(Refund::group(req.payment));
        world.ensure(g.filter(|r| !r.released).is_empty(), Refuse::Requested)?;
        world.insert(Refund::new().id(req.refund).payment_id(req.payment).released(false));
        Ok(())
    }

    #[derive(Request)]
    pub struct ReleaseRefund {
        pub refund: RefundId,
    }

    #[deed]
    pub fn release_refund(world: &World<Till>, req: ReleaseRefund) -> Result<(), Refuse> {
        let r = world.require(Refund::key(req.refund), Refuse::NotFound)?;
        world.ensure(!r.released, Refuse::Released)?;
        world.update(r, |r| r.released.set(true));
        Ok(())
    }

    #[deed]
    pub fn cancel_refund(world: &World<Till>, req: ReleaseRefund) -> Result<(), Refuse> {
        let r = world.require(Refund::key(req.refund), Refuse::NotFound)?;
        world.ensure(!r.released, Refuse::Released)?;
        world.delete(r);
        Ok(())
    }

    app! {
        pub Till {
            kinds: [Refund],
            deeds: [request_refund, release_refund, cancel_refund],
        }
    }
}

/// A composite key whose first column is the group (`#[key] #[group] account_id, #[key] starts_at`):
/// periods opened one at a time or in a batch under the account's group lock, and stretched by key.
mod periods {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Ledger;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AccountId(pub String);

    #[kind(in = Ledger, stored_as = "periods", ids = natural)]
    pub struct Period {
        #[key]
        #[group]
        pub account_id: AccountId,
        #[key]
        pub starts_at: i64,
        pub length: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Full,
        NotFound,
        Short,
    }

    #[derive(Request)]
    pub struct OpenPeriod {
        pub account: AccountId,
        pub starts_at: i64,
        pub length: i64,
    }

    #[deed]
    pub fn open_period(world: &World<Ledger>, req: OpenPeriod) -> Result<(), Refuse> {
        let g = world.lock(Period::group(req.account));
        world.ensure(g.len() < 12, Refuse::Full)?;
        world.insert(Period::new().account_id(req.account).starts_at(req.starts_at).length(req.length));
        Ok(())
    }

    #[derive(Item)]
    pub struct NewPeriod {
        pub starts_at: i64,
        pub length: i64,
    }

    #[derive(Request)]
    pub struct OpenPeriods {
        pub account: AccountId,
        pub periods: Vec<NewPeriod>,
    }

    #[deed]
    pub fn open_periods(world: &World<Ledger>, req: OpenPeriods) -> Result<(), Refuse> {
        let g = world.lock(Period::group(req.account));
        world.ensure(g.is_empty(), Refuse::Full)?;
        for p in req.periods {
            world.insert(Period::new().account_id(req.account).starts_at(p.starts_at).length(p.length));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct StretchPeriod {
        pub account: AccountId,
        pub starts_at: i64,
        pub length: i64,
    }

    #[deed]
    pub fn stretch_period(world: &World<Ledger>, req: StretchPeriod) -> Result<(), Refuse> {
        let p = world.require(Period::key(req.account, req.starts_at), Refuse::NotFound)?;
        world.ensure(p.length <= req.length, Refuse::Short)?;
        world.update(p, |p| p.length.set(req.length));
        Ok(())
    }

    app! {
        pub Ledger {
            kinds: [Period],
            deeds: [open_period, open_periods, stretch_period],
        }
    }
}

/// A plan renamed under a `#[unique] name` check and the whole kind's lock, beside deeds that
/// highlight or delete a plan under the whole kind's lock.
mod plans {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Shelf;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct PlanId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct PlanName(pub String);

    #[kind(in = Shelf, stored_as = "plans", ids = natural)]
    pub struct Plan {
        #[key]
        pub id: PlanId,
        #[unique]
        pub name: PlanName,
        pub highlighted: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
        Taken,
        TooMany,
    }

    #[derive(Request)]
    pub struct UpdatePlan {
        pub plan: PlanId,
        pub name: PlanName,
    }

    #[deed]
    pub fn update_plan(world: &World<Shelf>, req: UpdatePlan) -> Result<(), Refuse> {
        let all = world.lock(Plan::all());
        let p = all.filter(|p| p.id == req.plan).one().ok_or(Refuse::NotFound)?;
        world.ensure(!all.any(|p| p.name == req.name && p.id != req.plan), Refuse::Taken)?;
        world.update(p, |p| p.name.set(req.name));
        Ok(())
    }

    #[derive(Request)]
    pub struct OnePlan {
        pub plan: PlanId,
    }

    #[deed]
    pub fn highlight_plan(world: &World<Shelf>, req: OnePlan) -> Result<(), Refuse> {
        let all = world.lock(Plan::all());
        let p = all.filter(|p| p.id == req.plan).one().ok_or(Refuse::NotFound)?;
        world.ensure(!all.any(|p| p.highlighted && p.id != req.plan), Refuse::TooMany)?;
        world.update(p, |p| p.highlighted.set(true));
        Ok(())
    }

    #[deed]
    pub fn delete_plan(world: &World<Shelf>, req: OnePlan) -> Result<(), Refuse> {
        let all = world.lock(Plan::all());
        let _p = all.filter(|p| p.id == req.plan).one().ok_or(Refuse::NotFound)?;
        world.delete(Plan::key(req.plan));
        Ok(())
    }

    app! {
        pub Shelf {
            kinds: [Plan],
            deeds: [update_plan, highlight_plan, delete_plan],
        }
    }
}

/// A media item deleted only where no listing names it, checked under the listings' whole kind held
/// shared, beside deeds that insert, repoint and delete listings.
mod media {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Catalog;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct MediaId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ListingId(pub String);

    #[kind(in = Catalog, stored_as = "media", ids = natural)]
    pub struct Media {
        #[key]
        pub id: MediaId,
        pub size: i64,
    }

    #[kind(in = Catalog, stored_as = "listings", ids = natural)]
    pub struct Listing {
        #[key]
        pub id: ListingId,
        pub media_id: Option<MediaId>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
        InUse,
    }

    #[derive(Request)]
    pub struct DeleteMedia {
        pub media: MediaId,
    }

    #[deed]
    pub fn delete_media(world: &World<Catalog>, req: DeleteMedia) -> Result<(), Refuse> {
        let listings = world.lock_shared(Listing::all());
        world.ensure(!listings.any(|l| l.media_id == Some(req.media)), Refuse::InUse)?;
        let m = world.require(Media::key(req.media), Refuse::NotFound)?;
        world.delete(m);
        Ok(())
    }

    #[derive(Request)]
    pub struct CreateListing {
        pub listing: ListingId,
        pub media: MediaId,
    }

    #[deed]
    pub fn create_listing(world: &World<Catalog>, req: CreateListing) -> Result<(), Refuse> {
        world.insert(Listing::new().id(req.listing).media_id(Some(req.media)));
        Ok(())
    }

    #[deed]
    pub fn set_listing_media(world: &World<Catalog>, req: CreateListing) -> Result<(), Refuse> {
        let l = world.require(Listing::key(req.listing), Refuse::NotFound)?;
        world.update(l, |l| l.media_id.set(Some(req.media)));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteListing {
        pub listing: ListingId,
    }

    #[deed]
    pub fn delete_listing(world: &World<Catalog>, req: DeleteListing) -> Result<(), Refuse> {
        let l = world.require(Listing::key(req.listing), Refuse::NotFound)?;
        world.delete(l);
        Ok(())
    }

    app! {
        pub Catalog {
            kinds: [Media, Listing],
            deeds: [delete_media, create_listing, set_listing_media, delete_listing],
        }
    }
}

/// A session started from a template's items, each joined to its question by key (`perRow`, held
/// shared), beside deeds that edit a question by key and create questions in a batch.
mod sessions {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct QuestionId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TemplateId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ItemId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SessionId(pub String);

    #[kind(in = Desk, stored_as = "questions", ids = natural)]
    pub struct Question {
        #[key]
        pub id: QuestionId,
        pub answer_ver: i64,
    }

    #[kind(in = Desk, stored_as = "template_items", ids = natural)]
    pub struct TemplateItem {
        #[key]
        pub id: ItemId,
        #[group]
        pub template_id: TemplateId,
        #[reference(to = Question)]
        pub question_id: QuestionId,
    }

    #[kind(in = Desk, stored_as = "session_items", ids = natural)]
    pub struct SessionItem {
        #[key]
        pub id: ItemId,
        pub session_id: SessionId,
        pub answer_ver: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Empty,
        NotFound,
    }

    #[derive(Request)]
    pub struct StartSession {
        pub template: TemplateId,
        pub session: SessionId,
    }

    #[deed]
    pub fn start_session(world: &World<Desk>, req: StartSession) -> Result<(), Refuse> {
        let items = world.lock_shared(TemplateItem::group(req.template));
        world.ensure(!items.is_empty(), Refuse::Empty)?;
        world.insert_each_joined(items.all(), |it| Question::key(it.question_id), |it, q| SessionItem::new().id(it.id).session_id(req.session).answer_ver(q.answer_ver));
        Ok(())
    }

    #[derive(Request)]
    pub struct EditQuestion {
        pub question: QuestionId,
        pub answer_ver: i64,
    }

    #[deed]
    pub fn edit_question(world: &World<Desk>, req: EditQuestion) -> Result<(), Refuse> {
        let q = world.require(Question::key(req.question), Refuse::NotFound)?;
        world.update(q, |q| q.answer_ver.set(req.answer_ver));
        Ok(())
    }

    #[derive(Request)]
    pub struct OneQuestion {
        pub question: QuestionId,
    }

    /// Holds its question shared, then writes it.
    #[deed]
    pub fn bump_question(world: &World<Desk>, req: OneQuestion) -> Result<(), Refuse> {
        let q = world.lock_shared(Question::key(req.question)).ok_or(Refuse::NotFound)?;
        world.update(q, |q| q.answer_ver += 1);
        Ok(())
    }

    #[deed]
    pub fn create_question(world: &World<Desk>, req: OneQuestion) -> Result<(), Refuse> {
        world.insert(Question::new().id(req.question).answer_ver(0));
        Ok(())
    }

    #[derive(Request)]
    pub struct CopyQuestion {
        pub from: QuestionId,
        pub to: QuestionId,
    }

    /// Reads one question by key and inserts another from it.
    #[deed]
    pub fn copy_question(world: &World<Desk>, req: CopyQuestion) -> Result<(), Refuse> {
        let q = world.require(Question::key(req.from), Refuse::NotFound)?;
        world.ensure(q.answer_ver > 0, Refuse::Empty)?;
        world.insert(Question::new().id(req.to).answer_ver(q.answer_ver));
        Ok(())
    }

    #[derive(Item)]
    pub struct NewQuestion {
        pub id: QuestionId,
    }

    #[derive(Request)]
    pub struct CreateQuestions {
        pub questions: Vec<NewQuestion>,
    }

    #[deed]
    pub fn create_questions(world: &World<Desk>, req: CreateQuestions) -> Result<(), Refuse> {
        for q in req.questions {
            world.insert(Question::new().id(q.id).answer_ver(0));
        }
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Question, TemplateItem, SessionItem],
            deeds: [start_session, edit_question, bump_question, create_question, copy_question, create_questions],
        }
    }
}

/// No lock of kind `k0` in `name`'s whole design names the grouping over exactly the key columns
/// `key` (`byFields([0])`): such a lock is the key lock (`byKey`), never a second grouping beside it.
fn no_key_columns_grouping(name: &str, key: &str) {
    if no_checker() {
        return;
    }
    let whole = std::fs::read_to_string(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name).join("whole.miq")).unwrap();
    let decl = whole.lines().find(|l| l.trim_start().starts_with("granularities:")).expect("k0's groupings");
    let gs: Vec<&str> = decl.split_once('[').unwrap().1.trim_end_matches(']').split(", by").collect();
    let Some(g) = gs.iter().position(|g| g.trim_start_matches("by") == format!("Fields([{key}])")) else { return };
    assert!(!whole.contains(&format!("lock a0 k0 g{g} ")), "{name}: a lock on byFields([{key}]) beside byKey:\n{whole}");
}

/// An insert under its group's lock, a release by key and a delete by key (`Refund`, `#[group]
/// #[unique] payment_id`): no `groupOf` names the inserted record, and the inserted key's lock is
/// the key lock, not `byFields([id])` beside it.
#[test]
fn an_insert_under_its_group_and_a_key_writer_are_well_formed() {
    passes("wf-refunds", &refunds::Till::catalog(), &refunds::Till::deployment(), &["request_refund", "release_refund", "cancel_refund"]);
    no_key_columns_grouping("wf-refunds", "0");
}

/// A composite key whose first column is the group (`Period`), inserted one at a time and in a
/// batch under the group's lock, and set by key: no lock on `byFields([0, 1])` beside `byKey`.
#[test]
fn a_composite_key_lock_is_the_key_lock() {
    passes("wf-periods", &periods::Ledger::catalog(), &periods::Ledger::deployment(), &["open_period", "open_periods", "stretch_period"]);
    no_key_columns_grouping("wf-periods", "0, 1");
}

/// A `#[unique] name` check under the whole kind's lock (`Plan`), beside deeds that set another
/// field or delete a plan by key.
#[test]
fn a_unique_name_check_beside_whole_kind_writers() {
    passes("wf-plans", &plans::Shelf::catalog(), &plans::Shelf::deployment(), &["update_plan", "highlight_plan", "delete_plan"]);
}

/// A whole kind held shared (`world.lock_shared(Listing::all())`): every insert, set and delete of
/// a listing takes the whole kind exclusively (a shared lock excludes only an exclusive one).
#[test]
fn a_whole_kind_held_shared_beside_its_writers() {
    passes("wf-media", &media::Catalog::catalog(), &media::Catalog::deployment(), &["delete_media", "create_listing", "set_listing_media", "delete_listing"]);
}

/// A group held exclusively (`!g.is_empty()`), then filtered by key inside the same group, beside
/// a writer that bulk-deletes open records in that group and inserts a new one: the coarser
/// `[owner]` lock subsumes `[id, owner]`.
mod attempts {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Arena;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OwnerId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AttemptId(pub String);

    #[kind(in = Arena, stored_as = "attempts", ids = natural)]
    pub struct Attempt {
        #[key]
        pub id: AttemptId,
        #[group]
        pub owner_id: OwnerId,
        pub done: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
    }

    #[derive(Request)]
    pub struct StartAttempt {
        pub owner: OwnerId,
        pub attempt: AttemptId,
    }

    #[deed]
    pub fn start_attempt(world: &World<Arena>, req: StartAttempt) -> Result<(), Refuse> {
        let g = world.lock(Attempt::group(req.owner));
        world.delete(g.filter(|a| !a.done));
        world.insert(Attempt::new().id(req.attempt).owner_id(req.owner).done(false));
        Ok(())
    }

    #[deed]
    pub fn finish_attempt(world: &World<Arena>, req: StartAttempt) -> Result<(), Refuse> {
        let g = world.lock(Attempt::group(req.owner));
        world.ensure(!g.is_empty(), Refuse::NotFound)?;
        let a = g.filter(|a| a.id == req.attempt).one().ok_or(Refuse::NotFound)?;
        world.update(a, |a| a.done.set(true));
        Ok(())
    }

    app! {
        pub Arena {
            kinds: [Attempt],
            deeds: [start_attempt, finish_attempt],
        }
    }
}

/// A joined read held per row, shared (`perRow`, `start_session`), beside writers of the joined
/// kind: one of them reads a question by key and inserts another (`copy_question`); it holds the
/// read record exclusively, so no shared lock of a writer stops the `perRow` lock covering
/// (`hasSharedWriter`).
#[test]
fn a_joined_per_row_read_beside_key_writers() {
    passes("wf-sessions", &sessions::Desk::catalog(), &sessions::Desk::deployment(), &["start_session", "edit_question", "bump_question", "create_question", "copy_question", "create_questions"]);
}

/// A group holder (`[owner]`) that also filters the same group by key (`[id, owner]`) subsumes the
/// narrower `[id, owner]` lock, so a writer bulk-deleting under `[owner]` does not owe `[id, owner]`.
#[test]
fn a_group_holder_subsumes_narrower_filtered_read_in_group() {
    passes("wf-attempts", &attempts::Arena::catalog(), &attempts::Arena::deployment(), &["start_attempt", "finish_attempt"]);
}

