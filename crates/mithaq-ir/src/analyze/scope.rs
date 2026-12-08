//! Scope & reference validation (`validate_scopes`) and IR v1.2 form checks.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    ArenaId, BeforeMsg, Claim, ClaimOwner, Clause, Deed, Design, DiffTerm, FoldOther, GroupingSpec,
    IdSource, Kind, KindId, Machine, OptimisticCheck, OptimisticClause, PermId, Query, ReadKind,
    RetestTarget, StructuralClause, Val, Write,
};

// ---------------------------------------------------------------------------
// Scope & Reference Validator (`validate_scopes`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeError {
    SlotOutOfBounds {
        context: String,
        depth: u64,
        active_depth: u64,
    },
    OldOutsideLiveUpdate {
        context: String,
    },
    ReadOutOfBounds {
        context: String,
        read: crate::ir::ReadId,
        read_count: usize,
    },
    GroupingOutOfBounds {
        context: String,
        kind: KindId,
        grouping: u64,
        grouping_count: usize,
    },
    UnknownArena {
        context: String,
        arena: ArenaId,
    },
    UnknownKind {
        context: String,
        kind: KindId,
    },
    UnknownDeed {
        context: String,
        perm: PermId,
    },
    PremiseOutOfBounds {
        context: String,
        idx: u64,
        premise_count: usize,
    },
    CaseOutOfBounds {
        context: String,
        idx: u64,
        case_count: usize,
    },
    WritePathOutOfBounds {
        context: String,
        write_path: Vec<u64>,
    },
    MessageOutsideOutbox {
        context: String,
    },
    MessageKind {
        context: String,
        kind: KindId,
    },
    AsWrittenMisplaced {
        context: String,
        up_to: u64,
        writes: usize,
    },
}

pub(super) struct Validator<'a> {
    pub(super) arenas: BTreeSet<ArenaId>,
    pub(super) kinds: BTreeMap<KindId, &'a Kind>,
    pub(super) deeds: BTreeMap<PermId, &'a Deed>,
    pub(super) errors: Vec<ScopeError>,
}

#[derive(Clone, Copy)]
pub(super) struct ScopeCtx {
    pub(super) active_depth: u64,
    pub(super) allow_old: bool,
    pub(super) read_count: usize,
}

impl<'a> Validator<'a> {
    fn new(design: &'a Design) -> Self {
        let arenas = design.arenas.iter().map(|a| a.arena).collect();
        let kinds = design.kinds.iter().map(|k| (k.kind, k)).collect();
        let deeds = design.deeds.iter().map(|d| (d.permission, d)).collect();
        Self {
            arenas,
            kinds,
            deeds,
            errors: Vec::new(),
        }
    }

    pub(super) fn check_arena(&mut self, ctx_label: &str, arena: ArenaId) {
        if !self.arenas.contains(&arena) {
            self.errors.push(ScopeError::UnknownArena {
                context: ctx_label.to_string(),
                arena,
            });
        }
    }

    pub(super) fn check_kind(&mut self, ctx_label: &str, kind: KindId) {
        if !self.kinds.contains_key(&kind) {
            self.errors.push(ScopeError::UnknownKind {
                context: ctx_label.to_string(),
                kind,
            });
        }
    }

