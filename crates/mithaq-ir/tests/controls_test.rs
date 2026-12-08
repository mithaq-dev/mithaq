//! The deterministic negative controls and the audit that each changes exactly the parts it names.

use mithaq_ir::controls::{audit_control, generate_controls, ControlCase};
use mithaq_ir::ir::{
    Arena, Claim, ClaimOwner, Clause, Deed, Design, Kind, OptimisticCheck, OptimisticClause, Rest,
    RetestTarget, StructuralClause, UniqueFilter, Window, Write,
};

fn claim(fields: Option<Vec<i64>>) -> Claim {
    Claim {
        arena: 0,
        kind: 0,
        grouping: 0,
        owner: ClaimOwner::Values { vals: Vec::new() },
        shared: false,
        fields, intent: false,
    }
}

/// A design whose one deed has a re-check, two claims (one field-scoped), a usable write, and two
/// arenas with one clause of each kind plus a bystander.
fn rich() -> Design {
    let mut d = Design::empty(0, 1);
    d.kinds.push(Kind::new(0, 0, vec![0, 1]));
    d.arenas.push(Arena::new(0, true));
    d.arenas.push(Arena::new(1, true));

    let mut dd = Deed::new(0, 0);
    dd.protections.optimistic = vec![OptimisticCheck::ReadsSnapshot { scans: vec![] }];
    dd.protections.pessimistic = vec![claim(None), claim(Some(vec![0]))];
    dd.writes.push(Write::Delete {
        kind: 0,
        key: mithaq_ir::ir::Val::constant(1),
        if_present: false,
    });
    d.deeds.push(dd);

    let clauses = [
        Clause::Optimistic { mech: OptimisticClause::PredicateCas {
            perm: 0,
            target: RetestTarget::Premise { idx: 0 },
            code: 0,
        } },
        Clause::Structural { mech: StructuralClause::ForeignKey {
            kind: 0,
            field: 0,
            target: 1,
            code: 0,
        } },
        Clause::Structural { mech: StructuralClause::Unique {
            kind: 0,
            fields: vec![0],
            code: 0,
            by_fn: None,
            filter: UniqueFilter::All,
        } },
        Clause::Optimistic { mech: OptimisticClause::ParentVersionCas {
            child_kind: 0,
            parent_key_field: 0,
            parent_kind: 1,
            version_field: 1,
            code: 0,
        } },
    ];
    d.arenas[0].required = clauses.to_vec();
    d.arenas[0].runs = vec![Clause::Optimistic { mech: OptimisticClause::Notes { code: 1 } }, clauses[2].clone()];
    d.arenas[1].required = clauses.to_vec();
    d
}

fn find<'a>(controls: &'a [ControlCase], label: &str) -> &'a ControlCase {
    controls
        .iter()
        .find(|c| c.label == label)
        .unwrap_or_else(|| panic!("no control {label:?}"))
}

#[test]
fn recheck_control_clears_only_the_recheck() {
    let base = rich();
    let cs = generate_controls("d", 0, &base);
    let c = find(&cs, "without its validation");
    assert_eq!(c.id, "d: without its validation");
    assert_eq!(c.deed_id, "d");
    assert_eq!(c.changed_parts, vec!["re-check"]);
    assert!(!c.design.deeds[0].protections.reads_snapshot());
    assert_eq!(
        c.design.deeds[0].protections.pessimistic,
        base.deeds[0].protections.pessimistic
    );
    assert_eq!(audit_control(&base, c), Ok(()));
}

#[test]
fn claims_controls_clear_all_or_only_the_field_scoped() {
    let base = rich();
    let cs = generate_controls("d", 0, &base);
    let all = find(&cs, "without its locks");
    assert!(all.design.deeds[0].protections.pessimistic.is_empty());
    assert_eq!(all.changed_parts, vec!["claims"]);

    let scoped = find(&cs, "without its field-scoped locks");
    assert_eq!(scoped.design.deeds[0].protections.pessimistic, vec![claim(None)]);
    assert_eq!(scoped.changed_parts, vec!["claims"]);

    // Only claims with fields present get the narrower control.
    let plain = generate_controls(
        "d",
        0,
        &{
            let mut d = base.clone();
            d.deeds[0].protections.pessimistic = vec![claim(None)];
            d
        },
    );
    assert!(plain.iter().all(|c| c.label != "without its field-scoped locks"));
}

