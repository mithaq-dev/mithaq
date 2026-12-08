//! Exhaustive typed traversal traits ([`Visit`] and [`VisitMut`]) over Mithaq IR nodes, plus
//! canonical call-only predicates ([`call_only_val`], [`call_only_pred`]).
//!
//! Every `walk_*` function destructures its node exhaustively without `..` field wildcards so
//! adding a new field or variant to `mithaq_ir::ir` forces an explicit traversal update at
//! compile time.

use crate::ir::{
    AggregateOp, Arena, ArenaPredicate, Atom, BeforeMsg, Body, BodyProtections, Claim, ClaimOwner,
    Clause, Deed, DeedCase, DeedProtections, Design, DiffTerm, Ends, FoldOther, GroupFold,
    GroupingSpec, Guard, IdSource, InsertConflict, Items, Join, Kind, KindId, MarkRule,
    OptimisticCheck, OptimisticClause, OrderStatisticOp, PayloadDecl, PickInto, PickOp, Pred,
    Premise, Query, Read, ReadId, ReadKind, ReadSource, RecordBound, ReferenceDecl, RegionDecl,
    RetestTarget, Saga, SagaVersion, ScanEntry, Staged, StructuralClause, TombDecl, UniqueFilter,
    UpdateMode, Val, WaitRank, WhereAction, Write, WrittenDecl,
};

// ---------------------------------------------------------------------------
// Canonical call-only helpers
// ---------------------------------------------------------------------------

/// Whether `v` is computed strictly from call inputs and constants (no declared read, bound
/// slot, or stored value; matches the checker's `callOnlyVal`).
pub fn call_only_val(v: &Val) -> bool {
    match v {
        Val::Const { .. } => true,
        Val::Atom { a: Atom::Input { .. } } | Val::Holds { a: Atom::Input { .. } } => true,
        Val::Bin { l, r, .. } => call_only_val(l) && call_only_val(r),
        Val::Ite { cond, t, f } => {
            call_only_pred(cond) && call_only_val(t) && call_only_val(f)
        }
        Val::Apply { args, .. } => args.iter().all(call_only_val),
        Val::InList { v, .. } => call_only_val(v),
        Val::Atom { .. }
        | Val::Holds { .. }
        | Val::OpaqueRead { .. }
        | Val::OpaqueFold { .. }
        | Val::OrderStatistic { .. }
        | Val::Aggregate { .. }
        | Val::Among { .. }
        | Val::ListFold { .. }
        | Val::Carries { .. } => false,
    }
}

/// Whether `p` is computed strictly from call inputs and constants (matches the checker's
/// `callOnlyPred`).
pub fn call_only_pred(p: &Pred) -> bool {
    match p {
        Pred::Cmp { l, op: _, r } => call_only_val(l) && call_only_val(r),
        Pred::Holds { a: Atom::Input { .. } } => true,
        Pred::InList { v, .. } => call_only_val(v),
        Pred::Not { p } => call_only_pred(p),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().all(call_only_pred),
        Pred::Holds { .. }
        | Pred::InTuple { .. }
        | Pred::Found { .. }
        | Pred::CountAtLeast { .. }
        | Pred::Follow { .. }
        | Pred::Diffs { .. }
        | Pred::Unmarked { .. }
        | Pred::Every { .. } => false,
    }
}

// ---------------------------------------------------------------------------
// Immutable Visitor
// ---------------------------------------------------------------------------

/// Read-only exhaustive visitor over Mithaq IR trees.
///
/// Override any `visit_*` method to intercept that node kind; call the corresponding `walk_*`
/// free function inside your override to recurse into its children.
pub trait Visit: Sized {
    fn visit_design(&mut self, design: &Design) {
        walk_design(self, design);
    }
    fn visit_kind(&mut self, kind: &Kind) {
        walk_kind(self, kind);
    }
    fn visit_arena(&mut self, arena: &Arena) {
        walk_arena(self, arena);
    }
    fn visit_clause(&mut self, clause: &Clause) {
        walk_clause(self, clause);
    }
    fn visit_retest_target(&mut self, target: &RetestTarget) {
        walk_retest_target(self, target);
    }
    fn visit_unique_filter(&mut self, filter: &UniqueFilter) {
        walk_unique_filter(self, filter);
    }
    fn visit_body(&mut self, body: &Body) {
        walk_body(self, body);
    }
    fn visit_deed(&mut self, deed: &Deed) {
        walk_deed(self, deed);
    }
    fn visit_deed_case(&mut self, kase: &DeedCase) {
        walk_deed_case(self, kase);
    }
    fn visit_before_msg(&mut self, msg: &BeforeMsg) {
        walk_before_msg(self, msg);
    }
    fn visit_deed_protections(&mut self, prot: &DeedProtections) {
        walk_deed_protections(self, prot);
    }
    fn visit_optimistic_check(&mut self, check: &OptimisticCheck) {
        walk_optimistic_check(self, check);
    }
    fn visit_scan_entry(&mut self, entry: &ScanEntry) {
        walk_scan_entry(self, entry);
    }
    fn visit_claim(&mut self, claim: &Claim) {
        walk_claim(self, claim);
    }
    fn visit_claim_owner(&mut self, owner: &ClaimOwner) {
        walk_claim_owner(self, owner);
    }
    fn visit_read(&mut self, read: &Read) {
        walk_read(self, read);
    }
    fn visit_read_kind(&mut self, spec: &ReadKind) {
        walk_read_kind(self, spec);
    }
    fn visit_premise(&mut self, premise: &Premise) {
        walk_premise(self, premise);
    }
    fn visit_staged(&mut self, staged: &Staged) {
        walk_staged(self, staged);
    }
    fn visit_mark_rule(&mut self, rule: &MarkRule) {
        walk_mark_rule(self, rule);
    }
    fn visit_saga(&mut self, saga: &Saga) {
        walk_saga(self, saga);
    }
    fn visit_write(&mut self, write: &Write) {
        walk_write(self, write);
    }
    fn visit_items(&mut self, items: &Items) {
        walk_items(self, items);
    }
    fn visit_join(&mut self, join: &Join) {
        walk_join(self, join);
    }
    fn visit_read_source(&mut self, source: &ReadSource) {
        walk_read_source(self, source);
    }
    fn visit_query(&mut self, query: &Query) {
        walk_query(self, query);
    }
    fn visit_pred(&mut self, pred: &Pred) {
        walk_pred(self, pred);
    }
    fn visit_val(&mut self, val: &Val) {
        walk_val(self, val);
    }
    fn visit_atom(&mut self, atom: &Atom) {
        walk_atom(self, atom);
    }
    fn visit_aggregate_op(&mut self, op: &AggregateOp) {
        walk_aggregate_op(self, op);
    }
    fn visit_order_statistic_op(&mut self, op: &OrderStatisticOp) {
        walk_order_statistic_op(self, op);
    }
    fn visit_diff_term(&mut self, term: &DiffTerm) {
        walk_diff_term(self, term);
    }
    fn visit_read_id(&mut self, _read: ReadId) {}
    fn visit_kind_id(&mut self, _kind: KindId) {}
}

