// A selection is written as a whole: `for r in sel` does not compile, and the note names the verbs.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Store;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

#[kind(in = Store, stored_as = "entries")]
pub struct Entry {
    #[key]
    pub id: EntryId,
    pub mark: i64,
}

#[derive(Request)]
pub struct ClearMarked {
    pub mark: i64,
}

#[deed]
pub fn clear_marked(world: &World<Store>, req: ClearMarked) -> Result<(), Refuse> {
    let sel = world.get(Entry::filter(|e| e.mark == req.mark));
    for r in sel {
        world.delete(r);
    }
    Ok(())
}

fn main() {}