#[test]
fn clause_controls_take_one_clause_kind_from_required_and_runs() {
    let base = rich();
    let cs = generate_controls("d", 0, &base);
    let cases: [(&str, fn(&Clause) -> bool); 4] = [
        ("without its commit-time checks", |c| {
            matches!(c, Clause::Optimistic { mech: OptimisticClause::PredicateCas { .. } })
        }),
        ("without its foreign-key clauses", |c| {
            matches!(c, Clause::Structural { mech: StructuralClause::ForeignKey { .. } })
        }),
        ("without its unique clauses", |c| {
            matches!(c, Clause::Structural { mech: StructuralClause::Unique { .. } })
        }),
        ("without its parent-version clauses", |c| {
            matches!(c, Clause::Optimistic { mech: OptimisticClause::ParentVersionCas { .. } })
        }),
    ];
    for (label, drop) in cases {
        let c = find(&cs, label);
        assert_eq!(c.changed_parts, vec!["clauses"]);
        for arena in &c.design.arenas {
            assert!(arena.required.iter().chain(&arena.runs).all(|x| !drop(x)));
        }
        // The bystander run and the other clause kinds are untouched.
        assert!(c.design.arenas[0].runs.contains(&Clause::Optimistic { mech: OptimisticClause::Notes { code: 1 } }));
        assert_eq!(audit_control(&base, c), Ok(()));
    }
    // No unique clause, no control.
    let mut no_unique = base.clone();
    no_unique.arenas[0].runs.retain(|c| !matches!(c, Clause::Structural { mech: StructuralClause::Unique { .. } }));
    for arena in &mut no_unique.arenas {
        arena.required.retain(|c| !matches!(c, Clause::Structural { mech: StructuralClause::Unique { .. } }));
    }
    assert!(generate_controls("d", 0, &no_unique)
        .iter()
        .all(|c| c.label != "without its unique clauses"));
}

#[test]
fn window_controls_drop_the_list_and_put_each_gap_back_at_its_landing() {
    let mut base = rich();
    base.windows = Some(vec![Window {
        perm: 0,
        sealed: 1,
        rests: vec![Rest::Gap, Rest::AtLanding, Rest::Gap],
    }]);
    let cs = generate_controls("d", 0, &base);

    let none = find(&cs, "without its windows");
    assert_eq!(none.changed_parts, vec!["windows"]);
    assert!(none.design.windows.is_none());

    let g0 = find(&cs, "premise 0 at its landing, not on its gap");
    assert_eq!(
        g0.design.windows.as_ref().unwrap()[0].rests,
        vec![Rest::AtLanding, Rest::AtLanding, Rest::Gap]
    );
    let g2 = find(&cs, "premise 2 at its landing, not on its gap");
    assert_eq!(
        g2.design.windows.as_ref().unwrap()[0].rests,
        vec![Rest::Gap, Rest::AtLanding, Rest::AtLanding]
    );
    // A premise already at its landing gets no control of its own.
    assert!(cs.iter().all(|c| c.label != "premise 1 at its landing, not on its gap"));
    for c in &cs {
        assert_eq!(audit_control(&base, c), Ok(()));
    }
}

#[test]
fn a_deed_with_no_target_gets_no_controls() {
    let mut bare = Design::empty(0, 1);
    bare.deeds.push(Deed::new(0, 0));
    assert!(generate_controls("d", 0, &bare).is_empty());
    assert!(generate_controls("d", 0, &Design::empty(0, 1)).is_empty());
}