pub fn walk_design<V: Visit>(v: &mut V, design: &Design) {
    let Design {
        time,
        clock: _,
        kinds,
        arenas,
        deeds,
        others,
        pessimistic,
        written,
        payload,
        references,
        machines,
        ties,
        deadlines,
        timed_ties,
        endings: _,
        windows: _,
        compared: _,
        sagas,
        tombs,
        record_bounds,
        group_folds,
        arena_predicates,
    } = design;
    v.visit_kind_id(*time);
    for k in kinds {
        v.visit_kind(k);
    }
    for a in arenas {
        v.visit_arena(a);
    }
    for d in deeds {
        v.visit_deed(d);
    }
    for b in others {
        v.visit_body(b);
    }
    for Guard { kind, field: _, arena: _, claim_kind } in &pessimistic.guards {
        v.visit_kind_id(*kind);
        v.visit_kind_id(*claim_kind);
    }
    for WaitRank { arena: _, kind, rank: _ } in &pessimistic.wait_ranks {
        v.visit_kind_id(*kind);
    }
    for RegionDecl { lock_kind, lock_granularity: _, target_kind, target_key_field: _, fields: _ } in
        &pessimistic.regions
    {
        v.visit_kind_id(*lock_kind);
        v.visit_kind_id(*target_kind);
    }
    for WrittenDecl { perm: _, kind, field: _, value } in written {
        v.visit_kind_id(*kind);
        v.visit_val(value);
    }
    for PayloadDecl { perm: _, field: _, value } in payload {
        v.visit_val(value);
    }
    for ReferenceDecl { perm: _, kind, field: _, value, target, keep: _ } in references {
        v.visit_kind_id(*kind);
        v.visit_val(value);
        v.visit_kind_id(*target);
    }
    for m in machines {
        v.visit_kind_id(m.kind);
    }
    for t in ties {
        v.visit_kind_id(t.one.kind);
        v.visit_kind_id(t.other.kind);
    }
    for dl in deadlines {
        v.visit_kind_id(dl.machine.kind);
    }
    for tt in timed_ties {
        v.visit_kind_id(tt.one.machine.kind);
        v.visit_kind_id(tt.other.machine.kind);
    }
    for s in sagas {
        v.visit_saga(s);
    }
    for TombDecl { kind, tomb, exempt: _ } in tombs {
        v.visit_kind_id(*kind);
        v.visit_kind_id(*tomb);
    }
    for RecordBound { kind, terms, rels: _ } in record_bounds {
        v.visit_kind_id(*kind);
        for t in terms {
            v.visit_diff_term(t);
        }
    }
    for GroupFold { kind, grouping: _, fold, rel: _, other } in group_folds {
        v.visit_kind_id(*kind);
        v.visit_aggregate_op(fold);
        if let FoldOther::Field { kind, field: _ } = other {
            v.visit_kind_id(*kind);
        }
    }
    for ArenaPredicate { id: _, arena: _, kinds, label: _, trust: _, code: _ } in arena_predicates {
        for &k in kinds {
            v.visit_kind_id(k);
        }
    }
}

pub fn walk_kind<V: Visit>(v: &mut V, k: &Kind) {
    let Kind {
        kind,
        arena: _,
        fields: _,
        arrive: _,
        leave: _,
        raise: _,
        lower: _,
        optional: _,
        clear: _,
        fill: _,
        groupings,
        message: _,
        ids,
        uniques: _,
    } = k;
    v.visit_kind_id(*kind);
    for g in groupings {
        if let GroupingSpec::ByJoin { field: _, target, target_field: _ } = g {
            v.visit_kind_id(*target);
        }
    }
    if let Some(IdSource::Counter { kind, field: _ }) = ids {
        v.visit_kind_id(*kind);
    }
}

pub fn walk_arena<V: Visit>(v: &mut V, a: &Arena) {
    let Arena { arena: _, readable: _, required, runs, owed, answers } = a;
    for c in required {
        v.visit_clause(c);
    }
    for c in runs {
        v.visit_clause(c);
    }
    if let Some(k) = owed {
        v.visit_kind_id(*k);
    }
    if let Some(ans) = answers {
        v.visit_kind_id(ans.kind);
    }
}

pub fn walk_clause<V: Visit>(v: &mut V, clause: &Clause) {
    match clause {
        Clause::Optimistic { mech } => match mech {
            OptimisticClause::Notes { code: _ } => {}
            OptimisticClause::PredicateCas { perm: _, target, code: _ } => {
                v.visit_retest_target(target);
            }
            OptimisticClause::ParentVersionCas {
                child_kind,
                parent_key_field: _,
                parent_kind,
                version_field: _,
                code: _,
            } => {
                v.visit_kind_id(*child_kind);
                v.visit_kind_id(*parent_kind);
            }
        },
        Clause::Structural { mech } => match mech {
            StructuralClause::Unique { kind, fields: _, code: _, by_fn: _, filter } => {
                v.visit_kind_id(*kind);
                v.visit_unique_filter(filter);
            }
            StructuralClause::ForeignKey { kind, field: _, target, code: _ }
            | StructuralClause::Pointer { kind, field: _, target, code: _ } => {
                v.visit_kind_id(*kind);
                v.visit_kind_id(*target);
            }
            StructuralClause::Raises { kind, field: _, code: _ }
            | StructuralClause::Rises { kind, field: _, code: _ }
            | StructuralClause::Steps { kind, fields: _, bounds: _, code: _ }
            | StructuralClause::Count {
                kind,
                group_field: _,
                cond: _,
                val_note: _,
                bound_note: _,
                code: _,
            } => {
                v.visit_kind_id(*kind);
            }
        },
    }
}

pub fn walk_retest_target<V: Visit>(v: &mut V, target: &RetestTarget) {
    match target {
        RetestTarget::Premise { idx: _ }
        | RetestTarget::Kase { idx: _ }
        | RetestTarget::Write { kase: _, write_path: _ }
        | RetestTarget::Outbox { kase: _, write_path: _ } => {}
        RetestTarget::Value { v: val } => v.visit_val(val),
    }
}

pub fn walk_unique_filter<V: Visit>(v: &mut V, filter: &UniqueFilter) {
    match filter {
        UniqueFilter::All | UniqueFilter::WhereHeld => {}
        UniqueFilter::WherePred { when } => v.visit_pred(when),
    }
}

pub fn walk_body<V: Visit>(v: &mut V, body: &Body) {
    let Body {
        arena: _,
        writes,
        protections: BodyProtections { pessimistic },
        opens: _,
        ends: _,
        holds: _,
        sends,
    } = body;
    for w in writes {
        v.visit_write(w);
    }
    for c in pessimistic {
        v.visit_claim(c);
    }
    for w in sends {
        v.visit_write(w);
    }
}

