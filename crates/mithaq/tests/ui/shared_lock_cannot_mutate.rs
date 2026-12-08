// `world.lock_shared(K::all())` and `world.lock_shared(K::group(v))` return read-only handles
// (`SharedLock`): mutating via `.insert`, `.replace_with`, `world.update`, `world.delete`, or
// a record read through them (`SharedPinned`) must fail at compile time.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct App;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId(pub i64);

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerId(pub i64);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Empty,
}

#[kind(in = App, stored_as = "items", ids = natural)]
pub struct Item {
    #[key]
    pub id: ItemId,
    #[group]
    pub owner: OwnerId,
    pub count: i64,
}

#[derive(Item)]
pub struct Line {
    pub id: ItemId,
    pub count: i64,
}

#[derive(Request)]
pub struct Req {
    pub id: ItemId,
    pub owner: OwnerId,
    pub lines: Vec<Line>,
}

#[deed]
pub fn mutate_shared_whole(world: &World<App>, req: Req) -> Result<(), Refuse> {
    let all = world.lock_shared(Item::all());
    all.insert(Item::new().id(req.id).owner(req.owner).count(1));
    world.update(all, |i| i.count += 1);
    world.delete(all);
    Ok(())
}

#[deed]
pub fn mutate_shared_group(world: &World<App>, req: Req) -> Result<(), Refuse> {
    let grp = world.lock_shared(Item::group(req.owner));
    grp.insert(Item::new().id(req.id).owner(req.owner).count(1));
    grp.replace_with(req.lines, |l| Item::new().id(l.id).owner(req.owner).count(l.count));
    world.update(grp, |i| i.count += 1);
    world.delete(grp.filter(|i| i.count > 0));
    if let Some(r) = grp.one() {
        world.delete(r);
    }
    Ok(())
}

fn main() {}
