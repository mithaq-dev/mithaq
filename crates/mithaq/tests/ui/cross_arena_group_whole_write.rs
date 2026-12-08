// Writing through `Whole::insert*`, `Group::insert`, or `Group::replace_with` for a kind in
// another arena than the deed's `World<Arena>` must fail at compile time (`CommitsIn`).

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct AppA;

#[store(keeper = postgres)]
pub struct AppB;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Empty,
}

#[kind(in = AppB, stored_as = "owners", ids = natural)]
pub struct OtherOwner {
    #[key]
    pub id: OwnerId,
}

#[kind(in = AppB, stored_as = "notes", ids = natural)]
pub struct OtherNote {
    #[key]
    pub id: NoteId,
    #[owner]
    #[reference(to = OtherOwner, enforced)]
    pub owner: OwnerId,
    pub body: String,
}

#[kind(in = AppB, stored_as = "tags", ids = natural)]
pub struct OtherTag {
    #[key]
    pub id: NoteId,
    #[group]
    pub owner: OwnerId,
}

#[derive(Item)]
pub struct NoteLine {
    pub id: NoteId,
    pub body: String,
}

#[derive(Request)]
pub struct CrossReq {
    pub owner: OwnerId,
    pub note: NoteId,
    pub lines: Vec<NoteLine>,
}

#[deed]
pub fn write_other_arena_handles(world: &World<AppA>, req: CrossReq) -> Result<(), Refuse> {
    let all = world.lock(OtherTag::all());
    all.insert(OtherTag::new().id(req.note).owner(req.owner));

    let grp = world.lock(OtherTag::group(req.owner));
    grp.insert(OtherTag::new().id(req.note).owner(req.owner));

    let held = world.hold(OtherOwner::key(req.owner));
    let notes = held.owned::<OtherNote>();
    notes.insert(OtherNote::new().id(req.note).body("hi"));
    notes.replace_with(req.lines, |l| OtherNote::new().id(l.id).body(l.body));
    Ok(())
}

fn main() {}