pub fn walk_deed<V: Visit>(v: &mut V, deed: &Deed) {
    let Deed {
        permission: _,
        claimed: _,
        decides_in: _,
        protections,
        reads,
        premises,
        writes,
        payload,
        notes,
        staged,
        cases,
        before,
        owed,
        marks,
        sagas,
        ends,
        key: _,
    } = deed;
    v.visit_deed_protections(protections);
    for r in reads {
        v.visit_read(r);
    }
    for p in premises {
        v.visit_premise(p);
    }
    for w in writes {
        v.visit_write(w);
    }
    for val in payload {
        v.visit_val(val);
    }
    for (_, val) in notes {
        v.visit_val(val);
    }
    for s in staged {
        v.visit_staged(s);
    }
    for c in cases {
        v.visit_deed_case(c);
    }
    for b in before {
        v.visit_before_msg(b);
    }
    for w in owed {
        v.visit_write(w);
    }
    for m in marks {
        v.visit_mark_rule(m);
    }
    for s in sagas {
        v.visit_saga(s);
    }
    let _ = ends.as_ref().map(|Ends { saga: _, as_: _ }| ());
}

pub fn walk_deed_case<V: Visit>(v: &mut V, kase: &DeedCase) {
    let DeedCase { when, writes, payload, before, owed, sagas, ends } = kase;
    v.visit_pred(when);
    for w in writes {
        v.visit_write(w);
    }
    for val in payload {
        v.visit_val(val);
    }
    if let Some(bs) = before {
        for b in bs {
            v.visit_before_msg(b);
        }
    }
    if let Some(ws) = owed {
        for w in ws {
            v.visit_write(w);
        }
    }
    for s in sagas {
        v.visit_saga(s);
    }
    let _ = ends;
}

pub fn walk_before_msg<V: Visit>(v: &mut V, msg: &BeforeMsg) {
    let BeforeMsg { arena: _, writes, notes } = msg;
    for w in writes {
        v.visit_write(w);
    }
    for (_, val) in notes {
        v.visit_val(val);
    }
}

pub fn walk_deed_protections<V: Visit>(v: &mut V, prot: &DeedProtections) {
    let DeedProtections { pessimistic, optimistic } = prot;
    for c in pessimistic {
        v.visit_claim(c);
    }
    for o in optimistic {
        v.visit_optimistic_check(o);
    }
}

pub fn walk_optimistic_check<V: Visit>(v: &mut V, check: &OptimisticCheck) {
    match check {
        OptimisticCheck::RowCas { read, field: _ } => v.visit_read_id(*read),
        OptimisticCheck::LeaseCheck(c) => v.visit_claim(c),
        OptimisticCheck::ReadsSnapshot { scans } => {
            for s in scans {
                v.visit_scan_entry(s);
            }
        }
    }
}

pub fn walk_scan_entry<V: Visit>(v: &mut V, entry: &ScanEntry) {
    let ScanEntry { at: _, as_: _, when } = entry;
    if let Some(p) = when {
        v.visit_pred(p);
    }
}

pub fn walk_claim<V: Visit>(v: &mut V, claim: &Claim) {
    let Claim { arena: _, kind, grouping: _, owner, shared: _, fields: _, intent: _ } = claim;
    v.visit_kind_id(*kind);
    v.visit_claim_owner(owner);
}

pub fn walk_claim_owner<V: Visit>(v: &mut V, owner: &ClaimOwner) {
    match owner {
        ClaimOwner::Values { vals } => {
            for val in vals {
                v.visit_val(val);
            }
        }
        ClaimOwner::PerItem { list: _, parts: _ }
        | ClaimOwner::Selected { write: _ }
        | ClaimOwner::GroupOfWhere { write: _, grouping: _ } => {}
        ClaimOwner::GroupOf { kind, key, grouping: _, set } => {
            v.visit_kind_id(*kind);
            v.visit_val(key);
            for (_, val) in set {
                v.visit_val(val);
            }
        }
        ClaimOwner::PerRow { read, vals } => {
            v.visit_read_id(*read);
            for val in vals {
                v.visit_val(val);
            }
        }
        ClaimOwner::GroupOfTarget { kind, write: _, grouping: _, set } => {
            v.visit_kind_id(*kind);
            for (_, val) in set {
                v.visit_val(val);
            }
        }
    }
}

pub fn walk_read<V: Visit>(v: &mut V, read: &Read) {
    let Read { kind, spec, proposal: _ } = read;
    v.visit_kind_id(*kind);
    v.visit_read_kind(spec);
}

pub fn walk_read_kind<V: Visit>(v: &mut V, spec: &ReadKind) {
    match spec {
        ReadKind::ByKey { key } => v.visit_val(key),
        ReadKind::Select { q } => v.visit_query(q),
    }
}

pub fn walk_premise<V: Visit>(v: &mut V, premise: &Premise) {
    let Premise { holds, code: _ } = premise;
    v.visit_pred(holds);
}

pub fn walk_staged<V: Visit>(v: &mut V, staged: &Staged) {
    let Staged { input: _, read, field: _, pick, source } = staged;
    if let Some(src) = source {
        v.visit_val(src);
    } else {
        v.visit_read_id(*read);
        if let Some(p) = pick {
            match p {
                PickOp::Order(op) => v.visit_order_statistic_op(op),
                PickOp::Aggregate(op) => v.visit_aggregate_op(op),
            }
        }
    }
}

pub fn walk_mark_rule<V: Visit>(v: &mut V, rule: &MarkRule) {
    let MarkRule { premise: _, policy: _, scope } = rule;
    for &r in scope {
        v.visit_read_id(r);
    }
}

pub fn walk_saga<V: Visit>(v: &mut V, saga: &Saga) {
    let Saga {
        outbox: _,
        name: _,
        kind,
        mark: _,
        lease: _,
        unreached: _,
        on_rejection: _,
        open: _,
        ends_when_step_lands: _,
        if_version,
    } = saga;
    v.visit_kind_id(*kind);
    if let Some(SagaVersion { read, field: _, key_field: _ }) = if_version {
        v.visit_read_id(*read);
    }
}

