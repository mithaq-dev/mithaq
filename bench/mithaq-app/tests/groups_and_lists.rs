//! Phase 3B: `#[opaque]` unique lookups (K2), ordered top-N writes (B4), request lists and bulk
//! sources (5.4), and `world.snapshot` with accepted anomalies (5.5), each exported by the real
//! planner and checked by the real `mithaq-check`.

use mithaq::prelude::*;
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
// K2: a unique over an `#[opaque]` function (B1-opaque): coupons by their folded code
// ===========================================================================

mod coupons {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Shop;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct CouponId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoCoupon,
        Taken,
    }

    /// A code as the shop compares it: case does not matter.
    #[opaque]
    pub fn fold_code(code: &str) -> String {
        code.to_lowercase()
    }

    #[kind(in = Shop, stored_as = "coupons", ids = fresh)]
    #[unique(by = fold_code(code))]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Coupon {
        #[key]
        pub id: CouponId,
        pub code: String,
        pub active: bool,
    }

    #[derive(Request)]
    pub struct CreateCoupon {
        pub coupon: CouponId,
        pub code: String,
    }

    #[deed]
    pub fn create_coupon(world: &World<Shop>, req: CreateCoupon) -> Result<(), Refuse> {
        world.ensure(world.get(Coupon::by_code(req.code)).is_none(), Refuse::Taken)?;
        world.insert(Coupon::new().id(req.coupon).code(req.code).active(true));
        Ok(())
    }

    #[derive(Request)]
    pub struct CheckCoupon {
        pub code: String,
    }

    #[deed]
    pub fn check_coupon(world: &World<Shop>, req: CheckCoupon) -> Result<bool, Refuse> {
        let c = world.require(Coupon::by_code(req.code), Refuse::NoCoupon)?;
        Ok(c.active)
    }

    #[derive(Request)]
    pub struct UpdateCouponByCode {
        pub code: String,
        pub active: bool,
    }

    #[deed]
    pub fn update_coupon_by_code(world: &World<Shop>, req: UpdateCouponByCode) -> Result<(), Refuse> {
        let c = world.require(Coupon::by_code(req.code), Refuse::NoCoupon)?;
        world.update(c, |c| c.active.set(req.active));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteCouponByCode {
        pub code: String,
    }

    #[deed]
    pub fn delete_coupon_by_code(world: &World<Shop>, req: DeleteCouponByCode) -> Result<(), Refuse> {
        let c = world.require(Coupon::filter(|c| fold_code(c.code) == fold_code(req.code)).first(), Refuse::NoCoupon)?;
        world.delete(c);
        Ok(())
    }

    /// The scan-write form: every coupon whose folded code matches, deleted where it stands.
    #[deed]
    pub fn retire_code(world: &World<Shop>, req: DeleteCouponByCode) -> Result<(), Refuse> {
        world.delete(Coupon::filter(|c| fold_code(c.code) == fold_code(req.code)));
        Ok(())
    }

    app! {
        pub Shop {
            kinds: [Coupon],
            deeds: [create_coupon, check_coupon, update_coupon_by_code, delete_coupon_by_code, retire_code],
        }
    }
}

#[test]
fn k2_opaque_unique_lookup_then_write_passes() {
    let (deeds, whole, ex) = export_and_check("K2 opaque", &coupons::Shop::catalog(), &coupons::Shop::deployment());
    eprintln!("K2 opaque: mithaq-check deeds {deeds} ok, whole {whole} ok");
    assert_eq!((deeds, whole), (5, 1));
    assert!(ex.whole.contains("byFn"), "the unique's group is by the function:\n{}", ex.whole);
}