    fn check_deed(&mut self, ctx_label: &str, perm: PermId) -> Option<&'a Deed> {
        match self.deeds.get(&perm) {
            Some(d) => Some(*d),
            None => {
                self.errors.push(ScopeError::UnknownDeed {
                    context: ctx_label.to_string(),
                    perm,
                });
                None
            }
        }
    }

    pub(super) fn check_read_id(&mut self, ctx_label: &str, read: crate::ir::ReadId, scope: ScopeCtx) {
        if (read as usize) >= scope.read_count {
            self.errors.push(ScopeError::ReadOutOfBounds {
                context: ctx_label.to_string(),
                read,
                read_count: scope.read_count,
            });
        }
    }


    fn check_clause(&mut self, ctx_label: &str, clause: &Clause) {
        let top_scope = ScopeCtx {
            active_depth: 0,
            allow_old: false,
            read_count: 0,
        };
        match clause {
            Clause::Structural { mech } => match mech {
                StructuralClause::Pointer { kind, target, .. }
                | StructuralClause::ForeignKey { kind, target, .. } => {
                    self.check_kind(ctx_label, *kind);
                    self.check_kind(ctx_label, *target);
                }
                StructuralClause::Raises { kind, .. }
                | StructuralClause::Rises { kind, .. }
                | StructuralClause::Count { kind, .. }
                | StructuralClause::Steps { kind, .. } => {
                    self.check_kind(ctx_label, *kind);
                }
                StructuralClause::Unique { kind, filter, .. } => {
                    self.check_kind(ctx_label, *kind);
                    self.check_unique_filter(ctx_label, filter, top_scope);
                }
            },
            Clause::Optimistic {
                mech: OptimisticClause::Notes { .. },
            } => {}
            Clause::Optimistic {
                mech: OptimisticClause::PredicateCas { perm, target, .. },
            } => {
                if let Some(deed) = self.check_deed(ctx_label, *perm) {
                    let deed_scope = ScopeCtx {
                        active_depth: 0,
                        allow_old: false,
                        read_count: deed.reads.len(),
                    };
                    match target {
                        RetestTarget::Premise { idx } => {
                            if (*idx as usize) >= deed.premises.len() {
                                self.errors.push(ScopeError::PremiseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *idx,
                                    premise_count: deed.premises.len(),
                                });
                            }
                        }
                        RetestTarget::Kase { idx } => {
                            if (*idx as usize) >= deed.cases.len() {
                                self.errors.push(ScopeError::CaseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *idx,
                                    case_count: deed.cases.len(),
                                });
                            }
                        }
                        RetestTarget::Value { v } => {
                            self.check_val(ctx_label, v, deed_scope);
                        }
                        RetestTarget::Write { kase, write_path } => match kase {
                            None => self.check_write_path(ctx_label, &deed.writes, write_path),
                            Some(k_idx) => match deed.cases.get(*k_idx as usize) {
                                Some(c) => self.check_write_path(ctx_label, &c.writes, write_path),
                                None => self.errors.push(ScopeError::CaseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *k_idx,
                                    case_count: deed.cases.len(),
                                }),
                            },
                        },
                        RetestTarget::Outbox { kase, write_path } => match kase {
                            None => self.check_write_path(ctx_label, &deed.owed, write_path),
                            Some(k_idx) => match deed.cases.get(*k_idx as usize) {
                                Some(c) => self.check_write_path(
                                    ctx_label,
                                    c.owed.as_deref().unwrap_or(&deed.owed),
                                    write_path,
                                ),
                                None => self.errors.push(ScopeError::CaseOutOfBounds {
                                    context: ctx_label.to_string(),
                                    idx: *k_idx,
                                    case_count: deed.cases.len(),
                                }),
                            },
                        },
                    }
                }
            }
            Clause::Optimistic {
                mech:
                    OptimisticClause::ParentVersionCas {
                        child_kind,
                        parent_kind,
                        ..
                    },
            } => {
                self.check_kind(ctx_label, *child_kind);
                self.check_kind(ctx_label, *parent_kind);
            }
        }
    }

    fn check_machine(&mut self, ctx_label: &str, m: &Machine) {
        self.check_kind(ctx_label, m.kind);
    }

    fn check_grouping(&mut self, ctx_label: &str, kind: KindId, grouping: u64) {
        if let Some(kind_def) = self.kinds.get(&kind) {
            if (grouping as usize) >= kind_def.groupings.len() {
                self.errors.push(ScopeError::GroupingOutOfBounds {
                    context: ctx_label.to_string(),
                    kind,
                    grouping,
                    grouping_count: kind_def.groupings.len(),
                });
            }
        } else {
            self.check_kind(ctx_label, kind);
        }
    }

    fn check_claim(&mut self, cctx: &str, c: &Claim, scope: ScopeCtx) {
        self.check_arena(cctx, c.arena);
        self.check_grouping(cctx, c.kind, c.grouping);
        match &c.owner {
            ClaimOwner::Values { vals } => {
                for v in vals {
                    self.check_val(cctx, v, scope);
                }
            }
            ClaimOwner::GroupOf { kind, key, grouping, set } => {
                self.check_grouping(cctx, *kind, *grouping);
                self.check_val(cctx, key, scope);
                for (_, v) in set {
                    self.check_val(cctx, v, scope);
                }
            }
            ClaimOwner::PerRow { read, vals } => {
                self.check_read_id(cctx, *read, scope);
                let row_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                for v in vals {
                    self.check_val(cctx, v, row_scope);
                }
            }
            ClaimOwner::GroupOfTarget { kind, grouping, set, .. } => {
                self.check_grouping(cctx, *kind, *grouping);
                for (_, v) in set {
                    self.check_val(cctx, v, scope);
                }
            }
            ClaimOwner::PerItem { .. }
            | ClaimOwner::Selected { .. }
            | ClaimOwner::GroupOfWhere { .. } => {}
        }
    }

    fn validate_design(&mut self, design: &'a Design) {
        if !design.deadlines.is_empty() || !design.timed_ties.is_empty() {
            self.check_kind("design.time", design.time);
            self.check_arena("design.clock", design.clock);
        }

        for k in &design.kinds {
            let ctx = format!("kind[{}]", k.kind);
            self.check_arena(&ctx, k.arena);
            for (gidx, g) in k.groupings.iter().enumerate() {
                if let GroupingSpec::ByJoin { target, .. } = g {
                    self.check_kind(&format!("{ctx}.groupings[{gidx}]"), *target);
                }
            }
            if let Some(IdSource::Counter { kind, .. }) = k.ids {
                self.check_kind(&format!("{ctx}.ids"), kind);
            }
        }

        for a in &design.arenas {
            let ctx = format!("arena[{}]", a.arena);
            if let Some(owed) = a.owed {
                self.check_kind(&format!("{ctx}.owed"), owed);
            }
            if let Some(ans) = &a.answers {
                self.check_kind(&format!("{ctx}.answers"), ans.kind);
            }
            for (idx, c) in a.required.iter().enumerate() {
                self.check_clause(&format!("{ctx}.required[{idx}]"), c);
            }
            for (idx, c) in a.runs.iter().enumerate() {
                self.check_clause(&format!("{ctx}.runs[{idx}]"), c);
            }
        }

        for d in &design.deeds {
            let dctx = format!("deed[{}]", d.permission);
            self.check_arena(&format!("{dctx}.decidesIn"), d.decides_in);
            let scope = ScopeCtx {
                active_depth: 0,
                allow_old: false,
                read_count: d.reads.len(),
            };

            let claims = d
                .protections
                .pessimistic
                .iter()
                .enumerate()
                .map(|(i, c)| (format!("pessimistic[{i}]"), c))
                .chain(d.protections.optimistic.iter().enumerate().filter_map(
                    |(i, c)| match c {
                        OptimisticCheck::LeaseCheck(cl) => Some((format!("optimistic[{i}]"), cl)),
                        _ => None,
                    },
                ));
            for (place, c) in claims {
                let cctx = format!("{dctx}.protections.{place}");
                self.check_claim(&cctx, c, scope);
            }

            for (idx, c) in d.protections.optimistic.iter().enumerate() {
                match c {
                    OptimisticCheck::RowCas { read, .. } => {
                        self.check_read_id(
                            &format!("{dctx}.protections.optimistic[{idx}]"),
                            *read,
                            scope,
                        );
                    }
                    OptimisticCheck::ReadsSnapshot { scans } => {
                        for (sidx, scan) in scans.iter().enumerate() {
                            if let Some(when) = &scan.when {
                                self.check_pred(
                                    &format!("{dctx}.protections.optimistic[{idx}].scans[{sidx}].when"),
                                    when,
                                    scope,
                                );
                            }
                        }
                    }
                    OptimisticCheck::LeaseCheck(_) => {}
                }
            }

            for (idx, r) in d.reads.iter().enumerate() {
                let rctx = format!("{dctx}.reads[{idx}]");
                self.check_kind(&rctx, r.kind);
                match &r.spec {
                    ReadKind::ByKey { key } => self.check_val(&rctx, key, scope),
                    ReadKind::Select { q } => self.check_query(&rctx, q, scope),
                }
            }

            for (idx, p) in d.premises.iter().enumerate() {
                self.check_pred(&format!("{dctx}.premises[{idx}]"), &p.holds, scope);
            }

            for (idx, w) in d.writes.iter().enumerate() {
                self.check_write(&format!("{dctx}.writes[{idx}]"), w, scope);
            }

            for (idx, v) in d.payload.iter().enumerate() {
                self.check_val(&format!("{dctx}.payload[{idx}]"), v, scope);
            }

            for (idx, (_, v)) in d.notes.iter().enumerate() {
                self.check_val(&format!("{dctx}.notes[{idx}]"), v, scope);
            }

            for (idx, s) in d.staged.iter().enumerate() {
                let sctx = format!("{dctx}.staged[{idx}]");
                if let Some(v) = &s.source {
                    self.check_val(&sctx, v, scope);
                    continue;
                }
                self.check_read_id(&sctx, s.read, scope);
                if let Some(op) = &s.pick {
                    self.check_pick_op(&sctx, op, scope);
                }
            }

            for (idx, c) in d.cases.iter().enumerate() {
                let kctx = format!("{dctx}.cases[{idx}]");
                self.check_pred(&format!("{kctx}.when"), &c.when, scope);
                for (widx, w) in c.writes.iter().enumerate() {
                    self.check_write(&format!("{kctx}.writes[{widx}]"), w, scope);
                }
                for (pidx, v) in c.payload.iter().enumerate() {
                    self.check_val(&format!("{kctx}.payload[{pidx}]"), v, scope);
                }
                if let Some(before) = &c.before {
                    for (bidx, msg) in before.iter().enumerate() {
                        self.check_before(&format!("{kctx}.before[{bidx}]"), msg, scope);
                    }
                }
                if let Some(owed) = &c.owed {
                    for (oidx, w) in owed.iter().enumerate() {
                        self.check_write(&format!("{kctx}.owed[{oidx}]"), w, scope);
                    }
                }
                let case_owed = c.owed.as_deref().unwrap_or(&d.owed);
                for (sidx, s) in c.sagas.iter().enumerate() {
                    let sctx = format!("{kctx}.sagas[{sidx}]");
                    self.check_kind(&sctx, s.kind);
                    if (s.outbox as usize) >= case_owed.len() {
                        self.errors.push(ScopeError::WritePathOutOfBounds {
                            context: format!("{sctx}.outbox"),
                            write_path: vec![s.outbox],
                        });
                    }
                    if let Some(iv) = &s.if_version {
                        self.check_read_id(&format!("{sctx}.ifVersion"), iv.read, scope);
                    }
                }
            }

            for (idx, msg) in d.before.iter().enumerate() {
                self.check_before(&format!("{dctx}.before[{idx}]"), msg, scope);
            }

            for (idx, w) in d.owed.iter().enumerate() {
                self.check_write(&format!("{dctx}.owed[{idx}]"), w, scope);
            }

            for (idx, s) in d.sagas.iter().enumerate() {
                let sctx = format!("{dctx}.sagas[{idx}]");
                self.check_kind(&sctx, s.kind);
                if (s.outbox as usize) >= d.owed.len() {
                    self.errors.push(ScopeError::WritePathOutOfBounds {
                        context: format!("{sctx}.outbox"),
                        write_path: vec![s.outbox],
                    });
                }
                if let Some(iv) = &s.if_version {
                    self.check_read_id(&format!("{sctx}.ifVersion"), iv.read, scope);
                }
            }

            for (idx, m) in d.marks.iter().enumerate() {
                let mctx = format!("{dctx}.marks[{idx}]");
                if (m.premise as usize) >= d.premises.len() {
                    self.errors.push(ScopeError::PremiseOutOfBounds {
                        context: mctx.clone(),
                        idx: m.premise,
                        premise_count: d.premises.len(),
                    });
                }
                for &r in &m.scope {
                    self.check_read_id(&mctx, r, scope);
                }
            }
        }

        let no_reads = ScopeCtx {
            active_depth: 0,
            allow_old: false,
            read_count: 0,
        };
        for (idx, b) in design.others.iter().enumerate() {
            let bctx = format!("others[{idx}]");
            self.check_arena(&bctx, b.arena);
            for (pidx, c) in b.protections.pessimistic.iter().enumerate() {
                self.check_claim(&format!("{bctx}.protections.pessimistic[{pidx}]"), c, no_reads);
            }
            for (widx, w) in b.writes.iter().enumerate() {
                self.check_write(&format!("{bctx}.writes[{widx}]"), w, no_reads);
            }
            for (sidx, w) in b.sends.iter().enumerate() {
                self.check_write(&format!("{bctx}.sends[{sidx}]"), w, no_reads);
            }
        }

        for (idx, w) in design.pessimistic.wait_ranks.iter().enumerate() {
            let wctx = format!("pessimistic.waitRanks[{idx}]");
            self.check_arena(&wctx, w.arena);
            self.check_kind(&wctx, w.kind);
        }

        for (idx, g) in design.pessimistic.guards.iter().enumerate() {
            let gctx = format!("pessimistic.guards[{idx}]");
            self.check_kind(&gctx, g.kind);
            self.check_arena(&gctx, g.arena);
            self.check_kind(&gctx, g.claim_kind);
        }

        for (idx, r) in design.pessimistic.regions.iter().enumerate() {
            let rctx = format!("pessimistic.regions[{idx}]");
            self.check_grouping(&rctx, r.lock_kind, r.lock_granularity);
            self.check_kind(&rctx, r.target_kind);
        }

        for (idx, s) in design.sagas.iter().enumerate() {
            self.check_kind(&format!("sagas[{idx}]"), s.kind);
        }

        for (idx, t) in design.tombs.iter().enumerate() {
            let tctx = format!("tombs[{idx}]");
            self.check_kind(&tctx, t.kind);
            self.check_kind(&tctx, t.tomb);
        }

        for (idx, rb) in design.record_bounds.iter().enumerate() {
            let rbctx = format!("recordBounds[{idx}]");
            self.check_kind(&rbctx, rb.kind);
            for term in &rb.terms {
                if let DiffTerm::Val { v } = term {
                    self.check_val(&rbctx, v, no_reads);
                }
            }
        }

        for (idx, gf) in design.group_folds.iter().enumerate() {
            let gfctx = format!("groupFolds[{idx}]");
            if gf.grouping < 0 {
                if let Some(kind_def) = self.kinds.get(&gf.kind) {
                    self.errors.push(ScopeError::GroupingOutOfBounds {
                        context: gfctx.clone(),
                        kind: gf.kind,
                        grouping: gf.grouping as u64,
                        grouping_count: kind_def.groupings.len(),
                    });
                } else {
                    self.check_kind(&gfctx, gf.kind);
                }
            } else {
                self.check_grouping(&gfctx, gf.kind, gf.grouping as u64);
            }
            self.check_agg_op(&gfctx, &gf.fold, no_reads);
            if let FoldOther::Field { kind, .. } = gf.other {
                self.check_kind(&gfctx, kind);
            }
        }

        for (idx, ap) in design.arena_predicates.iter().enumerate() {
            let apctx = format!("arenaPredicates[{idx}]");
            self.check_arena(&apctx, ap.arena);
            for &k in &ap.kinds {
                self.check_kind(&apctx, k);
            }
        }

        for (idx, wd) in design.written.iter().enumerate() {
            let wctx = format!("written[{idx}]");
            self.check_kind(&wctx, wd.kind);
            if let Some(d) = self.check_deed(&wctx, wd.perm) {
                let sc = ScopeCtx {
                    active_depth: 0,
                    allow_old: false,
                    read_count: d.reads.len(),
                };
                self.check_val(&wctx, &wd.value, sc);
            }
        }

        for (idx, pd) in design.payload.iter().enumerate() {
            let pctx = format!("payload[{idx}]");
            if let Some(d) = self.check_deed(&pctx, pd.perm) {
                let sc = ScopeCtx {
                    active_depth: 0,
                    allow_old: false,
                    read_count: d.reads.len(),
                };
                self.check_val(&pctx, &pd.value, sc);
            }
        }

        for (idx, rd) in design.references.iter().enumerate() {
            let rctx = format!("references[{idx}]");
            self.check_kind(&rctx, rd.kind);
            self.check_kind(&rctx, rd.target);
            if let Some(d) = self.check_deed(&rctx, rd.perm) {
                let sc = ScopeCtx {
                    active_depth: 0,
                    allow_old: false,
                    read_count: d.reads.len(),
                };
                self.check_val(&rctx, &rd.value, sc);
            }
        }

        for (idx, m) in design.machines.iter().enumerate() {
            self.check_machine(&format!("machines[{idx}]"), m);
        }

        for (idx, t) in design.ties.iter().enumerate() {
            self.check_machine(&format!("ties[{idx}].one"), &t.one);
            self.check_machine(&format!("ties[{idx}].other"), &t.other);
        }

        for (idx, dl) in design.deadlines.iter().enumerate() {
            self.check_machine(&format!("deadlines[{idx}]"), &dl.machine);
        }

        for (idx, tt) in design.timed_ties.iter().enumerate() {
            self.check_machine(&format!("timedTies[{idx}].one"), &tt.one.machine);
            self.check_machine(&format!("timedTies[{idx}].other"), &tt.other.machine);
        }

        if let Some(windows) = &design.windows {
            for (idx, w) in windows.iter().enumerate() {
                self.check_deed(&format!("windows[{idx}]"), w.perm);
            }
        }
    }
}

