//! One new record per record of a selection, each holding a value of the record the request names.
//!
//! `open_schedule` copies every slot of a schedule into a receipt, each with the count the
//! schedule has. The count is read **once, before the per-record closure**, from the schedule the
//! request names and the deed locks; the closure of `world.insert_each` then uses that value.
//! `set_count` changes the count and `add_slot` adds a slot.
//!
//! *Example.* Schedule S has count 7 and slots 1 and 2. `open_schedule` is held inside its
//! commit, its locks taken; `set_count` of S to 9 waits for it; the two receipts hold 7, the
//! count at the commit of `open_schedule`.
//!
//! What this case does not cover (gap `gap-insert-from-join`, open): a read made *inside* the
//! closure, of a record each selected record names (`world.get(Schedule::key(s.schedule))`
//! per slot), where the records named differ from one to the next. There is no form to hold "the
//! records these rows name"; the deed is refused with `Isolation / readNotLocked`.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct ScheduleId(pub String);

/// `schedules`.
#[kind(in = Records, stored_as = "schedules")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    #[key]
    pub id: ScheduleId,
    pub count: i64,
}

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct Id(pub String);

/// `slots`: the slots of a schedule.
#[kind(in = Records, stored_as = "slots", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    #[key]
    pub id: Id,
    #[group]
    pub schedule: ScheduleId,
    pub number: i64,
}

/// `receipts`: a slot as copied, with its schedule's count at the copy's commit.
#[kind(in = Records, stored_as = "receipts", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    #[key]
    pub id: Id,
    pub number: i64,
    pub count: i64,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

/// Copies each slot of the schedule into a receipt holding the schedule's count.
#[derive(Request)]
pub struct OpenSchedule {
    pub schedule: ScheduleId,
}

#[deed]
pub fn open_schedule(world: &World<Records>, req: OpenSchedule) -> Result<(), Refuse> {
    let _ = world.lock_shared(Schedule::key(req.schedule));
    let schedule = world.require(Schedule::key(req.schedule), Refuse::Gone)?;
    let count = schedule.count;
    let slots = world.get(Slot::filter(|s| s.schedule == req.schedule));
    world.insert_each(slots, |s| Receipt::new().id(s.id).number(s.number).count(count));
    Ok(())
}

/// Sets a schedule's count.
#[derive(Request)]
pub struct SetCount {
    pub schedule: ScheduleId,
    pub count: i64,
}

#[deed]
pub fn set_count(world: &World<Records>, req: SetCount) -> Result<(), Refuse> {
    let schedule = world.require(Schedule::key(req.schedule), Refuse::Gone)?;
    world.update(schedule, |s| s.count.set(req.count));
    Ok(())
}

/// Adds a slot to a schedule.
#[derive(Request)]
pub struct AddSlot {
    pub slot: Id,
    pub schedule: ScheduleId,
    pub number: i64,
}

#[deed]
pub fn add_slot(world: &World<Records>, req: AddSlot) -> Result<(), Refuse> {
    world.insert(Slot::new().id(req.slot).schedule(req.schedule).number(req.number));
    Ok(())
}

app! {
    pub Records {
        kinds: [Schedule, Slot, Receipt],
        deeds: [open_schedule, set_count, add_slot],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
