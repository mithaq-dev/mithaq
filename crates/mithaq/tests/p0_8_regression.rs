//! Regression tests for Batch 2 (P0-8 DSL & Macro fixes):
//! 1. `LockShared for Query<K, Grouped>` pushes a shared group `LockRef`
//! 2. `Group::one()` returns `Option<Rec<C, Pinned>>` (works with `#[owner]` kinds)
//! 3. `VERBS` includes `"insert_each_joined"` so `#[deed]` registers `V2_SITE`
//! 4. Handles (`Val`, `Rec`, `Group`, `Whole`, `Held`, `List`) are `!Send + !Sync`
//! 5. `Rec` checks debug `scope` on use across runs
//! 6. `MithaqNoneRet` supports `()`, `Result<T, E>`, and `Sym<A>`
//! 7. `ReadStale` supports `Query<K, All>` and `Query<K, Grouped>`
//! 8. `named_deed!` compiles cleanly from downstream crates (`mithaq::Named` re-exported)
//! 9. Snapshot anomaly & `Joint::between` interning reuses static slices without per-call leaks

use mithaq::hooks::{Joint, Key, MachineState};
use mithaq::inspect::{trace_paths, Outcome};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct RegStore;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum RegRefuse {
    NotFound,
}

#[kind(in = RegStore, stored_as = "owners", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    #[key]
    pub id: OwnerId,
    pub label: String,
    pub note: Option<String>,
}

#[kind(in = RegStore, stored_as = "children", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    #[key]
    pub id: ChildId,
    #[owner]
    #[reference(to = Owner, enforced)]
    pub owner_id: OwnerId,
    pub count: i64,
}

#[kind(in = RegStore, stored_as = "grouped_items", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedItem {
    #[key]
    pub id: ItemId,
    #[group]
    pub owner_id: OwnerId,
    pub score: i64,
}

#[derive(Request)]
pub struct ByOwner {
    pub owner_id: OwnerId,
}

#[derive(Item)]
pub struct LineInput {
    pub id: ItemId,
    pub owner_id: OwnerId,
    pub score: i64,
}

