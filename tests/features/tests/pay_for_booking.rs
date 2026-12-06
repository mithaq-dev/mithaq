//! The feature case `pay_for_booking`: a charge at the payment gateway owed through the outbox,
//! with its mark, its three endings and its export pinned.
//!
//! 1. The case exported alone is byte for byte the golden file `golden/pay_for_booking.miq`
//!    (re-bless with `MITHAQ_BLESS=1 cargo test -p mithaq-features --test pay_for_booking`, only
//!    when the new text is what the deeds mean).
//!    The same case written with the effect API (`pay_for_booking_send`: `impl Effect`,
//!    `world.send`) exports the same bytes.
//! 2. It passes; the same design without its undo (`noCompensation`), or without any ending
//!    (`sagaNoEnding`), is refused by the saga rule (`Sagas`, page M0700). Without its completion
//!    alone it passes: the undetermined ending still ends every instance.
//!
//! The checker part is skipped with a note where `mithaq-check` is not built.

use mithaq_features::{pay_for_booking, pay_for_booking_send, TABLES};

fn export(catalog: &mithaq::inspect::Catalog) -> String {
    mithaq_cli::export(catalog, &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("the case must export: {e:?}")).whole
}

fn whole() -> String {
    export(&pay_for_booking::catalog())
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
fn the_effect_api_exports_the_golden_file_byte_for_byte() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/pay_for_booking.miq");
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let got = export(&pay_for_booking_send::catalog());
    assert!(got == want, "`impl Effect` + `world.send` drifted from {}:\n{got}", path.display());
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

/// The relay runs an ending deed itself only where its request implements `FromEnded`: the three
/// endings do, the opening deed does not (`#[deed]` finds it, with no registration).
#[test]
fn the_relay_can_build_the_requests_of_the_three_endings_only() {
    use mithaq::Deed;
    use pay_for_booking_send::{book_paid_room, cancel_unpaid_booking, confirm_payment, flag_stuck};
    assert!(confirm_payment::from_ended().is_some() && cancel_unpaid_booking::from_ended().is_some() && flag_stuck::from_ended().is_some());
    assert!(book_paid_room::from_ended().is_none());
}