#[tokio::test]
async fn k2_opaque_unique_runs() -> Result<(), Fault> {
    use coupons::*;
    let app = Shop::in_memory();
    let id = |s: &str| CouponId(s.into());
    assert_eq!(app.run(create_coupon, CreateCoupon { coupon: id("c1"), code: "Spring".into() }).await?, Ok(()));
    assert_eq!(app.run(create_coupon, CreateCoupon { coupon: id("c2"), code: "SPRING".into() }).await?, Err(Refuse::Taken));
    assert_eq!(app.run(check_coupon, CheckCoupon { code: "spring".into() }).await?, Ok(true));
    assert_eq!(app.run(update_coupon_by_code, UpdateCouponByCode { code: "sPring".into(), active: false }).await?, Ok(()));
    assert_eq!(app.run(check_coupon, CheckCoupon { code: "SPRING".into() }).await?, Ok(false));
    assert_eq!(app.run(delete_coupon_by_code, DeleteCouponByCode { code: "spring".into() }).await?, Ok(()));
    assert_eq!(app.run(check_coupon, CheckCoupon { code: "spring".into() }).await?, Err(Refuse::NoCoupon));
    Ok(())
}

// ===========================================================================
// B4: ordered top-N writes, beside competing inserters and re-rankers
// ===========================================================================

mod jobs {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Queue;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct JobId(pub String);
    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct QueueId(pub i64);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoJob,
    }

    #[kind(in = Queue, stored_as = "jobs", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Job {
        #[key]
        pub id: JobId,
        #[group]
        pub queue: QueueId,
        pub rank: i64,
        pub done: bool,
    }

    #[derive(Request)]
    pub struct AddJob {
        pub job: JobId,
        pub queue: QueueId,
        pub rank: i64,
    }

    #[deed]
    pub fn add_job(world: &World<Queue>, req: AddJob) -> Result<(), Refuse> {
        world.insert(Job::new().id(req.job).queue(req.queue).rank(req.rank).done(false));
        Ok(())
    }

    #[derive(Request)]
    pub struct Rerank {
        pub job: JobId,
        pub rank: i64,
    }

    #[deed]
    pub fn rerank(world: &World<Queue>, req: Rerank) -> Result<(), Refuse> {
        let job = world.require(Job::key(req.job), Refuse::NoJob)?;
        world.update(job, |j| j.rank.set(req.rank));
        Ok(())
    }

    #[derive(Request)]
    pub struct OfQueue {
        pub queue: QueueId,
    }

    /// The first open job by rank, marked done: "first by order".
    #[deed]
    pub fn finish_first(world: &World<Queue>, req: OfQueue) -> Result<(), Refuse> {
        let first = world.require(Job::filter(|j| j.queue == req.queue && !j.done).order_by(Job::rank).first(), Refuse::NoJob)?;
        world.update(first, |j| j.done.set(true));
        Ok(())
    }

    /// The three best-ranked open jobs, deleted.
    #[deed]
    pub fn delete_top_n(world: &World<Queue>, req: OfQueue) -> Result<(), Refuse> {
        world.delete(Job::filter(|j| j.queue == req.queue && !j.done).order_by(Job::rank).limit(3));
        Ok(())
    }

    /// The two best-ranked open jobs, marked done.
    #[deed]
    pub fn finish_top_two(world: &World<Queue>, req: OfQueue) -> Result<(), Refuse> {
        world.update(Job::filter(|j| j.queue == req.queue && !j.done).order_by(Job::rank).limit(2), |j| j.done.set(true));
        Ok(())
    }

    app! {
        pub Queue {
            kinds: [Job],
            deeds: [add_job, rerank, finish_first, delete_top_n, finish_top_two],
        }
    }
}

#[test]
fn b4_top_n_writes_pass() {
    let (deeds, whole, ex) = export_and_check("B4 top-n", &jobs::Queue::catalog(), &jobs::Queue::deployment());
    eprintln!("B4 top-n: mithaq-check deeds {deeds} ok, whole {whole} ok");
    assert_eq!((deeds, whole), (5, 1));
    // the probed form: each pick a carried key under the group's lock, never a write over `limit`
    assert!(ex.whole.contains("groupOfTarget"), "{}", ex.whole);
    assert!(!ex.whole.contains("where limit"), "{}", ex.whole);
}

