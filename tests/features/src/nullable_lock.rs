//! A lock taken through a reference that may be absent (gap `gap-nullable-dependent-lock`).
//!
//! A part may name a parent (`parts.parent_id` is nullable). The parent counts its parts, up to a
//! cap. `add_part` raises the count, `delete_part` lowers it, `set_cap` reads it. Since `set_cap`
//! decides on `count`, every writer of `count` takes the parent's lock; `delete_part` learns which
//! parent only from the part it read, so its lock is a *dependent lock*: keyed by a value read in
//! the same request. Here that value may be absent.
//!
//! *Example.* Part P1 names parent 7; part P2 names none. `delete_part(P1)` locks parent 7 and
//! lowers its count. `delete_part(P2)` has no parent to lock and writes only the part.
//!
//! The exported design pins the key the lock is taken by with a guarded re-check, `require any
//! [not(?r0.1), r0.1 == in1]`: where the part names a parent, it is the parent locked.
//!
//! `cancel_part` and `release_part` are `delete_part` with a precondition ("the part exists"), as
//! a real cancellation has. The export then writes the path where the part names a parent as the
//! deed's *fallback writes* (the writes taken when no case's condition holds) and gives the other
//! path a case, `when: not(?r0.1)`. That the part names a parent is known in the fallback only from
//! that case not holding.
//!
//! *Example.* Part P1 names parent 7. `cancel_part(P1)` takes no case (`not(?r0.1)` is false), so
//! it runs the fallback: delete P1, lower parent 7's count. The write is keyed by the carried
//! input, `set k1[in1].2 -= 1`, the key the lock on parent 7 was taken by.
//!
//! The two are the two ways a developer writes it:
//! - `cancel_part` reads the parent inside the guard (`if let Some(p) = world.get(..)`);
//! - `release_part` locks it and takes it as present (`world.lock_shared(..)`, then `world.expect(..)`).

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PartId(pub String);

/// `parents`: `count` parts name it, at most `cap`.
#[kind(in = Records, stored_as = "parents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    #[key]
    pub id: i64,
    pub cap: i64,
    pub count: i64,
}

/// `parts`: a part may name a parent.
#[kind(in = Records, stored_as = "parts", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    #[key]
    pub id: PartId,
    #[reference(to = Parent)]
    pub parent_id: Option<i64>,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoPart,
    NoParent,
    Full,
    CapUnderCount,
}

/// Adds part `part`, under `parent` if one is named and has room.
#[derive(Request)]
pub struct AddPart {
    pub part: PartId,
    pub parent: Option<i64>,
}

#[deed]
pub fn add_part(world: &World<Records>, req: AddPart) -> Result<(), Refuse> {
    if let Some(id) = req.parent {
        let p = world.require(Parent::key(id), Refuse::NoParent)?;
        world.ensure(p.count < p.cap, Refuse::Full)?;
        world.update(p, |parent| parent.count += 1);
    }
    world.insert(Part::new().id(req.part).parent_id(req.parent));
    Ok(())
}

/// Deletes part `part` and, where it names a parent, lowers the parent's count.
#[derive(Request)]
pub struct DeletePart {
    pub part: PartId,
}

#[deed]
pub fn delete_part(world: &World<Records>, req: DeletePart) -> Result<(), Refuse> {
    let part = world.get(Part::key(req.part)).ok_or(Refuse::NoPart)?;
    world.delete(Part::key(req.part));
    // the parent is read, so locked, through the part's nullable reference
    if let Some(id) = part.parent_id {
        if let Some(parent) = world.get(Parent::key(id)) {
            world.update(parent, |p| p.count -= 1);
        }
    }
    Ok(())
}

/// `delete_part` with a precondition; the parent is read inside the guard.
#[derive(Request)]
pub struct CancelPart {
    pub part: PartId,
}

#[deed]
pub fn cancel_part(world: &World<Records>, req: CancelPart) -> Result<(), Refuse> {
    let part = world.require(Part::key(req.part), Refuse::NoPart)?;
    world.delete(Part::key(req.part));
    if let Some(id) = part.parent_id {
        if let Some(parent) = world.get(Parent::key(id)) {
            world.update(parent, |p| p.count -= 1);
        }
    }
    Ok(())
}

/// `delete_part` with a precondition; the parent is locked, then taken as present.
#[derive(Request)]
pub struct ReleasePart {
    pub part: PartId,
}

#[deed]
pub fn release_part(world: &World<Records>, req: ReleasePart) -> Result<(), Refuse> {
    let part = world.require(Part::key(req.part), Refuse::NoPart)?;
    world.delete(Part::key(req.part));
    if let Some(id) = part.parent_id {
        let _ = world.lock_shared(Parent::key(id));
        let _ = world.expect(Parent::by_key(id), "a part's parent exists");
        world.update(Parent::key(id), |p| p.count -= 1);
    }
    Ok(())
}