/// Validates lexical slot depths, `Atom::Old` placement, `ReadId` bounds,
/// `Claim.grouping` bounds, and `Arena`/`Kind`/`Deed` ID references across `design`.
pub fn validate_scopes(design: &Design) -> Vec<ScopeError> {
    validate_scopes_in(design, None)
}

/// [`validate_scopes`] of a design that differs from one with no scope error in its deed `j` and
/// in no other deed, nor in which kinds are messages (a control): the checks of one deed's write
/// forms, which read that deed and the message kinds alone, are run for deed `j` only. They are
/// most of the cost: a control of a 73-deed design validates in 0.3 ms instead of 21 ms.
pub(crate) fn validate_scopes_of_changed_deed(design: &Design, j: usize) -> Vec<ScopeError> {
    validate_scopes_in(design, Some(j))
}

fn validate_scopes_in(design: &Design, only: Option<usize>) -> Vec<ScopeError> {
    let mut validator = Validator::new(design);
    validator.validate_design(design);
    let mut errors = validator.errors;
    validate_v12_forms(design, only, &mut errors);
    errors
}

/// `asWritten` only inside a branch, with `up_to <= |writes|`, feeding only writes at index `>=
/// up_to`, the outbox or the answer.
fn validate_v12_forms(design: &Design, only: Option<usize>, errors: &mut Vec<ScopeError>) {
    use crate::visit::{walk_query, walk_write, Visit};

    struct FormCollector {
        as_written: Vec<u64>,
        messages: Vec<KindId>,
        mut_kinds: Vec<KindId>,
    }
    impl FormCollector {
        fn new() -> Self {
            Self { as_written: Vec::new(), messages: Vec::new(), mut_kinds: Vec::new() }
        }
    }
    impl Visit for FormCollector {
        fn visit_query(&mut self, query: &Query) {
            if let Query::AsWritten { up_to, .. } = query {
                self.as_written.push(*up_to);
            }
            walk_query(self, query);
        }
        fn visit_write(&mut self, write: &Write) {
            match write {
                Write::Message { kind, .. } => self.messages.push(*kind),
                Write::Insert { kind, .. }
                | Write::Set { kind, .. }
                | Write::Delete { kind, .. }
                | Write::Unset { kind, .. }
                | Write::Fill { kind, .. } => self.mut_kinds.push(*kind),
                Write::WhereOp { query, .. } => {
                    self.mut_kinds.push(crate::analyze::query_root_kind(query));
                }
                Write::SetOneOf { kind, pick_into, .. } => {
                    self.mut_kinds.push(*kind);
                    if let Some(p) = pick_into {
                        self.mut_kinds.push(p.kind);
                    }
                }
                Write::When { .. } | Write::Each { .. } => {}
            }
            walk_write(self, write);
        }
    }

    let message_kinds: BTreeSet<KindId> = design.kinds.iter().filter(|k| k.message).map(|k| k.kind).collect();
    for (di, d) in design.deeds.iter().enumerate().filter(|(di, _)| only.is_none_or(|j| j == *di)) {
        let dctx = format!("deeds[{di}]");
        let mut branches: Vec<(String, &Vec<Write>, &Vec<Val>, Vec<&Write>, Vec<&BeforeMsg>)> =
            vec![(dctx.clone(), &d.writes, &d.payload, d.owed.iter().collect(), d.before.iter().collect())];
        for (ci, c) in d.cases.iter().enumerate() {
            let owed = c.owed.iter().flatten().collect();
            let before = c.before.iter().flatten().collect();
            branches.push((format!("{dctx}.cases[{ci}]"), &c.writes, &c.payload, owed, before));
            let mut fc = FormCollector::new();
            fc.visit_pred(&c.when);
            for up_to in fc.as_written {
                errors.push(ScopeError::AsWrittenMisplaced { context: format!("{dctx}.cases[{ci}].when"), up_to, writes: 0 });
            }
        }
        let mut rp = FormCollector::new();
        for r in &d.reads {
            rp.visit_read(r);
        }
        for p in &d.premises {
            rp.visit_premise(p);
        }
        for (_, v) in &d.notes {
            rp.visit_val(v);
        }
        for s in &d.staged {
            rp.visit_staged(s);
        }
        rp.visit_deed_protections(&d.protections);
        for up_to in rp.as_written {
            errors.push(ScopeError::AsWrittenMisplaced { context: format!("{dctx}.reads/preconditions"), up_to, writes: 0 });
        }
        for (bctx, writes, payload, owed, before) in branches {
            for (wi, w) in writes.iter().enumerate() {
                let mut fc = FormCollector::new();
                fc.visit_write(w);
                if !fc.messages.is_empty() {
                    errors.push(ScopeError::MessageOutsideOutbox { context: format!("{bctx}.writes[{wi}]") });
                }
                for up_to in fc.as_written {
                    if up_to > wi as u64 {
                        errors.push(ScopeError::AsWrittenMisplaced { context: format!("{bctx}.writes[{wi}]"), up_to, writes: writes.len() });
                    }
                }
                for kind in fc.mut_kinds {
                    if message_kinds.contains(&kind) {
                        errors.push(ScopeError::MessageKind { context: format!("{bctx}.writes[{wi}]"), kind });
                    }
                }
            }
            for (bi, b) in before.iter().enumerate() {
                let mut fc = FormCollector::new();
                fc.visit_before_msg(b);
                if !fc.messages.is_empty() {
                    errors.push(ScopeError::MessageOutsideOutbox { context: format!("{bctx}.compensatable[{bi}]") });
                }
                for up_to in fc.as_written {
                    errors.push(ScopeError::AsWrittenMisplaced { context: format!("{bctx}.compensatable[{bi}]"), up_to, writes: 0 });
                }
                for kind in fc.mut_kinds {
                    if message_kinds.contains(&kind) {
                        errors.push(ScopeError::MessageKind { context: format!("{bctx}.compensatable[{bi}]"), kind });
                    }
                }
            }
            let mut po = FormCollector::new();
            for val in payload {
                po.visit_val(val);
            }
            for w in &owed {
                po.visit_write(w);
            }
            for up_to in po.as_written {
                if up_to > writes.len() as u64 {
                    errors.push(ScopeError::AsWrittenMisplaced { context: format!("{bctx}.payload/outbox"), up_to, writes: writes.len() });
                }
            }
            for kind in po.messages {
                if !message_kinds.contains(&kind) {
                    errors.push(ScopeError::MessageKind { context: format!("{bctx}.outbox"), kind });
                }
            }
        }
    }
}

