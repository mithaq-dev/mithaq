//! A name taken after checking that nobody holds it, set on a member found by key.
//!
//! `take_name` reads the holders of the name to answer `Taken`, then sets the name on a member it
//! locked by key. The read is pinned to the name, so the deed holds the name's group exclusively:
//! two requests for one name wait for each other, and the second answers `Taken`. The set moves
//! the member from the group of its old name to the group of the new one, and a writer holds both
//! groups as writers do (shared intent). Alone, the deed holds those two locks as in the whole
//! design; before, they were listed only there and the deed alone was refused
//! (`writerNotLocked`).
//!
//! The check rests on that lock, not on a unique key of the store: `members` declares none, and
//! the deed passes with or without one in the deployment's `UNIQUES`. A unique index is then a
//! backstop for writers outside the catalog.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct MemberId(pub String);

/// `members`: a name has at most one holder.
#[kind(in = Records, stored_as = "members")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    #[key]
    pub id: MemberId,
    pub name: Option<String>,
}

/// Every refusal of the case's deed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Taken,
}

/// Gives `member` the name, if no member holds it.
#[derive(Request)]
pub struct TakeName {
    pub member: MemberId,
    pub name: String,
}

#[deed]
pub fn take_name(world: &World<Records>, req: TakeName) -> Result<(), Refuse> {
    let _ = world.hold(Member::key(req.member));
    let _ = world.expect(Member::by_key(req.member), "exists");
    let held = world.get(Member::filter(|m| m.name == req.name.some()));
    world.ensure(held.is_empty(), Refuse::Taken)?;
    world.update(Member::key(req.member), |m| m.name.set(Some(req.name)));
    Ok(())
}

app! {
    pub Records {
        kinds: [Member],
        deeds: [take_name],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