pub fn walk_write<V: Visit>(v: &mut V, write: &Write) {
    match write {
        Write::Insert { kind, key, fields, on_conflict } => {
            v.visit_kind_id(*kind);
            v.visit_val(key);
            for (_, val) in fields {
                v.visit_val(val);
            }
            if let InsertConflict::Nothing { unique_fields: _, by_fn: _, filter } = on_conflict {
                v.visit_unique_filter(filter);
            }
        }
        Write::Set { kind, key, field: _, mode, if_absent } => {
            v.visit_kind_id(*kind);
            v.visit_val(key);
            match mode {
                UpdateMode::Fixed { op: _, val }
                | UpdateMode::Live { val }
                | UpdateMode::ValueCas { guard_field: _, guard_val: _, op: _, val } => {
                    v.visit_val(val);
                }
            }
            if let Some(fs) = if_absent {
                for (_, val) in fs {
                    v.visit_val(val);
                }
            }
        }
        Write::Delete { kind, key, if_present: _ }
        | Write::Unset { kind, key, field: _ } => {
            v.visit_kind_id(*kind);
            v.visit_val(key);
        }
        Write::Fill { kind, key, field: _, val } => {
            v.visit_kind_id(*kind);
            v.visit_val(key);
            v.visit_val(val);
        }
        Write::WhereOp { query, action } => {
            v.visit_query(query);
            match action {
                WhereAction::Delete => {}
                WhereAction::Set { field: _, op: _, val } => v.visit_val(val),
            }
        }
        Write::When { cond, body } => {
            v.visit_pred(cond);
            for w in body {
                v.visit_write(w);
            }
        }
        Write::Each { items, joins, cond, body } => {
            v.visit_items(items);
            for j in joins {
                v.visit_join(j);
            }
            if let Some(c) = cond {
                v.visit_pred(c);
            }
            for w in body {
                v.visit_write(w);
            }
        }
        Write::Message { arena: _, kind, payload } => {
            v.visit_kind_id(*kind);
            for (_, val) in payload {
                v.visit_val(val);
            }
        }
        Write::SetOneOf { kind, among, field: _, change, pick_into } => {
            v.visit_kind_id(*kind);
            v.visit_pred(among);
            v.visit_val(change);
            if let Some(PickInto { kind, key, field: _ }) = pick_into {
                v.visit_kind_id(*kind);
                v.visit_val(key);
            }
        }
    }
}

pub fn walk_items<V: Visit>(v: &mut V, items: &Items) {
    match items {
        Items::List { l: _ } => {}
        Items::Source { s } => v.visit_read_source(s),
        Items::Opaque { v: val } => v.visit_val(val),
    }
}

pub fn walk_join<V: Visit>(v: &mut V, join: &Join) {
    let Join { source, on } = join;
    v.visit_read_source(source);
    for (_, val) in on {
        v.visit_val(val);
    }
}

pub fn walk_read_source<V: Visit>(v: &mut V, source: &ReadSource) {
    match source {
        ReadSource::Top { read } => v.visit_read_id(*read),
        ReadSource::Query { q } => v.visit_query(q),
    }
}

pub fn walk_query<V: Visit>(v: &mut V, query: &Query) {
    match query {
        Query::Scan { kind, when } => {
            v.visit_kind_id(*kind);
            if let Some(p) = when {
                v.visit_pred(p);
            }
        }
        Query::Limit { inner, order: _, n } => {
            v.visit_query(inner);
            v.visit_val(n);
        }
        Query::Filter { inner, when } => {
            v.visit_query(inner);
            v.visit_pred(when);
        }
        Query::AsWritten { inner, up_to: _ } => {
            v.visit_query(inner);
        }
    }
}

pub fn walk_pred<V: Visit>(v: &mut V, pred: &Pred) {
    match pred {
        Pred::Cmp { l, op: _, r } => {
            v.visit_val(l);
            v.visit_val(r);
        }
        Pred::Holds { a } => v.visit_atom(a),
        Pred::InList { v: val, list: _ } => v.visit_val(val),
        Pred::InTuple { pairs, list: _ } => {
            for (val, _) in pairs {
                v.visit_val(val);
            }
        }
        Pred::Not { p } => v.visit_pred(p),
        Pred::And { ps } | Pred::Or { ps } => {
            for p in ps {
                v.visit_pred(p);
            }
        }
        Pred::Found { source } => v.visit_read_source(source),
        Pred::CountAtLeast { source, n } => {
            v.visit_read_source(source);
            v.visit_val(n);
        }
        Pred::Follow { kind, key, when } => {
            v.visit_kind_id(*kind);
            v.visit_val(key);
            v.visit_pred(when);
        }
        Pred::Diffs { read, kind, key, terms, rels: _ } => {
            v.visit_read_id(*read);
            v.visit_kind_id(*kind);
            v.visit_val(key);
            for t in terms {
                v.visit_diff_term(t);
            }
        }
        Pred::Unmarked { read } => v.visit_read_id(*read),
        Pred::Every { items, joins, body } => {
            v.visit_items(items);
            for j in joins {
                v.visit_join(j);
            }
            v.visit_pred(body);
        }
    }
}

pub fn walk_val<V: Visit>(v: &mut V, val: &Val) {
    match val {
        Val::Const { n: _ } => {}
        Val::Atom { a } | Val::Holds { a } => v.visit_atom(a),
        Val::Bin { op: _, l, r } => {
            v.visit_val(l);
            v.visit_val(r);
        }
        Val::Ite { cond, t, f } => {
            v.visit_pred(cond);
            v.visit_val(t);
            v.visit_val(f);
        }
        Val::Apply { fn_id: _, args } => {
            for a in args {
                v.visit_val(a);
            }
        }
        Val::InList { v: inner, list: _ } => v.visit_val(inner),
        Val::OpaqueRead { fn_id: _, reads, inputs: _, list: _ } => {
            for &r in reads {
                v.visit_read_id(r);
            }
        }
        Val::OpaqueFold { fn_id: _, sources, args, fields: _ } => {
            for s in sources {
                v.visit_read_source(s);
            }
            for a in args {
                v.visit_val(a);
            }
        }
        Val::OrderStatistic { source, op, field: _ } => {
            v.visit_read_source(source);
            v.visit_order_statistic_op(op);
        }
        Val::Aggregate { source, op, field: _ } => {
            v.visit_read_source(source);
            v.visit_aggregate_op(op);
        }
        Val::Among { source, v: inner } => {
            v.visit_read_source(source);
            v.visit_val(inner);
        }
        Val::ListFold { list: _, joins, body, summary: _, extra } => {
            for j in joins {
                v.visit_join(j);
            }
            v.visit_val(body);
            for e in extra {
                v.visit_val(e);
            }
        }
        Val::Carries { read, field: _, list: _, scope } => {
            v.visit_read_id(*read);
            for &(r, _) in scope {
                v.visit_read_id(r);
            }
        }
    }
}

pub fn walk_atom<V: Visit>(v: &mut V, atom: &Atom) {
    match atom {
        Atom::Input { field: _ } | Atom::Slot { depth: _, field: _ } | Atom::Old => {}
        Atom::Fact { read, field: _ } | Atom::KeyOf { read } => v.visit_read_id(*read),
    }
}

pub fn walk_aggregate_op<V: Visit>(v: &mut V, op: &AggregateOp) {
    match op {
        AggregateOp::Count
        | AggregateOp::Sum { field: _ }
        | AggregateOp::Max { field: _ }
        | AggregateOp::Min { field: _ } => {}
        AggregateOp::SumJoined { joins, body } => {
            for j in joins {
                v.visit_join(j);
            }
            v.visit_val(body);
        }
    }
}