#[tokio::test]
async fn b4_top_n_writes_run() -> Result<(), Fault> {
    use jobs::*;
    let app = Queue::in_memory();
    let add = |j: &str, q, rank| AddJob { job: JobId(j.into()), queue: QueueId(q), rank };
    for (j, rank) in [("a", 5), ("b", 1), ("c", 3), ("d", 4), ("e", 2)] {
        assert_eq!(app.run(add_job, add(j, 1, rank)).await?, Ok(()));
    }
    // b (1) and e (2) done, then a re-ranked first
    assert_eq!(app.run(finish_top_two, OfQueue { queue: QueueId(1) }).await?, Ok(()));
    assert_eq!(app.run(rerank, Rerank { job: JobId("a".into()), rank: 0 }).await?, Ok(()));
    // the three best open: a (0), c (3), d (4)
    assert_eq!(app.run(delete_top_n, OfQueue { queue: QueueId(1) }).await?, Ok(()));
    assert_eq!(app.run(finish_first, OfQueue { queue: QueueId(1) }).await?, Err(Refuse::NoJob));
    assert_eq!(app.run(rerank, Rerank { job: JobId("a".into()), rank: 9 }).await?, Err(Refuse::NoJob));
    assert_eq!(app.run(rerank, Rerank { job: JobId("b".into()), rank: 9 }).await?, Ok(()));
    // fewer than three: the ones there are
    assert_eq!(app.run(add_job, add("f", 2, 7)).await?, Ok(()));
    assert_eq!(app.run(delete_top_n, OfQueue { queue: QueueId(2) }).await?, Ok(()));
    assert_eq!(app.run(rerank, Rerank { job: JobId("f".into()), rank: 1 }).await?, Err(Refuse::NoJob));
    assert_eq!(app.run(delete_top_n, OfQueue { queue: QueueId(2) }).await?, Ok(()));
    Ok(())
}

// ===========================================================================
// 5.4: a batch over a request list (`clear_lines`) and a group replaced by a list (`replace_items`)
// ===========================================================================

mod store {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Store;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct EntryId(pub String);
    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ShelfId(pub i64);
    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ListingId(pub i64);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoEntry,
        NoShelf,
        Stale,
    }

    #[kind(in = Store, stored_as = "entries", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Entry {
        #[key]
        pub id: EntryId,
        pub mark: i64,
    }

    #[kind(in = Store, stored_as = "shelves")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Shelf {
        #[key]
        pub id: ShelfId,
        pub version: i64,
    }

    #[kind(in = Store, stored_as = "listings", ids = natural)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Listing {
        #[key]
        pub id: ListingId,
        #[owner]
        #[reference(to = Shelf, enforced)]
        pub shelf: ShelfId,
        pub item: String,
        pub place: i64,
    }

    #[derive(Item)]
    pub struct Line {
        pub entry: EntryId,
        pub mark: i64,
    }

    #[derive(Request)]
    pub struct ClearLines {
        pub lines: Vec<Line>,
    }

    /// Each listed entry that still holds its line's mark, deleted.
    #[deed]
    pub fn clear_lines(world: &World<Store>, req: ClearLines) -> Result<(), Refuse> {
        for line in req.lines {
            world.delete(Entry::filter(|e| e.id == line.entry && e.mark == line.mark));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct MarkEntry {
        pub entry: EntryId,
        pub mark: i64,
    }

    #[deed]
    pub fn mark_entry(world: &World<Store>, req: MarkEntry) -> Result<(), Refuse> {
        let e = world.require(Entry::key(req.entry), Refuse::NoEntry)?;
        world.update(e, |e| e.mark.set(req.mark));
        Ok(())
    }

    #[derive(Request)]
    pub struct AddEntry {
        pub entry: EntryId,
        pub mark: i64,
    }

    #[deed]
    pub fn add_entry(world: &World<Store>, req: AddEntry) -> Result<(), Refuse> {
        world.insert(Entry::new().id(req.entry).mark(req.mark));
        Ok(())
    }

    #[derive(Item)]
    pub struct Item {
        pub id: ListingId,
        pub item: String,
        pub place: i64,
    }

    #[derive(Request)]
    pub struct ReplaceItems {
        pub shelf: ShelfId,
        pub version: i64,
        pub items: Vec<Item>,
    }

    /// A list in place of a shelf's listings, if the caller saw the current version.
    #[deed]
    pub fn replace_items(world: &World<Store>, req: ReplaceItems) -> Result<(), Refuse> {
        let shelf = world.lock(Shelf::key(req.shelf)).ok_or(Refuse::NoShelf)?;
        world.ensure(shelf.version == req.version, Refuse::Stale)?;
        let listings = shelf.owned::<Listing>();
        listings.replace_with(req.items, |x| Listing::new().id(x.id).item(x.item).place(x.place));
        world.update(shelf, |s| s.version += 1);
        Ok(())
    }

    #[kind(in = Store, stored_as = "archived", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Archived {
        #[key]
        pub id: EntryId,
        pub mark: i64,
    }

    #[derive(Request)]
    pub struct AddEntries {
        pub lines: Vec<Line>,
    }

    /// One entry per line (a list source).
    #[deed]
    pub fn add_entries(world: &World<Store>, req: AddEntries) -> Result<(), Refuse> {
        world.insert_each(req.lines, |l| Entry::new().id(l.entry).mark(l.mark));
        Ok(())
    }

    /// Each line's entry at its mark, whatever was there.
    #[deed]
    pub fn put_entries(world: &World<Store>, req: AddEntries) -> Result<(), Refuse> {
        world.put_each(req.lines, |l| Entry::new().id(l.entry).mark(l.mark));
        Ok(())
    }

    #[derive(Request)]
    pub struct Archive {
        pub mark: i64,
    }

    /// A copy of every entry with a mark (a selection source).
    #[deed]
    pub fn archive(world: &World<Store>, req: Archive) -> Result<(), Refuse> {
        world.insert_each(world.get(Entry::filter(|e| e.mark == req.mark)), |e| Archived::new().id(e.id).mark(e.mark));
        Ok(())
    }

    #[derive(Request)]
    pub struct ShelfSize {
        pub shelf: ShelfId,
    }

    #[deed]
    pub fn shelf_size(world: &World<Store>, req: ShelfSize) -> Result<i64, Refuse> {
        let shelf = world.lock(Shelf::key(req.shelf)).ok_or(Refuse::NoShelf)?;
        Ok(shelf.owned::<Listing>().all().len())
    }

    app! {
        pub Store {
            kinds: [Entry, Shelf, Listing, Archived],
            deeds: [clear_lines, mark_entry, add_entry, replace_items, add_entries, put_entries, archive, shelf_size],
        }
    }
}

