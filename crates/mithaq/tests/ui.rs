//! The compile-time guardrails of the 0.2 surface (proposal §4.2.4), one file per row, and a check
//! that no expected error names a generated `__` item.

#[test]
fn guardrails() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/eq_outside_deed.rs");
    t.compile_fail("tests/ui/if_cond_outside_deed.rs");
    t.compile_fail("tests/ui/lt_on_tuple_and_option.rs");
    t.compile_fail("tests/ui/unwrap_in_deed.rs");
    t.compile_fail("tests/ui/fresh_id_non_fresh_key.rs");
    t.compile_fail("tests/ui/reference_wrong_key_type.rs");
    t.compile_fail("tests/ui/missing_required_field.rs");
    t.compile_fail("tests/ui/owned_kind_written_directly.rs");
    t.compile_fail("tests/ui/owned_filter_written_directly.rs");
    t.compile_fail("tests/ui/selection_not_iterated.rs");
    t.compile_fail("tests/ui/bulk_closure_is_fn.rs");
    t.compile_fail("tests/ui/branch_mismatch.rs");
    t.compile_fail("tests/ui/tuple_branch_mismatch.rs");
    t.compile_fail("tests/ui/none_on_required_field.rs");
    t.compile_fail("tests/ui/owned_for_each_direct_delete.rs");
    t.compile_fail("tests/ui/lock_shared_filter.rs");
    t.compile_fail("tests/ui/shared_lock_cannot_mutate.rs");
    t.compile_fail("tests/ui/cross_arena_group_whole_write.rs");
    t.compile_fail("tests/ui/effect_keep_asking_not_once_per_key.rs");
    t.compile_fail("tests/ui/effect_no_ending.rs");
    t.compile_fail("tests/ui/effect_undo_after_nothing_to_undo.rs");
    t.compile_fail("tests/ui/effect_ending_not_a_deed.rs");
    t.compile_fail("tests/ui/effect_give_up_after_honours_deadline_alone.rs");
    t.compile_fail("tests/ui/deed_of_another_app.rs");
    t.pass("tests/ui/typestate_deed_fn.rs");
    t.pass("tests/ui/schema_builder_pass.rs");
    t.pass("tests/ui/logged_field_pass.rs");
}

#[test]
fn no_expected_error_names_a_generated_item() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui");
    let mut seen = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "stderr") {
            seen += 1;
            let text = std::fs::read_to_string(&p).unwrap();
            // a `__name`, not rustc's `|____^` drawing
            let named = text.match_indices("__").any(|(i, _)| text[i + 2..].starts_with(|c: char| c.is_alphanumeric()));
            assert!(!named, "{} names a `__` item:\n{text}", p.display());
        }
    }
    assert!(seen >= 10, "the UI snapshots are missing ({seen} found)");
}