#[test]
fn audit_rejects_a_change_the_control_does_not_name() {
    let base = rich();
    let c = find(&generate_controls("d", 0, &base), "without its locks").clone();

    // A collateral behaviour change is caught as an unnamed part.
    let mut sneak = c.clone();
    sneak.design.deeds[0].writes.clear();
    assert!(audit_control(&base, &sneak).is_err());

    // Naming the wrong part is caught even when only the named part changed.
    let mut misnamed = c.clone();
    misnamed.changed_parts = vec!["windows"];
    let err = audit_control(&base, &misnamed).unwrap_err();
    assert!(err.contains("changed [\"claims\"]"), "{err}");

    // A control that names parts but changes nothing is refused.
    let mut still = c.clone();
    still.design = base.clone();
    assert!(audit_control(&base, &still).is_err());

    // A control that names nothing is refused.
    let mut unnamed = c.clone();
    unnamed.design = base.clone();
    unnamed.changed_parts = Vec::new();
    assert!(audit_control(&base, &unnamed).is_err());
}

#[test]
fn audit_rejects_a_change_outside_the_compared_parts() {
    let base = rich();
    let c = find(&generate_controls("d", 0, &base), "without its validation").clone();
    for tweak in [
        (|d: &mut Design| d.time = 7) as fn(&mut Design),
        |d: &mut Design| d.arenas[0].readable = false,
        |d: &mut Design| d.deeds[0].claimed = true,
        |d: &mut Design| d.compared = Some(vec![0]),
    ] {
        let mut bad = c.clone();
        tweak(&mut bad.design);
        assert!(audit_control(&base, &bad).is_err());
    }
}

#[test]
fn validated_scans_control_clears_only_the_scan_entries() {
    use mithaq_ir::ir::{ScanAs, ScanEntry};
    assert!(generate_controls("d", 0, &rich()).iter().all(|c| c.label != "without its validated scans"));
    let mut base = rich();
    base.deeds[0].protections.optimistic = vec![OptimisticCheck::ReadsSnapshot { scans: vec![ScanEntry { at: "/preconditions/0/holds/body".into(), as_: ScanAs::Found, when: None }] }];
    let cs = generate_controls("d", 0, &base);
    let c = find(&cs, "without its validated scans");
    assert_eq!(c.changed_parts, vec!["re-check"]);
    assert_eq!(c.design.deeds[0].protections.optimistic, vec![OptimisticCheck::ReadsSnapshot { scans: vec![] }]);
    assert_eq!(audit_control(&base, c), Ok(()));
}

#[test]
fn shared_lock_controls_only_where_the_lock_kind_is_touched() {
    // a shared lock on a kind the deed neither reads nor writes gets none
    let mut base = rich();
    base.deeds[0].protections.pessimistic = vec![claim(None), Claim { kind: 5, shared: true, ..claim(None) }];
    let cs = generate_controls("d", 0, &base);
    assert!(cs.iter().all(|c| !c.label.starts_with("without its shared lock")));

    // on the kind the deed deletes: the lock alone, and the lock with the re-check
    base.deeds[0].protections.pessimistic[1].kind = 0;
    let cs = generate_controls("d", 0, &base);
    let one = find(&cs, "without its shared lock");
    assert_eq!(one.design.deeds[0].protections.pessimistic, vec![claim(None)]);
    let pair = find(&cs, "without its shared lock and its validation");
    assert_eq!(pair.changed_parts, vec!["claims", "re-check"]);
    assert_eq!(pair.design.deeds[0].protections.pessimistic, vec![claim(None)]);
    assert!(!pair.design.deeds[0].protections.reads_snapshot());
    assert_eq!(audit_control(&base, pair), Ok(()));
}

