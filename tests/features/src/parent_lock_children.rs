//! A lock on the holder's record orders the holder's notes: no lock on a note, no `#[group]`.
//!
//! A holder keeps notes, and no two notes of one holder share a title. `Note::holder` names the
//! holder by a reference no deed changes (`#[owner]`). Every deed that writes a note first holds
//! the holder's record exclusively (`world.hold(Holder::key(req.holder)).owned::<Note>()`), and
//! reads and writes only notes of that holder. The planner then declares the region "the holder's
//! record keeps the notes naming it" (`regions=` in the export), restates a write by key as a
//! write of the note *of that holder*, and takes no lock on `Note`.
//!
//! *Example.* Holder 1 has note "a". `add_note` of "b" locks holder 1 and reads that "b" is free;
//! `replace_note` of "a" to "b" asks for holder 1 and waits; the first commits, the second reads
//! "b" taken and answers `Taken`. One note "b" is stored. A request on holder 2 does not wait.
//!
//! The region is declared only where every writer of `Note` holds the holder exclusively at the
//! note's holder, and no deed changes `Note::holder`; otherwise the planner declares nothing and
//! the deeds are refused (`tests/parent_lock_children.rs`).

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct HolderId(pub String);

/// `holders`.
#[kind(in = Records, stored_as = "holders")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    #[key]
    pub id: HolderId,
}

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct NoteId(pub String);

/// `notes`: within one holder, a title has at most one note.
#[kind(in = Records, stored_as = "notes", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    #[key]
    pub id: NoteId,
    #[owner]
    #[reference(to = Holder)]
    pub holder: HolderId,
    pub title: String,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Taken,
    Gone,
}

/// Adds a note to the holder, if the holder has none of that title.
#[derive(Request)]
pub struct AddNote {
    pub holder: HolderId,
    pub note: NoteId,
    pub title: String,
}

#[deed]
pub fn add_note(world: &World<Records>, req: AddNote) -> Result<(), Refuse> {
    let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
    world.ensure(notes.filter(|n| n.title == req.title).is_empty(), Refuse::Taken)?;
    notes.insert(Note::new().id(req.note).title(req.title));
    Ok(())
}

/// Gives the holder's note a new title, if no other note of the holder has it.
#[derive(Request)]
pub struct ReplaceNote {
    pub holder: HolderId,
    pub note: NoteId,
    pub title: String,
}

#[deed]
pub fn replace_note(world: &World<Records>, req: ReplaceNote) -> Result<(), Refuse> {
    let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
    let found = notes.get(req.note).ok_or(Refuse::Gone)?;
    world.ensure(notes.filter(|n| n.title == req.title && n.id != req.note).is_empty(), Refuse::Taken)?;
    world.update(found, |n| n.title.set(req.title));
    Ok(())
}

/// Deletes the holder's note.
#[derive(Request)]
pub struct DeleteNote {
    pub holder: HolderId,
    pub note: NoteId,
}

#[deed]
pub fn delete_note(world: &World<Records>, req: DeleteNote) -> Result<(), Refuse> {
    let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
    let found = notes.get(req.note).ok_or(Refuse::Gone)?;
    world.delete(found);
    Ok(())
}

app! {
    pub Records {
        kinds: [Holder, Note],
        deeds: [add_note, replace_note, delete_note],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