/// `insert_each` from a selection, checked beside a by-key writer of the field it selects on.
mod archive_store {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Arch;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct EntryId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoEntry,
    }

    #[kind(in = Arch, stored_as = "entries", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Entry {
        #[key]
        pub id: EntryId,
        pub mark: i64,
    }

    #[kind(in = Arch, stored_as = "archived", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Archived {
        #[key]
        pub id: EntryId,
        pub mark: i64,
    }

    #[derive(Request)]
    pub struct MarkEntry {
        pub entry: EntryId,
        pub mark: i64,
    }

    #[deed]
    pub fn mark_entry(world: &World<Arch>, req: MarkEntry) -> Result<(), Refuse> {
        let e = world.require(Entry::key(req.entry), Refuse::NoEntry)?;
        world.update(e, |e| e.mark.set(req.mark));
        Ok(())
    }

    #[derive(Request)]
    pub struct Archive {
        pub mark: i64,
    }

    /// A copy of every entry with a mark (a selection source).
    #[deed]
    pub fn archive(world: &World<Arch>, req: Archive) -> Result<(), Refuse> {
        world.insert_each(world.get(Entry::filter(|e| e.mark == req.mark)), |e| Archived::new().id(e.id).mark(e.mark));
        Ok(())
    }

    app! {
        pub Arch {
            kinds: [Entry, Archived],
            deeds: [mark_entry, archive],
        }
    }
}

