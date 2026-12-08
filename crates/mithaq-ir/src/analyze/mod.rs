//! Static analysis, predicate canonicalization, and scope validation over Mithaq IR.

mod canon;
mod reads;
mod scope;
mod scope_expr;
mod written;

pub use canon::canonicalize_pred;
pub use reads::{reads_of_deed, reads_of_pred, reads_of_query, reads_of_val, reads_of_write};
pub use scope::{validate_scopes, ScopeError};
pub(crate) use scope::validate_scopes_of_changed_deed;
pub use written::{
    fields_written_in_deed, fields_written_in_write, kinds_read_in_pred, kinds_read_in_query,
    kinds_read_in_val, kinds_read_in_write, query_root_kind, write_node_count, WrittenFields,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use crate::ir::{
        AggregateOp, Arena, Claim, ClaimOwner, CmpOp, Deed, Design, GroupingSpec, Kind, ListSpec,
        OnRejection, OptimisticCheck, Pred, Query, Read, ReadKind, ReadSource, Saga, SagaVersion,
        ScanAs, ScanEntry, Unreached, Val,
    };

    #[test]
    fn list_fold_extra_is_walked_for_reads_kinds_and_scopes() {
        let list = ListSpec { count: 0, base: 100, width: 1 };
        let fold = Val::ListFold {
            list,
            joins: vec![],
            body: Box::new(Val::constant(1)),
            summary: None,
            extra: vec![
                Val::fact(0, 1),
                Val::Aggregate {
                    source: ReadSource::Query {
                        q: Box::new(Query::scan(7, None)),
                    },
                    op: AggregateOp::Count,
                    field: None,
                },
                // Out-of-bounds slot (depth 1 when only depth 0 is bound by ListFold)
                Val::slot(1, 0),
            ],
        };

        assert_eq!(reads_of_val(&fold), BTreeSet::from([0]));
        assert_eq!(kinds_read_in_val(&fold), BTreeSet::from([7]));

        let mut design = Design::empty(99, 99);
        design.arenas.push(Arena::new(0, true));
        design.kinds.push(Kind::new(0, 0, vec![0, 1]));
        let mut deed = Deed::new(1, 0);
        deed.reads.push(Read {
            kind: 0,
            spec: ReadKind::ByKey { key: Val::input(0) },
            proposal: false,
        });
        deed.payload.push(fold);
        design.deeds.push(deed);

        let errs = validate_scopes(&design);
        assert!(
            errs.iter().any(|e| matches!(e, ScopeError::UnknownKind { kind: 7, .. })),
            "expected UnknownKind(7) from ListFold::extra, got: {errs:?}"
        );
        assert!(
            errs.iter().any(|e| matches!(e, ScopeError::SlotOutOfBounds { depth: 1, active_depth: 1, .. })),
            "expected SlotOutOfBounds from ListFold::extra, got: {errs:?}"
        );
    }

    #[test]
    fn reads_and_scopes_cover_group_of_per_row_saga_version_and_snapshot_scans() {
        let mut design = Design::empty(99, 99);
        design.arenas.push(Arena::new(0, true));
        let mut k0 = Kind::new(0, 0, vec![0, 1]);
        k0.groupings.push(GroupingSpec::ByFields { fields: vec![1], by_fn: None });
        design.kinds.push(k0);

        let mut deed = Deed::new(1, 0);
        for _ in 0..5 {
            deed.reads.push(Read {
                kind: 0,
                spec: ReadKind::ByKey { key: Val::input(0) },
                proposal: false,
            });
        }
        deed.protections.pessimistic.push(Claim {
            arena: 0,
            kind: 0,
            grouping: 1,
            owner: ClaimOwner::GroupOf {
                kind: 0,
                key: Val::fact(0, 0),
                grouping: 1,
                set: vec![(1, Val::fact(1, 1))],
            },
            shared: true,
            fields: None,
            intent: true,
        });
        deed.protections.pessimistic.push(Claim {
            arena: 0,
            kind: 0,
            grouping: 0,
            owner: ClaimOwner::PerRow {
                read: 2,
                vals: vec![Val::slot(0, 0)],
            },
            shared: true,
            fields: None,
            intent: false,
        });
        deed.protections.optimistic.push(OptimisticCheck::ReadsSnapshot {
            scans: vec![ScanEntry {
                at: "/preconditions/0".into(),
                as_: ScanAs::Found,
                when: Some(Pred::Cmp {
                    l: Box::new(Val::fact(3, 0)),
                    op: CmpOp::Eq,
                    r: Box::new(Val::constant(1)),
                }),
            }],
        });
        deed.owed.push(crate::Write::Delete { kind: 0, key: Val::input(0), if_present: false });
        deed.sagas.push(Saga {
            outbox: 0,
            name: 1,
            kind: 0,
            mark: false,
            lease: 1000,
            unreached: Unreached::None,
            on_rejection: OnRejection::None,
            open: None,
            ends_when_step_lands: false,
            if_version: Some(SagaVersion { read: 4, field: 1, key_field: 0 }),
        });

        assert_eq!(reads_of_deed(&deed), BTreeSet::from([0, 1, 2, 3, 4]));

        // Valid references pass scope validation.
        let mut valid_design = design.clone();
        valid_design.deeds.push(deed.clone());
        assert_eq!(validate_scopes(&valid_design), vec![]);

        // Out-of-bounds references in each of the 4 places are caught.
        let mut bad = deed;
        bad.protections.pessimistic[0].owner = ClaimOwner::GroupOf {
            kind: 0,
            key: Val::fact(99, 0),
            grouping: 9,
            set: vec![],
        };
        bad.protections.pessimistic[1].owner = ClaimOwner::PerRow {
            read: 88,
            vals: vec![Val::slot(2, 0)],
        };
        bad.protections.optimistic[0] = OptimisticCheck::ReadsSnapshot {
            scans: vec![ScanEntry {
                at: "/preconditions/0".into(),
                as_: ScanAs::Found,
                when: Some(Pred::Cmp {
                    l: Box::new(Val::fact(77, 0)),
                    op: CmpOp::Eq,
                    r: Box::new(Val::constant(1)),
                }),
            }],
        };
        bad.sagas[0].if_version = Some(SagaVersion { read: 66, field: 1, key_field: 0 });
        design.deeds.push(bad);

        let errs = validate_scopes(&design);
        assert!(errs.iter().any(|e| matches!(e, ScopeError::GroupingOutOfBounds { grouping: 9, .. })), "{errs:?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::ReadOutOfBounds { read: 99, .. })), "{errs:?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::ReadOutOfBounds { read: 88, .. })), "{errs:?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::SlotOutOfBounds { depth: 2, .. })), "{errs:?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::ReadOutOfBounds { read: 77, .. })), "{errs:?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::ReadOutOfBounds { read: 66, .. })), "{errs:?}");
    }

    /// Regression test for R2-P1-10: validate_scopes covers `others.protections`/`sends`,
    /// `Arena.answers.kind`, `Kind.groupings` (`ByJoin`), `Kind.ids` (`Counter`),
    /// `Design.pessimistic.regions`, `Design.sagas`/`tombs`/`record_bounds`/`group_folds`/
    /// `arena_predicates`, `Deed.sagas.{kind,outbox}`, `FormCollector` write variants, and
    /// misplaced `AsWritten` in `notes`/`staged`/`protections`/`before`/`cases.when`.
    #[test]
    fn validate_scopes_covers_extended_design_sections_and_v12_forms() {
        use crate::{
            Answers, ArenaPredicate, Body, BodyProtections, DeedCase, FoldOther, GroupFold,
            IdSource, PredicateTrust, RecordBound, RegionDecl, TombDecl, Write,
        };
        let mut design = Design::empty(99, 99);
        let mut arena = Arena::new(0, true);
        arena.answers = Some(Answers { kind: 404, lifetime: 60 });
        design.arenas.push(arena);

        let mut k0 = Kind::new(0, 0, vec![0, 1]);
        k0.groupings.push(GroupingSpec::ByJoin { field: 1, target: 405, target_field: 0 });
        k0.ids = Some(IdSource::Counter { kind: 406, field: 0 });
        design.kinds.push(k0);

        let mut msg_kind = Kind::new(1, 0, vec![0]);
        msg_kind.message = true;
        design.kinds.push(msg_kind);

        let mut deed = Deed::new(1, 0);
        deed.owed.push(crate::Write::Delete { kind: 0, key: Val::input(0), if_present: false });
        deed.sagas.push(Saga {
            outbox: 3, // out of bounds (d.owed is empty)
            name: 1,
            kind: 407,
            mark: false,
            lease: 1000,
            unreached: Unreached::None,
            on_rejection: OnRejection::None,
            open: None,
            ends_when_step_lands: false,
            if_version: None,
        });
        deed.writes.push(Write::Unset { kind: 1, key: Val::constant(0), field: 0 });
        deed.notes.push((
            0,
            Val::Aggregate {
                source: ReadSource::Query {
                    q: Box::new(Query::AsWritten { inner: Box::new(Query::scan(0, None)), up_to: 5 }),
                },
                op: AggregateOp::Count,
                field: None,
            },
        ));
        deed.cases.push(DeedCase {
            when: Pred::Found {
                source: ReadSource::Query {
                    q: Box::new(Query::AsWritten { inner: Box::new(Query::scan(0, None)), up_to: 7 }),
                },
            },
            writes: vec![],
            payload: vec![],
            before: None,
            owed: None,
            sagas: vec![],
            ends: None,
        });
        design.deeds.push(deed);

        design.others.push(Body {
            arena: 0,
            writes: vec![],
            protections: BodyProtections {
                pessimistic: vec![Claim {
                    arena: 408,
                    kind: 0,
                    grouping: 0,
                    owner: ClaimOwner::Values { vals: vec![] },
                    shared: false,
                    fields: None,
                    intent: false,
                }],
            },
            opens: None,
            ends: None,
            holds: vec![],
            sends: vec![Write::Delete { kind: 409, key: Val::constant(0), if_present: false }],
        });
        design.pessimistic.regions.push(RegionDecl {
            lock_kind: 0,
            lock_granularity: 99,
            target_kind: 410,
            target_key_field: None,
            fields: None,
        });
        design.tombs.push(TombDecl { kind: 411, tomb: 412, exempt: vec![] });
        design.record_bounds.push(RecordBound { kind: 413, terms: vec![], rels: vec![] });
        design.group_folds.push(GroupFold {
            kind: 0,
            grouping: 99,
            fold: AggregateOp::Count,
            rel: CmpOp::Le,
            other: FoldOther::Field { kind: 414, field: 0 },
        });
        design.arena_predicates.push(ArenaPredicate {
            id: "p1".into(),
            arena: 415,
            kinds: vec![416],
            label: "pred".into(),
            trust: PredicateTrust::StoreAssumed { mechanism: "check".into() },
            code: None,
        });

        let errs = validate_scopes(&design);
        for missing_kind in [404, 405, 406, 407, 409, 410, 411, 412, 413, 414, 416] {
            assert!(
                errs.iter().any(|e| matches!(e, ScopeError::UnknownKind { kind, .. } if *kind == missing_kind)),
                "expected UnknownKind({missing_kind}), got: {errs:#?}"
            );
        }
        for missing_arena in [408, 415] {
            assert!(
                errs.iter().any(|e| matches!(e, ScopeError::UnknownArena { arena, .. } if *arena == missing_arena)),
                "expected UnknownArena({missing_arena}), got: {errs:#?}"
            );
        }
        assert!(errs.iter().any(|e| matches!(e, ScopeError::WritePathOutOfBounds { write_path, .. } if write_path == &[3])), "{errs:#?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::MessageKind { kind: 1, .. })), "{errs:#?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::AsWrittenMisplaced { up_to: 5, .. })), "{errs:#?}");
        assert!(errs.iter().any(|e| matches!(e, ScopeError::AsWrittenMisplaced { up_to: 7, .. })), "{errs:#?}");
    }
}
