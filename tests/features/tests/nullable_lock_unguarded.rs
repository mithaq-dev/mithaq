//! The negative control of `nullable_lock` written in Rust: `delete_part` without its
//! `if let Some(id) = ..` guard, so the parent is written for a part that names none (parent `0`
//! stands in for "none"). The whole design is refused: for a part with no parent, the write of
//! parent 0's count is under no lock, and `set_cap` decides on that count.
//!
//! A file of its own: its kinds have the names of the case's, and a test binary holds one of each.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PartId(pub String);

#[kind(in = Records, stored_as = "parents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    #[key]
    pub id: i64,
    pub cap: i64,
    pub count: i64,
}

#[kind(in = Records, stored_as = "parts", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    #[key]
    pub id: PartId,
    #[reference(to = Parent)]
    pub parent_id: Option<i64>,
}

#[derive(Debug, Rejection)]
pub enum Refuse {
    NoPart,
    NoParent,
    Full,
    CapUnderCount,
}

#[derive(Request)]
pub struct AddPart {
    pub part: PartId,
    pub parent: i64,
}

#[deed]
pub fn add_part(world: &World<Records>, req: AddPart) -> Result<(), Refuse> {
    let parent = world.require(Parent::key(req.parent), Refuse::NoParent)?;
    world.ensure(parent.count < parent.cap, Refuse::Full)?;
    world.update(parent, |p| p.count += 1);
    world.insert(Part::new().id(req.part).parent_id(req.parent));
    Ok(())
}

#[derive(Request)]
pub struct DeletePart {
    pub part: PartId,
}

#[deed]
pub fn delete_part(world: &World<Records>, req: DeletePart) -> Result<(), Refuse> {
    let part = world.get(Part::key(req.part)).ok_or(Refuse::NoPart)?;
    world.delete(Part::key(req.part));
    // the one change: no `if let Some(id) = part.parent_id`
    let id = part.parent_id.unwrap_or(0);
    if let Some(parent) = world.get(Parent::key(id)) {
        world.update(parent, |p| p.count -= 1);
    }
    Ok(())
}

#[derive(Request)]
pub struct SetCap {
    pub parent: i64,
    pub cap: i64,
}

#[deed]
pub fn set_cap(world: &World<Records>, req: SetCap) -> Result<(), Refuse> {
    world.lock(Parent::key(req.parent));
    let parent = world.require(Parent::key(req.parent), Refuse::NoParent)?;
    world.ensure(req.cap >= parent.count, Refuse::CapUnderCount)?;
    world.update(parent, |p| p.cap.set(req.cap));
    Ok(())
}

app! {
    pub Records {
        kinds: [Parent, Part],
        deeds: [add_part, delete_part, set_cap],
    }
}

fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}

#[test]
fn without_the_guard_the_whole_design_is_refused() {
    let dep = mithaq_pg::deployment(&[("Parent", "parents"), ("Part", "parts")], &[]);
    let whole = mithaq_cli::export(&catalog(), &dep).unwrap_or_else(|e| panic!("the control must export: {e:?}")).whole;
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    let answers = mithaq_cli::check_batch(&checker, &whole).expect("mithaq-check answers");
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["ok"], false, "the control must be refused:\n{whole}");
    let pairs: Vec<(&str, &str)> = answers[0]["refusals"].as_array().unwrap().iter().map(|r| (r["rule"].as_str().unwrap(), r["lack"]["name"].as_str().unwrap())).collect();
    // one refusal per lock on the parent that the unguarded write skips
    assert!(!pairs.is_empty() && pairs.iter().all(|p| *p == ("LockingDiscipline", "writerNotLocked")), "{pairs:?}");
}