#[test]
fn s5_4_lists_and_bulk_sources_pass() {
    // the list sources: every deed but `archive`, a selection source, checked apart
    let cat = store::Store::catalog();
    let dep = store::Store::deployment();
    // with `archive` in the design, its lock on the mark's group is met per item: `clear_lines`
    // and `add_entries` take `perItem(lines, [mark]) shared intent` (an intent lock per item, well
    // formed since Lean `0d6d02e`). `put_entries` is still refused `writerNotLocked` against
    // `archive`'s lock 0 (deed 6): its upsert's update arm writes a stored record, which an intent
    // lock per item does not credit.
    let ex = cat.with_registry(|| mithaq_cli::export(&cat, &dep)).unwrap_or_else(|e| panic!("5.4 store: export: {e:#?}"));
    let checker = mithaq_cli::checker_path().expect("mithaq-check (lean/.lake/build/bin)");
    let answer = mithaq_cli::check_batch(&checker, &ex.whole).expect("mithaq-check runs").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, ex.deeds.len());
    let refused: Vec<(&str, Vec<String>)> = ex.deeds.iter().zip(&by_deed).filter(|(_, rs)| !rs.is_empty()).map(|(d, rs)| (d.as_str(), rs.iter().map(|r| format!("{} {}", r["lack"]["name"].as_str().unwrap_or("?"), r["item"]["detail"].as_str().unwrap_or("?"))).collect())).collect();
    let against_archive = || vec!["writerNotLocked 6.0".to_string()];
    assert_eq!(refused, [("put_entries", against_archive())]);
    assert!(ex.whole.lines().any(|l| l.trim_start().starts_with("lock ") && l.contains(" perItem(") && l.ends_with(" shared intent")), "an intent lock per item:\n{}", ex.whole);
    assert!(rest.is_empty(), "{rest:?}");
    let mut lists = store::Store::catalog();
    lists.deeds.retain(|d| d.name != "archive");
    let (deeds, whole, ex) = export_and_check("5.4 lists", &lists, &dep);
    eprintln!("5.4 lists: mithaq-check whole (7 list-source deeds): {deeds} deeds ok, {whole} design ok");
    assert_eq!((deeds, whole), (7, 1));
    assert!(ex.whole.contains("each"), "{}", ex.whole);
}

#[test]
fn s5_4_insert_each_from_a_selection_passes() {
    let (deeds, whole, _) = export_and_check("5.4 archive", &archive_store::Arch::catalog(), &archive_store::Arch::deployment());
    eprintln!("5.4 insert_each from a selection: mithaq-check deeds {deeds} ok, whole {whole} ok");
    assert_eq!((deeds, whole), (2, 1));
}

#[tokio::test]
async fn s5_4_lists_and_bulk_sources_run() -> Result<(), Fault> {
    use store::*;
    let app = Store::in_memory().with(Seed::new().put(Shelf { id: ShelfId(1), version: 0 }));
    let line = |e: i64, mark| Line { entry: EntryId(e.to_string()), mark };
    assert_eq!(app.run(add_entries, AddEntries { lines: vec![line(1, 5), line(2, 7), line(3, 1)] }).await?, Ok(()));
    assert_eq!(app.run(mark_entry, MarkEntry { entry: EntryId("2".into()), mark: 9 }).await?, Ok(()));
    // entry 2 was marked again since it was listed: kept; entry 1 cleared; entry 4 absent
    assert_eq!(app.run(clear_lines, ClearLines { lines: vec![line(1, 5), line(2, 7), line(4, 0)] }).await?, Ok(()));
    assert_eq!(app.run(mark_entry, MarkEntry { entry: EntryId("1".into()), mark: 0 }).await?, Err(Refuse::NoEntry));
    assert_eq!(app.run(mark_entry, MarkEntry { entry: EntryId("2".into()), mark: 9 }).await?, Ok(()));
    assert_eq!(app.run(put_entries, AddEntries { lines: vec![line(1, 9), line(3, 9)] }).await?, Ok(()));
    assert_eq!(app.run(archive, Archive { mark: 9 }).await?, Ok(()));
    assert_eq!(app.run(clear_lines, ClearLines { lines: vec![line(1, 9), line(2, 9), line(3, 9)] }).await?, Ok(()));
    for e in 1..=3 {
        assert_eq!(app.run(mark_entry, MarkEntry { entry: EntryId(e.to_string()), mark: 0 }).await?, Err(Refuse::NoEntry));
    }
    let item = |id, place| Item { id: ListingId(id), item: format!("i{id}"), place };
    let replace = |version, items| ReplaceItems { shelf: ShelfId(1), version, items };
    assert_eq!(app.run(replace_items, replace(0, vec![item(1, 1), item(2, 2)])).await?, Ok(()));
    assert_eq!(app.run(shelf_size, ShelfSize { shelf: ShelfId(1) }).await?, Ok(2));
    assert_eq!(app.run(replace_items, replace(0, vec![item(3, 1)])).await?, Err(Refuse::Stale));
    assert_eq!(app.run(replace_items, replace(1, vec![item(3, 1)])).await?, Ok(()));
    assert_eq!(app.run(shelf_size, ShelfSize { shelf: ShelfId(1) }).await?, Ok(1));
    Ok(())
}

