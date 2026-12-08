//! A name free per owner: three deeds that keep `(owner, name)` unique through the owner's group.
//!
//! An account keeps labels, and no two labels of one account share a name. `add_label` and
//! `replace_label` check the name, then write; `delete_label` removes one label. The label's
//! `owner` field is its `#[group]`: the one field its records are locked by. Each deed takes
//! the lock on the owner's labels and reads and writes through it (`Label::group(req.owner)`), or
//! takes one label of the owner (`Label::key(req.label)`).
//!
//! *Example.* Account 1 has label "a". `add_label` of "b" reads that "b" is free and is held before
//! its commit; `replace_label` of "a" to "b" then waits for the lock on account 1's labels; the
//! first commits, the second reads "b" taken and answers `Taken`. One label "b" is stored.
//!
//! Nothing here locks the `Account` record. The same order written as "lock the owner's record
//! first", with no `#[group]`, is the case `parent_lock_children`.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct AccountId(pub String);

/// `accounts`.
#[kind(in = Records, stored_as = "accounts")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    #[key]
    pub id: AccountId,
}

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct LabelId(pub String);

/// `labels`: within one owner, a name has at most one label.
#[kind(in = Records, stored_as = "labels", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    #[key]
    pub id: LabelId,
    #[group]
    pub owner: AccountId,
    pub name: String,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Taken,
    Gone,
}

/// Adds a label to the owner, if the owner has none of that name.
#[derive(Request)]
pub struct AddLabel {
    pub owner: AccountId,
    pub label: LabelId,
    pub name: String,
}

#[deed]
pub fn add_label(world: &World<Records>, req: AddLabel) -> Result<(), Refuse> {
    let held = world.lock(Label::group(req.owner));
    world.ensure(held.filter(|l| l.name == req.name).is_empty(), Refuse::Taken)?;
    held.insert(Label::new().id(req.label).owner(req.owner).name(req.name));
    Ok(())
}

/// Gives the owner's label a new name, if no other label of the owner has it.
#[derive(Request)]
pub struct ReplaceLabel {
    pub owner: AccountId,
    pub label: LabelId,
    pub name: String,
}

#[deed]
pub fn replace_label(world: &World<Records>, req: ReplaceLabel) -> Result<(), Refuse> {
    let held = world.lock(Label::group(req.owner));
    let found = held.get(req.label).ok_or(Refuse::Gone)?;
    world.ensure(held.filter(|l| l.name == req.name && l.id != req.label).is_empty(), Refuse::Taken)?;
    world.update(found, |l| l.name.set(req.name));
    Ok(())
}

/// Deletes the owner's label.
#[derive(Request)]
pub struct DeleteLabel {
    pub owner: AccountId,
    pub label: LabelId,
}

#[deed]
pub fn delete_label(world: &World<Records>, req: DeleteLabel) -> Result<(), Refuse> {
    let found = world.lock(Label::group(req.owner)).get(req.label).ok_or(Refuse::Gone)?;
    world.delete(found);
    Ok(())
}

app! {
    pub Records {
        kinds: [Account, Label],
        deeds: [add_label, replace_label, delete_label],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
