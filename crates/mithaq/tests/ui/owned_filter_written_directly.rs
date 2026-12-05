// Direct filtered delete on an `#[owner]` kind still fails at compile time naming the owner,
// even though `notes.filter(..)` (returning `OwnedSel<Note>`) is accepted.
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
pub struct DeleteByTitle {
    pub title: String,
}

#[deed]
pub fn delete_by_title(world: &World<Desk>, req: DeleteByTitle) -> Result<(), Refuse> {
    world.delete(Note::filter(|n| n.title == req.title));
    Ok(())
}

fn main() {}
