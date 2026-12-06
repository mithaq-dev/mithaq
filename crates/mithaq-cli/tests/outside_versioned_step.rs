//! A versioned replace sent from a deed deciding in the database: kept where it lands for a
//! snapshot read, refused for a plain read and for every shape missing one condition.
//!
//! `trim_snapshot` reads `File` from the object store as a snapshot (its staleness accepted),
//! then sends `File::put(..)` carrying the version it read (`.version(f.version)`). At run time
//! the relay sends it after the deed's commit and the store lands it only at that version; a
//! conflict is answered by the effect's rejection ending (`swap_refused`), never by refusing the
//! deed. The exporter conditions the step on that version (`ifVersion: r0.3 key .0`), and the
//! checker keeps the copied version where it lands (`keptAtLanding`, the named assumption
//! `stepLandsOnlyAtItsVersion`).
//!
//! `trim_read` (a plain read) stays refused at its precondition and its outbox entry: a plain read
//! never becomes eventual. Refused too: a step to another file (`trim_other`), a copied size beside
//! the version (`trim_size`), a copied size with a version not read (`trim_blind`), and, on the text,
//! the same design without the rejection ending or without the store's version clause.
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
    pub other: FileKey,
    pub blob: BlobId,
    pub at: String,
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

#[deed]
pub fn trim_other(world: &World<Records>, req: Trim) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
    world.ensure(f.size > 100, Refuse::Big)?;
    world.send(ReplaceFile, File::put(File::new().key(req.other).staged(req.blob).size(100).version(f.version)), Swap::insert(Swap::new().key(req.key)));
    Ok(())
}

#[deed]
pub fn trim_size(world: &World<Records>, req: Trim) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
    world.ensure(f.size > 100, Refuse::Big)?;
    world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(f.size).version(f.version)), Swap::insert(Swap::new().key(req.key)));
    Ok(())
}

#[deed]
pub fn trim_blind(world: &World<Records>, req: Trim) -> Result<(), Refuse> {
    let f = world.snapshot(File::key(req.key), "the replace lands only at the version read").ok_or(Refuse::NotUploaded)?;
    world.ensure(f.size > 100, Refuse::Big)?;
    world.send(ReplaceFile, File::put(File::new().key(req.key).staged(req.blob).size(f.size).version(req.at)), Swap::insert(Swap::new().key(req.key)));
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
        deeds: [trim_read, trim_snapshot, swapped, swap_refused, trim_other, trim_size, trim_blind],
    }
}

/// One refusal per line: `item lack: read z`.
fn lines(rs: &[serde_json::Value]) -> Vec<String> {
    rs.iter().map(|r| format!("{} {}: read {}", r["item"]["tag"].as_str().unwrap_or("?"), r["lack"]["tag"].as_str().unwrap_or("?"), r["lack"]["read"])).collect()
}

#[test]
fn a_snapshot_read_s_version_is_kept_where_its_step_lands() {
    let x = mithaq_cli::export(&Records::catalog(), &mithaq_pg::deployment(&[("Swap", "swaps")], &[])).unwrap_or_else(|e| panic!("exports: {e:?}"));
    assert_eq!(x.deeds, ["trim_read", "trim_snapshot", "swapped", "swap_refused", "trim_other", "trim_size", "trim_blind"]);
    assert!(x.whole.contains("send a1 k10000 {.0 = in0, .1 = in2, .2 = 100, .3 = r0.3}"), "the step carries the version read: {}", x.whole);
    assert!(x.whole.contains("ifVersion: r0.3 key .0"), "the step is conditioned on it: {}", x.whole);
    assert!(x.whole.contains("\"versionMatch\""), "the object store offers the version clause");
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    assert_eq!(lines(&by_deed[0]), ["precondition readNotLocked: read 0", "outbox readNotLocked: read 0"], "a plain read stays refused");
    assert!(by_deed[1].is_empty(), "the snapshot's version, kept where it lands: {:?}", by_deed[1]);
    assert!(by_deed[2].is_empty() && by_deed[3].is_empty() && rest.is_empty(), "{by_deed:?} {rest:?}");
    assert_eq!(lines(&by_deed[4]), ["outbox readNotLocked: read 0"], "a step to another file");
    assert_eq!(lines(&by_deed[5]), ["outbox readNotLocked: read 0"], "a copied size beside the version");
    assert_eq!(lines(&by_deed[6]), ["outbox readNotLocked: read 0"], "a copied size, a version not read");
    assert_eq!(answer["keptAtLanding"], serde_json::json!([{ "deed": 1, "outbox": 0, "read": 0 }]), "named: {answer}");

    // the same text without the rejection ending, or without the store's version clause: refused
    for (what, from, to) in [("no rejection ending", "onRejection: compensate", "onRejection: none"), ("no version clause", ", \"versionMatch\"", "")] {
        let text = x.whole.replace(from, to);
        assert_ne!(text, x.whole, "{what}: the text changed");
        let answer = mithaq_cli::check_batch(&checker, &text).expect("mithaq-check answers").remove(0);
        let (by_deed, _) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
        assert_eq!(lines(&by_deed[1]), ["outbox readNotLocked: read 0"], "{what}");
        assert!(answer.get("keptAtLanding").is_none(), "{what}: {answer}");
    }
}
