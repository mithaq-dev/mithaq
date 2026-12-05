use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParentId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PartId(pub String);

#[kind(in = Records, stored_as = "parents")]
pub struct Parent {
    #[key]
    pub id: ParentId,
    pub cap: i64,
    pub count: i64,
}

#[kind(in = Records, stored_as = "parts", ids = fresh)]
pub struct Part {
    #[key]
    pub id: PartId,
    #[reference(to = Parent)]
    pub parent_id: Option<ParentId>,
}

#[derive(Debug, Rejection)]
pub enum Refuse {
    NoPart,
    NoParent,
    CapUnderCount,
}

#[derive(Request)]
pub struct DeletePart {
    pub part: PartId,
}

#[deed]
pub fn delete_part(world: &World<Records>, req: DeletePart) -> Result<(), Refuse> {
    let part = world.get(Part::key(req.part)).ok_or(Refuse::NoPart)?;
    world.delete(part);
    if let Some(id) = part.parent_id {
        if let Some(parent) = world.get(Parent::key(id)) {
            world.update(parent, |p| p.count -= 1);
        }
    }
    Ok(())
}

#[derive(Request)]
pub struct SetCap {
    pub parent: ParentId,
    pub cap: i64,
}

#[deed]
pub fn set_cap(world: &World<Records>, req: SetCap) -> Result<(), Refuse> {
    let parent = world.get(Parent::key(req.parent)).ok_or(Refuse::NoParent)?;
    if req.cap < parent.count {
        return Err(Refuse::CapUnderCount);
    }
    world.update(parent, |p| p.cap.set(req.cap));
    Ok(())
}

app! {
    pub Records {
        kinds: [Parent, Part],
        deeds: [delete_part, set_cap],
    }
}

pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