#[derive(Request)]
pub struct BatchInsertReq {
    pub lines: Vec<LineInput>,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct SimpleAns {
    pub total: i64,
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// 1. LockShared for Query<K, Grouped>
// ---------------------------------------------------------------------------

#[deed]
pub fn read_group_shared(world: &World<RegStore>, req: ByOwner) -> Result<i64, RegRefuse> {
    let g = world.lock_shared(GroupedItem::group(req.owner_id));
    Ok(g.len())
}

#[test]
fn lock_shared_grouped_records_shared_group_lock() {
    let trace = trace_paths::<read_group_shared>(200);
    let done = trace
        .paths
        .iter()
        .find(|p| matches!(p.outcome, Outcome::Done { .. }))
        .expect("read_group_shared must have a Done path");
    assert!(
        done.locks.iter().any(|l| l.kind == "GroupedItem" && l.shared && l.group),
        "expected a shared group LockRef on GroupedItem, got: {:?}",
        done.locks
    );
}

// ---------------------------------------------------------------------------
// 2. Group::one() returns Rec<C, Pinned> (works with #[owner] kinds)
// ---------------------------------------------------------------------------

#[deed]
pub fn bump_owner_child(world: &World<RegStore>, req: ByOwner) -> Result<(), RegRefuse> {
    let held = world.hold(Owner::key(req.owner_id));
    let child = held.owned::<Child>().one().ok_or(RegRefuse::NotFound)?;
    world.update(child, |c| c.count += 1);
    Ok(())
}

#[test]
fn group_one_returns_pinned_rec_for_owner_kind() {
    let trace = trace_paths::<bump_owner_child>(200);
    assert!(
        trace.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "bump_owner_child should have a Done path"
    );
    assert!(
        trace.paths.iter().any(|p| matches!(p.outcome, Outcome::Refused { .. })),
        "bump_owner_child should have a Refused path"
    );
}

// ---------------------------------------------------------------------------
// 3. VERBS includes "insert_each_joined"
// ---------------------------------------------------------------------------

#[deed]
pub fn insert_joined_batch(world: &World<RegStore>, req: BatchInsertReq) -> Result<(), RegRefuse> {
    world.insert_each_joined(
        req.lines,
        |l| Owner::key(l.owner_id),
        |l, _owner| {
            GroupedItem::new()
                .id(l.id)
                .owner_id(l.owner_id)
                .score(l.score)
        },
    );
    Ok(())
}

#[test]
fn verbs_covers_insert_each_joined() {
    let sites = <insert_joined_batch as mithaq::Deed>::sites();
    assert!(
        !sites.is_empty(),
        "insert_each_joined must trigger V2_SITE registration in #[deed]"
    );
    let trace = trace_paths::<insert_joined_batch>(200);
    assert!(
        trace.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "insert_joined_batch should trace a Done path"
    );
}

// ---------------------------------------------------------------------------
// 4. Handles are !Send and !Sync
// ---------------------------------------------------------------------------

#[test]
fn handles_are_not_send_and_not_sync() {
    trait AmbiguousIfSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    struct IsSend;
    impl<T: Send + ?Sized> AmbiguousIfSend<IsSend> for T {}

    trait AmbiguousIfSync<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    struct IsSync;
    impl<T: Sync + ?Sized> AmbiguousIfSync<IsSync> for T {}

    fn assert_not_send_not_sync<T: ?Sized>()
    where
        T: AmbiguousIfSend<()> + AmbiguousIfSync<()>,
    {
        <T as AmbiguousIfSend<()>>::check();
        <T as AmbiguousIfSync<()>>::check();
    }

    // If any of these implemented Send or Sync, the unconstrained method call would fail
    // ambiguity resolution unless we call via the trait — instead, use a blanket marker that
    // compiles ONLY when T is !Send / !Sync via inherent-vs-trait method dispatch.
    struct Check<T: ?Sized>(std::marker::PhantomData<T>);

    trait NotSendFallback {
        const IS_SEND: bool = false;
    }
    impl<T: ?Sized> NotSendFallback for Check<T> {}
    impl<T: Send + ?Sized> Check<T> {
        const IS_SEND: bool = true;
    }

    trait NotSyncFallback {
        const IS_SYNC: bool = false;
    }
    impl<T: ?Sized> NotSyncFallback for Check<T> {}
    impl<T: Sync + ?Sized> Check<T> {
        const IS_SYNC: bool = true;
    }

    assert_not_send_not_sync::<Val<i64>>();
    assert!(Check::<i64>::IS_SEND && Check::<i64>::IS_SYNC);
    assert!(!Check::<Val<i64>>::IS_SEND && !Check::<Val<i64>>::IS_SYNC);
    assert!(!Check::<Rec<Owner>>::IS_SEND && !Check::<Rec<Owner>>::IS_SYNC);
    assert!(!Check::<Group<GroupedItem>>::IS_SEND && !Check::<Group<GroupedItem>>::IS_SYNC);
    assert!(!Check::<Whole<Owner>>::IS_SEND && !Check::<Whole<Owner>>::IS_SYNC);
    assert!(!Check::<Held<Owner>>::IS_SEND && !Check::<Held<Owner>>::IS_SYNC);
    assert!(!Check::<List<LineInput>>::IS_SEND && !Check::<List<LineInput>>::IS_SYNC);
    assert!(!Check::<Sel<Owner>>::IS_SEND && !Check::<Sel<Owner>>::IS_SYNC);
    assert!(!Check::<OwnedSel<Child>>::IS_SEND && !Check::<OwnedSel<Child>>::IS_SYNC);
    assert!(!Check::<World<RegStore>>::IS_SEND && !Check::<World<RegStore>>::IS_SYNC);
    assert!(!Check::<mithaq::Assign<Owner, i64>>::IS_SEND && !Check::<mithaq::Assign<Owner, i64>>::IS_SYNC);
}

// ---------------------------------------------------------------------------
// 5. Rec cross-scope panic in debug builds
// ---------------------------------------------------------------------------

#[cfg(debug_assertions)]
#[test]
fn rec_escaped_from_run_panics_in_debug() {
    use std::cell::RefCell;

    thread_local! {
        static ESCAPED: RefCell<Option<Rec<Owner>>> = const { RefCell::new(None) };
    }

    #[deed]
    fn capture_owner(world: &World<RegStore>, req: ByOwner) -> Result<(), RegRefuse> {
        if let Some(o) = world.get(Owner::key(req.owner_id)) {
            ESCAPED.with(|e| *e.borrow_mut() = Some(o));
        }
        Ok(())
    }

    let _ = trace_paths::<capture_owner>(200);
    let stale = ESCAPED.with(|e| e.borrow_mut().take()).expect("captured a Rec during trace");

    // Even inside a fresh run that allocates its own slot 0, dereferencing the escaped Rec must
    // panic because its originating debug scope is no longer active.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        mithaq::with_run(|| {
            let _ = stale.label;
        });
    }));
    assert!(res.is_err(), "using an escaped Rec in a new run must panic in debug builds");
}

