//! The lock matrix: a guard against a silent planner regression.
//!
//! Every lock level (`whole`, a `#[group]` group, `by_key`, a field's group derived from a pinned
//! selection) is paired with every write form (`insert`, a set by key, a delete by key,
//! `delete_where`): 16 designs of two deeds. Every deed of the 16 passes in its whole design (`OPEN`
//! is empty; a cell that stops passing is recorded there with its exact refusal), judged per deed
//! by the refusals placed at it. A writer the planner stops giving its intent lock is refused with
//! `writerNotLocked`, and the failure names the pair. The eight deeds in one design pass too.
//!
//! Skipped with a note where `mithaq-check` is not built.

use mithaq::inspect::Catalog;
use mithaq_features as f;

const HOLDERS: [&str; 4] = ["hold_whole", "hold_group", "hold_key", "hold_code"];
const WRITERS: [&str; 4] = ["put_article", "set_article", "drop_article", "clear_article"];

/// The whole design's verdict per deed, by the refusals placed at it (`checkAll`): each deed's
/// name and lacks, then the lacks of every refusal of the design.
fn judged(checker: &std::path::Path, name: &str, cat: &Catalog) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let e = mithaq_cli::export(cat, &mithaq_pg::deployment(f::TABLES, &[])).unwrap_or_else(|e| panic!("{name} must export: {e:?}"));
    // kept for `miq check target/lock-matrix/<name>` when a cell fails
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/lock-matrix").join(name.replace(" x ", "-"));
    std::fs::create_dir_all(&dir).expect("target/lock-matrix");
    for (file, text) in [("whole.miq", &e.whole), ("names.txt", &e.names)] {
        std::fs::write(dir.join(file), text).expect("the design is written");
    }
    let answer = mithaq_cli::check_batch(checker, &e.whole).expect("mithaq-check answers").remove(0);
    // each refusal: the deed it is placed at, and its lack
    let found: Vec<(Option<u64>, String)> = answer["refusals"].as_array().into_iter().flatten().map(|r| ((r["place"]["tag"] == "deed").then(|| r["place"]["idx"].as_u64()).flatten(), r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?").to_string())).collect();
    let per_deed = e.deeds.iter().enumerate().map(|(i, d)| (d.clone(), found.iter().filter(|(at, _)| *at == Some(i as u64)).map(|(_, l)| l.clone()).collect())).collect();
    (per_deed, found.into_iter().map(|(_, l)| l).collect())
}

/// The cells refused today, each with its one lack: none. `hold_code` checks that no article has a
/// code (a selection pinned by `==`); beside a deed that only deletes articles it holds no lock and
/// passes: a delete cannot make "none found" false, and the checker credits that under the named
/// assumption `FiniteStore` (the store holds finitely many articles). A cell that starts failing
/// fails this test until it is recorded here.
const OPEN: [(&str, &str, &str); 0] = [];

#[test]
fn every_lock_level_meets_every_write_form() {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    let (mut wrong, mut passed) = (Vec::new(), 0);
    for h in HOLDERS {
        for w in WRITERS {
            let mut cat = f::lock_matrix::catalog();
            cat.deeds.retain(|d| d.name == h || d.name == w);
            assert_eq!(cat.deeds.len(), 2, "{h} x {w}");
            let (each, whole) = judged(&checker, &format!("{h} x {w}"), &cat);
            // the holder's lacks, the writer's, the whole design's
            let of = |deed: &str| each.iter().find(|(id, _)| id == deed).map(|(_, l)| l.clone()).unwrap_or_else(|| vec!["no verdict".into()]);
            let got = (of(h), of(w), whole);
            let want = match OPEN.iter().find(|(oh, ow, _)| *oh == h && *ow == w) {
                Some((_, _, lack)) => (vec![lack.to_string()], vec![], vec![lack.to_string()]),
                None => (vec![], vec![], vec![]),
            };
            if got == want {
                passed += usize::from(want.0.is_empty());
            } else {
                wrong.push(format!("{h} x {w}: the holder, the writer, whole: expected {want:?}, got {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of the 16 pairs are not as recorded (`miq check target/lock-matrix/<holder>-<writer> --all` shows why):\n{}", wrong.len(), wrong.join("\n"));
    assert_eq!(passed, 16 - OPEN.len(), "the pairs that pass");
}

/// All eight deeds in one design: every deed passes, and so does the design. With the
/// insert present, `hold_code` takes its lock on the code's group. Its only use of what it reads there
/// is "none found", so the checker takes that lock as one that stops an arrival (an insert into the
/// group, a set of the code) and lets a delete through; `drop_article` and `clear_article`, which only
/// delete and hold no lock of that grouping, owe it nothing. The pass names the assumption
/// `FiniteStore` (the store holds finitely many articles).
#[test]
fn the_eight_deeds_together() {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    let cat = f::lock_matrix::catalog();
    let (each, whole) = judged(&checker, "lock_matrix", &cat);
    assert_eq!(each.len(), 8, "one verdict per deed");
    for (deed, lacks) in &each {
        assert!(lacks.is_empty(), "{deed}: {lacks:?}");
    }
    assert!(whole.is_empty(), "whole: {whole:?}");
    // the pass rests on the finite store, and says so
    let e = mithaq_cli::export(&cat, &mithaq_pg::deployment(f::TABLES, &[])).expect("lock_matrix exports");
    let answers = mithaq_cli::check_batch(&checker, &e.whole).expect("mithaq-check answers");
    let names: Vec<&str> = answers[0]["assumptions"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).collect();
    assert!(names.contains(&"FiniteStore"), "whole rests on FiniteStore: {names:?}");
}