pub fn walk_order_statistic_op<V: Visit>(v: &mut V, op: &OrderStatisticOp) {
    match op {
        OrderStatisticOp::Nth { index } => v.visit_val(index),
    }
}

pub fn walk_diff_term<V: Visit>(v: &mut V, term: &DiffTerm) {
    match term {
        DiffTerm::Field { f: _ } => {}
        DiffTerm::Val { v: val } => v.visit_val(val),
    }
}

// ---------------------------------------------------------------------------
// Mutable Visitor
// ---------------------------------------------------------------------------

/// Mutable exhaustive visitor over Mithaq IR trees.
///
/// Override any `visit_*_mut` method to rewrite that node kind; call the corresponding
/// `walk_*_mut` free function inside your override to recurse into its children.
pub trait VisitMut: Sized {
    fn visit_design_mut(&mut self, design: &mut Design) {
        walk_design_mut(self, design);
    }
    fn visit_kind_mut(&mut self, kind: &mut Kind) {
        walk_kind_mut(self, kind);
    }
    fn visit_arena_mut(&mut self, arena: &mut Arena) {
        walk_arena_mut(self, arena);
    }
    fn visit_clause_mut(&mut self, clause: &mut Clause) {
        walk_clause_mut(self, clause);
    }
    fn visit_retest_target_mut(&mut self, target: &mut RetestTarget) {
        walk_retest_target_mut(self, target);
    }
    fn visit_unique_filter_mut(&mut self, filter: &mut UniqueFilter) {
        walk_unique_filter_mut(self, filter);
    }
    fn visit_body_mut(&mut self, body: &mut Body) {
        walk_body_mut(self, body);
    }
    fn visit_deed_mut(&mut self, deed: &mut Deed) {
        walk_deed_mut(self, deed);
    }
    fn visit_deed_case_mut(&mut self, kase: &mut DeedCase) {
        walk_deed_case_mut(self, kase);
    }
    fn visit_before_msg_mut(&mut self, msg: &mut BeforeMsg) {
        walk_before_msg_mut(self, msg);
    }
    fn visit_deed_protections_mut(&mut self, prot: &mut DeedProtections) {
        walk_deed_protections_mut(self, prot);
    }
    fn visit_optimistic_check_mut(&mut self, check: &mut OptimisticCheck) {
        walk_optimistic_check_mut(self, check);
    }
    fn visit_scan_entry_mut(&mut self, entry: &mut ScanEntry) {
        walk_scan_entry_mut(self, entry);
    }
    fn visit_claim_mut(&mut self, claim: &mut Claim) {
        walk_claim_mut(self, claim);
    }
    fn visit_claim_owner_mut(&mut self, owner: &mut ClaimOwner) {
        walk_claim_owner_mut(self, owner);
    }
    fn visit_read_mut(&mut self, read: &mut Read) {
        walk_read_mut(self, read);
    }
    fn visit_read_kind_mut(&mut self, spec: &mut ReadKind) {
        walk_read_kind_mut(self, spec);
    }
    fn visit_premise_mut(&mut self, premise: &mut Premise) {
        walk_premise_mut(self, premise);
    }
    fn visit_staged_mut(&mut self, staged: &mut Staged) {
        walk_staged_mut(self, staged);
    }
    fn visit_mark_rule_mut(&mut self, rule: &mut MarkRule) {
        walk_mark_rule_mut(self, rule);
    }
    fn visit_saga_mut(&mut self, saga: &mut Saga) {
        walk_saga_mut(self, saga);
    }
    fn visit_write_mut(&mut self, write: &mut Write) {
        walk_write_mut(self, write);
    }
    fn visit_items_mut(&mut self, items: &mut Items) {
        walk_items_mut(self, items);
    }
    fn visit_join_mut(&mut self, join: &mut Join) {
        walk_join_mut(self, join);
    }
    fn visit_read_source_mut(&mut self, source: &mut ReadSource) {
        walk_read_source_mut(self, source);
    }
    fn visit_query_mut(&mut self, query: &mut Query) {
        walk_query_mut(self, query);
    }
    fn visit_pred_mut(&mut self, pred: &mut Pred) {
        walk_pred_mut(self, pred);
    }
    fn visit_val_mut(&mut self, val: &mut Val) {
        walk_val_mut(self, val);
    }
    fn visit_atom_mut(&mut self, atom: &mut Atom) {
        walk_atom_mut(self, atom);
    }
    fn visit_aggregate_op_mut(&mut self, op: &mut AggregateOp) {
        walk_aggregate_op_mut(self, op);
    }
    fn visit_order_statistic_op_mut(&mut self, op: &mut OrderStatisticOp) {
        walk_order_statistic_op_mut(self, op);
    }
    fn visit_diff_term_mut(&mut self, term: &mut DiffTerm) {
        walk_diff_term_mut(self, term);
    }
    fn visit_read_id_mut(&mut self, _read: &mut ReadId) {}
    fn visit_kind_id_mut(&mut self, _kind: &mut KindId) {}
}

pub fn walk_design_mut<V: VisitMut>(v: &mut V, design: &mut Design) {
    let Design {
        time,
        clock: _,
        kinds,
        arenas,
        deeds,
        others,
        pessimistic,
        written,
        payload,
        references,
        machines,
        ties,
        deadlines,
        timed_ties,
        endings: _,
        windows: _,
        compared: _,
        sagas,
        tombs,
        record_bounds,
        group_folds,
        arena_predicates,
    } = design;
    v.visit_kind_id_mut(time);
    for k in kinds {
        v.visit_kind_mut(k);
    }
    for a in arenas {
        v.visit_arena_mut(a);
    }
    for d in deeds {
        v.visit_deed_mut(d);
    }
    for b in others {
        v.visit_body_mut(b);
    }
    for Guard { kind, field: _, arena: _, claim_kind } in &mut pessimistic.guards {
        v.visit_kind_id_mut(kind);
        v.visit_kind_id_mut(claim_kind);
    }
    for WaitRank { arena: _, kind, rank: _ } in &mut pessimistic.wait_ranks {
        v.visit_kind_id_mut(kind);
    }
    for RegionDecl { lock_kind, lock_granularity: _, target_kind, target_key_field: _, fields: _ } in
        &mut pessimistic.regions
    {
        v.visit_kind_id_mut(lock_kind);
        v.visit_kind_id_mut(target_kind);
    }
    for WrittenDecl { perm: _, kind, field: _, value } in written {
        v.visit_kind_id_mut(kind);
        v.visit_val_mut(value);
    }
    for PayloadDecl { perm: _, field: _, value } in payload {
        v.visit_val_mut(value);
    }
    for ReferenceDecl { perm: _, kind, field: _, value, target, keep: _ } in references {
        v.visit_kind_id_mut(kind);
        v.visit_val_mut(value);
        v.visit_kind_id_mut(target);
    }
    for m in machines {
        v.visit_kind_id_mut(&mut m.kind);
    }
    for t in ties {
        v.visit_kind_id_mut(&mut t.one.kind);
        v.visit_kind_id_mut(&mut t.other.kind);
    }
    for dl in deadlines {
        v.visit_kind_id_mut(&mut dl.machine.kind);
    }
    for tt in timed_ties {
        v.visit_kind_id_mut(&mut tt.one.machine.kind);
        v.visit_kind_id_mut(&mut tt.other.machine.kind);
    }
    for s in sagas {
        v.visit_saga_mut(s);
    }
    for TombDecl { kind, tomb, exempt: _ } in tombs {
        v.visit_kind_id_mut(kind);
        v.visit_kind_id_mut(tomb);
    }
    for RecordBound { kind, terms, rels: _ } in record_bounds {
        v.visit_kind_id_mut(kind);
        for t in terms {
            v.visit_diff_term_mut(t);
        }
    }
    for GroupFold { kind, grouping: _, fold, rel: _, other } in group_folds {
        v.visit_kind_id_mut(kind);
        v.visit_aggregate_op_mut(fold);
        if let FoldOther::Field { kind, field: _ } = other {
            v.visit_kind_id_mut(kind);
        }
    }
    for ArenaPredicate { id: _, arena: _, kinds, label: _, trust: _, code: _ } in arena_predicates {
        for k in kinds {
            v.visit_kind_id_mut(k);
        }
    }
}

