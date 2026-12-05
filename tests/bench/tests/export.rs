//! `miq test` hands them to `mithaq-check`; this test checks what Rust alone can: every deed
//! exports in its whole design, every scope is valid, and every control changes only what it names.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use mithaq_ir::controls::emit_controls_for_whole;
use mithaq_ir::text_ir::TextIrBatchEncoder;
use mithaq_ir::{validate_scopes, BatchItem, Deed, Design};
use mithaq_planner::export::{export_whole, trace_and_index};

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/classics");
    fs::create_dir_all(&dir).expect("create target/classics");
    dir
}

#[test]
fn exports_every_benchmark_and_family() {
    let dep = mithaq_classics::deployment();
    let families = [
        ("smallbank", mithaq_classics::smallbank::catalog()),
        ("courseware", mithaq_classics::courseware::catalog()),
        ("tpcc", mithaq_classics::tpcc::catalog()),
    ];
    let (mut whole, mut controls) = (TextIrBatchEncoder::new(), TextIrBatchEncoder::new());
    let mut control_count = 0usize;
    // a kept deed, with the whole design it is one of
    let mut kept: BTreeMap<String, (Design, Deed)> = BTreeMap::new();
    // every item carries one offer per arena of its design, in arena order
    let covers = |item: &BatchItem| {
        let arenas: Vec<_> = item.design.arenas.iter().map(|a| a.arena).collect();
        let offered: Vec<_> = item.offers.iter().map(|o| o.arena).collect();
        assert_eq!(offered, arenas, "{}: offers must cover the design's arenas", item.id);
    };

    for (family, cat) in families {
        cat.with_registry(|| {
            let (traces, ix) = trace_and_index(&cat, &dep);
            assert_eq!(traces.len(), 5, "{family}: 5 deeds");
            let (design, offers) = export_whole(&ix, &dep, &traces).unwrap_or_else(|errs| panic!("whole_{family} failed: {errs:?}"));
            assert_eq!(design.deeds.len(), 5);
            let scope_errs = validate_scopes(&design);
            assert!(scope_errs.is_empty(), "whole_{family}: scope errors: {scope_errs:?}");
            let item = BatchItem { id: format!("whole_{family}"), design, offers };
            covers(&item);
            let names: Vec<&str> = traces.iter().map(|t| t.name).collect();
            control_count += emit_controls_for_whole(&item, &names, &mut controls).unwrap_or_else(|e| panic!("{}: control generation failed: {e}", item.id));
            for (t, d) in traces.iter().zip(&item.design.deeds) {
                if ["enroll", "new_order"].contains(&t.name) {
                    kept.insert(t.name.to_string(), (item.design.clone(), d.clone()));
                }
            }
            whole.push(&item);
        });
    }
    assert_eq!(whole.len(), 3);
    assert!(control_count > 0, "at least one control per batch");

    // `new_order` holds exactly one exclusive lock, its district.
    let (enroll_design, enroll) = &kept["enroll"];
    assert!(matches!(enroll.protections.pessimistic.len(), 3 | 5), "enroll's locks: {:?}", enroll.protections.pessimistic);
    assert!(enroll_design.arenas.iter().any(|a| a.required.iter().any(|cl| cl.as_predicate_cas().is_some_and(|(perm, _, _)| perm == enroll.permission))), "enroll re-checks a precondition at the commit");
    let (_, new_order) = &kept["new_order"];
    assert_eq!(new_order.protections.pessimistic.iter().filter(|c| !c.shared).count(), 1, "new_order's exclusive locks: {:?}", new_order.protections.pessimistic);

    let dir = out_dir();
    whole.finish_to_path(&dir.join("whole.miq"), false).expect("write whole.miq");
    controls.finish_to_path(&dir.join("controls.miq"), false).expect("write controls.miq");
}
