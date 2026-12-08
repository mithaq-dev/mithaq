//! A list of lines, each clearing its record only where the record still holds the line's mark.
//!
//! `clear_lines` takes a list of lines, each naming a notice and the mark the notice had when the
//! caller listed it, and deletes each notice that still holds that mark. `mark_notice` gives a
//! notice a new mark. The comparison is part of the delete (`world.delete(Notice::filter(..))`),
//! so the store evaluates it on the row it holds at the commit and the deed reads nothing before.
//!
//! *Example.* Notices 1 (mark 5) and 2 (mark 7) are listed. `clear_lines` with the lines (1, 5)
//! and (2, 7) is held before its commit; `mark_notice` gives notice 2 the mark 9 and commits; the
//! round then deletes notice 1 and leaves notice 2, whose mark is no longer the line's.
//!
//! `clear_lines` borrows the list (`for line in req.lines.iter()`); `clear_in_loop` consumes it
//! (`for line in req.lines`). Both pass and export as the same conditional delete.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)] #[stored(key)]
pub struct NoticeId(pub String);

/// `notices`.
#[kind(in = Records, stored_as = "notices")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    #[key]
    pub id: NoticeId,
    pub mark: i64,
}

/// One line of a round: a notice and the mark it had when listed.
#[derive(Item, Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub notice: NoticeId,
    pub mark: i64,
}

/// Every refusal of the case's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

/// Deletes each listed notice that still holds its line's mark.
#[derive(Request)]
pub struct ClearLines {
    pub lines: Vec<Line>,
}

#[deed]
pub fn clear_lines(world: &World<Records>, req: ClearLines) -> Result<(), Refuse> {
    for line in req.lines.iter() {
        world.delete(Notice::filter(|n| n.id == line.notice && n.mark == line.mark));
    }
    Ok(())
}

/// The same rule consuming `req.lines` via `IntoIterator`.
#[derive(Request)]
pub struct ClearInLoop {
    pub lines: Vec<Line>,
}

#[deed]
pub fn clear_in_loop(world: &World<Records>, req: ClearInLoop) -> Result<(), Refuse> {
    for line in req.lines {
        world.delete(Notice::filter(|n| n.id == line.notice && n.mark == line.mark));
    }
    Ok(())
}

/// Gives a notice a new mark.
#[derive(Request)]
pub struct MarkNotice {
    pub notice: NoticeId,
    pub mark: i64,
}

#[deed]
pub fn mark_notice(world: &World<Records>, req: MarkNotice) -> Result<(), Refuse> {
    let notice = world.require(Notice::key(req.notice), Refuse::Gone)?;
    world.update(notice, |n| n.mark.set(req.mark));
    Ok(())
}

app! {
    pub Records {
        kinds: [Notice],
        deeds: [clear_lines, clear_in_loop, mark_notice],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