pub fn walk_kind_mut<V: VisitMut>(v: &mut V, k: &mut Kind) {
    let Kind {
        kind,
        arena: _,
        fields: _,
        arrive: _,
        leave: _,
        raise: _,
        lower: _,
        optional: _,
        clear: _,
        fill: _,
        groupings,
        message: _,
        ids,
        uniques: _,
    } = k;
    v.visit_kind_id_mut(kind);
    for g in groupings {
        if let GroupingSpec::ByJoin { field: _, target, target_field: _ } = g {
            v.visit_kind_id_mut(target);
        }
    }
    if let Some(IdSource::Counter { kind, field: _ }) = ids {
        v.visit_kind_id_mut(kind);
    }
}

pub fn walk_arena_mut<V: VisitMut>(v: &mut V, a: &mut Arena) {
    let Arena { arena: _, readable: _, required, runs, owed, answers } = a;
    for c in required {
        v.visit_clause_mut(c);
    }
    for c in runs {
        v.visit_clause_mut(c);
    }
    if let Some(k) = owed {
        v.visit_kind_id_mut(k);
    }
    if let Some(ans) = answers {
        v.visit_kind_id_mut(&mut ans.kind);
    }
}

pub fn walk_clause_mut<V: VisitMut>(v: &mut V, clause: &mut Clause) {
    match clause {
        Clause::Optimistic { mech } => match mech {
            OptimisticClause::Notes { code: _ } => {}
            OptimisticClause::PredicateCas { perm: _, target, code: _ } => {
                v.visit_retest_target_mut(target);
            }
            OptimisticClause::ParentVersionCas {
                child_kind,
                parent_key_field: _,
                parent_kind,
                version_field: _,
                code: _,
            } => {
                v.visit_kind_id_mut(child_kind);
                v.visit_kind_id_mut(parent_kind);
            }
        },
        Clause::Structural { mech } => match mech {
            StructuralClause::Unique { kind, fields: _, code: _, by_fn: _, filter } => {
                v.visit_kind_id_mut(kind);
                v.visit_unique_filter_mut(filter);
            }
            StructuralClause::ForeignKey { kind, field: _, target, code: _ }
            | StructuralClause::Pointer { kind, field: _, target, code: _ } => {
                v.visit_kind_id_mut(kind);
                v.visit_kind_id_mut(target);
            }
            StructuralClause::Raises { kind, field: _, code: _ }
            | StructuralClause::Rises { kind, field: _, code: _ }
            | StructuralClause::Steps { kind, fields: _, bounds: _, code: _ }
            | StructuralClause::Count {
                kind,
                group_field: _,
                cond: _,
                val_note: _,
                bound_note: _,
                code: _,
            } => {
                v.visit_kind_id_mut(kind);
            }
        },
    }
}

pub fn walk_retest_target_mut<V: VisitMut>(v: &mut V, target: &mut RetestTarget) {
    match target {
        RetestTarget::Premise { idx: _ }
        | RetestTarget::Kase { idx: _ }
        | RetestTarget::Write { kase: _, write_path: _ }
        | RetestTarget::Outbox { kase: _, write_path: _ } => {}
        RetestTarget::Value { v: val } => v.visit_val_mut(val),
    }
}

pub fn walk_unique_filter_mut<V: VisitMut>(v: &mut V, filter: &mut UniqueFilter) {
    match filter {
        UniqueFilter::All | UniqueFilter::WhereHeld => {}
        UniqueFilter::WherePred { when } => v.visit_pred_mut(when),
    }
}

pub fn walk_body_mut<V: VisitMut>(v: &mut V, body: &mut Body) {
    let Body {
        arena: _,
        writes,
        protections: BodyProtections { pessimistic },
        opens: _,
        ends: _,
        holds: _,
        sends,
    } = body;
    for w in writes {
        v.visit_write_mut(w);
    }
    for c in pessimistic {
        v.visit_claim_mut(c);
    }
    for w in sends {
        v.visit_write_mut(w);
    }
}

pub fn walk_deed_mut<V: VisitMut>(v: &mut V, deed: &mut Deed) {
    let Deed {
        permission: _,
        claimed: _,
        decides_in: _,
        protections,
        reads,
        premises,
        writes,
        payload,
        notes,
        staged,
        cases,
        before,
        owed,
        marks,
        sagas,
        ends,
        key: _,
    } = deed;
    v.visit_deed_protections_mut(protections);
    for r in reads {
        v.visit_read_mut(r);
    }
    for p in premises {
        v.visit_premise_mut(p);
    }
    for w in writes {
        v.visit_write_mut(w);
    }
    for val in payload {
        v.visit_val_mut(val);
    }
    for (_, val) in notes {
        v.visit_val_mut(val);
    }
    for s in staged {
        v.visit_staged_mut(s);
    }
    for c in cases {
        v.visit_deed_case_mut(c);
    }
    for b in before {
        v.visit_before_msg_mut(b);
    }
    for w in owed {
        v.visit_write_mut(w);
    }
    for m in marks {
        v.visit_mark_rule_mut(m);
    }
    for s in sagas {
        v.visit_saga_mut(s);
    }
    let _ = ends;
}

