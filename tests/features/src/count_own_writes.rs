//! A filtered count over a group the deed itself writes keeps the lock on the whole group.
//!
//! `take_lines` stores one seat per line in a course, each flagged high or not, and records on
//! the course how many high seats the course had when the request read them. It takes the lock on
//! the course's seats (`world.lock(Seat::group(req.course))`) and reads and inserts through it.
//!
//! The lock stays on every seat of the course (`lock .. g1 [in0]`, grouped by `course`): the
//! filter `high == true` narrows what is counted, not what is locked. Before, the lock narrowed to
//! the group (`course`, `high = true`), which the deed's own inserts with the flag unset are not
//! in, and the deed was refused (`writerNotLocked`) alone and whole.
//!
//! *Example.* Lines 2, 5 and 7 with limit 4 store three seats, two of them high. A second request
//! for the same course waits for the first, so it counts those two. `add_seat`, which only inserts
//! a seat, takes the course's group as writers do: it waits for a `take_lines` of its course and
//! for no request of another course.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct CourseId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct SeatId(pub String);

/// `courses`: `count` is the number of high seats the last request read.
#[kind(in = Records, stored_as = "courses")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Course {
    #[key]
    pub id: CourseId,
    pub count: Option<i64>,
}

/// `seats`: one per line taken, in a course.
#[kind(in = Records, stored_as = "seats", ids = natural)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    #[key]
    pub id: SeatId,
    #[group]
    pub course: CourseId,
    pub number: i64,
    pub high: Option<bool>,
}

/// One line of the request.
#[derive(Item, Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub seat: SeatId,
    pub number: i64,
}

/// The case's deed refuses nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

/// Stores the lines as seats of the course and records the count of high seats as read.
#[derive(Request)]
pub struct TakeLines {
    pub course: CourseId,
    pub lines: Vec<Line>,
    pub limit: i64,
}

#[deed]
pub fn take_lines(world: &World<Records>, req: TakeLines) -> Result<(), Refuse> {
    let _ = world.hold(Course::key(req.course));
    let _ = world.expect(Course::by_key(req.course), "exists");
    let stored = world.lock(Seat::group(req.course));
    world.insert_each(req.lines, |line| {
        Seat::new()
            .id(line.seat)
            .course(req.course)
            .number(line.number)
            .high((line.number > req.limit).then_else::<bool>(true, false))
    });
    let high = stored.filter(|e| e.high == Some(true)).len();
    world.update(Course::key(req.course), |c| c.count.set(Some(high)));
    Ok(())
}

/// Stores one seat of a course, flagged as given. It decides on nothing and takes no lock of its
/// own: as a writer of the course's seats it waits for a `take_lines` of that course.
#[derive(Request)]
pub struct AddSeat {
    pub seat: SeatId,
    pub course: CourseId,
    pub number: i64,
    pub high: bool,
}

#[deed]
pub fn add_seat(world: &World<Records>, req: AddSeat) -> Result<(), Refuse> {
    world.insert(Seat::new().id(req.seat).course(req.course).number(req.number).high(req.high));
    Ok(())
}

app! {
    pub Records {
        kinds: [Course, Seat],
        deeds: [take_lines, add_seat],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
