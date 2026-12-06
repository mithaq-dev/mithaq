//! The feature case `pay_for_booking`: a charge at the payment gateway owed through the outbox,
//! with its mark, its three endings and its export pinned.
//!
//! 1. The case exported alone is byte for byte the golden file `golden/pay_for_booking.miq`
//!    (re-bless with `MITHAQ_BLESS=1 cargo test -p mithaq-features --test pay_for_booking`, only
//!    when the new text is what the deeds mean).
//! 2. It passes; the same design without its undo (`noCompensation`), or without any ending
//!    (`sagaNoEnding`), is refused by the saga rule (`Sagas`, page M0700). Without its completion
//!    alone it passes: the undetermined ending still ends every instance.
//!
//! The checker part is skipped with a note where `mithaq-check` is not built.

use mithaq_features::pay_for_booking::catalog;
use mithaq_features::TABLES;

fn whole() -> String {
    mithaq_cli::export(&catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("the case must export: {e:?}")).whole
}

/// The text with the lines ending the saga as one of `as_` taken out (one line each).
fn without_endings(text: &str, as_: &[&str]) -> String {
    let ends = |l: &str| l.contains("ends: ends(") && as_.iter().any(|a| l.contains(&format!(", {a})")));
    assert_eq!(text.lines().filter(|l| ends(l)).count(), as_.len(), "one ending each of {as_:?} in: {text}");
    text.lines().filter(|l| !ends(l)).map(|l| format!("{l}\n")).collect()
}

/// The design's refusals as (rule, lack); `None` where `mithaq-check` is not built.
fn refusals(text: &str) -> Option<Vec<(String, String)>> {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return None;
    };
    let answers = mithaq_cli::check_batch(&checker, text).expect("mithaq-check answers");
    assert_eq!(answers.len(), 1);
    Some(answers[0]["refusals"].as_array().into_iter().flatten().map(|r| (r["rule"].as_str().unwrap_or("?").to_string(), r["lack"]["name"].as_str().unwrap_or("?").to_string())).collect())
}

#[test]
fn the_export_is_the_golden_file() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/pay_for_booking.miq");
    let got = whole();
    if std::env::var_os("MITHAQ_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e} (bless with MITHAQ_BLESS=1)", path.display()));
    assert!(got == want, "the export drifted from {} (bless with MITHAQ_BLESS=1 only if the new text is right)", path.display());
}

#[test]
fn the_charge_is_a_message_to_the_gateway_with_its_saga() {
    let w = whole();
    // the arena the offers name `Payments`
    let at = w.find("name: \"Payments").unwrap_or_else(|| panic!("no Payments offer: {w}"));
    let n = w[..at].rsplit("arena: ").next().and_then(|t| t.split_whitespace().next()).expect("its number");
    let send = format!("send a{n} k10000 {{.0 = in1, .1 = in3}}");
    for line in [send.as_str(), "lease: 30000000", "unreached: forwardRecovery", "onRejection: compensate", "open: sagaOpen([3, 4])", ", completion)", ", compensation)", ", undetermined)", ", false, 86400000000)"] {
        assert!(w.contains(line), "{line} in: {w}");
    }
    let Some(r) = refusals(&w) else { return };
    assert_eq!(r, vec![]);
}

#[test]
fn without_its_undo_or_any_ending_it_is_refused() {
    let w = whole();
    for (gone, lack) in [(&["compensation"][..], "noCompensation"), (&["completion", "compensation", "undetermined"][..], "sagaNoEnding")] {
        let Some(r) = refusals(&without_endings(&w, gone)) else { return };
        assert!(r.contains(&("Sagas".to_string(), lack.to_string())) && r.iter().all(|(rule, _)| rule == "Sagas"), "without {gone:?}: {r:?}");
    }
}

/// Without its completion alone it still passes: the undetermined ending, a day on, still ends
/// every instance (an operator settles it). Recorded so a change in that is seen.
#[test]
fn without_its_completion_alone_it_passes() {
    let Some(r) = refusals(&without_endings(&whole(), &["completion"])) else { return };
    assert_eq!(r, vec![]);
}