pub fn walk_deed_case_mut<V: VisitMut>(v: &mut V, kase: &mut DeedCase) {
    let DeedCase { when, writes, payload, before, owed, sagas, ends } = kase;
    v.visit_pred_mut(when);
    for w in writes {
        v.visit_write_mut(w);
    }
    for val in payload {
        v.visit_val_mut(val);
    }
    if let Some(bs) = before {
        for b in bs {
            v.visit_before_msg_mut(b);
        }
    }
    if let Some(ws) = owed {
        for w in ws {
            v.visit_write_mut(w);
        }
    }
    for s in sagas {
        v.visit_saga_mut(s);
    }
    let _ = ends;
}

pub fn walk_before_msg_mut<V: VisitMut>(v: &mut V, msg: &mut BeforeMsg) {
    let BeforeMsg { arena: _, writes, notes } = msg;
    for w in writes {
        v.visit_write_mut(w);
    }
    for (_, val) in notes {
        v.visit_val_mut(val);
    }
}

pub fn walk_deed_protections_mut<V: VisitMut>(v: &mut V, prot: &mut DeedProtections) {
    let DeedProtections { pessimistic, optimistic } = prot;
    for c in pessimistic {
        v.visit_claim_mut(c);
    }
    for o in optimistic {
        v.visit_optimistic_check_mut(o);
    }
}

pub fn walk_optimistic_check_mut<V: VisitMut>(v: &mut V, check: &mut OptimisticCheck) {
    match check {
        OptimisticCheck::RowCas { read, field: _ } => v.visit_read_id_mut(read),
        OptimisticCheck::LeaseCheck(c) => v.visit_claim_mut(c),
        OptimisticCheck::ReadsSnapshot { scans } => {
            for s in scans {
                v.visit_scan_entry_mut(s);
            }
        }
    }
}

pub fn walk_scan_entry_mut<V: VisitMut>(v: &mut V, entry: &mut ScanEntry) {
    let ScanEntry { at: _, as_: _, when } = entry;
    if let Some(p) = when {
        v.visit_pred_mut(p);
    }
}

pub fn walk_claim_mut<V: VisitMut>(v: &mut V, claim: &mut Claim) {
    let Claim { arena: _, kind, grouping: _, owner, shared: _, fields: _, intent: _ } = claim;
    v.visit_kind_id_mut(kind);
    v.visit_claim_owner_mut(owner);
}

pub fn walk_claim_owner_mut<V: VisitMut>(v: &mut V, owner: &mut ClaimOwner) {
    match owner {
        ClaimOwner::Values { vals } => {
            for val in vals {
                v.visit_val_mut(val);
            }
        }
        ClaimOwner::PerItem { list: _, parts: _ }
        | ClaimOwner::Selected { write: _ }
        | ClaimOwner::GroupOfWhere { write: _, grouping: _ } => {}
        ClaimOwner::GroupOf { kind, key, grouping: _, set } => {
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
            for (_, val) in set {
                v.visit_val_mut(val);
            }
        }
        ClaimOwner::PerRow { read, vals } => {
            v.visit_read_id_mut(read);
            for val in vals {
                v.visit_val_mut(val);
            }
        }
        ClaimOwner::GroupOfTarget { kind, write: _, grouping: _, set } => {
            v.visit_kind_id_mut(kind);
            for (_, val) in set {
                v.visit_val_mut(val);
            }
        }
    }
}

pub fn walk_read_mut<V: VisitMut>(v: &mut V, read: &mut Read) {
    let Read { kind, spec, proposal: _ } = read;
    v.visit_kind_id_mut(kind);
    v.visit_read_kind_mut(spec);
}

pub fn walk_read_kind_mut<V: VisitMut>(v: &mut V, spec: &mut ReadKind) {
    match spec {
        ReadKind::ByKey { key } => v.visit_val_mut(key),
        ReadKind::Select { q } => v.visit_query_mut(q),
    }
}

pub fn walk_premise_mut<V: VisitMut>(v: &mut V, premise: &mut Premise) {
    let Premise { holds, code: _ } = premise;
    v.visit_pred_mut(holds);
}

pub fn walk_staged_mut<V: VisitMut>(v: &mut V, staged: &mut Staged) {
    let Staged { input: _, read, field: _, pick, source } = staged;
    if let Some(src) = source {
        v.visit_val_mut(src);
    } else {
        v.visit_read_id_mut(read);
        if let Some(p) = pick {
            match p {
                PickOp::Order(op) => v.visit_order_statistic_op_mut(op),
                PickOp::Aggregate(op) => v.visit_aggregate_op_mut(op),
            }
        }
    }
}

pub fn walk_mark_rule_mut<V: VisitMut>(v: &mut V, rule: &mut MarkRule) {
    let MarkRule { premise: _, policy: _, scope } = rule;
    for r in scope {
        v.visit_read_id_mut(r);
    }
}

pub fn walk_saga_mut<V: VisitMut>(v: &mut V, saga: &mut Saga) {
    let Saga {
        outbox: _,
        name: _,
        kind,
        mark: _,
        lease: _,
        unreached: _,
        on_rejection: _,
        open: _,
        ends_when_step_lands: _,
        if_version,
    } = saga;
    v.visit_kind_id_mut(kind);
    if let Some(SagaVersion { read, field: _, key_field: _ }) = if_version {
        v.visit_read_id_mut(read);
    }
}

pub fn walk_write_mut<V: VisitMut>(v: &mut V, write: &mut Write) {
    match write {
        Write::Insert { kind, key, fields, on_conflict } => {
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
            for (_, val) in fields {
                v.visit_val_mut(val);
            }
            if let InsertConflict::Nothing { unique_fields: _, by_fn: _, filter } = on_conflict {
                v.visit_unique_filter_mut(filter);
            }
        }
        Write::Set { kind, key, field: _, mode, if_absent } => {
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
            match mode {
                UpdateMode::Fixed { op: _, val }
                | UpdateMode::Live { val }
                | UpdateMode::ValueCas { guard_field: _, guard_val: _, op: _, val } => {
                    v.visit_val_mut(val);
                }
            }
            if let Some(fs) = if_absent {
                for (_, val) in fs {
                    v.visit_val_mut(val);
                }
            }
        }
        Write::Delete { kind, key, if_present: _ }
        | Write::Unset { kind, key, field: _ } => {
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
        }
        Write::Fill { kind, key, field: _, val } => {
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
            v.visit_val_mut(val);
        }
        Write::WhereOp { query, action } => {
            v.visit_query_mut(query);
            match action {
                WhereAction::Delete => {}
                WhereAction::Set { field: _, op: _, val } => v.visit_val_mut(val),
            }
        }
        Write::When { cond, body } => {
            v.visit_pred_mut(cond);
            for w in body {
                v.visit_write_mut(w);
            }
        }
        Write::Each { items, joins, cond, body } => {
            v.visit_items_mut(items);
            for j in joins {
                v.visit_join_mut(j);
            }
            if let Some(c) = cond {
                v.visit_pred_mut(c);
            }
            for w in body {
                v.visit_write_mut(w);
            }
        }
        Write::Message { arena: _, kind, payload } => {
            v.visit_kind_id_mut(kind);
            for (_, val) in payload {
                v.visit_val_mut(val);
            }
        }
        Write::SetOneOf { kind, among, field: _, change, pick_into } => {
            v.visit_kind_id_mut(kind);
            v.visit_pred_mut(among);
            v.visit_val_mut(change);
            if let Some(PickInto { kind, key, field: _ }) = pick_into {
                v.visit_kind_id_mut(kind);
                v.visit_val_mut(key);
            }
        }
    }
}

