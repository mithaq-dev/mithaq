//! `miq`'s messages on deeds made to fail: a write no path reaches, a deed no path of which
//! commits, and a deed that another deed's new write breaks.
//!
//! Each test exports a catalog of this file with the library, then runs the built `miq` on the
//! directory. Needs `mithaq-check`; skipped, with a line saying so, where it is not built.

use std::path::{Path, PathBuf};
use std::process::Command;

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

/// An item, archived by a deed whose last write no path reaches.
mod items {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ItemId(pub String);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ChangeId(pub String);

    #[kind(in = Records, stored_as = "items", ids = fresh)]
    pub struct Item {
        #[key]
        pub id: ItemId,
        pub listed: bool,
        pub note: String,
    }

    #[kind(in = Records, stored_as = "changes", ids = fresh)]
    pub struct Change {
        #[key]
        pub id: ChangeId,
        pub note: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoItem,
        StillListed,
        Closed,
    }

    #[derive(Request)]
    pub struct KeepItem {
        pub item: ItemId,
        pub note: String,
    }

    #[deed]
    pub fn keep_item(world: &World<Records>, req: KeepItem) -> Result<(), Refuse> {
        let item = world.require(Item::key(req.item), Refuse::NoItem)?;
        world.update(item, |i| i.note.set(req.note));
        Ok(())
    }

    #[derive(Request)]
    pub struct AddItem {
        pub item: ItemId,
        pub listed: bool,
        pub note: String,
    }

    #[deed]
    pub fn add_item(world: &World<Records>, req: AddItem) -> Result<(), Refuse> {
        world.insert(rec!(Item { id: req.item, listed: req.listed, note: req.note }));
        Ok(())
    }

    #[derive(Request)]
    pub struct ArchiveItem {
        pub item: ItemId,
        pub change: ChangeId,
        pub note: String,
    }

    #[deed]
    pub fn archive_item(world: &World<Records>, req: ArchiveItem) -> Result<(), Refuse> {
        let item = world.get(Item::key(req.item)).ok_or(Refuse::NoItem)?;
        world.ensure(!item.listed, Refuse::StillListed)?;
        if item.listed {
            world.write(Change::insert(rec!(Change { id: req.change, note: req.note })));
        }
        world.update(item, |i| i.note.set(req.note));
        Ok(())
    }

    #[derive(Request)]
    pub struct CloseItem {
        pub item: ItemId,
    }

    #[deed]
    pub fn close_item(world: &World<Records>, req: CloseItem) -> Result<(), Refuse> {
        world.get(Item::key(req.item)).ok_or(Refuse::NoItem)?;
        Err(Refuse::Closed)
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<Item>()
            .kind::<Change>()
            .deed::<add_item>()
            .deed::<keep_item>()
            .deed::<archive_item>()
            .deed::<close_item>()
            .build()
    }
}

/// A note made where a label above a floor exists: it passes while no deed writes a label.
mod notes {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct LabelId(pub String);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoteId(pub String);

    #[kind(in = Records, stored_as = "labels", ids = fresh)]
    pub struct Label {
        #[key]
        pub id: LabelId,
        pub rank: i64,
    }

    #[kind(in = Records, stored_as = "notes", ids = fresh)]
    pub struct Note {
        #[key]
        pub id: NoteId,
        pub rank: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoLabel,
    }

    #[derive(Request)]
    pub struct CreateNote {
        pub note: NoteId,
        pub floor: i64,
    }

    #[deed]
    pub fn create_note(world: &World<Records>, req: CreateNote) -> Result<(), Refuse> {
        let above = world.get(Label::filter(|l| l.rank > req.floor));
        world.ensure(!above.is_empty(), Refuse::NoLabel)?;
        world.insert(rec!(Note { id: req.note, rank: req.floor }));
        Ok(())
    }

    #[derive(Request)]
    pub struct AddLabel {
        pub label: LabelId,
        pub rank: i64,
    }