/// Sets parent `parent`'s cap, never under its count.
#[derive(Request)]
pub struct SetCap {
    pub parent: i64,
    pub cap: i64,
}

#[deed]
pub fn set_cap(world: &World<Records>, req: SetCap) -> Result<(), Refuse> {
    let parent = world.require(Parent::key(req.parent), Refuse::NoParent)?;
    world.ensure(req.cap >= parent.count, Refuse::CapUnderCount)?;
    world.update(parent, |p| p.cap.set(req.cap));
    Ok(())
}

app! {
    pub Records {
        kinds: [Parent, Part],
        deeds: [add_part, delete_part, cancel_part, release_part, set_cap],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}

/// The case's deeds as calls: one async function per deed, taking plain values. Each answers the
/// run's statistics and, where the request was decided at all, its answer or refusal; `None` is a
/// fault (a database error, a retry budget spent), not an answer.
pub mod api {
    use mithaq::{Out, Req};
    use mithaq_pg::pg::{execute, Conn, Cx, Stats, Strategy};

    use super::{add_part as add_part_deed, cancel_part as cancel_part_deed, delete_part as delete_part_deed, release_part as release_part_deed, set_cap as set_cap_deed};
    use super::{AddPart, CancelPart, DeletePart, PartId, Refuse, ReleasePart, SetCap};

    /// What a call answers.
    pub type Answer = (Stats, Option<Result<(), Refuse>>);

    fn plain(r: Option<Result<Out<()>, Refuse>>) -> Option<Result<(), Refuse>> {
        r.map(|res| res.map(|o| o.plain()))
    }

    /// The part id whose 128 bits are `n`, in the canonical 36-character form.
    pub fn part_id(n: u128) -> String {
        let h = format!("{n:032x}");
        format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
    }

    pub async fn add_part(cx: &Cx, conn: &mut Conn, strategy: Strategy, part: u128, parent: Option<i64>) -> Answer {
        let req = Req::new(AddPart { part: PartId(part_id(part)), parent });
        let (stats, res) = execute::<add_part_deed>(cx, conn, &req, strategy).await;
        (stats, plain(res))
    }

    pub async fn delete_part(cx: &Cx, conn: &mut Conn, strategy: Strategy, part: u128) -> Answer {
        let (stats, res) = execute::<delete_part_deed>(cx, conn, &Req::new(DeletePart { part: PartId(part_id(part)) }), strategy).await;
        (stats, plain(res))
    }

    pub async fn cancel_part(cx: &Cx, conn: &mut Conn, strategy: Strategy, part: u128) -> Answer {
        let (stats, res) = execute::<cancel_part_deed>(cx, conn, &Req::new(CancelPart { part: PartId(part_id(part)) }), strategy).await;
        (stats, plain(res))
    }

    pub async fn release_part(cx: &Cx, conn: &mut Conn, strategy: Strategy, part: u128) -> Answer {
        let (stats, res) = execute::<release_part_deed>(cx, conn, &Req::new(ReleasePart { part: PartId(part_id(part)) }), strategy).await;
        (stats, plain(res))
    }

    /// The three deeds that delete a part: `delete_part`, `cancel_part`, `release_part`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Delete {
        Plain,
        Cancel,
        Release,
    }

    impl Delete {
        pub const ALL: [Delete; 3] = [Delete::Plain, Delete::Cancel, Delete::Release];

        /// The deed's name.
        pub fn deed(self) -> &'static str {
            match self {
                Delete::Plain => "delete_part",
                Delete::Cancel => "cancel_part",
                Delete::Release => "release_part",
            }
        }

        pub async fn run(self, cx: &Cx, conn: &mut Conn, strategy: Strategy, part: u128) -> Answer {
            match self {
                Delete::Plain => delete_part(cx, conn, strategy, part).await,
                Delete::Cancel => cancel_part(cx, conn, strategy, part).await,
                Delete::Release => release_part(cx, conn, strategy, part).await,
            }
        }
    }

    pub async fn set_cap(cx: &Cx, conn: &mut Conn, strategy: Strategy, parent: i64, cap: i64) -> Answer {
        let (stats, res) = execute::<set_cap_deed>(cx, conn, &Req::new(SetCap { parent, cap }), strategy).await;
        (stats, plain(res))
    }
}

/// The case's two invariants, each as a query that returns the number of violations.
pub const INVARIANTS: &[(&str, &str)] = &[
    ("N1 count within cap", "SELECT count(*) FROM parents WHERE count > cap"),
    ("N2 count is the parts naming the parent", "SELECT count(*) FROM parents p WHERE p.count <> (SELECT count(*) FROM parts x WHERE x.parent_id = p.id)"),
];
