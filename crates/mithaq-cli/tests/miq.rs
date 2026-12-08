//! `miq` as a user runs it: the built binary, its exit code and what it prints.
//!
//! Every test needs `mithaq-check` (see docs/CHECKER.md) and is skipped, with a
//! line saying so, where it is not built.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// One export at a time: `miq check PACKAGE` and `miq test` both write `target/miq/PACKAGE`.
static EXPORT: Mutex<()> = Mutex::new(());

fn one_export() -> MutexGuard<'static, ()> {
    EXPORT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `cmd`: its exit code, standard output and standard error.
fn run(cmd: &mut Command) -> (i32, String, String) {
    let out = cmd.output().expect("the command runs");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn miq(args: &[&str]) -> (i32, String, String) {
    run(Command::new(env!("CARGO_BIN_EXE_miq")).args(args))
}

fn no_checker() -> bool {
    let missing = mithaq_cli::checker_path().is_none();
    if missing {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
    }
    missing
}

/// The venue desk, exported once for the tests that read an export.
fn venue() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("venue-desk");
        let _ = std::fs::remove_dir_all(&dir);
        let _one = one_export();
        let (code, out, err) = miq(&["export", "venue-desk", "--out", dir.to_str().unwrap()]);
        assert_eq!(code, 0, "{out}{err}");
        dir
    })
}

fn venue_file(name: &str) -> String {
    venue().join(name).to_str().unwrap().to_string()
}