    #[deed]
    pub fn add_label(world: &World<Records>, req: AddLabel) -> Result<(), Refuse> {
        world.insert(rec!(Label { id: req.label, rank: req.rank }));
        Ok(())
    }

    /// Before: nobody writes a label.
    pub mod before {
        use super::*;
        pub fn catalog() -> mithaq::inspect::Catalog {
            mithaq::inspect::Catalog::builder()
                .kind::<Label>()
                .kind::<Note>()
                .deed::<create_note>()
                .build()
        }
    }

    /// After: `add_label` inserts labels.
    pub mod after {
        use super::*;
        pub fn catalog() -> mithaq::inspect::Catalog {
            mithaq::inspect::Catalog::builder()
                .kind::<Label>()
                .kind::<Note>()
                .deed::<create_note>()
                .deed::<add_label>()
                .build()
        }
    }
}

/// A stock lowered under its key lock, and raised by a deed whose control drops its locks.
mod stocks {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct Sku(pub String);

    #[kind(in = Records, stored_as = "stocks", ids = natural)]
    pub struct Stock {
        #[key]
        pub sku: Sku,
        pub count: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Gone,
        Short,
    }

    #[derive(Request)]
    pub struct Move {
        pub sku: Sku,
        pub count: i64,
    }

    #[deed]
    pub fn take_stock(world: &World<Records>, req: Move) -> Result<(), Refuse> {
        let s = world.lock(Stock::key(req.sku)).ok_or(Refuse::Gone)?;
        world.ensure(s.count >= req.count, Refuse::Short)?;
        world.update(s, |s| s.count -= req.count);
        Ok(())
    }

    #[deed]
    pub fn add_stock(world: &World<Records>, req: Move) -> Result<(), Refuse> {
        let s = world.require(Stock::key(req.sku), Refuse::Gone)?;
        world.update(s, |s| s.count += req.count);
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder().kind::<Stock>().deed::<take_stock>().deed::<add_stock>().build()
    }
}

const TABLES: &[(&str, &str)] = &[("Item", "items"), ("Change", "changes"), ("Label", "labels"), ("Note", "notes"), ("Stock", "stocks")];

/// Runs `miq`: its exit code, standard output and standard error.
fn miq(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_miq")).args(args).output().expect("miq runs");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn no_checker() -> bool {
    let missing = mithaq_cli::checker_path().is_none();
    if missing {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
    }
    missing
}

/// Writes an export as `export_main` does, into a fresh directory of the test's own.
fn write(name: &str, x: &mithaq_cli::Exported) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    dir
}

/// The 1-based line of this file that holds `text`.
fn line_of(text: &str) -> u32 {
    include_str!("diagnostics.rs").lines().position(|l| l.contains(text)).unwrap_or_else(|| panic!("this file holds `{text}`")) as u32 + 1
}

const THIS: &str = "crates/mithaq-cli/tests/diagnostics.rs";