// ===========================================================================
// 5.5: a tolerated stale copy (`world.snapshot`), and the optional copy (K3)
// ===========================================================================

mod orders {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Plans;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct PlanId(pub i64);
    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AccountId(pub i64);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct OrderId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoPlan,
    }

    #[kind(in = Plans, stored_as = "plans")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Plan {
        #[key]
        pub id: PlanId,
        pub title: String,
        pub price: i64,
        pub note: Option<String>,
    }

    #[kind(in = Plans, stored_as = "accounts")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        pub name: String,
    }

    #[kind(in = Plans, stored_as = "orders", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        #[reference(to = Account, enforced)]
        pub buyer: AccountId,
        #[reference(to = Plan, enforced)]
        pub plan_id: PlanId,
        pub amount: i64,
        pub title: String,
        pub note: Option<String>,
    }

    #[derive(Request)]
    pub struct CheckoutOrder {
        pub order: OrderId,
        pub buyer: AccountId,
        pub plan: PlanId,
    }

    #[derive(Answer, Debug, PartialEq, Eq)]
    pub struct Ordered {
        pub amount: i64,
    }

    #[deed]
    pub fn checkout_order(world: &World<Plans>, req: CheckoutOrder) -> Result<Ordered, Refuse> {
        let plan = world.snapshot(Plan::key(req.plan), "an order keeps the terms it saw").ok_or(Refuse::NoPlan)?;
        world.insert(Order::new().id(req.order).buyer(req.buyer).plan_id(req.plan).amount(plan.price).title(plan.title).note(plan.note));
        Ok(rec!(Ordered { amount: plan.price }))
    }

    #[derive(Request)]
    pub struct SetPlan {
        pub plan: PlanId,
        pub price: i64,
        pub title: String,
        pub note: Option<String>,
    }

    #[deed]
    pub fn set_plan(world: &World<Plans>, req: SetPlan) -> Result<(), Refuse> {
        let plan = world.require(Plan::key(req.plan), Refuse::NoPlan)?;
        world.update(plan, |p| {
            p.price.set(req.price);
            p.title.set(req.title);
            p.note.set(req.note);
        });
        Ok(())
    }

    /// The terms as read, kept: plain fields only, nothing answered from the plan.
    #[deed]
    pub fn quote_terms(world: &World<Plans>, req: CheckoutOrder) -> Result<(), Refuse> {
        let plan = world.snapshot(Plan::key(req.plan), "a quote keeps the terms it saw").ok_or(Refuse::NoPlan)?;
        world.insert(Order::new().id(req.order).buyer(req.buyer).plan_id(req.plan).amount(plan.price).title(plan.title));
        Ok(())
    }

    app! {
        pub Plans {
            kinds: [Plan, Account, Order],
            deeds: [checkout_order, set_plan, quote_terms],
        }
    }
}