/// In a design of two deeds, a control of deed 1 takes only deed 1's protections and the store
/// clauses it rests on; deed 0 is left as it is, and changing it is caught.
#[test]
fn a_control_of_one_deed_of_a_whole_design_leaves_the_others() {
    let mut base = rich();
    let mut other = Deed::new(1, 0);
    other.protections.pessimistic = vec![Claim { kind: 1, ..claim(None) }];
    other.writes.push(Write::Delete { kind: 1, key: mithaq_ir::ir::Val::constant(2), if_present: false });
    base.deeds.push(other);
    base.windows = Some(vec![Window { perm: 0, sealed: 1, rests: vec![Rest::Gap] }, Window { perm: 1, sealed: 1, rests: vec![Rest::Gap] }]);

    let cs = generate_controls("other", 1, &base);
    let locks = find(&cs, "without its locks");
    assert_eq!((locks.id.as_str(), locks.deed), ("other: without its locks", 1));
    assert!(locks.design.deeds[1].protections.pessimistic.is_empty());
    assert_eq!(locks.design.deeds[0], base.deeds[0]);
    // deed 1's permission has no commit-time check, and it touches neither kind 0 clause
    assert!(cs.iter().all(|c| c.label != "without its commit-time checks" && c.label != "without its unique clauses"));
    // its parent-version clause names kind 1 as the parent: it rests on it
    assert!(cs.iter().any(|c| c.label == "without its parent-version clauses"));
    // its own window only
    let w = find(&cs, "without its windows");
    assert_eq!(w.design.windows.as_ref().unwrap().iter().map(|w| w.perm).collect::<Vec<_>>(), vec![0]);
    let g = find(&cs, "premise 0 at its landing, not on its gap");
    assert_eq!(g.design.windows.as_ref().unwrap()[0].rests, vec![Rest::Gap]);
    assert_eq!(g.design.windows.as_ref().unwrap()[1].rests, vec![Rest::AtLanding]);
    for c in &cs {
        assert_eq!(audit_control(&base, c), Ok(()));
    }
    let mut sneak = locks.clone();
    sneak.design.deeds[0].writes.clear();
    assert!(audit_control(&base, &sneak).unwrap_err().contains("other deeds"));
}

#[test]
fn audit_control_catches_hidden_sagas_bounds_folds_tombs_predicates_answers_and_deed_fields() {
    use mithaq_ir::ir::{
        AggregateOp, Answers, ArenaPredicate, CmpOp, Ends, EndsAs, FoldOther, GroupFold,
        OnRejection, PredicateTrust, RecordBound, Saga, TombDecl, Unreached,
    };
    let base = rich();
    let cs = generate_controls("d", 0, &base);
    let c = find(&cs, "without its validation");

    let sample_saga = || Saga {
        outbox: 0,
        name: 1,
        kind: 0,
        mark: false,
        lease: 1000,
        unreached: Unreached::None,
        on_rejection: OnRejection::None,
        open: None,
        ends_when_step_lands: false,
        if_version: None,
    };

    let tweaks: Vec<(&str, Box<dyn Fn(&mut Design)>)> = vec![
        ("sagas", Box::new(move |d| d.sagas.push(sample_saga()))),
        ("record bounds", Box::new(|d| d.record_bounds.push(RecordBound { kind: 0, terms: vec![], rels: vec![] }))),
        ("group folds", Box::new(|d| d.group_folds.push(GroupFold { kind: 0, grouping: 0, fold: AggregateOp::Count, rel: CmpOp::Le, other: FoldOther::Const { n: 1 } }))),
        ("tombs", Box::new(|d| d.tombs.push(TombDecl { kind: 0, tomb: 1, exempt: vec![] }))),
        ("arena predicates", Box::new(|d| d.arena_predicates.push(ArenaPredicate { id: "p".into(), arena: 0, kinds: vec![0], label: "l".into(), trust: PredicateTrust::StoreAssumed { mechanism: "check".into() }, code: None }))),
        ("arenas", Box::new(|d| d.arenas[0].answers = Some(Answers { kind: 0, lifetime: 60 }))),
        ("deed sagas", Box::new(move |d| d.deeds[0].sagas.push(sample_saga()))),
        ("deed ends", Box::new(|d| d.deeds[0].ends = Some(Ends { saga: 1, as_: EndsAs::Completion }))),
        ("deed key", Box::new(|d| d.deeds[0].key = Some(0))),
    ];

    for (expected, tweak) in tweaks {
        let mut bad = c.clone();
        tweak(&mut bad.design);
        let err = audit_control(&base, &bad).unwrap_err();
        assert!(
            err.contains(expected),
            "expected audit_control error to mention {expected:?}, got: {err}"
        );
    }
}