/// A write no path reaches and a deed no path of which commits are each drawn at their line, and
/// the deed that can be exported still is, and is checked.
#[test]
fn a_deed_that_cannot_be_exported_is_drawn_and_the_rest_is_checked() {
    let x = mithaq_cli::export(&items::catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("the rest of the catalog exports: {e:?}"));
    assert_eq!(x.deeds, ["add_item", "keep_item"], "the two deeds that cannot be exported are left out");
    let codes: Vec<(&str, &str)> = x.left_out.iter().map(|e| (e.code.as_str(), e.deed.as_str())).collect();
    assert_eq!(codes, [("M0008", "close_item"), ("M0007", "archive_item")]);
    // the unreached insert, at its line; the deed with no committing path, at its `fn close_item`
    let unreached = x.left_out[1].span.as_ref().expect("the write's place");
    assert_eq!((unreached.file.as_str(), unreached.line), (THIS, line_of("world.write(Change::insert(rec!(Change {")));
    assert!(unreached.text.contains("world.write(Change::insert("), "{unreached:?}");
    assert_eq!(x.left_out[0].span.as_ref().map(|s| s.line), Some(line_of("pub fn close_item(")));
    assert!(!x.whole.contains("archive_item") && !x.whole.contains("spans") && !x.whole.contains(".rs"), "a design holds nothing of the source map");
    if no_checker() {
        return;
    }
    let dir = write("left-out", &x);
    let (code, out, err) = miq(&["check", dir.to_str().unwrap()]);
    assert_eq!(code, 1, "a deed left out fails the check:\n{out}{err}");
    let at = line_of("world.write(Change::insert(rec!(Change {");
    assert!(out.contains("error[M0007]: this insert of `Change` is never reached\n"), "{out}");
    assert!(out.contains(&format!("--> {THIS}:{at}:13      deed archive_item\n")), "{out}");
    assert!(out.contains("^ no explored path reaches this write\n") && out.contains("= note: `archive_item` is left out of the export; the rest of the catalog is checked without it\n"), "{out}");
    assert!(out.contains("error[M0008]: `close_item` has no path that commits\n") && out.contains("^ 2 path(s) traced: 2 refuse, 0 break\n"), "{out}");
    assert!(out.contains("ok       keep_item\n") && out.contains("ok       whole\n"), "the rest is checked:\n{out}");
    assert!(out.ends_with("deeds: 2 ok, 2 refused (2 of them left out of the export)\n"), "{out}");
    // --json: the checker's answers alone on standard output, the deeds left out on standard error
    let (code, out, err) = miq(&["check", dir.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1);
    assert!(out.lines().all(|l| serde_json::from_str::<serde_json::Value>(l).is_ok()) && err.contains("error[M0007]"), "{out}{err}");
}

/// `--since`: a deed that passed and is refused now is said so, with the write another deed makes
/// now and did not make then.
#[test]
fn a_newly_refused_deed_points_at_the_deed_that_now_writes() {
    if no_checker() {
        return;
    }
    let dep = mithaq_pg::deployment(TABLES, &[]);
    let before = write("since-before", &mithaq_cli::export(&notes::before::catalog(), &dep).unwrap_or_else(|e| panic!("{e:?}")));
    let after = write("since-after", &mithaq_cli::export(&notes::after::catalog(), &dep).unwrap_or_else(|e| panic!("{e:?}")));
    let verdicts = before.join("miq.verdicts");
    let (code, out, err) = miq(&["check", before.to_str().unwrap(), "--write-verdicts", verdicts.to_str().unwrap()]);
    assert_eq!(code, 0, "nobody writes a label yet:\n{out}{err}");
    assert!(out.ends_with("deeds: 1 ok, 0 refused\n"), "{out}");
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&verdicts).unwrap()).unwrap();
    assert_eq!(kept["designs"], serde_json::json!({"create_note": true, "whole": true}));
    assert_eq!(kept["writes"], serde_json::json!({"create_note": ["insert Note.{id,rank}"]}));

    let (code, out, err) = miq(&["check", after.to_str().unwrap(), "--since", verdicts.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}{err}");
    let file = verdicts.to_str().unwrap();
    assert!(out.contains(&format!("]: `create_note` is newly refused (it passed in {file}): ")), "{out}");
    // the read that broke, and the insert that is new
    assert!(out.contains(&format!("--> {THIS}:{}:9      deed create_note\n", line_of("let above = world.get(Label::filter("))), "{out}");
    let insert = line_of("world.insert(rec!(Label {");
    assert!(out.contains(&format!("::: {THIS}:{insert}:15      deed add_label (new since {file})\n")), "{out}");
    assert!(out.contains("- now: insert of `Label` {id, rank}\n"), "{out}");
    // the footer: the rule with its read, the closest strategy and each item's place; no `--raw`
    assert!(out.contains("    = rule: Isolation / notByKey (read 0)   closest strategy: confluent   `miq explain M0403`\n    = at:   precondition 0\n") && !out.contains("--raw"), "{out}");
    // the summary: each refused deed with its line and its codes, then every code's count
    let read = line_of("let above = world.get(Label::filter(");
    assert!(out.contains(&format!("  create_note  {THIS}:{read}         1  M0403 x1\nby code: M0403 x1\ndeeds: 1 ok, 1 refused\n")), "{out}");
    assert!(out.contains(&format!("since {file}: 2 newly refused (create_note, whole), 0 newly passing\n")), "{out}");
    // the same run against its own verdicts: nothing is new
    let now = after.join("miq.verdicts");
    miq(&["check", after.to_str().unwrap(), "--write-verdicts", now.to_str().unwrap()]);
    let (_, out, _) = miq(&["check", after.to_str().unwrap(), "--since", now.to_str().unwrap()]);
    assert!(!out.contains("newly refused (it passed") && out.contains(": 0 newly refused, 0 newly passing\n"), "{out}");
    assert_eq!(miq(&["check", after.to_str().unwrap(), "--since"]).0, 2, "--since takes a file");
}