#[test]
fn s5_5_snapshot_copy_passes() {
    let (deeds, whole, ex) = export_and_check("5.5 snapshot", &orders::Plans::catalog(), &orders::Plans::deployment());
    eprintln!("5.5 snapshot: mithaq-check deeds {deeds} ok, whole {whole} ok");
    assert_eq!((deeds, whole), (3, 1));
    assert!(ex.whole.contains("written"), "{}", ex.whole);
    // `miq check` lists the tolerances, and `--deny-anomalies Plan` fails on them
    let map = mithaq_planner::spans::SourceMap::from_json(&ex.spans).expect("spans.json");
    let (lines, denied) = mithaq_cli::anomaly_lines(&map.anomalies, &[]);
    eprintln!("{}", lines.join("\n"));
    assert_eq!(lines[0], "accepted anomalies:");
    assert_eq!(denied, 0);
    assert!(lines.iter().any(|l| l.contains("checkout_order: reads Plan (stale): \"an order keeps the terms it saw\"") && l.contains("groups_and_lists.rs:")), "{lines:#?}");
    assert!(lines.iter().any(|l| l.contains("quote_terms: writes Order.amount from Plan as read")), "{lines:#?}");
    assert!(!lines.iter().any(|l| l.contains("Order.note")), "an optional copy is validated, not tolerated: {lines:#?}");
    let (lines, denied) = mithaq_cli::anomaly_lines(&map.anomalies, &["Plan"]);
    assert!(denied > 0 && lines.last().unwrap().contains("--deny-anomalies"), "{lines:#?}");
    assert_eq!(mithaq_cli::anomaly_lines(&map.anomalies, &["Wallet"]).1, 0);
    // the export, for `miq check <dir> --deny-anomalies Plan`
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("plans");
    std::fs::create_dir_all(&dir).expect("a directory");
    for (f, text) in [("whole.miq", &ex.whole), ("names.txt", &ex.names), ("spans.json", &ex.spans)] {
        std::fs::write(dir.join(f), text).expect("written");
    }
}


// ===========================================================================
// K3: an optional field copied into an optional field, on every write path (probe P5)
// ===========================================================================

mod copies {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Copies;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct PlanId(pub i64);
    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CopyId(pub i64);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoPlan,
        NoCopy,
    }

    #[kind(in = Copies, stored_as = "plans")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Plan {
        #[key]
        pub id: PlanId,
        pub a: Option<String>,
        pub b: Option<String>,
        pub c: Option<String>,
        pub d: Option<String>,
        pub e: Option<String>,
    }

    #[kind(in = Copies, stored_as = "copies", ids = natural)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Copy {
        #[key]
        pub id: CopyId,
        pub a: Option<String>,
        pub b: Option<String>,
        pub c: Option<String>,
        pub d: Option<String>,
        pub e: Option<String>,
    }

    #[derive(Request)]
    pub struct FromPlan {
        pub plan: PlanId,
        pub copy: CopyId,
    }

    /// An insert copying five optional fields (more than the four the guard split before).
    #[deed]
    pub fn copy_five(world: &World<Copies>, req: FromPlan) -> Result<(), Refuse> {
        let p = world.require(Plan::key(req.plan), Refuse::NoPlan)?;
        world.insert(Copy::new().id(req.copy).a(p.a).b(p.b).c(p.c).d(p.d).e(p.e));
        Ok(())
    }

    /// A set of an optional field from an optional field.
    #[deed]
    pub fn copy_one(world: &World<Copies>, req: FromPlan) -> Result<(), Refuse> {
        let p = world.require(Plan::key(req.plan), Refuse::NoPlan)?;
        world.update(Copy::key(req.copy), |c| c.a.set(p.a));
        Ok(())
    }

    /// An upsert copying optional fields.
    #[deed]
    pub fn put_copy(world: &World<Copies>, req: FromPlan) -> Result<(), Refuse> {
        let p = world.require(Plan::key(req.plan), Refuse::NoPlan)?;
        world.put(Copy::new().id(req.copy).a(p.a).b(p.b));
        Ok(())
    }

    #[derive(Request)]
    pub struct SetPlan {
        pub plan: PlanId,
        pub a: Option<String>,
    }

    #[deed]
    pub fn set_plan(world: &World<Copies>, req: SetPlan) -> Result<(), Refuse> {
        let p = world.require(Plan::key(req.plan), Refuse::NoPlan)?;
        world.update(p, |p| p.a.set(req.a));
        Ok(())
    }

    app! {
        pub Copies {
            kinds: [Plan, Copy],
            deeds: [copy_five, copy_one, put_copy, set_plan],
        }
    }
}

#[test]
fn k3_optional_copies_are_guarded() {
    let (deeds, whole, _) = export_and_check("K3 copies", &copies::Copies::catalog(), &copies::Copies::deployment());
    eprintln!("K3 optional copies: mithaq-check deeds {deeds} ok, whole {whole} ok");
    assert_eq!((deeds, whole), (4, 1));
}

