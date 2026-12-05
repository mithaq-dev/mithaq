//! Holder × writer × key shape: small catalogs of two or three deeds, one cell each, where a lock
//! a holder takes meets a writer of another shape. Every cell's whole design is refused nothing by
//! `mithaq-check` (no `M0100`, every deed and `whole` pass), breaks none of the planner's
//! structural rules (`wf_check`), drops no lock outside the documented reasons (`unnamed_locks` in
//! `spans.json`), and its controls with the cell's locks taken away are refused.
//!
//! The cells:
//! 1. `bins`: a group holder (`byFields([bin])`) beside a `for`-loop insert whose `bin` is an
//!    item's part: the writer takes `perItem(entries, [bin]) shared intent`.
//! 2. `vouchers`: a key holder (`world.lock(Voucher::key(..))`) beside a deed that locks a voucher
//!    by its `#[unique]` order and either inserts one or updates the one found.
//! 3. `tags`: a composite key (`ItemTag { #[key] item, #[key] tag }`) required, locked and updated
//!    by key, beside a `for`-loop insert of tags.
//! 4. `stocks`: a single-column key holder beside a `for`-loop insert (`perItem` on `byKey`).
//! 5. `links`: a group holder (`byFields([source])`) beside a `delete_where` on another field
//!    (`target`), as the deed's first write and after an earlier write.
//! 6. `shelves`: the whole kind held exclusive and shared, beside an insert, a set, a delete and a
//!    `for`-loop insert.
//! 7. `vaults`: a rare bulk writer holding the whole kind exclusively (`world.lock(Sheet::all())`)
//!    and updating filtered rows (`active.for_each(...)`), beside every finer holder shape
//!    (`ExistsKey` + `WriterWholeKind`, `HoldRecord`, explicit `byKey` lock, `byFields` group lock)
//!    and a `whole_shared` reader: every holder lists `wholeKind` before its finer lock
//!    (`coarseCredit`).
//! 8. `accounts`: a writer that updates one record (`to`) while reading a distinct record (`from`)
//!    of the same kind (`Account`), beside a joined `perRow` reader (`audit_team`): generalized
//!    `I18` upgrades the unshadowed `from` key lock to exclusive so Lean's `hasSharedWriter` does
//!    not strip `audit_team`'s `perRow` coverage.
//! 9. `coupons_hard`: a deed looking up a parent record via `#[unique(by = norm_code(code))]`
//!    `.first()` (`Src::Aggregate`) and scanning a child kind pinned to `Some(parent.id)`: the
//!    carried `parent.id` names the child's dependent group lock in IR with zero unnamed locks.
//! 10. `soft_cap`: a multi-case deed comparing `world.snapshot(Order::filter(..), "..").len()`
//!     against another stored record's field (`coupon.max_uses`): `Order` is tolerated lock-free
//!     (flagged by `--deny-anomalies Order`), while `Coupon` stays strictly locked.
//! 11. `write_only_group`: a deed taking `world.lock(Grant::group(req.owner))` and only inserting
//!     (no dummy read): emits the explicit exclusive group lock with zero idle-lock warnings.
//! 12. `sharded_pool`: a hard cap split over parts through the 0.2 `hooks::Pool`
//!     (`tests/sharded_pool/mod.rs`): `take` beside `give_back` and `set_total_cap`.
//! 13. `versions`: a writer inserting a child whose group values are computed from a parent it
//!     read (`next_ver(doc.ver)`, an `#[opaque]` call, and `doc.ver + 1`), beside holders of the
//!     child's composite group (`doc`, `ver`).
//!
//! Needs `mithaq-check`; skipped, with a line saying so, where it is not built.

use std::path::{Path, PathBuf};
use std::process::Command;

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

#[path = "sharded_pool/mod.rs"]
mod sharded_pool;

mod bins {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Shelf;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct EntryId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct BinId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TallyId(pub String);

    #[kind(in = Shelf, stored_as = "entries", ids = natural)]
    pub struct Entry {
        #[key]
        pub id: EntryId,
        #[group]
        pub bin: BinId,
        pub size: i64,
    }

    #[kind(in = Shelf, stored_as = "tallies", ids = natural)]
    pub struct Tally {
        #[key]
        pub id: TallyId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct CountBin {
        pub bin: BinId,
        pub tally: TallyId,
    }

    /// The holder: a bin's entries counted under the bin's exclusive group lock.
    #[deed]
    pub fn count_bin(world: &World<Shelf>, req: CountBin) -> Result<(), Refuse> {
        let g = world.lock(Entry::group(req.bin));
        world.insert(Tally::new().id(req.tally).value(g.len()));
        Ok(())
    }

    #[derive(Item)]
    pub struct NewEntry {
        pub entry: EntryId,
        pub bin: BinId,
        pub size: i64,
    }

    #[derive(Request)]
    pub struct AddEntries {
        pub entries: Vec<NewEntry>,
    }

    /// The writer: one entry per item, each into the item's own bin.
    #[deed]
    pub fn add_entries(world: &World<Shelf>, req: AddEntries) -> Result<(), Refuse> {
        for n in req.entries {
            world.insert(Entry::new().id(n.entry).bin(n.bin).size(n.size));
        }
        Ok(())
    }

    app! {
        pub Shelf {
            kinds: [Entry, Tally],
            deeds: [count_bin, add_entries],
        }
    }
}

mod vouchers {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Till;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct VoucherId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OrderId(pub String);

    #[kind(in = Till, stored_as = "vouchers", ids = natural)]
    pub struct Voucher {
        #[key]
        pub id: VoucherId,
        #[unique]
        pub order_id: OrderId,
        pub asked_at: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct ReleaseVoucher {
        pub voucher: VoucherId,
    }

    /// The holder: the voucher locked by its key, then deleted.
    #[deed]
    pub fn release_voucher(world: &World<Till>, req: ReleaseVoucher) -> Result<(), Refuse> {
        let v = world.lock(Voucher::key(req.voucher)).ok_or(Refuse::Gone)?;
        world.delete(v);
        Ok(())
    }

    #[derive(Request)]
    pub struct RequestVoucher {
        pub voucher: VoucherId,
        pub order: OrderId,
        pub at: i64,
    }