/// A lock the store takes and the IR omits (`unnamed_locks` in spans.json) is said under the
/// `M0301` of the deed and kind it belongs to: the checker never saw it.
#[test]
fn a_writer_not_locked_notes_the_lock_the_ir_omits() {
    if no_checker() {
        return;
    }
    let x = mithaq_cli::export(&stocks::catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{e:?}"));
    let dir = write("unnamed-note", &x);
    let controls = dir.join("controls.miq");
    let refused = |out: &str| out.split_once("REFUSED  add_stock: without its locks\n").map(|(_, c)| c.split("REFUSED  ").next().unwrap_or("").to_string()).unwrap_or_else(|| panic!("the control is refused:\n{out}"));
    let (_, out, _) = miq(&["check", controls.to_str().unwrap()]);
    let control = refused(&out);
    assert!(control.starts_with("error[M0301]: `add_stock` changes a `Stock`"), "{control}");
    assert!(!control.contains("omitted from the IR"), "no lock is left out: {control}");
    // the same export, its source map saying the store takes a lock on `Stock` the IR omits
    let mut map: serde_json::Value = serde_json::from_str(&x.spans).unwrap();
    let deeds = map["designs"]["whole"].as_array_mut().unwrap();
    let add = deeds.iter_mut().find(|d| d["name"] == "add_stock").unwrap();
    add["unnamed_locks"] = serde_json::json!([{"kind": "Stock", "what": "exclusive key lock", "why": "a value the deed read: no read of the deed's carries it"}, {"kind": "Other", "what": "exclusive key lock", "why": "not this kind"}]);
    std::fs::write(dir.join("spans.json"), serde_json::to_string(&map).unwrap()).unwrap();
    let (_, out, _) = miq(&["check", controls.to_str().unwrap()]);
    let control = refused(&out);
    assert!(control.contains("= note: Postgres takes a lock on `Stock` here that the IR omits (exclusive key lock): a value the deed read: no read of the deed's carries it\n"), "{control}");
    assert!(!control.contains("not this kind"), "{control}");
}

/// `--only-refused`, `--compact` and `--deed` change what is shown, never what is checked: the
/// whole design is checked each time, and the counts and the exit code are the same.
#[test]
fn only_refused_compact_and_deed_show_less_of_the_same_check() {
    if no_checker() {
        return;
    }
    let dir = write("fewer-lines", &mithaq_cli::export(&notes::after::catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{e:?}")));
    let dir = dir.to_str().unwrap();
    let read = line_of("let above = world.get(Label::filter(");
    let table = format!("  create_note  {THIS}:{read}         1  M0403 x1\nby code: M0403 x1\ndeeds: 1 ok, 1 refused\n");
    let (code, all, _) = miq(&["check", dir]);
    assert_eq!(code, 1);
    assert!(all.contains("ok       add_label\n") && all.contains("REFUSED  create_note\nerror[M0403]: ") && all.ends_with(&table), "{all}");

    // no `ok` line; the refused deed as before
    let (code, out, _) = miq(&["check", dir, "--only-refused"]);
    assert_eq!(code, 1);
    assert!(!out.contains("ok   ") && out.contains("REFUSED  create_note\nerror[M0403]: ") && out.contains("= help, in order of preference:") && out.ends_with(&table), "{out}");

    // one line per refusal: its code, its line, its deed, what it is and its coordinates
    let (code, out, _) = miq(&["check", dir, "--compact"]);
    assert_eq!(code, 1);
    let line = out.lines().find(|l| l.starts_with("M0403  ")).unwrap_or_else(|| panic!("a compact line:\n{out}"));
    assert!(line.starts_with(&format!("M0403  {THIS}:{read}  create_note  ")) && line.ends_with(" [precondition 0]"), "{line}");
    assert!(!out.contains("error[") && !out.contains("-->") && !out.contains("ok   ") && !out.contains("REFUSED  create_note") && out.ends_with(&table), "{out}");

    // one deed alone: the other deed is checked and counted, and not shown
    let (code, out, _) = miq(&["check", dir, "--deed", "add_label"]);
    assert_eq!(code, 1, "the design is refused whoever is shown:\n{out}");
    assert_eq!(out, "ok       add_label\ndeeds: 1 ok, 1 refused\n");
    let (_, out, _) = miq(&["check", dir, "--deed", "create_note,add_label", "--compact"]);
    assert!(out.starts_with("M0403  ") && out.ends_with(&table), "{out}");
    let (code, out, _) = miq(&["check", dir, "--deed", "create_note"]);
    assert_eq!(code, 1);
    assert!(out.starts_with("REFUSED  create_note\nerror[M0403]: ") && !out.contains("add_label\n") && !out.contains("REFUSED  whole") && out.ends_with(&table), "{out}");
    // a name no deed has is a usage error, with the names there are
    let (code, _, err) = miq(&["check", dir, "--deed", "no_such_deed"]);
    assert_eq!(code, 2);
    assert!(err.contains("no deed named `no_such_deed` (the deeds: create_note, add_label)"), "{err}");
    assert_eq!(miq(&["check", dir, "--deed"]).0, 2, "--deed takes a name");
}

/// The source map says what each lock of a design is on (`key`, `group (..)`): what `= writer
/// holds:` under an `M0301` is made of. A control's deed has its locks taken away, so nothing is
/// said of what it holds.
#[test]
fn the_source_map_says_what_each_lock_is_on() {
    let x = mithaq_cli::export(&stocks::catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{e:?}"));
    let map: serde_json::Value = serde_json::from_str(&x.spans).unwrap();
    let locks: Vec<(&str, &str, &str, &str)> = map["designs"]["whole"].as_array().unwrap().iter().flat_map(|d| d["locks"].as_array().unwrap().iter().map(move |l| (d["name"].as_str().unwrap(), l["kind"].as_str().unwrap(), l["what"].as_str().unwrap(), l["on"].as_str().unwrap_or("")))).collect();
    assert!(!locks.is_empty() && locks.iter().all(|(_, kind, _, on)| (*kind, *on) == ("Stock", "key")), "{locks:?}");
    assert!(locks.iter().any(|(deed, _, what, _)| (*deed, *what) == ("take_stock", "lock")), "{locks:?}");
    if no_checker() {
        return;
    }
    let dir = write("lock-on", &x);
    let (_, out, _) = miq(&["check", dir.join("controls.miq").to_str().unwrap()]);
    assert!(out.contains("error[M0301]: `add_stock` changes a `Stock`") && !out.contains("writer holds"), "{out}");
}