// ---------------------------------------------------------------------------
// 6. MithaqNoneRet for (), Result<T, E>, and Sym<A>
// ---------------------------------------------------------------------------

#[deed_fn]
fn helper_unit(world: &World<RegStore>, id: Val<OwnerId>, note: Val<Option<String>>) {
    world.insert(Owner::new().id(id).label("a").note(note));
}

#[deed_fn]
fn helper_result_unit(world: &World<RegStore>, id: Val<OwnerId>, note: Val<Option<String>>) -> Result<(), RegRefuse> {
    world.insert(Owner::new().id(id).label("b").note(note));
    Ok(())
}

#[deed_fn]
fn helper_sym(total: Val<i64>, note: Val<Option<String>>) -> Sym<SimpleAns> {
    rec!(SimpleAns { total, note })
}

#[deed]
pub fn test_none_ret_helpers(world: &World<RegStore>, req: ByOwner) -> Result<SimpleAns, RegRefuse> {
    helper_unit(world, req.owner_id, None);
    helper_result_unit(world, req.owner_id, None)?;
    let _plain_some: Option<Option<i64>> = Option::Some(None);
    let _plain_ok: Result<Option<i64>, RegRefuse> = Result::Ok(None);
    Ok(helper_sym(42, None))
}

#[test]
fn mithaq_none_ret_unit_result_and_sym() {
    let trace = trace_paths::<test_none_ret_helpers>(200);
    assert!(
        trace.paths.iter().any(|p| matches!(p.outcome, Outcome::Done { .. })),
        "test_none_ret_helpers should trace cleanly"
    );
}

// ---------------------------------------------------------------------------
// 7. ReadStale for All and Grouped queries
// ---------------------------------------------------------------------------

#[deed]
pub fn snapshot_all_and_group(world: &World<RegStore>, req: ByOwner) -> Result<(), RegRefuse> {
    let all_owners = world.snapshot(Owner::all(), "stale owner scan");
    let group_items = world.snapshot(GroupedItem::group(req.owner_id), "stale group scan");
    if all_owners.is_empty() && group_items.is_empty() {
        return Err(RegRefuse::NotFound);
    }
    Ok(())
}

#[test]
fn read_stale_supports_all_and_grouped() {
    let trace = trace_paths::<snapshot_all_and_group>(200);
    assert!(
        trace.anomalies.iter().any(|a| a.because == "stale owner scan"),
        "expected anomaly for Owner::all() snapshot, got: {:?}",
        trace.anomalies
    );
    assert!(
        trace.anomalies.iter().any(|a| a.because == "stale group scan"),
        "expected anomaly for GroupedItem::group(..) snapshot, got: {:?}",
        trace.anomalies
    );
    // Repeated trace reuses the exact same interned slice pointer (no per-trace leak).
    let trace2 = trace_paths::<snapshot_all_and_group>(200);
    assert!(
        std::ptr::eq(trace.anomalies.as_ptr(), trace2.anomalies.as_ptr()),
        "re-tracing a snapshot deed must reuse the interned slice"
    );
}

// ---------------------------------------------------------------------------
// 8. named_deed! compiles cleanly from downstream crates
// ---------------------------------------------------------------------------

mithaq::named_deed! {
    ExternalSettlement = "external_settlement",
}

#[test]
fn named_deed_compiles_from_downstream_crate() {
    assert_eq!(<ExternalSettlement as mithaq::Named>::NAME, "external_settlement");
}

// ---------------------------------------------------------------------------
// 9. Joint::between interns state-name slices (no per-call leak)
// ---------------------------------------------------------------------------

struct OrderState(&'static str);
impl MachineState for OrderState {
    type Kind = Owner;
    fn state_name(&self) -> &'static str {
        self.0
    }
}

struct ItemState(&'static str);
impl MachineState for ItemState {
    type Kind = GroupedItem;
    fn state_name(&self) -> &'static str {
        self.0
    }
}

#[test]
fn joint_between_interns_state_slices() {
    let link: Field<Owner, Key<GroupedItem>> = Field::new("item_id");
    let j1 = Joint::between("order_item", &[OrderState("done")], link, &[ItemState("used")]);
    let j2 = Joint::between("order_item", &[OrderState("done")], link, &[ItemState("used")]);
    assert!(std::ptr::eq(j1.a_states.as_ptr(), j2.a_states.as_ptr()));
    assert!(std::ptr::eq(j1.b_states.as_ptr(), j2.b_states.as_ptr()));
}