    /// The writer: the order's voucher, looked up by its unique order under that lookup's lock;
    /// inserted where there is none, its `asked_at` moved where there is one.
    #[deed]
    pub fn request_voucher(world: &World<Till>, req: RequestVoucher) -> Result<(), Refuse> {
        if let Some(r) = world.lock(Voucher::by_order_id(req.order)) {
            world.update(r, |v| v.asked_at.set(req.at));
        } else {
            world.insert(Voucher::new().id(req.voucher).order_id(req.order).asked_at(req.at));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct MoveVoucher {
        pub voucher: VoucherId,
        pub order: OrderId,
    }

    /// The second key holder: the voucher moved to another order under its key lock. It changes
    /// the field the writer's lookup is grouped by, so the writer's update is credited by its key
    /// lock only, never by its lookup's group lock (Lean's `ownSelected` needs the field fixed).
    #[deed]
    pub fn move_voucher(world: &World<Till>, req: MoveVoucher) -> Result<(), Refuse> {
        let v = world.lock(Voucher::key(req.voucher)).ok_or(Refuse::Gone)?;
        world.update(v, |v| v.order_id.set(req.order));
        Ok(())
    }

    app! {
        pub Till {
            kinds: [Voucher],
            deeds: [release_voucher, request_voucher, move_voucher],
        }
    }
}

mod tags {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Board;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ItemId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct Tag(pub String);

    #[kind(in = Board, stored_as = "item_tags", ids = natural)]
    pub struct ItemTag {
        #[key]
        pub item_id: ItemId,
        #[key]
        pub tag: Tag,
        pub title: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct RenameTag {
        pub item: ItemId,
        pub tag: Tag,
        pub title: String,
    }

    /// The optimistic holder: the tag required by its key, then renamed.
    #[deed]
    pub fn rename_tag(world: &World<Board>, req: RenameTag) -> Result<(), Refuse> {
        let t = world.require(ItemTag::key(req.item, req.tag), Refuse::Gone)?;
        world.update(t, |t| t.title.set(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct DropTag {
        pub item: ItemId,
        pub tag: Tag,
    }

    /// The key holder: the tag locked by its key, then deleted.
    #[deed]
    pub fn drop_tag(world: &World<Board>, req: DropTag) -> Result<(), Refuse> {
        let t = world.lock(ItemTag::key(req.item, req.tag)).ok_or(Refuse::Gone)?;
        world.delete(t);
        Ok(())
    }

    #[derive(Item)]
    pub struct NewTag {
        pub item: ItemId,
        pub tag: Tag,
        pub title: String,
    }

    #[derive(Request)]
    pub struct AddTags {
        pub tags: Vec<NewTag>,
    }

    /// The writer: one tag per item.
    #[deed]
    pub fn add_tags(world: &World<Board>, req: AddTags) -> Result<(), Refuse> {
        for n in req.tags {
            world.insert(ItemTag::new().item_id(n.item).tag(n.tag).title(n.title));
        }
        Ok(())
    }

    app! {
        pub Board {
            kinds: [ItemTag],
            deeds: [rename_tag, drop_tag, add_tags],
        }
    }
}

mod stocks {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Depot;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct Sku(pub String);

    #[kind(in = Depot, stored_as = "stocks", ids = natural)]
    pub struct Stock {
        #[key]
        pub sku: Sku,
        pub count: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
        Short,
    }

    #[derive(Request)]
    pub struct TakeStock {
        pub sku: Sku,
        pub count: i64,
    }

    /// The holder: one stock locked by its key, then lowered.
    #[deed]
    pub fn take_stock(world: &World<Depot>, req: TakeStock) -> Result<(), Refuse> {
        let s = world.lock(Stock::key(req.sku)).ok_or(Refuse::Gone)?;
        world.ensure(s.count >= req.count, Refuse::Short)?;
        world.update(s, |s| s.count -= req.count);
        Ok(())
    }

    #[derive(Item)]
    pub struct NewStock {
        pub sku: Sku,
        pub count: i64,
    }

    #[derive(Request)]
    pub struct AddStocks {
        pub stocks: Vec<NewStock>,
    }

    /// The writer: one stock per item.
    #[deed]
    pub fn add_stocks(world: &World<Depot>, req: AddStocks) -> Result<(), Refuse> {
        for n in req.stocks {
            world.insert(Stock::new().sku(n.sku).count(n.count));
        }
        Ok(())
    }

    app! {
        pub Depot {
            kinds: [Stock],
            deeds: [take_stock, add_stocks],
        }
    }
}

mod links {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Graph;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct LinkId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct NodeId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TallyId(pub String);

    #[kind(in = Graph, stored_as = "links", ids = natural)]
    pub struct Link {
        #[key]
        pub id: LinkId,
        #[group]
        pub source: NodeId,
        pub target: NodeId,
    }

    #[kind(in = Graph, stored_as = "tallies", ids = natural)]
    pub struct Tally {
        #[key]
        pub id: TallyId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct CountOut {
        pub source: NodeId,
        pub tally: TallyId,
    }

    /// The holder: a node's outgoing links counted under the node's exclusive group lock.
    #[deed]
    pub fn count_out(world: &World<Graph>, req: CountOut) -> Result<(), Refuse> {
        let g = world.lock(Link::group(req.source));
        world.insert(Tally::new().id(req.tally).value(g.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct Unlink {
        pub target: NodeId,
        pub tally: TallyId,
    }

    /// The writer: every link into a node deleted, as its only write.
    #[deed]
    pub fn unlink(world: &World<Graph>, req: Unlink) -> Result<(), Refuse> {
        world.delete(Link::filter(|l| l.target == req.target));
        Ok(())
    }

    /// The writer: every link into a node deleted, after an earlier write.
    #[deed]
    pub fn unlink_after(world: &World<Graph>, req: Unlink) -> Result<(), Refuse> {
        world.insert(Tally::new().id(req.tally).value(0));
        world.delete(Link::filter(|l| l.target == req.target));
        Ok(())
    }

    app! {
        pub Graph {
            kinds: [Link, Tally],
            deeds: [count_out, unlink, unlink_after],
        }
    }
}

mod shelves {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Hall;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SlotId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TallyId(pub String);

    #[kind(in = Hall, stored_as = "slots", ids = natural)]
    pub struct Slot {
        #[key]
        pub id: SlotId,
        pub size: i64,
    }

    #[kind(in = Hall, stored_as = "tallies", ids = natural)]
    pub struct Tally {
        #[key]
        pub id: TallyId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct Count {
        pub tally: TallyId,
    }

    /// The exclusive holder: every slot counted under the whole kind's exclusive lock.
    #[deed]
    pub fn count_all(world: &World<Hall>, req: Count) -> Result<(), Refuse> {
        let all = world.lock(Slot::all());
        world.insert(Tally::new().id(req.tally).value(all.len()));
        Ok(())
    }

    /// The shared holder: every slot counted under the whole kind's shared lock.
    #[deed]
    pub fn count_all_shared(world: &World<Hall>, req: Count) -> Result<(), Refuse> {
        let all = world.lock_shared(Slot::all());
        world.insert(Tally::new().id(req.tally).value(all.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct OfSlot {
        pub slot: SlotId,
        pub size: i64,
    }

    #[deed]
    pub fn add_slot(world: &World<Hall>, req: OfSlot) -> Result<(), Refuse> {
        world.insert(Slot::new().id(req.slot).size(req.size));
        Ok(())
    }

    #[deed]
    pub fn resize_slot(world: &World<Hall>, req: OfSlot) -> Result<(), Refuse> {
        let s = world.require(Slot::key(req.slot), Refuse::Gone)?;
        world.update(s, |s| s.size.set(req.size));
        Ok(())
    }

    #[deed]
    pub fn drop_slot(world: &World<Hall>, req: OfSlot) -> Result<(), Refuse> {
        let s = world.require(Slot::key(req.slot), Refuse::Gone)?;
        world.delete(s);
        Ok(())
    }

    #[derive(Item)]
    pub struct NewSlot {
        pub slot: SlotId,
        pub size: i64,
    }

    #[derive(Request)]
    pub struct AddSlots {
        pub slots: Vec<NewSlot>,
    }

    #[deed]
    pub fn add_slots(world: &World<Hall>, req: AddSlots) -> Result<(), Refuse> {
        for n in req.slots {
            world.insert(Slot::new().id(n.slot).size(n.size));
        }
        Ok(())
    }

    app! {
        pub Hall {
            kinds: [Slot, Tally],
            deeds: [count_all, count_all_shared, add_slot, resize_slot, drop_slot, add_slots],
        }
    }
}

mod vaults {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Vault;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SheetId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct DeckId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct NoteId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct LogId(pub String);

    #[kind(in = Vault, stored_as = "sheets", ids = natural)]
    pub struct Sheet {
        #[key]
        pub id: SheetId,
        #[group]
        pub deck: DeckId,
        pub active: bool,
    }

    #[kind(in = Vault, stored_as = "notes", ids = natural)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        pub sheet: SheetId,
    }

    #[kind(in = Vault, stored_as = "logs", ids = natural)]
    pub struct Log {
        #[key]
        pub id: LogId,
        pub count: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Exists,
        Gone,
        Closed,
    }

    #[derive(Request)]
    pub struct OpenSheet {
        pub sheet: SheetId,
        pub deck: DeckId,
    }

    /// Holder 1 (`ExistsKey` + `WriterWholeKind`): checks the sheet key is absent and inserts it.
    #[deed]
    pub fn open_sheet(world: &World<Vault>, req: OpenSheet) -> Result<(), Refuse> {
        world.ensure(world.get(Sheet::key(req.sheet)).is_none(), Refuse::Exists)?;
        world.insert(Sheet::new().id(req.sheet).deck(req.deck).active(true));
        Ok(())
    }

    #[derive(Request)]
    pub struct InspectSheet {
        pub sheet: SheetId,
        pub note: NoteId,
    }

    /// Holder 2 (`HoldRecord`): reads a sheet by key (`Scope::Row`) and records a note if active.
    #[deed]
    pub fn inspect_sheet(world: &World<Vault>, req: InspectSheet) -> Result<(), Refuse> {
        let s = world.require(Sheet::key(req.sheet), Refuse::Gone)?;
        world.ensure(s.active, Refuse::Closed)?;
        world.insert(Note::new().id(req.note).sheet(req.sheet));
        Ok(())
    }

    /// Holder 3 (`Explicit` finer key lock): locks a sheet by key explicitly.
    #[deed]
    pub fn lock_sheet(world: &World<Vault>, req: InspectSheet) -> Result<(), Refuse> {
        let s = world.lock(Sheet::key(req.sheet)).ok_or(Refuse::Gone)?;
        world.ensure(s.active, Refuse::Closed)?;
        world.insert(Note::new().id(req.note).sheet(req.sheet));
        Ok(())
    }

    #[derive(Request)]
    pub struct CountDeck {
        pub deck: DeckId,
        pub log: LogId,
    }

    /// Holder 4 (`byFields` group lock): counts active sheets in one deck.
    #[deed]
    pub fn count_deck(world: &World<Vault>, req: CountDeck) -> Result<(), Refuse> {
        let g = world.lock(Sheet::group(req.deck)).filter(|s| s.active);
        world.insert(Log::new().id(req.log).count(g.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct AuditAll {
        pub log: LogId,
    }

    /// Holder 5 (`whole_shared`): counts all sheets under a shared whole-kind lock.
    #[deed]
    pub fn audit_all(world: &World<Vault>, req: AuditAll) -> Result<(), Refuse> {
        let all = world.lock_shared(Sheet::all());
        world.insert(Log::new().id(req.log).count(all.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct SweepSheets {}

    /// Rare bulk writer: holds `Sheet::all()` exclusively and deactivates every active sheet
    /// without per-key or per-deck locks (`coarseCredit`).
    #[deed]
    pub fn sweep_sheets(world: &World<Vault>, _req: SweepSheets) -> Result<(), Refuse> {
        let active = world.lock(Sheet::all()).filter(|s| s.active);
        active.for_each(|s| world.update(s, |s| s.active.set(false)));
        Ok(())
    }

    app! {
        pub Vault {
            kinds: [Sheet, Note, Log],
            deeds: [open_sheet, inspect_sheet, lock_sheet, count_deck, audit_all, sweep_sheets],
        }
    }
}

mod accounts {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Ledger;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AccountId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TeamId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct MemberId(pub String);

    #[kind(in = Ledger, stored_as = "accounts", ids = natural)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        pub cap: i64,
    }

    #[kind(in = Ledger, stored_as = "members", ids = natural)]
    pub struct Member {
        #[key]
        pub id: MemberId,
        #[group]
        pub team: TeamId,
        #[reference(to = Account)]
        pub account: AccountId,
    }

    #[kind(in = Ledger, stored_as = "audits", ids = natural)]
    pub struct Audit {
        #[key]
        pub id: MemberId,
        pub account: AccountId,
        pub cap: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
        Zero,
        Empty,
    }

    #[derive(Request)]
    pub struct CopyCap {
        pub from: AccountId,
        pub to: AccountId,
        pub new_cap: i64,
    }

    /// Reads one `Account` (`from`, not written) while updating another (`to`) of the same kind.
    #[deed]
    pub fn copy_cap(world: &World<Ledger>, req: CopyCap) -> Result<(), Refuse> {
        let src = world.require(Account::key(req.from), Refuse::Gone)?;
        world.ensure(src.cap > 0, Refuse::Zero)?;
        let dst = world.require(Account::key(req.to), Refuse::Gone)?;
        world.update(dst, |a| a.cap.set(req.new_cap));
        Ok(())
    }

    #[derive(Request)]
    pub struct AuditTeam {
        pub team: TeamId,
    }

    /// Copies each team member's joined `Account.cap` (`perRow` shared lock on `Account`).
    #[deed]
    pub fn audit_team(world: &World<Ledger>, req: AuditTeam) -> Result<(), Refuse> {
        let members = world.lock_shared(Member::group(req.team));
        world.ensure(!members.is_empty(), Refuse::Empty)?;
        world.insert_each_joined(members.all(), |m| Account::key(m.account), |m, a| Audit::new().id(m.id).account(m.account).cap(a.cap));
        Ok(())
    }

    app! {
        pub Ledger {
            kinds: [Account, Member, Audit],
            deeds: [copy_cap, audit_team],
        }
    }
}

mod coupons_hard {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Shop;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct CouponId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OrderId(pub String);

    #[opaque]
    pub fn norm_code(s: String) -> String {
        s.trim().to_ascii_lowercase()
    }

    #[kind(in = Shop, stored_as = "coupons", ids = natural)]
    #[unique(by = norm_code(code))]
    pub struct Coupon {
        #[key]
        pub id: CouponId,
        pub code: String,
        pub max_uses: i64,
        pub active: bool,
    }

    #[kind(in = Shop, stored_as = "orders", ids = natural)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        pub coupon_id: Option<CouponId>,
        pub paid: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
        Inactive,
        Exhausted,
    }

    #[derive(Request)]
    pub struct RedeemHard {
        pub order: OrderId,
        pub code: String,
    }

    /// Looks up a coupon via expression-unique `.first()` and enforces a hard redemption cap
    /// (`Order` pinned to `Some(coupon.id)`).
    #[deed]
    pub fn redeem_hard(world: &World<Shop>, req: RedeemHard) -> Result<(), Refuse> {
        let coupon = world.require(Coupon::filter(|c| norm_code(c.code) == norm_code(req.code)).first(), Refuse::Gone)?;
        world.ensure(coupon.active, Refuse::Inactive)?;
        let uses = world.get(Order::filter(|o| o.coupon_id == Some(coupon.id) && o.paid)).len();
        world.ensure(uses < coupon.max_uses, Refuse::Exhausted)?;
        world.insert(Order::new().id(req.order).coupon_id(Some(coupon.id)).paid(true));
        Ok(())
    }

    #[derive(Request)]
    pub struct EditCoupon {
        pub coupon: CouponId,
        pub max_uses: i64,
        pub active: bool,
    }

    #[deed]
    pub fn edit_coupon(world: &World<Shop>, req: EditCoupon) -> Result<(), Refuse> {
        let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
        world.update(coupon, |c| {
            c.max_uses.set(req.max_uses);
            c.active.set(req.active);
        });
        Ok(())
    }

    #[derive(Request)]
    pub struct MarkPaid {
        pub order: OrderId,
        pub paid: bool,
    }

    #[deed]
    pub fn mark_paid(world: &World<Shop>, req: MarkPaid) -> Result<(), Refuse> {
        let order = world.require(Order::key(req.order), Refuse::Gone)?;
        world.update(order, |o| o.paid.set(req.paid));
        Ok(())
    }

    app! {
        pub Shop {
            kinds: [Coupon, Order],
            deeds: [redeem_hard, edit_coupon, mark_paid],
        }
    }
}

mod soft_cap {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Storefront;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct CouponId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OrderId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct PlanId(pub String);

    #[opaque]
    pub fn norm_code(s: String) -> String {
        s.trim().to_ascii_lowercase()
    }

    #[kind(in = Storefront, stored_as = "coupons", ids = natural)]
    #[unique(by = norm_code(code))]
    pub struct Coupon {
        #[key]
        pub id: CouponId,
        pub code: String,
        pub max_uses: i64,
        pub active: bool,
    }

    #[kind(in = Storefront, stored_as = "plans", ids = natural)]
    pub struct Plan {
        #[key]
        pub id: PlanId,
        pub price: i64,
    }

    #[kind(in = Storefront, stored_as = "orders", ids = natural)]
    pub struct Order {
        #[key]
        pub id: OrderId,
        pub coupon_id: Option<CouponId>,
        pub paid: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
        Inactive,
        Exhausted,
    }

    #[derive(Request)]
    pub struct RedeemSoft {
        pub order: OrderId,
        pub plan: PlanId,
        pub code: String,
    }

    /// Multi-case checkout using a lock-free `world.snapshot` soft cap (`uses < coupon.max_uses`):
    /// `Order` is tolerated stale (no `Order(coupon_id)` lock), while `Coupon` and `Plan` stay
    /// strictly protected.
    #[deed]
    pub fn redeem_soft(world: &World<Storefront>, req: RedeemSoft) -> Result<(), Refuse> {
        let plan = world.require(Plan::key(req.plan), Refuse::Gone)?;
        let coupon = world.require(Coupon::filter(|c| norm_code(c.code) == norm_code(req.code)).first(), Refuse::Gone)?;
        world.ensure(coupon.active, Refuse::Inactive)?;
        let uses = world.snapshot(Order::filter(|o| o.coupon_id == Some(coupon.id) && o.paid), "soft cap allows slight over-redemption").len();
        world.ensure(uses < coupon.max_uses, Refuse::Exhausted)?;
        if plan.price > 0 {
            world.insert(Order::new().id(req.order).coupon_id(Some(coupon.id)).paid(true));
        } else {
            world.insert(Order::new().id(req.order).coupon_id(Some(coupon.id)).paid(false));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct EditCoupon {
        pub coupon: CouponId,
        pub max_uses: i64,
        pub active: bool,
    }

    #[deed]
    pub fn edit_coupon(world: &World<Storefront>, req: EditCoupon) -> Result<(), Refuse> {
        let coupon = world.require(Coupon::key(req.coupon), Refuse::Gone)?;
        world.update(coupon, |c| {
            c.max_uses.set(req.max_uses);
            c.active.set(req.active);
        });
        Ok(())
    }

    #[derive(Request)]
    pub struct MarkPaid {
        pub order: OrderId,
        pub paid: bool,
    }

    #[deed]
    pub fn mark_paid(world: &World<Storefront>, req: MarkPaid) -> Result<(), Refuse> {
        let order = world.require(Order::key(req.order), Refuse::Gone)?;
        world.update(order, |o| o.paid.set(req.paid));
        Ok(())
    }

    app! {
        pub Storefront {
            kinds: [Coupon, Plan, Order],
            deeds: [redeem_soft, edit_coupon, mark_paid],
        }
    }
}

mod write_only_group {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Access;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct GrantId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OwnerId(pub String);

    #[kind(in = Access, stored_as = "grants", ids = natural)]
    pub struct Grant {
        #[key]
        pub id: GrantId,
        #[group]
        pub owner: OwnerId,
        pub active: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Full,
    }

    #[derive(Request)]
    pub struct IssueGrant {
        pub id: GrantId,
        pub owner: OwnerId,
    }

    /// Write-only explicit group lock: no dummy read needed.
    #[deed]
    pub fn issue_grant(world: &World<Access>, req: IssueGrant) -> Result<(), Refuse> {
        let g = world.lock(Grant::group(req.owner));
        g.insert(Grant::new().id(req.id).owner(req.owner).active(true));
        Ok(())
    }

    #[derive(Request)]
    pub struct IssueCapped {
        pub id: GrantId,
        pub owner: OwnerId,
        pub limit: i64,
    }

    #[deed]
    pub fn issue_capped(world: &World<Access>, req: IssueCapped) -> Result<(), Refuse> {
        let g = world.lock(Grant::group(req.owner));
        world.ensure(g.filter(|r| r.active).len() < req.limit, Refuse::Full)?;
        g.insert(Grant::new().id(req.id).owner(req.owner).active(true));
        Ok(())
    }

    app! {
        pub Access {
            kinds: [Grant],
            deeds: [issue_grant, issue_capped],
        }
    }
}

mod versions {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Archive;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct DocId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct RevId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TallyId(pub String);

    #[opaque]
    pub fn next_ver(v: i64) -> i64 {
        v + 1
    }

    #[kind(in = Archive, stored_as = "docs", ids = natural)]
    pub struct Doc {
        #[key]
        pub id: DocId,
        pub ver: i64,
    }

    #[kind(in = Archive, stored_as = "revs", ids = natural)]
    pub struct Rev {
        #[key]
        pub id: RevId,
        pub doc: DocId,
        pub ver: i64,
    }

    #[kind(in = Archive, stored_as = "tallies", ids = natural)]
    pub struct Tally {
        #[key]
        pub id: TallyId,
        pub value: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
    }

    #[derive(Request)]
    pub struct CountRevs {
        pub tally: TallyId,
        pub doc: DocId,
        pub ver: i64,
    }

    /// The holder: a document version's revisions counted under the (`doc`, `ver`) group lock.
    #[deed]
    pub fn count_revs(world: &World<Archive>, req: CountRevs) -> Result<(), Refuse> {
        let revs = world.lock(Rev::filter(|r| r.doc == req.doc && r.ver == req.ver));
        world.insert(Tally::new().id(req.tally).value(revs.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct AddRev {
        pub doc: DocId,
        pub rev: RevId,
    }

    /// The writer: a revision at the document's next version, by an `#[opaque]` call.
    #[deed]
    pub fn add_rev(world: &World<Archive>, req: AddRev) -> Result<(), Refuse> {
        let d = world.require(Doc::key(req.doc), Refuse::Gone)?;
        world.insert(Rev::new().id(req.rev).doc(d.id).ver(next_ver(d.ver)));
        Ok(())
    }

    /// The writer: a revision at the document's next version, by arithmetic.
    #[deed]
    pub fn add_rev_plus(world: &World<Archive>, req: AddRev) -> Result<(), Refuse> {
        let d = world.require(Doc::key(req.doc), Refuse::Gone)?;
        world.insert(Rev::new().id(req.rev).doc(d.id).ver(d.ver + 1));
        Ok(())
    }

    app! {
        pub Archive {
            kinds: [Doc, Rev, Tally],
            deeds: [count_revs, add_rev, add_rev_plus],
        }
    }
}

mod run_items {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Runs;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TemplateId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SpecId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct RunId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ItemId(pub String);

    #[kind(in = Runs, stored_as = "specs", ids = natural)]
    pub struct Spec {
        #[key]
        pub id: SpecId,
        pub ver: i64,
    }

    #[kind(in = Runs, stored_as = "template_rows", ids = natural)]
    pub struct TemplateRow {
        #[key]
        pub id: ItemId,
        #[group]
        pub template_id: TemplateId,
        pub pos: i64,
        #[reference(to = Spec)]
        pub spec_id: SpecId,
    }

    #[kind(in = Runs, stored_as = "run_items", ids = natural)]
    pub struct RunItem {
        #[key]
        pub id: ItemId,
        pub run_id: RunId,
        pub pos: i64,
        pub spec_id: SpecId,
        pub ver: i64,
        pub done: bool,
    }

    #[kind(in = Runs, stored_as = "run_totals", ids = natural)]
    pub struct RunTotal {
        #[key]
        pub id: RunId,
        pub total: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Empty,
    }

    #[derive(Request)]
    pub struct StartRun {
        pub template: TemplateId,
        pub run: RunId,
    }

    /// The writer: one run item per template row, each carrying its spec's version (a join).
    #[deed]
    pub fn start_run(world: &World<Runs>, req: StartRun) -> Result<(), Refuse> {
        let rows = world.lock_shared(TemplateRow::group(req.template));
        world.ensure(!rows.is_empty(), Refuse::Empty)?;
        world.insert_each_joined(rows.all(), |t| Spec::key(t.spec_id), |t, s| RunItem::new().id(t.id).run_id(req.run).pos(t.pos).spec_id(t.spec_id).ver(s.ver).done(false));
        Ok(())
    }

    /// The writer, as a loop: one run item per template row, inserted in the loop's body.
    #[deed]
    pub fn start_run_loop(world: &World<Runs>, req: StartRun) -> Result<(), Refuse> {
        let rows = world.lock_shared(TemplateRow::group(req.template));
        world.ensure(!rows.is_empty(), Refuse::Empty)?;
        rows.for_each(|t| world.insert(RunItem::new().id(t.id).run_id(req.run).pos(t.pos).spec_id(t.spec_id).ver(0).done(false)));
        Ok(())
    }

    #[derive(Request)]
    pub struct CloseRun {
        pub run: RunId,
    }

    /// The holder: a run's items, read under the run's group lock, all marked done.
    #[deed]
    pub fn close_run(world: &World<Runs>, req: CloseRun) -> Result<(), Refuse> {
        let items = world.lock(RunItem::filter(|r| r.run_id == req.run));
        world.ensure(!items.is_empty(), Refuse::Empty)?;
        world.insert(RunTotal::new().id(req.run).total(items.len()));
        Ok(())
    }

    /// A tally of a run's items read stale (`world.snapshot`): no `RunItem` lock, the anomaly named.
    #[deed]
    pub fn tally_run(world: &World<Runs>, req: CloseRun) -> Result<(), Refuse> {
        let total = world.require(RunTotal::key(req.run), Refuse::Empty)?;
        let n = world.snapshot(RunItem::filter(|r| r.run_id == req.run), "a total may trail a starting run").len();
        world.update(total, |t| t.total.set(n));
        Ok(())
    }

    /// A run's done items read stale and deleted: no `RunItem` group lock, the anomaly named.
    #[deed]
    pub fn purge_run(world: &World<Runs>, req: CloseRun) -> Result<(), Refuse> {
        world.snapshot(RunItem::filter(|r| r.run_id == req.run && r.done), "a purge may miss a just-finished item").for_each(|r| world.delete(r));
        Ok(())
    }

    #[derive(Item)]
    pub struct Probe {
        pub pos: i64,
    }

    #[derive(Request)]
    pub struct CheckRun {
        pub run: RunId,
        pub probes: Vec<Probe>,
    }

    /// Each probe's position looked up stale among a run's items, per item of the request.
    #[deed]
    pub fn check_run(world: &World<Runs>, req: CheckRun) -> Result<(), Refuse> {
        let total = world.require(RunTotal::key(req.run), Refuse::Empty)?;
        let items = world.snapshot(RunItem::filter(|r| r.run_id == req.run), "a check may trail a starting run");
        for p in req.probes {
            world.ensure(items.any(|r| r.pos == p.pos), Refuse::Empty)?;
        }
        world.update(total, |t| t.total.set(0));
        Ok(())
    }

    app! {
        pub Runs {
            kinds: [Spec, TemplateRow, RunItem, RunTotal],
            deeds: [start_run, start_run_loop, close_run, tally_run, purge_run, check_run],
        }
    }
}

mod grading {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Grades;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OrderId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ItemId(pub String);

    #[kind(in = Grades, stored_as = "catalog_items", ids = natural)]
    pub struct CatalogItem {
        #[key]
        pub item_id: ItemId,
        #[key]
        pub ver: i64,
        pub answer: i64,
    }

    #[kind(in = Grades, stored_as = "prices", ids = natural)]
    pub struct Price {
        #[key]
        pub item_id: ItemId,
        pub cents: i64,
    }

    #[kind(in = Grades, stored_as = "line_results", ids = natural)]
    pub struct LineResult {
        #[key]
        pub order: OrderId,
        #[key]
        pub item: ItemId,
        pub ok: bool,
    }

    #[kind(in = Grades, stored_as = "order_totals", ids = natural)]
    pub struct OrderTotal {
        #[key]
        pub order: OrderId,
        pub good: i64,
        pub cents: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
        Negative,
    }

    #[derive(Item)]
    pub struct Line {
        pub item_id: ItemId,
        pub ver: i64,
        pub choice: i64,
    }

    #[derive(Request)]
    pub struct Grade {
        pub order: OrderId,
        pub items: Vec<Line>,
    }

    /// The holder: each line's catalog item looked up by its composite key, per item.
    #[deed]
    pub fn grade(world: &World<Grades>, req: Grade) -> Result<(), Refuse> {
        for item in req.items {
            let row = world.require(CatalogItem::key(item.item_id, item.ver), Refuse::Missing)?;
            world.put(LineResult::new().order(req.order).item(item.item_id).ok(item.choice == row.answer));
        }
        Ok(())
    }

    #[derive(Item)]
    pub struct PriceLine {
        pub item_id: ItemId,
    }

    #[derive(Request)]
    pub struct PriceCart {
        pub order: OrderId,
        pub items: Vec<PriceLine>,
    }

    /// The holder: each line's price looked up by its single-field key, per item.
    #[deed]
    pub fn price_cart(world: &World<Grades>, req: PriceCart) -> Result<(), Refuse> {
        for item in req.items {
            let p = world.require(Price::key(item.item_id), Refuse::Missing)?;
            world.put(LineResult::new().order(req.order).item(item.item_id).ok(p.cents >= 0));
        }
        Ok(())
    }

    /// Each line's price read stale by its key, per item.
    #[deed]
    pub fn price_stale(world: &World<Grades>, req: PriceCart) -> Result<(), Refuse> {
        for item in req.items {
            let p = world.snapshot(Price::key(item.item_id), "a cart may use a just-changed price").ok_or(Refuse::Missing)?;
            world.ensure(p.cents >= 0, Refuse::Negative)?;
            world.insert(LineResult::new().order(req.order).item(item.item_id).ok(true));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct Rekey {
        pub item_id: ItemId,
        pub ver: i64,
        pub answer: i64,
        pub cents: i64,
    }

    /// The writer: a catalog item's answer and its price changed.
    #[deed]
    pub fn rekey(world: &World<Grades>, req: Rekey) -> Result<(), Refuse> {
        let c = world.require(CatalogItem::key(req.item_id, req.ver), Refuse::Missing)?;
        world.update(c, |c| c.answer.set(req.answer));
        let p = world.require(Price::key(req.item_id), Refuse::Missing)?;
        world.update(p, |p| p.cents.set(req.cents));
        Ok(())
    }

    app! {
        pub Grades {
            kinds: [CatalogItem, Price, LineResult, OrderTotal],
            deeds: [grade, price_cart, price_stale, rekey],
        }
    }
}

/// Why the IR may leave a planned lock out, each a documented loss (`lockplan::ir::render`): any
/// other reason in a cell fails it.
const ALLOWED_UNNAMED: &[&str] = &["a writer's lock no holder claims"];

fn no_checker() -> bool {
    let missing = mithaq_cli::checker_path().is_none();
    if missing {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
    }
    missing
}

/// One cell: its catalog exported into `$CARGO_TARGET_TMPDIR/lock-grid-<name>`, checked by `miq
/// check` and `wf_check`; `want` are texts some lock line of whole.miq must hold (`perItem(`);
/// `broken` are the deeds whose control without its locks must be refused; `refused` are the deeds
/// the checker refuses `writerNotLocked` (`M0301`) today, each an open limit named at its cell
/// (the whole design is refused with them), every other deed passes.
fn cell(name: &str, cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment, want: &[&str], broken: &[&str], refused: &[&str]) -> String {
    let x = cat.with_registry(|| mithaq_cli::export(cat, dep)).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out);
    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("lock-grid-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    // the structural rules, on the design the export built
    cat.with_registry(|| {
        let (traces, ix) = mithaq_planner::export::trace_and_index(cat, dep);
        let (d, _) = mithaq_planner::export::export_whole(&ix, dep, &traces).expect("the whole design");
        assert_eq!(mithaq_planner::export::wf_check::violations(&d), Vec::<String>::new(), "{name}: wf_check");
    });
    // no lock left out but for a documented reason
    let map = mithaq_planner::spans::SourceMap::from_json(&x.spans).expect("spans.json");
    let odd: Vec<String> = map.designs.values().flatten().flat_map(|d| d.unnamed_locks.iter().filter(|u| !ALLOWED_UNNAMED.contains(&u.why.as_str())).map(move |u| format!("{} {} {}: {}", d.name, u.kind, u.what, u.why))).collect();
    assert!(odd.is_empty(), "{name}: unexpected unnamed locks: {odd:#?}");
    for w in want {
        assert!(x.whole.lines().any(|l| l.trim_start().starts_with("lock ") && l.contains(w)), "{name}: whole.miq holds no `{w}` lock:\n{}", x.whole);
    }
    if no_checker() {
        return x.whole;
    }
    let out = Command::new(env!("CARGO_BIN_EXE_miq")).args(["check", dir.to_str().unwrap()]).output().expect("miq runs");
    let out = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!out.contains("M0100"), "{name}: no WellFormedness refusal:\n{out}");
    for d in x.deeds.iter().map(String::as_str).chain(["whole"]) {
        let pass = refused.is_empty() || (d != "whole" && !refused.contains(&d));
        assert_eq!(out.contains(&format!("ok       {d}\n")), pass, "{name}: {d} {}:\n{out}", if pass { "passes" } else { "is refused" });
    }
    for d in refused {
        assert!(out.contains(&format!("error[M0301]: `{d}` changes")), "{name}: {d} is refused M0301:\n{out}");
    }
    // the controls: each named deed without its locks is refused, never as ill-formed
    let checker = mithaq_cli::checker_path().expect("checked above");
    let answers = mithaq_cli::check_batch(&checker, &x.controls).expect("mithaq-check runs");
    for d in broken {
        let id = format!("{d}: without its locks");
        let a = answers.iter().find(|a| a["id"] == id.as_str()).unwrap_or_else(|| panic!("{name}: no control `{id}`"));
        assert_eq!(a["ok"], false, "{name}: `{id}` passes: {a}");
        assert!(a["refusals"].as_array().into_iter().flatten().all(|r| r["rule"] != "WellFormedness"), "{name}: `{id}`: {a}");
    }
    x.whole
}

/// Cell 1: the item's bin group, `perItem(entries, [bin])` taken shared intent, against the
/// group's exclusive holder.
#[test]
fn group_holder_beside_a_per_item_insert() {
    use bins::*;
    cell("bins", &Shelf::catalog(), &Shelf::deployment(), &["perItem(listSpec(1, 10000, 100), [1]) shared intent"], &["add_entries"], &[]);
}

/// Cell 2: the branch that updates the voucher its unique lookup found holds that voucher's key
/// lock, as the branch that inserts holds the new key's: both exclusive, as the store takes them
/// (the found record's key carried).
#[test]
fn key_holder_beside_an_insert_or_update_by_a_unique_lookup() {
    use vouchers::*;
    cell("vouchers", &Till::catalog(), &Till::deployment(), &[], &["request_voucher", "move_voucher"], &[]);
    // the writer alone beside the holder that moves the lookup's field
    let cat = mithaq::inspect::Catalog::builder().kind::<Voucher>().deed::<move_voucher>().deed::<request_voucher>().build();
    let whole = cell("vouchers-moved", &cat, &Till::deployment(), &[], &["request_voucher"], &[]);
    let writer = &whole[whole.find("permission: 2").expect("request_voucher")..];
    let locks: Vec<&str> = writer[..writer.find("reads:").unwrap()].lines().map(str::trim).filter(|l| l.starts_with("lock a0 k0 g0 ")).collect();
    assert!(locks.len() == 2 && locks.iter().all(|l| !l.contains("shared")), "both branches' key locks, exclusive: {locks:?}");
}

/// Cell 3: a composite key (`ItemTag { #[key] item_id, #[key] tag }`) required, locked and deleted
/// by key, beside a per-item insert of tags (`perItem(tags, [item, tag])` on `byKey` combines the
/// item's parts via `tupleGranule` to match the paired store key `(item pair tag)`).
#[test]
fn composite_key_holders_beside_a_per_item_insert() {
    use tags::*;
    cell("tags", &Board::catalog(), &Board::deployment(), &["perItem("], &["add_tags"], &[]);
}

/// Cell 4: a single-column key's `perItem` insert beside its key holder.
#[test]
fn key_holder_beside_a_per_item_insert() {
    use stocks::*;
    cell("stocks", &Depot::catalog(), &Depot::deployment(), &["perItem("], &["add_stocks"], &[]);
}

/// Cell 5: a `delete_where` on another field, as the deed's first write or after an earlier one,
/// names the groups it deletes from (`groupOfWhere`).
#[test]
fn group_holder_beside_a_delete_where_on_another_field() {
    use links::*;
    let whole = cell("links", &Graph::catalog(), &Graph::deployment(), &["groupOfWhere("], &["unlink", "unlink_after"], &[]);
    // `unlink`'s delete is its write 0, `unlink_after`'s its write 1
    for w in [0, 1] {
        assert!(whole.contains(&format!("groupOfWhere({w}, ")), "write {w}:\n{whole}");
    }
}

/// Cell 6: the whole kind held exclusive and shared, beside an insert, a set, a delete and a
/// per-item insert: each writer holds the whole kind exclusively (a shared holder is beside them).
/// `resize_slot`'s lock is redundant: the holders count slots, which a set of `size` leaves as it
/// is, so its control without its locks passes; the others' are refused.
#[test]
fn whole_kind_holders_beside_every_write() {
    use shelves::*;
    cell("shelves", &Hall::catalog(), &Hall::deployment(), &[], &["add_slot", "drop_slot", "add_slots"], &[]);
}

/// Cell 7: a rare bulk writer holding `Sheet::all()` exclusively (`sweep_sheets`) beside every
/// finer holder shape (`open_sheet`, `inspect_sheet`, `lock_sheet`, `count_deck`) and a
/// `whole_shared` holder (`audit_all`). Every finer holder takes `wholeKind` before its finer
/// lock, so Lean's `coarseCredit` accepts `sweep_sheets` without per-key or per-deck locks.
#[test]
fn whole_kind_bulk_writer_beside_every_finer_holder() {
    use vaults::*;
    cell("vaults", &Vault::catalog(), &Vault::deployment(), &[], &["open_sheet", "sweep_sheets"], &[]);
}

/// Cell 8: a writer updating one record (`to`) while reading a distinct record (`from`) of the
/// same kind (`Account`), beside a joined `perRow` reader (`audit_team`). Generalized `I18`
/// upgrades the unshadowed `from` key lock to exclusive so Lean's `hasSharedWriter` stays false.
#[test]
fn writer_reading_a_second_record_of_its_kind_does_not_trip_has_shared_writer() {
    use accounts::*;
    let whole = cell("accounts", &Ledger::catalog(), &Ledger::deployment(), &["perRow("], &["copy_cap", "audit_team"], &[]);
    let copy = &whole[whole.find("permission: 1").expect("copy_cap")..];
    let locks: Vec<&str> = copy[..copy.find("reads:").unwrap()].lines().map(str::trim).filter(|l| l.starts_with("lock a0 k0 g0 ")).collect();
    assert!(locks.len() == 2 && locks.iter().all(|l| !l.contains("shared")), "both key locks on copy_cap are exclusive: {locks:?}");
}

/// Cell 9: a hard redemption cap looking up `Coupon` via expression-unique `.first()`
/// (`Src::Aggregate`) and counting `Order` pinned to `Some(coupon.id)`: `DesignNames::read` carries
/// `coupon.id` from the `.first()` read so the dependent `Order(coupon_id)` lock renders cleanly.
#[test]
fn first_lookup_carries_dependent_child_group_lock() {
    use coupons_hard::*;
    let whole = cell("coupons_hard", &Shop::catalog(), &Shop::deployment(), &[], &["redeem_hard", "edit_coupon", "mark_paid"], &[]);
    let redeem = &whole[whole.find("permission: 1").expect("redeem_hard")..];
    let locks = &redeem[..redeem.find("reads:").unwrap()];
    // `redeem_hard` must hold the dependent `Order(coupon_id)` group lock (`k1`, non-key grouping).
    assert!(locks.lines().any(|l| l.trim_start().starts_with("lock a0 k1 g1 ")), "redeem_hard takes dependent Order(coupon_id) lock:\n{locks}");
}

/// Cell 10: a multi-case checkout using `world.snapshot(Order::filter(..), "..").len() < coupon.max_uses`:
/// `Order` is tolerated lock-free (audited by `--deny-anomalies Order`), while `Coupon` stays locked.
#[test]
fn mixed_record_snapshot_soft_cap_is_lock_free_for_snapshot_kind_only() {
    use soft_cap::*;
    let whole = cell("soft_cap", &Storefront::catalog(), &Storefront::deployment(), &[], &["redeem_soft", "edit_coupon"], &[]);
    let redeem = &whole[whole.find("permission: 1").expect("redeem_soft")..];
    let locks = &redeem[..redeem.find("reads:").unwrap()];
    // `Order` is `k2` (`kinds: [Coupon, Plan, Order]`): `redeem_soft` takes NO lock on `Order`.
    assert!(!locks.lines().any(|l| l.trim_start().starts_with("lock a0 k2 ")), "redeem_soft must take no Order lock:\n{locks}");
    if !no_checker() {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lock-grid-soft_cap");
        let deny = Command::new(env!("CARGO_BIN_EXE_miq")).args(["check", dir.to_str().unwrap(), "--deny-anomalies", "Order"]).output().expect("miq runs");
        assert!(!deny.status.success(), "--deny-anomalies Order must refuse redeem_soft:\n{}{}", String::from_utf8_lossy(&deny.stdout), String::from_utf8_lossy(&deny.stderr));
    }
}

/// Cell 11: write-only `world.lock(Grant::group(req.owner))` emits an exclusive advisory group lock
/// without needing a dummy read and produces zero idle-lock warnings.
#[test]
fn write_only_explicit_group_lock_is_honored_without_idle_warning() {
    use write_only_group::*;
    let whole = cell("write_only_group", &Access::catalog(), &Access::deployment(), &["lock a0 k0 g1 [in1]"], &["issue_grant", "issue_capped"], &[]);
    // `issue_grant` is locked (not unlocked/dropped) and shares the exclusive `Grant(owner)` lock.
    let issue = &whole[whole.find("permission: 1").expect("issue_grant")..whole.find("permission: 2").expect("issue_capped")];
    assert!(issue.contains("locked: true"), "issue_grant must be locked:\n{issue}");
    if !no_checker() {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lock-grid-write_only_group");
        let out = Command::new(env!("CARGO_BIN_EXE_miq")).args(["check", dir.to_str().unwrap()]).output().expect("miq runs");
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(!text.contains("idle"), "write-only explicit group lock must not emit an idle-lock warning:\n{text}");
    }
}

/// Cell 12: a hard cap split over parts (`hooks::Pool`): `use_coupon` takes one use from a part with
/// room, `refund` gives it back to the part its redemption carries, `set_cap` splits a new cap
/// over the parts.
#[test]
fn sharded_pool_take_give_back_and_set_total_cap() {
    use sharded_pool::*;
    // `kinds: [Coupon, Part, CouponUse, Tally]`: the take's part lock is `Part(coupon_id)`
    // (`k1 g1`), named by the take's own set (write 0); the taken insert's `CouponUse(coupon_id)`
    // lock by its values
    let whole = cell("sharded_pool", &Desk::catalog(), &Desk::deployment(), &["k2 g1 [in1] shared intent"], &["use_coupon", "refund", "set_cap"], &[]);
    // (shared by two deeds, the lock is written once, as a `%` definition)
    assert!(whole.contains("lock a0 k1 g1 groupOfTarget(1, 0, 1) shared intent"), "the take's part lock:\n{whole}");
    let taker = &whole[whole.find("permission: 1").expect("use_coupon")..whole.find("permission: 2").expect("refund")];
    assert!(taker.contains("+= 1") && taker.contains("insert k2"), "the take is the part's set and the redemption's insert:\n{taker}");
}

/// Cell 13: a child's group values computed from a parent the writer read (`next_ver(d.ver)`, an
/// `#[opaque]` call, and `d.ver + 1`): each names the holder's (`doc`, `ver`) group by the call
/// or the sum over the read's carried field, so no lock is left out.
#[test]
fn group_values_computed_from_a_read_parent_are_named() {
    use versions::*;
    // `kinds: [Doc, Rev, Tally]`: `Rev(doc, ver)` is `k1 g1`; `in2` carries `d.ver`
    cell("versions", &Archive::catalog(), &Archive::deployment(), &["k1 g1 [in0, fn1[in2]] shared intent", "k1 g1 [in0, (in2 + 1)] shared intent"], &["add_rev", "add_rev_plus"], &[]);
}

/// Cell 14: a run's items inserted per template row, as a computed insert (`insert_each_joined`,
/// each item carrying its spec's version) and as a loop's insert (`rows.for_each(|t|
/// world.insert(..))`), beside a holder of the run's group (`close_run`): each writer takes the
/// run's group shared intent (`RunItem(run_id)` at `req.run`), as a single insert does. Beside them,
/// stale reads of the run's items (`world.snapshot`): a count written into a total (`tally_run`)
/// and a per-item `.any` in a request-list loop (`check_run`) take no `RunItem` lock, and
/// `--deny-anomalies RunItem` refuses them. A loop over a snapshot (`purge_run`, deleting the
/// records it ranges over) keeps its selection guarded: the checker refuses a loop over an unheld
/// read (`readsFact`), and no lock names the groups of the records a stale read found.
#[test]
fn joined_child_insert() {
    use run_items::*;
    // `RunItem(run_id)` is `k1 g1`: both writers' lock (one shared `%` definition), each needed
    // (their controls are refused)
    let whole = cell("run_items", &Runs::catalog(), &Runs::deployment(), &["k1 g1 [in1] shared intent"], &["start_run", "start_run_loop", "close_run"], &[]);
    let deed = |p: usize| {
        let d = &whole[whole.find(&format!("permission: {p}\n")).unwrap_or_else(|| panic!("permission {p}"))..];
        let end = d[1..].find("permission: ").map_or(d.len(), |e| e + 1);
        d[..end].to_string()
    };
    for (p, name) in [(4, "tally_run"), (6, "check_run")] {
        let d = deed(p);
        assert!(d.contains("locked: false") && !d.contains("lock a0 k1 "), "{name} takes no RunItem lock:\n{d}");
    }
    if !no_checker() {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lock-grid-run_items");
        let deny = Command::new(env!("CARGO_BIN_EXE_miq")).args(["check", dir.to_str().unwrap(), "--deny-anomalies", "RunItem"]).output().expect("miq runs");
        let text = format!("{}{}", String::from_utf8_lossy(&deny.stdout), String::from_utf8_lossy(&deny.stderr));
        assert!(!deny.status.success(), "--deny-anomalies RunItem refuses:\n{text}");
        for name in ["tally_run", "check_run"] {
            assert!(text.contains(&format!("DENIED {name}:")), "{name} is denied:\n{text}");
        }
    }
}

/// Cell 15: a request-list loop looking up each item's record by its key, held or read stale, beside a
/// writer of the kind (`rekey`). A single-field key (`Price::key(item.item_id)`): held by `price_cart`
/// (`perItem(.., [0]) shared`), read stale by `price_stale` (no lock, its found validated, its field
/// decision a named anomaly). A composite key (`CatalogItem::key(item.item_id, item.ver)`, `grade`):
/// held `perItem(.., [0, 1]) shared`, which the checker credits as the records keyed by some item's
/// parts paired (`Meaning.packedKeyAmong`, `keyedByItem`); without its locks `grade` is refused.
#[test]
fn loop_key_lookup() {
    use grading::*;
    let cat = mithaq::inspect::Catalog::builder().kind::<CatalogItem>().kind::<Price>().kind::<LineResult>().kind::<OrderTotal>().deed::<price_cart>().deed::<price_stale>().deed::<rekey>().build();
    let whole = cell("loop_key_lookup", &cat, &Grades::deployment(), &["perItem(listSpec(2, 10000, 100), [0]) shared"], &["price_cart"], &[]);
    let stale = &whole[whole.find("permission: 2\n").expect("price_stale")..whole.find("permission: 3\n").expect("rekey")];
    assert!(stale.contains("locked: false") && !stale.contains("lock a0 "), "price_stale takes no lock:\n{stale}");
    // the composite key: `grade` passes under its per-item lock on both key parts
    cell("grading", &Grades::catalog(), &Grades::deployment(), &["perItem(listSpec(2, 10000, 100), [0, 1]) shared"], &["grade", "price_cart"], &[]);
}