#[tokio::test]
async fn s5_5_snapshot_copy_runs() -> Result<(), Fault> {
    use orders::*;
    let app = Plans::in_memory().with(
        Seed::new()
            .put(Account { id: AccountId(1), name: "ada".into() })
            .put(Plan { id: PlanId(7), title: "basic".into(), price: 40, note: Some("monthly".into()) })
            .put(Plan { id: PlanId(8), title: "bare".into(), price: 10, note: None }),
    );
    let order = |o: &str, plan| CheckoutOrder { order: OrderId(o.into()), buyer: AccountId(1), plan: PlanId(plan) };
    assert_eq!(app.run(checkout_order, order("o1", 7)).await?, Ok(Ordered { amount: 40 }));
    assert_eq!(app.run(checkout_order, order("o2", 8)).await?, Ok(Ordered { amount: 10 }));
    assert_eq!(app.run(checkout_order, order("o3", 9)).await?, Err(Refuse::NoPlan));
    assert_eq!(app.run(set_plan, SetPlan { plan: PlanId(7), price: 50, title: "basic+".into(), note: None }).await?, Ok(()));
    assert_eq!(app.run(checkout_order, order("o4", 7)).await?, Ok(Ordered { amount: 50 }));
    assert_eq!(app.run(quote_terms, order("o5", 7)).await?, Ok(()));
    Ok(())
}

// ===========================================================================
// An explicit lock nothing relies on: kept, and `miq check` warns at its line
// ===========================================================================

mod idle_lock {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RoomId(pub i64);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct LogId(pub String);

    #[derive(Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoRoom,
    }

    #[kind(in = Desk, stored_as = "rooms")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Room {
        #[key]
        pub id: RoomId,
        pub open: bool,
    }

    #[kind(in = Desk, stored_as = "logs", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Log {
        #[key]
        pub id: LogId,
        pub room: RoomId,
    }

    #[derive(Request)]
    pub struct Note {
        pub log: LogId,
        pub room: RoomId,
    }

    /// Locks the room and decides nothing on it.
    #[deed]
    pub fn note_room(world: &World<Desk>, req: Note) -> Result<(), Refuse> {
        let _room = world.lock(Room::key(req.room));
        world.insert(Log::new().id(req.log).room(req.room));
        Ok(())
    }

    #[derive(Request)]
    pub struct Close {
        pub room: RoomId,
    }

    /// Locks the room and decides on it: the lock is relied on.
    #[deed]
    pub fn close_room(world: &World<Desk>, req: Close) -> Result<(), Refuse> {
        let room = world.lock(Room::key(req.room)).ok_or(Refuse::NoRoom)?;
        world.ensure(room.open, Refuse::NoRoom)?;
        world.update(room, |r| r.open.set(false));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Room, Log],
            deeds: [note_room, close_room],
        }
    }
}

#[test]
fn an_unused_lock_is_kept_and_warned() {
    let (deeds, whole, ex) = export_and_check("idle lock", &idle_lock::Desk::catalog(), &idle_lock::Desk::deployment());
    assert_eq!((deeds, whole), (2, 1));
    assert!(ex.whole.contains("lock a0 k0 g0 [in1]"), "the lock is kept:\n{}", ex.whole);
    let checker = mithaq_cli::checker_path().expect("mithaq-check");
    let answers = |batch: &str| mithaq_cli::check_batch(&checker, batch).expect("mithaq-check runs").into_iter().map(|v| (v["id"].as_str().unwrap_or("?").to_string(), v)).collect::<Vec<_>>();
    let all = answers(&ex.whole);
    let map = mithaq_planner::spans::SourceMap::from_json(&ex.spans).expect("spans.json");
    let warned = mithaq_cli::idle_lock_lines(&map, &all);
    eprintln!("{}", warned.join("\n"));
    assert_eq!(warned.len(), 1, "{warned:#?}");
    assert!(warned[0].contains("note_room: the lock on Room at bench/mithaq-app/tests/groups_and_lists.rs:"), "{warned:#?}");
    // `close_room`'s lock, which its decision rests on, is not warned of
}
