// Direct `Sel::for_each(|n| world.delete(n))` on an `#[owner]` kind still fails at compile time
// naming the owner, because `Sel::for_each` yields `Rec<Note, Direct>` (unlike `OwnedSel::for_each`,
// which yields `Rec<Note, Pinned>`).
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Desk;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HolderId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct NoteId(pub String);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

#[kind(in = Desk, stored_as = "holders")]
pub struct Holder {
    #[key]
    pub id: HolderId,
}

#[kind(in = Desk, stored_as = "notes", ids = fresh)]
pub struct Note {
    #[key]
    pub id: NoteId,
    #[owner]
    #[reference(to = Holder, enforced)]
    pub holder: HolderId,
    pub title: String,
}

#[derive(Request)]
pub struct WipeAll {
    pub dummy: i64,
}

#[deed]
pub fn wipe_all(world: &World<Desk>, _req: WipeAll) -> Result<(), Refuse> {
    world.get(Note::all()).for_each(|n| world.delete(n));
    Ok(())
}

fn main() {}
