//! A versioned replace sent from a deed deciding in the database: the checker refuses it, and
//! accepting it needs a change to the checker (not made here).
//!
//! `trim_snapshot` reads `File` from the object store as a snapshot (its staleness accepted),
//! then sends `File::put(..)` carrying the version it read (`.version(f.version)`). At run time
//! the relay sends it after the deed's commit and the store lands it only at that version; a
//! conflict is answered by the effect's ending (`swap_refused`), never by refusing the deed.
//!
//! The checker sees a message whose payload copies a field of a read the deed holds no lock on
//! (`send a1 k10000 {.., .3 = r0.3}`) and refuses it (`readNotLocked`, at the outbox entry). It
//! has no form for "a value the receiving store re-checks when the step lands": that is a rule
//! of the checker (Lean), so this design is pinned refused. `trim_read` (a plain read) is refused
//! at its precondition too.
use mithaq::hooks::{Effect, Ended, FromEnded, Planned, Unplanned};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[store(keeper = objects, once_per_key, written_once, readable, version_match)]
pub struct Media;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BlobId(pub String);

#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
    pub staged: BlobId,
    pub size: i64,
    pub version: String,
}

#[kind(in = Records, stored_as = "swaps", ids = natural)]
pub struct Swap {
    #[key]
    pub key: FileKey,
    pub done_at: Option<Instant>,
    pub refused_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NotUploaded,
    Big,
    NoSwap,
    NotOpen,
}

pub struct ReplaceFile;
impl Effect for ReplaceFile {
    type Step = File;
    type Mark = Swap;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.keep_asking(std::time::Duration::from_secs(30)).open_while_absent(Swap::done_at).open_while_absent(Swap::refused_at).done_by(swapped).undone_on_rejection_by(swap_refused)
    }
}

#[derive(Request)]
pub struct Trim {
    pub key: FileKey,
    pub blob: BlobId,
}

#[deed]
pub fn trim_read(world: &World<Records>, req: Trim) -> Result<(), Refuse> {
    let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
    world.ensure(f.size > 100, Refuse::Big)?;
    world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(100).version(f.version)), Swap::insert(Swap::new().key(req.key)));
    Ok(())
}

#[deed]
pub fn trim_snapshot(world: &World<Records>, req: Trim) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
    world.ensure(f.size > 100, Refuse::Big)?;
    world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(100).version(f.version)), Swap::insert(Swap::new().key(req.key)));
    Ok(())
}

#[derive(Request)]
pub struct Ending {
    pub key: FileKey,
    pub at: Instant,
}

impl FromEnded for Ending {
    fn from_ended(e: &Ended) -> Option<Self> {
        Some(Ending { key: e.key::<FileKey>()?, at: e.at() })
    }
}

#[deed]
pub fn swapped(world: &World<Records>, req: Ending) -> Result<(), Refuse> {
    let s = world.require(Swap::key(req.key), Refuse::NoSwap)?;
    world.ensure(s.done_at.is_none() && s.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(s, |s| s.done_at.set(req.at));
    Ok(())
}

#[deed]
pub fn swap_refused(world: &World<Records>, req: Ending) -> Result<(), Refuse> {
    let s = world.require(Swap::key(req.key), Refuse::NoSwap)?;
    world.ensure(s.done_at.is_none() && s.refused_at.is_none(), Refuse::NotOpen)?;
    world.update(s, |s| s.refused_at.set(req.at));
    Ok(())
}

app! {
    pub Records {
        kinds: [Swap, File],
        deeds: [trim_read, trim_snapshot, swapped, swap_refused],
    }
}

#[test]
fn the_checker_refuses_a_step_carrying_a_version_read_elsewhere() {
    let x = mithaq_cli::export(&Records::catalog(), &mithaq_pg::deployment(&[("Swap", "swaps")], &[])).unwrap_or_else(|e| panic!("exports: {e:?}"));
    assert!(x.whole.contains("send a1 k10000 {.0 = in0, .1 = in1, .2 = 100, .3 = r0.3}"), "the step carries the version read: {}", x.whole);
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    let at = |rs: &Vec<serde_json::Value>| rs.iter().map(|r| format!("{} {}: read {}", r["item"]["tag"].as_str().unwrap_or("?"), r["lack"]["tag"].as_str().unwrap_or("?"), r["lack"]["read"])).collect::<Vec<_>>();
    assert_eq!(x.deeds, ["trim_read", "trim_snapshot", "swapped", "swap_refused"]);
    assert_eq!(at(&by_deed[0]), ["precondition readNotLocked: read 0", "outbox readNotLocked: read 0"]);
    assert_eq!(at(&by_deed[1]), ["outbox readNotLocked: read 0"], "the snapshot's version, sent");
    assert!(by_deed[2].is_empty() && by_deed[3].is_empty() && rest.is_empty(), "{by_deed:?} {rest:?}");
}
