// A kind with an `#[owner]` field is written only through its owner's group: a direct
// `world.insert(Note::new()..)` does not compile, and the message names the owner.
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
pub struct CreateNote {
    pub note: NoteId,
    pub title: String,
}

#[deed]
pub fn create_note(world: &World<Desk>, req: CreateNote) -> Result<(), Refuse> {
    world.insert(Note::new().id(req.note).title(req.title));
    Ok(())
}

fn main() {}