pub fn walk_items_mut<V: VisitMut>(v: &mut V, items: &mut Items) {
    match items {
        Items::List { l: _ } => {}
        Items::Source { s } => v.visit_read_source_mut(s),
        Items::Opaque { v: val } => v.visit_val_mut(val),
    }
}

pub fn walk_join_mut<V: VisitMut>(v: &mut V, join: &mut Join) {
    let Join { source, on } = join;
    v.visit_read_source_mut(source);
    for (_, val) in on {
        v.visit_val_mut(val);
    }
}

pub fn walk_read_source_mut<V: VisitMut>(v: &mut V, source: &mut ReadSource) {
    match source {
        ReadSource::Top { read } => v.visit_read_id_mut(read),
        ReadSource::Query { q } => v.visit_query_mut(q),
    }
}

pub fn walk_query_mut<V: VisitMut>(v: &mut V, query: &mut Query) {
    match query {
        Query::Scan { kind, when } => {
            v.visit_kind_id_mut(kind);
            if let Some(p) = when {
                v.visit_pred_mut(p);
            }
        }
        Query::Limit { inner, order: _, n } => {
            v.visit_query_mut(inner);
            v.visit_val_mut(n);
        }
        Query::Filter { inner, when } => {
            v.visit_query_mut(inner);
            v.visit_pred_mut(when);
        }
        Query::AsWritten { inner, up_to: _ } => {
            v.visit_query_mut(inner);
        }
    }
}

pub fn walk_pred_mut<V: VisitMut>(v: &mut V, pred: &mut Pred) {
    match pred {
        Pred::Cmp { l, op: _, r } => {
            v.visit_val_mut(l);
            v.visit_val_mut(r);
        }
        Pred::Holds { a } => v.visit_atom_mut(a),
        Pred::InList { v: val, list: _ } => v.visit_val_mut(val),
        Pred::InTuple { pairs, list: _ } => {
            for (val, _) in pairs {
                v.visit_val_mut(val);
            }
        }
        Pred::Not { p } => v.visit_pred_mut(p),
        Pred::And { ps } | Pred::Or { ps } => {
            for p in ps {
                v.visit_pred_mut(p);
            }
        }
        Pred::Found { source } => v.visit_read_source_mut(source),
        Pred::CountAtLeast { source, n } => {
            v.visit_read_source_mut(source);
            v.visit_val_mut(n);
        }
        Pred::Follow { kind, key, when } => {
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
            v.visit_pred_mut(when);
        }
        Pred::Diffs { read, kind, key, terms, rels: _ } => {
            v.visit_read_id_mut(read);
            v.visit_kind_id_mut(kind);
            v.visit_val_mut(key);
            for t in terms {
                v.visit_diff_term_mut(t);
            }
        }
        Pred::Unmarked { read } => v.visit_read_id_mut(read),
        Pred::Every { items, joins, body } => {
            v.visit_items_mut(items);
            for j in joins {
                v.visit_join_mut(j);
            }
            v.visit_pred_mut(body);
        }
    }
}

pub fn walk_val_mut<V: VisitMut>(v: &mut V, val: &mut Val) {
    match val {
        Val::Const { n: _ } => {}
        Val::Atom { a } | Val::Holds { a } => v.visit_atom_mut(a),
        Val::Bin { op: _, l, r } => {
            v.visit_val_mut(l);
            v.visit_val_mut(r);
        }
        Val::Ite { cond, t, f } => {
            v.visit_pred_mut(cond);
            v.visit_val_mut(t);
            v.visit_val_mut(f);
        }
        Val::Apply { fn_id: _, args } => {
            for a in args {
                v.visit_val_mut(a);
            }
        }
        Val::InList { v: inner, list: _ } => v.visit_val_mut(inner),
        Val::OpaqueRead { fn_id: _, reads, inputs: _, list: _ } => {
            for r in reads {
                v.visit_read_id_mut(r);
            }
        }
        Val::OpaqueFold { fn_id: _, sources, args, fields: _ } => {
            for s in sources {
                v.visit_read_source_mut(s);
            }
            for a in args {
                v.visit_val_mut(a);
            }
        }
        Val::OrderStatistic { source, op, field: _ } => {
            v.visit_read_source_mut(source);
            v.visit_order_statistic_op_mut(op);
        }
        Val::Aggregate { source, op, field: _ } => {
            v.visit_read_source_mut(source);
            v.visit_aggregate_op_mut(op);
        }
        Val::Among { source, v: inner } => {
            v.visit_read_source_mut(source);
            v.visit_val_mut(inner);
        }
        Val::ListFold { list: _, joins, body, summary: _, extra } => {
            for j in joins {
                v.visit_join_mut(j);
            }
            v.visit_val_mut(body);
            for e in extra {
                v.visit_val_mut(e);
            }
        }
        Val::Carries { read, field: _, list: _, scope } => {
            v.visit_read_id_mut(read);
            for (r, _) in scope {
                v.visit_read_id_mut(r);
            }
        }
    }
}

pub fn walk_atom_mut<V: VisitMut>(v: &mut V, atom: &mut Atom) {
    match atom {
        Atom::Input { field: _ } | Atom::Slot { depth: _, field: _ } | Atom::Old => {}
        Atom::Fact { read, field: _ } | Atom::KeyOf { read } => v.visit_read_id_mut(read),
    }
}

pub fn walk_aggregate_op_mut<V: VisitMut>(v: &mut V, op: &mut AggregateOp) {
    match op {
        AggregateOp::Count
        | AggregateOp::Sum { field: _ }
        | AggregateOp::Max { field: _ }
        | AggregateOp::Min { field: _ } => {}
        AggregateOp::SumJoined { joins, body } => {
            for j in joins {
                v.visit_join_mut(j);
            }
            v.visit_val_mut(body);
        }
    }
}

pub fn walk_order_statistic_op_mut<V: VisitMut>(v: &mut V, op: &mut OrderStatisticOp) {
    match op {
        OrderStatisticOp::Nth { index } => v.visit_val_mut(index),
    }
}

pub fn walk_diff_term_mut<V: VisitMut>(v: &mut V, term: &mut DiffTerm) {
    match term {
        DiffTerm::Field { f: _ } => {}
        DiffTerm::Val { v: val } => v.visit_val_mut(val),
    }
}