#[test]
fn check_exports_a_package_and_checks_it_in_one_step() {
    if no_checker() {
        return;
    }
    let _one = one_export();
    let (code, out, err) = miq(&["check", "venue-desk"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("ok       book_room\n") && out.contains("ok       whole\n"), "{out}");
    assert!(out.ends_with("deeds: 7 ok, 0 refused\n"), "{out}");
}

#[test]
fn check_reads_a_directory_and_a_file_and_names_the_deed() {
    if no_checker() {
        return;
    }
    let (code, out, err) = miq(&["check", &venue_file("")]);
    assert_eq!(code, 0, "{out}{err}");
    // one line per deed of the whole design, by the refusals placed at it, then the design's
    assert!(out.starts_with("ok       open_wallet\nok       top_up_wallet\nok       book_room\n"), "{out}");
    assert!(out.ends_with("ok       whole\ndeeds: 7 ok, 0 refused\n"), "{out}");

    // a control is refused: exit code 1; --raw is the checker's own line, where `deed 2` carries
    // the name names.txt gives it (a control is numbered as its whole design)
    let (code, out, _) = miq(&["check", &venue_file("controls.miq"), "--raw"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("REFUSED  book_room: without its locks and its validation\n"), "{out}");
    assert!(out.contains("\n           LockingDiscipline / writerNotLocked (kind 1 (Wallet)) at deed 2 (book_room), lock 0 of deed 1 (top_up_wallet); closest strategy: none\n"), "{out}");
    assert!(out.contains("--all lists every one") && !out.contains("error["), "{out}");
    let (_, all, _) = miq(&["check", &venue_file("controls.miq"), "--raw", "--all"]);
    assert!(all.lines().count() > out.lines().count(), "--all lists more refusals:\n{all}");

    // --controls adds controls.miq to a directory; --json is one JSON object per design. A refused
    // control is no refused design: exit code 0
    let (code, out, _) = miq(&["check", &venue_file(""), "--controls", "--json"]);
    assert_eq!(code, 0, "{out}");
    let answers: Vec<serde_json::Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
    assert!(answers.len() > 8 && answers.iter().all(|a| a["id"].is_string() && a["ok"].is_boolean()), "{out}");
    assert!(answers[0].get("locks").is_some(), "the lock reliance is there without --no-locks");
    let (_, out, _) = miq(&["check", &venue_file("whole.miq"), "--json", "--no-locks"]);
    assert!(!out.contains("\"locks\""), "{out}");
}

/// `miq check my-app` from a workspace root, where `./my-app/` is the package's directory:
/// a directory that holds a `Cargo.toml` and no export is checked as its package, by the name its
/// manifest gives (here `venue-desk`, in `bench/mithaq-app`).
#[test]
fn check_takes_the_directory_of_a_package() {
    if no_checker() {
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/mithaq-app");
    assert!(dir.join("Cargo.toml").is_file() && !dir.join("whole.miq").exists(), "the venue desk's package directory");
    let _one = one_export();
    let (code, out, err) = miq(&["check", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with("exported 7 deeds to ") && out.contains("target/miq/venue-desk/"), "{out}");
    assert!(out.ends_with("deeds: 7 ok, 0 refused\n"), "{out}");

    // a directory with neither an export nor a manifest is still said to hold nothing to check
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let (code, _, err) = miq(&["check", empty.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(err.contains("no whole.miq in this directory"), "{err}");
}

/// `--controls` counts the controls apart: a refused control is its protection doing its work, so
/// it fails nothing; a refused design still does.
#[test]
fn check_counts_controls_apart_from_designs() {
    if no_checker() {
        return;
    }
    let (code, out, err) = miq(&["check", &venue_file(""), "--controls"]);
    assert_eq!(code, 0, "every design passes, so the refused controls fail nothing:\n{out}{err}");
    let (designs, controls) = out.split_once("controls (each a deed with one protection taken away").expect("the controls have their own part");
    assert!(designs.contains("ok       whole\n") && !designs.contains("without its"), "{out}");
    assert!(controls.contains("refused  book_room: without its locks and its validation\n") && controls.contains("ok       book_room: without its validation\n"), "{out}");
    assert!(!out.contains("REFUSED"), "`REFUSED` is a design's:\n{out}");
    assert!(out.ends_with("deeds: 7 ok, 0 refused\ncontrols: 13 broken variants refused, 7 ok (the first refusal of each deed or design is shown; --all lists every one)\n"), "{out}");

    // a refused design beside the same controls: exit code 1, and each count is its own
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("refused-design");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (from, to) in [("controls.miq", "whole.miq"), ("controls.miq", "controls.miq"), ("names.txt", "names.txt")] {
        std::fs::copy(venue().join(from), dir.join(to)).unwrap();
    }
    let (code, out, _) = miq(&["check", dir.to_str().unwrap(), "--controls", "--all"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("REFUSED  book_room: without its locks and its validation\n"), "{out}");
    assert!(out.ends_with("designs: 7 ok, 13 refused\ncontrols: 13 broken variants refused, 7 ok\n"), "{out}");
}

/// The export names the numbers of the whole design, its one section, and the crate's own copy of
/// the vocabulary is the documented one.
#[test]
fn names_cover_the_whole_design_and_the_vocabulary_copy_is_in_step() {
    if !no_checker() {
        let names = std::fs::read_to_string(venue().join("names.txt")).unwrap();
        assert!(names.starts_with("# whole\ndeed 0 = open_wallet\n") && names.contains("\ndeed 3 = cancel_booking\n"), "{names}");
        assert_eq!(names.matches("\n# ").count(), 0, "one section:\n{names}");
    }
    // the copy inside the crate is what `miq` is built with, so the crate builds vendored or
    // packaged alone; outside a checkout there is no docs/ to compare with
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let copy = std::fs::read_to_string(here.join("neutral-vocabulary.txt")).expect("crates/mithaq-cli/neutral-vocabulary.txt");
    match std::fs::read_to_string(here.join("../../docs/neutral-vocabulary.txt")) {
        Ok(docs) => assert_eq!(copy, docs, "crates/mithaq-cli/neutral-vocabulary.txt differs from docs/neutral-vocabulary.txt: copy the docs file over it"),
        Err(_) => eprintln!("skipped: no docs/neutral-vocabulary.txt (the crate is outside its checkout)"),
    }
}

#[test]
fn check_incremental_answers_an_unchanged_design_from_its_cache() {
    if no_checker() {
        return;
    }
    // a copy, so the cache this writes is beside no other test's files
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("incremental");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(venue().join("whole.miq"), dir.join("whole.miq")).unwrap();
    let file = dir.join("whole.miq");
    let (code, first, err) = miq(&["check", file.to_str().unwrap(), "--incremental"]);
    assert_eq!(code, 0, "{first}{err}");
    assert_eq!(first, "ok       whole\ndesigns: 1 ok, 0 refused\n");
    let (_, second, _) = miq(&["check", file.to_str().unwrap(), "--incremental"]);
    assert_eq!(second, "ok       whole  (unchanged)\ndesigns: 1 ok, 0 refused\n");
}

#[test]
fn inspect_finds_a_deed_by_name_and_by_index() {
    if no_checker() {
        return;
    }
    let whole = venue_file("whole.miq");
    let (code, by_name, err) = miq(&["inspect", &whole, "--deed", "cancel_booking"]);
    assert_eq!(code, 0, "{err}");
    assert!(by_name.starts_with("deed {\n") && by_name.contains("delete k4[in0]"), "{by_name}");
    // names.txt: `deed 3 = cancel_booking`; a directory means its whole.miq
    assert_eq!(miq(&["inspect", &whole, "--deed", "3"]).1, by_name);
    assert_eq!(miq(&["inspect", &venue_file(""), "--deed", "cancel_booking"]).1, by_name);
    assert_ne!(miq(&["inspect", &whole, "--deed", "0"]).1, by_name);

    // a batch of several designs: a deed's index needs --item
    let (code, _, err) = miq(&["inspect", &venue_file("controls.miq"), "--deed", "0"]);
    assert_eq!(code, 2);
    assert!(err.contains("--item") && err.contains("book_room: without its locks"), "{err}");
    let (code, item, _) = miq(&["inspect", &venue_file("controls.miq"), "--item", "book_room: without its locks"]);
    assert_eq!(code, 0);
    assert!(item.starts_with("mithaq-ir 1.0\n") && item.contains("item \"book_room: without its locks\" design {") && !item.contains("item \"cancel_booking"), "{item}");

    // with no selection, the file as the checker reprints it: byte for byte
    assert_eq!(miq(&["inspect", &whole]).1, std::fs::read_to_string(&whole).unwrap());
    let (code, _, err) = miq(&["inspect", &whole, "--deed", "no_such_deed"]);
    assert_eq!(code, 2);
    assert!(err.contains("no deed named `no_such_deed`") && err.contains("book_room"), "{err}");
}

#[test]
fn scrub_passes_neutral_words_and_fails_others() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scrub");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("repro.rs"), "pub struct Booking {\n    pub room_id: u64,\n}\n").unwrap();
    let (code, out, _) = miq(&["scrub", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.ends_with("scrub: 1 file(s), 0 finding(s): passed\n"), "{out}");

    std::fs::write(dir.join("repro.miq"), "mithaq-ir 1.0\nitem \"zorblax\" design {\n}\n").unwrap();
    let (code, out, _) = miq(&["scrub", dir.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("repro.miq:2: `zorblax` (in `zorblax`) is not in docs/neutral-vocabulary.txt"), "{out}");
    assert!(out.ends_with("FAILED\n"), "{out}");

    // the export's source map holds the project's source lines: never part of a report
    std::fs::remove_file(dir.join("repro.miq")).unwrap();
    std::fs::write(dir.join("spans.json"), "{}").unwrap();
    let (code, out, _) = miq(&["scrub", dir.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("spans.json: a source map holds lines of the project's source: leave it out of a report"), "{out}");

    // recursion into subdirectories + /run/media/ and /root/ absolute path prefixes
    std::fs::remove_file(dir.join("spans.json")).unwrap();
    let nested = dir.join("sub").join("deep");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("log.md"), "seen at /run/media/alice/EXT/project\n").unwrap();
    let (code, out, _) = miq(&["scrub", dir.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("log.md:1: a URL or an absolute path"), "{out}");
    std::fs::write(nested.join("log.md"), "seen at /root/work/project\n").unwrap();
    let (code, out, _) = miq(&["scrub", dir.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("log.md:1: a URL or an absolute path"), "{out}");

    let (code, words, _) = miq(&["scrub", "--words"]);
    assert_eq!(code, 0);
    assert!(words.lines().any(|w| w == "booking") && words.lines().any(|w| w == "miq"), "the vocabulary allows `booking` and `miq`");
}

#[test]
fn test_runs_the_conformance_suites() {
    if no_checker() {
        return;
    }
    let _one = one_export();
    let (code, out, err) = miq(&["test"]);
    assert_eq!(code, 0, "{out}{err}");
    for suite in ["mithaq-classics", "venue-desk", "mithaq-features"] {
        assert!(out.contains(&format!("{suite}: ok (")), "{out}");
    }
    assert_eq!(miq(&["test", "no-such-suite"]).0, 2);
}

/// A copy of `miq` in a directory outside the checkout finds the checker by `$MITHAQ_CHECK` or on
/// `PATH`, and says how to give it one otherwise.
#[test]
fn miq_runs_from_a_directory_outside_the_checkout() {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    let dir = std::env::temp_dir().join(format!("miq-outside-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("miq");
    std::fs::copy(env!("CARGO_BIN_EXE_miq"), &copy).unwrap();
    let outside = |path: &str, checker: Option<&Path>| {
        let mut cmd = Command::new(&copy);
        cmd.current_dir(&dir).env_remove("MITHAQ_CHECK").env("PATH", path).args(["check", &venue_file("")]);
        if let Some(c) = checker {
            cmd.env("MITHAQ_CHECK", c);
        }
        run(&mut cmd)
    };
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&checker, bin_dir.join("mithaq-check")).unwrap();
    #[cfg(not(unix))]
    std::fs::copy(&checker, bin_dir.join("mithaq-check")).unwrap();
    let by_variable = outside("", Some(&checker));
    let on_path = outside(bin_dir.to_str().unwrap(), None);
    let nowhere = outside("", None);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((by_variable.0, by_variable.1.ends_with("deeds: 7 ok, 0 refused\n")), (0, true), "{by_variable:?}");
    assert_eq!((on_path.0, on_path.1.ends_with("deeds: 7 ok, 0 refused\n")), (0, true), "{on_path:?}");
    assert_eq!(nowhere.0, 2, "{nowhere:?}");
    assert!(nowhere.2.contains("mithaq-check not found") && nowhere.2.contains("MITHAQ_CHECK"), "{nowhere:?}");
}

/// `miq check PACKAGE` exports no controls (most of an export's time) unless `--controls` asks
/// for them, and the rest of the export is the same either way.
#[test]
fn check_exports_the_controls_only_when_asked() {
    if no_checker() {
        return;
    }
    let full = venue();
    let _one = one_export();
    let same = |dir: &Path, file: &str| assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), std::fs::read_to_string(full.join(file)).unwrap(), "{file} of {}", dir.display());
    let (code, out, err) = miq(&["check", "venue-desk", "--only-refused"]);
    assert_eq!(code, 0, "{out}{err}");
    let (exported, rest) = out.split_once('\n').unwrap();
    let dir = PathBuf::from(exported.strip_prefix("exported 7 deeds to ").and_then(|l| l.split("/whole.miq ").next()).unwrap_or_else(|| panic!("the export's line: {exported}")));
    assert_eq!(rest, "deeds: 7 ok, 0 refused\n", "no `ok` line with --only-refused");
    assert!(!dir.join("controls.miq").exists(), "no controls without --controls");
    for file in ["whole.miq", "names.txt", "spans.json"] {
        same(&dir, file);
    }
    // the directory holds no controls now: asking for them of it says how to get them
    let (code, _, err) = miq(&["check", dir.to_str().unwrap(), "--controls"]);
    assert_eq!(code, 2);
    assert!(err.contains("holds no controls.miq") && err.contains("miq check PACKAGE --controls"), "{err}");
    // the package with --controls: exported with them, as `miq export` writes them
    let (code, out, err) = miq(&["check", "venue-desk", "--controls"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with("exported 7 deeds to ") && out.contains("/{whole,controls}.miq ") && out.contains("controls: 13 broken variants refused, 7 ok"), "{out}");
    for file in ["whole.miq", "controls.miq", "names.txt", "spans.json"] {
        same(&dir, file);
    }
    // --deed with --controls: the deed's own controls
    let (_, out, _) = miq(&["check", dir.to_str().unwrap(), "--controls", "--deed", "book_room"]);
    assert!(out.contains("ok       book_room\n") && out.contains("refused  book_room: without its locks and its validation\n") && !out.lines().any(|l| l.starts_with("ok       cancel_booking") || l.starts_with("refused  cancel_booking")), "{out}");
}

#[test]
fn help_and_version() {
    let (code, out, _) = miq(&["--help"]);
    assert_eq!(code, 0);
    assert!(!out.contains("lean/.lake"), "public --help must not advertise private lean/.lake path:\n{out}");
    for flag in ["--only-refused", "--compact", "--deed NAME[,NAME..]"] {
        assert!(out.contains(&format!("\n        {flag}")), "{flag} is in the help");
    }
    for command in ["check", "explain", "show", "contention", "repro", "export", "emit", "inspect", "test", "scrub", "bench"] {
        assert!(out.contains(&format!("\n  {command} ")), "{command} is in the help");
        let (c_long, o_long, e_long) = miq(&[command, "--help"]);
        assert_eq!(c_long, 0, "`miq {command} --help` failed: {e_long}");
        let (c_short, o_short, e_short) = miq(&[command, "-h"]);
        assert_eq!(c_short, 0, "`miq {command} -h` failed: {e_short}");
        if command == "bench" {
            for flag in ["--scenario", "--seconds", "--workers", "--rtt-us", "--modes", "--port"] {
                assert!(o_long.contains(flag), "`miq bench --help` missing {flag}:\n{o_long}");
            }
            assert_eq!(o_short, o_long, "`miq bench -h` output");
        } else {
            assert_eq!(o_long, out, "`miq {command} --help` output");
            assert_eq!(o_short, out, "`miq {command} -h` output");
        }
    }
    assert_eq!(miq(&["-h"]).1, out);
    assert_eq!(miq(&["--version"]), (0, format!("miq {}\n", env!("CARGO_PKG_VERSION")), String::new()));
    assert_eq!(miq(&["-V"]).1, miq(&["--version"]).1);
    assert_eq!(miq(&[]).0, 2);
    assert_eq!(miq(&["frobnicate"]).0, 2);
}

/// The 1-based line of `file` (relative to the checkout) that holds `text`, and the line itself.
fn source_line(file: &str, text: &str) -> (u32, String) {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
    let (n, line) = src.lines().enumerate().find(|(_, l)| l.contains(text)).unwrap_or_else(|| panic!("{file} holds `{text}`"));
    (n as u32 + 1, line.to_string())
}

const VENUE: &str = "bench/mithaq-app/src/lib.rs";

/// The export writes `spans.json` beside its files: each read, lock, precondition and write of
/// `book_room` and `cancel_booking` at its line of the venue desk's source, and no `.miq` file
/// holds any of it.
#[test]
fn the_source_map_names_each_item_of_a_deed_at_its_line() {
    use mithaq_planner::spans::SourceMap;
    let text = std::fs::read_to_string(venue().join("spans.json")).expect("the export writes spans.json");
    let map = SourceMap::from_json(&text).expect("spans.json reads");
    assert_eq!(map.to_json(), text, "the file is read back as written");
    assert!(map.errors.is_empty());

    // the whole design names its deeds by index, as names.txt does
    let deed = |name: &str| map.designs["whole"].iter().find(|d| d.name == name).unwrap_or_else(|| panic!("{name} in the whole design"));
    assert_eq!(map.designs.len(), 1, "one design: the whole");
    let book = deed("book_room");
    // `book_room` records its own declaration line (`DeedEntry::at` / `Deed::LINE`)
    let book_at = book.at.as_ref().expect("book_room carries its declaration span");
    assert_eq!((book_at.file.as_str(), book_at.line), (VENUE, source_line(VENUE, "pub fn book_room(").0));
    assert!(!text.contains("run.rs"), "spans.json must never point at mithaq internals:\n{text}");
    // the reads, in the design's order (`read 0` .. `read 3`)
    let reads: Vec<(&str, &str)> = book.reads.iter().map(|r| (r.kind.as_str(), r.what.as_str())).collect();
    let at = |text: &str| source_line(VENUE, text).0;
    assert_eq!(
        reads,
        [
            ("Room", "read by key"),
            ("Booking", "selection"),
            ("Wallet", "read by key"),
            ("Coupon", "read by key"),
        ]
    );
    // every read, lock, and precondition points into the user's deed file (`bench/mithaq-app/src/lib.rs`)
    assert_eq!(book.reads[0].span.as_ref().map(|s| (s.file.as_str(), s.line)), Some((VENUE, at("let room = world.require(Room::key(req.room), NoRoom)?;"))));
    assert_eq!(book.reads[2].span.as_ref().map(|s| (s.file.as_str(), s.line)), Some((VENUE, at("let wallet = world.require(Wallet::key(user), NoWallet)?;"))));
    assert_eq!(book.reads[3].span.as_ref().map(|s| (s.file.as_str(), s.line)), Some((VENUE, at("let c = world.require(Coupon::key(id), NoCoupon)?;"))));
    // a span holds its line as it is in the file, and the column of its first token
    let (line, src) = source_line(VENUE, "Booking::filter(|b| b.room_id == req.room && b.day == req.day)");
    let booking = book.reads[1].span.as_ref().unwrap();
    assert_eq!((booking.file.as_str(), booking.line, booking.text.as_str()), (VENUE, line, src.as_str()));
    assert_eq!(booking.col as usize, src.len() - src.trim_start().len() + 1);
    assert_eq!(book.reads[0].fields, ["open", "price"], "the fields the decision reads of the room");
    // the locks are derived from the reads: each at the read it comes from
    let lock = |kind: &str| book.locks.iter().find(|l| l.kind == kind).unwrap_or_else(|| panic!("book_room locks {kind}"));
    assert!(book.locks.iter().all(|l| l.derived), "{:?}", book.locks);
    assert_eq!(lock("Booking").span.as_ref().unwrap().line, at("Booking::filter(|b| b.room_id == req.room && b.day == req.day)"));
    assert_eq!(lock("Room").span.as_ref().map(|s| (s.file.as_str(), s.line)), Some((VENUE, at("let room = world.require(Room::key(req.room), NoRoom)?;"))));
    assert_eq!(lock("Room").what.as_str(), "shared lock");
    // the preconditions the deed checks, each where it is first asked
    assert!(book.preconditions.iter().any(|p| p.span.as_ref().is_some_and(|s| s.file == VENUE && s.line == at("world.ensure(same_day.is_empty(), Taken)"))), "{:?}", book.preconditions);
    assert!(book.preconditions.iter().any(|p| p.span.as_ref().is_some_and(|s| s.file == VENUE && s.line == at("world.ensure(room.open, RoomClosed)"))), "{:?}", book.preconditions);

    // a write records its column: `update` of `world.update(..)`
    let cancel = deed("cancel_booking");
    let (line, src) = source_line(VENUE, "world.update(Coupon::key(id), |c| c.used -= 1);");
    let lowered = cancel.writes.iter().chain(cancel.cases.iter().flatten()).find(|w| w.kind == "Coupon").expect("cancel_booking writes a coupon");
    let span = lowered.span.as_ref().unwrap();
    assert_eq!((lowered.what.as_str(), &lowered.fields[..], span.line), ("set", &["used".to_string()][..], line));
    assert!(src[span.col as usize - 1..].starts_with("update(Coupon::key("), "column {} of `{src}`", span.col);
    // the whole design names the same deeds by index, as names.txt does
    let whole: Vec<&str> = map.designs["whole"].iter().map(|d| d.name.as_str()).collect();
    assert_eq!(whole[2..4], ["book_room", "cancel_booking"]);
    assert_eq!(map.deeds["cancel_booking"].writes.len(), 3, "a delete and two sets: {:?}", map.deeds["cancel_booking"].writes);

    // the source map is beside the designs, never in them
    for file in ["whole.miq", "controls.miq"] {
        let miq = std::fs::read_to_string(venue().join(file)).unwrap();
        assert!(!miq.contains(".rs") && !miq.contains("spans") && !miq.contains("world."), "{file} holds no source position");
    }
}

/// A refusal is drawn on the source: the read that is not held, the precondition that decides on
/// it, the schematic timeline, what to try, and the rule with its code.
#[test]
fn check_draws_a_refusal_on_the_source() {
    if no_checker() {
        return;
    }
    let (code, out, err) = miq(&["check", &venue_file("controls.miq"), "--all"]);
    assert_eq!(code, 1, "{out}{err}");
    assert!(!out.contains("run.rs"), "refusals must point to user code, never mithaq internals:\n{out}");
    let (_, control) = out.split_once("REFUSED  book_room: without its shared lock and its validation\n").expect("the control is refused");
    let control = control.split("\nREFUSED").next().unwrap();
    let room_read = source_line(VENUE, "let room = world.require(Room::key(req.room), NoRoom)?;").0;
    let room_open = source_line(VENUE, "world.ensure(room.open, RoomClosed)?;").0;
    assert!(control.starts_with("error[M0401]: `book_room` decides on a `Room` it does not hold until it commits\n"), "{control}");
    assert!(control.contains(&format!("--> {VENUE}:{room_read}:")), "{control}");
    assert!(control.contains(&format!("::: {VENUE}:{room_open}:")), "{control}");
    assert!(control.contains("read 0: read by key of `Room` {open, price}, not held until the commit"), "{control}");
    assert!(control.contains("= note: the deeds of this catalog that write `Room`: set_room_open ("), "{control}");
    assert!(control.contains("    = interleaving (schematic: built from the rule, not a recorded run)\n        T1  book_room        book_room reads the Room and decides\n        T2  another request  another request changes that Room and commits\n        T3  book_room        book_room commits a decision made on the value it read at T1\n"), "{control}");
    assert!(control.contains("    = rule: Isolation / readNotLocked (read 0)   closest strategy: locked   `miq explain M0401`\n"), "{control}");
    // a deed that holds nothing at all: `readsFact`, with what to try, once
    assert!(out.contains("error[M0402]: `book_room` decides on a `Room` and holds nothing\n"), "{out}");
    assert!(out.matches("= help, in order of preference:\n").count() < out.matches("error[").count(), "a code's fixes are listed once:\n{out}");
    assert!(out.contains("= (timeline & fixes: see the first M0402 above, or `miq explain M0402`)\n"), "{out}");

    // a file with no spans.json beside it: the checker's line, with its code and its page
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-spans");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(venue().join("controls.miq"), dir.join("controls.miq")).unwrap();
    let (code, out, _) = miq(&["check", dir.join("controls.miq").to_str().unwrap(), "--all"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("error[M0406]: Isolation / recordsArrive (read 1) at deed 0, precondition 1; closest strategy: confluent\n   = interleaving (schematic"), "{out}");
    assert!(out.contains("T1  this deed") && out.contains("`miq explain M0406`"), "{out}");
}

/// A deed that writes what another deed's lock holds, without the lock: both deeds are drawn, the
/// writer first (it is the one to change).
#[test]
fn check_draws_a_writer_that_skips_a_lock() {
    if no_checker() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("features");
    let _ = std::fs::remove_dir_all(&dir);
    let _one = one_export();
    let (code, out, err) = miq(&["export", "mithaq-features", "--out", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    drop(_one);
    const CASE: &str = "tests/features/src/name_per_owner.rs";
    let (code, out, _) = miq(&["check", dir.join("controls.miq").to_str().unwrap()]);
    assert_eq!(code, 1, "{out}");
    let (_, control) = out.split_once("REFUSED  replace_label: without its shared lock\n").expect("the control is refused");
    let (write, src) = source_line(CASE, "world.update(found, |l| l.name.set(req.name));");
    let (lock, _) = source_line(CASE, "let held = world.lock(Label::group(req.owner));");
    assert!(control.starts_with(&format!("error[M0301]: `replace_label` changes a `Label` while `add_label` decides on it\n  --> {CASE}:{write}:{}      deed replace_label\n", src.find("update(").unwrap() + 1)), "{control}");
    assert!(control.contains("^ set of `Label` {name} without waiting for the lock on it\n"), "{control}");
    // the other deed of the whole design whose lock it skips, at the line the lock comes from
    assert!(control.contains(&format!("  ::: {CASE}:{lock}:")) && control.contains("- lock 0 of add_label: holds this `Label` (lock) from here to its commit"), "{control}");
    // the timeline of a code is told with its first refusal, and pointed at after it
    assert!(out.matches(" and commits, without waiting for the lock\n").count() == 1, "{out}");
    assert!(control.contains("= (timeline & fixes: see the first M0301 above, or `miq explain M0301`)\n") && control.contains("= at:   lock 0 of add_label\n"), "{control}");
    assert!(control.contains("= rule: LockingDiscipline / writerNotLocked (kind Label)   `miq explain M0301`\n"), "{control}");

    // `miq repro DIR DEED`: the test of the deed's first refused control, the two parties named
    let (code, test, err) = miq(&["repro", dir.to_str().unwrap(), "replace_label"]);
    assert_eq!(code, 0, "{err}");
    assert!(test.starts_with("// from `replace_label: without its locks` of ") && test.contains("// M0301: LockingDiscipline / writerNotLocked\n"), "{test}");
    assert!(test.contains("paused.pause = Some((0, KEY));") && test.contains("Strategy::Unprotected") && test.contains("(schematic: built from the rule, not a recorded run)"), "{test}");
    let (code, _, err) = miq(&["repro", dir.to_str().unwrap(), "no_such_deed"]);
    assert_eq!(code, 2);
    assert!(err.contains("nothing to reproduce for `no_such_deed`"), "{err}");
}

#[test]
fn explain_show_and_repro() {
    let (code, list, _) = miq(&["explain"]);
    assert_eq!(code, 0);
    assert!(list.contains("  M0301  LockingDiscipline / writerNotLocked") && list.contains("  M0007  export / unreachedWrite") && list.contains("  M0400  Isolation / (any other lack)"), "{list}");
    let (code, page, _) = miq(&["explain", "M0401"]);
    assert_eq!(code, 0);
    assert!(page.starts_with("M0401: deed A decides on a record it does not hold until it commits\nrule: Isolation / readNotLocked\n") && page.contains("Interleaving (schematic: built from the rule, not a recorded run):\n  T1  deed A") && page.contains("What to try, in order of preference:\n  1. "), "{page}");
    assert_eq!(miq(&["explain", "M9999"]).0, 2);

    // a code's test needs no export
    let (code, test, _) = miq(&["repro", "M0402"]);
    assert_eq!(code, 0);
    assert!(test.starts_with("// M0402: Isolation / readsFact\n") && test.contains("//   T1  deed_a  deed_a reads the record and decides\n") && test.contains("todo!(\"the request of `deed_a`\")"), "{test}");
    assert!(test.contains("#[store(keeper = postgres)]") && test.contains("#[kind(") && test.contains("#[deed]") && test.contains("app! {") && !test.contains("#[deed(name ="), "{test}");
    assert_eq!(miq(&["repro", "M0007"]).0, 2, "one request alone shows it");

    // a deed's paths, from the export's spans.json: no checker is run
    let (code, shown, err) = miq(&["show", &venue_file(""), "cancel_booking"]);
    assert_eq!(code, 0, "{err}");
    let (line, src) = source_line(VENUE, "world.delete(b);");
    assert!(shown.starts_with("deed cancel_booking"), "{shown}");
    assert!(shown.contains("locks its commit takes") && shown.contains("  lock         Booking"), "{shown}");
    assert!(shown.contains(": commits\n") && shown.contains(": refuses NoBooking\n"), "{shown}");
    assert!(shown.contains(&format!("  write  delete Booking\n         {VENUE}:{line} | {}\n", src.trim())), "{shown}");
    let (code, _, err) = miq(&["show", &venue_file(""), "no_such_deed"]);
    assert_eq!(code, 2);
    assert!(err.contains("no deed `no_such_deed`") && err.contains("book_room"), "{err}");
    // several deeds from one directory, as words or a list: each shown whole, in the order named,
    // and nothing printed where one is unknown
    let (code, both, err) = miq(&["show", &venue_file(""), "cancel_booking", "book_room"]);
    assert_eq!(code, 0, "{err}");
    assert!(both.starts_with(&shown) && both[shown.len()..].starts_with("\ndeed book_room"), "{both}");
    assert_eq!(miq(&["show", &venue_file(""), "cancel_booking,book_room"]).1, both);
    let (code, out, err) = miq(&["show", &venue_file(""), "cancel_booking", "no_such_deed"]);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.contains("no deed `no_such_deed`"), "{err}");
}

/// The planner's predicted contention of the venue desk, from its export: no checker is run.
#[test]
fn contention_prints_the_predicted_waits() {
    let (code, out, err) = miq(&["contention", &venue_file("")]);
    assert_eq!(code, 0, "{err}");
    for header in [
        "# whole\n# Contention predicted (from the planner's index)\n",
        "\n## Each lock key: who takes it, how, from which values\n",
        "\n## Deeds that can wait on each other (a key both take, one exclusively)\n",
        "\n## Hot keys: taken exclusively with no value of the request (every request of the deed shares it)\n",
        "\n## Keys a deed takes exclusively from a request value:",
    ] {
        assert!(out.contains(header), "{header:?} in {out}");
    }
    // a waiting pair: a booking and a cap change both take the coupon's row exclusively
    assert!(out.contains("\nbook_room <-> set_coupon_cap: Coupon row, "), "{out}");
    assert!(out.contains("\nSAME Coupon row: book_room (id = request.coupon)\n"), "{out}");
    assert_eq!(std::fs::read_to_string(venue().join("contention.txt")).unwrap(), out, "the export's contention.txt");
}

/// Many refusals drawn in full end with the shorter ways to read them; `--compact` needs no hint.
#[test]
fn many_refusals_name_the_shorter_outputs() {
    if no_checker() {
        return;
    }
    // the controls checked as designs: each is a design with a protection taken away, most refused
    let file = venue_file("controls.miq");
    let hint = "hint: re-run with --compact (1 line per refusal), --only-refused, or --deed <name>\n";
    let (code, out, err) = miq(&["check", &file]);
    assert_eq!(code, 1, "{err}");
    assert!(out.contains(hint), "{out}");
    let (_, out, _) = miq(&["check", &file, "--compact"]);
    assert!(!out.contains("hint:"), "{out}");
    // a design that passes, or one refused deed: no hint
    let (_, out, _) = miq(&["check", &venue_file("")]);
    assert!(!out.contains("hint:"), "{out}");
}

#[test]
fn show_multiple_deeds_inside_package_dir_is_not_greedy() {
    let _one = one_export();
    let pkg_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/mithaq-app");
    let (code, out, err) = run(Command::new(env!("CARGO_BIN_EXE_miq")).current_dir(&pkg_dir).args(["show", "cancel_booking", "book_room"]));
    assert_eq!(code, 0, "{out}{err}");
    let c_pos = out.find("deed cancel_booking").expect("shows cancel_booking");
    let b_pos = out.find("\ndeed book_room").expect("shows book_room");
    assert!(c_pos < b_pos, "expected cancel_booking before book_room:\n{out}");
}

#[test]
fn emit_outputs_predeployable_keeper_artifacts() {
    let _one = one_export();
    // Explicit --keeper postgres
    let (code, sql, err) = miq(&["emit", "--keeper", "postgres", "venue-desk"]);
    assert_eq!(code, 0, "{sql}{err}");
    assert!(sql.contains("CREATE TABLE IF NOT EXISTS mithaq_outbox"), "{sql}");
    assert!(sql.contains("CREATE OR REPLACE FUNCTION land_"), "{sql}");

    // Alias --adapter pg produces identical output
    let (code, sql_alias, err) = miq(&["emit", "--adapter", "pg", "venue-desk"]);
    assert_eq!(code, 0, "{sql_alias}{err}");
    assert_eq!(sql_alias, sql);

    // Auto-detect keeper when --keeper is omitted
    let (code, sql_auto, err) = miq(&["emit", "venue-desk"]);
    assert_eq!(code, 0, "{sql_auto}{err}");
    assert_eq!(sql_auto, sql);

    // --out FILE creates missing parent directories and writes the artifact without printing to stdout
    let out_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("emit-nested/dir");
    let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    let out_file = out_dir.join("venue-desk-ddl.sql");
    let (code, stdout, err) = miq(&["emit", "--keeper", "postgres", "venue-desk", "--out", out_file.to_str().unwrap()]);
    assert_eq!(code, 0, "{stdout}{err}");
    assert!(stdout.is_empty(), "expected artifact written to file, not stdout: {stdout}");
    let written = std::fs::read_to_string(&out_file).expect("artifact written to --out file");
    assert_eq!(written, sql);
    let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());

    // Passing a .miq file to `miq emit` fails cleanly with exit code 2
    let (code, _, err) = miq(&["emit", "whole.miq"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("not a package"), "{err}");

    // Unsupported keeper fails cleanly with a helpful error
    let (code, _, err) = miq(&["emit", "--keeper", "nosuchkeeper", "venue-desk"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("unsupported keeper `nosuchkeeper`") && err.contains("postgres"), "{err}");
}
