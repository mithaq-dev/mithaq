//! (Lean) `Read.proposal`: a `.select` read of a **non-deciding** arena whose rows are a past-state
//! candidate list, carried into the deciding transaction, where the keeper's
//! `preconditionValidation` re-tests every safety guard over those candidates against live
//! deciding-arena state (`ProposalCarriedToCommit`).
//!
//! The rule, with no deed, kind or table name in it:
//!
//! 1. **Cross-arena `.select`.** The read is `ReadKind::Select`, its query references no other
//!    declared read (`readsOfQueryRaw` empty), and its kind is not stored in the arena the deed
//!    decides in. A read of the deciding arena stays re-observed: never a proposal.
//! 2. **A candidate iterator.** It is used as the items of a top-level `every` in a precondition,
//!    or of an `each` in the writes, the outbox or a case's writes/outbox: the rows are iterated as
//!    a list, which is what a carried candidate list can stand for. A read only folded into a
//!    payload (no `every`/`each` over it) is **not** marked: an answer position the design
//!    tolerates says so through its `PayloadDecl`, not through the read.
//! 3. **Lean's(a)–(e)**, re-checked deed-wide after marking (below); a deed that fails any of them
//!    keeps none of its candidates marked.
//!
//! The deed-wide conditions match the checker's proposal well-formedness rules, one for one:
//!
//! * **(a)** shape: `.select` reading no other declared read (never `.byKey`), and **(e)**: every
//!   field of it read in the preconditions, the writes or the outbox is the key (`-1`) or a fixed
//!   field of its kind (not in `raise`, `lower`, `clear`, `fill` — Lean's `fixedField`).
//! * **(b)** protections: no lock, `perRow` granule, `versionCas`, `leaseCheck` claim or
//!   `readSetValidation` scan names it. A design whose `readSetValidation` carries scans is skipped
//!   (the wire's scan `at` is a pointer; not resolved here, so not claimed).
//! * **(c)** preconditions: it appears only as the items of a top-level `every (.source (.top z))
//!   [] body`, with `z` absent from `body`.
//! * **(d)** writes and outbox (own and cases): only as `each (.source (.top z)) [] cond body`
//!   (optionally under `when` with a non-proposal condition), `z` absent from `cond` and `body`.
//! * `dependent`, `validations`, `compensatable`, `cases.when` and other reads' queries never name
//!   it.
//! * **Payloads** (own and cases): a slot naming it is tolerated (`staleness` present and a
//!   `PayloadDecl` for `(permission, slot)`), as Lean's `proposalPayloadTolerated`.
//!
//! What this pass does **not** compute: Lean's `!deedSpares` and `proposalWriteKept`'s
//! `!retestRouteUsed` / `!lookupWriteUsed` / value-scan gates. They are Lean-side conditions on the
//! same design; a deed that fails one is refused by Lean (`proposalWriteNotKept`), never credited
//! here.

use std::collections::BTreeSet;

use mithaq_ir::{
    Atom, Claim, ClaimOwner, Deed, Design, FieldId, Items, OptimisticCheck, Pred, Query, ReadId,
    ReadKind, ReadSource, Val, Write,
};



/// Mark every read of `design` that Lean's accepts as a proposal read. `name` is the design's id.
pub fn apply(_name: &str, design: &mut Design) {
    for j in 0..design.deeds.len() {
        let cands: Vec<ReadId> = {
            let dd = &design.deeds[j];
            (0..dd.reads.len() as ReadId).filter(|z| candidate(design, dd, *z)).collect()
        };
        if cands.is_empty() {
            continue;
        }
        for z in &cands {
            design.deeds[j].reads[*z as usize].proposal = true;
        }
        if well_formed(design, j) {
        } else {
            for z in &cands {
                design.deeds[j].reads[*z as usize].proposal = false;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 1–2: which reads are candidates
// ---------------------------------------------------------------------------

fn candidate(d: &Design, dd: &Deed, z: ReadId) -> bool {
    let Some(r) = dd.reads.get(z as usize) else { return false };
    match &r.spec {
        ReadKind::Select { q } => {
            if !mithaq_ir::reads_of_query(q).is_empty() {
                return false;
            }
        }
        ReadKind::ByKey { .. } => return false,
    }
    // cross-arena: a read of the deciding arena is re-observed there, never carried
    if arena_of_kind(d, r.kind) == Some(dd.decides_in) {
        return false;
    }
    if arena_of_kind(d, r.kind).is_none() {
        return false;
    }
    dd.premises.iter().any(|p| every_over(&p.holds, z))
        || writes_iterate(&dd.writes, z)
        || writes_iterate(&dd.owed, z)
        || dd.cases.iter().any(|c| writes_iterate(&c.writes, z) || c.owed.as_deref().is_some_and(|ws| writes_iterate(ws, z)))
}

/// `p` is `every (.source (.top z)) [] _` at any depth (not under another `every` over a read).
fn every_over(p: &Pred, z: ReadId) -> bool {
    match p {
        Pred::Every { items, joins, body } => {
            let here = joins.is_empty() && matches!(items, Items::Source { s: ReadSource::Top { read } } if *read == z);
            here || every_over(body, z)
        }
        Pred::Not { p } => every_over(p, z),
        Pred::And { ps } | Pred::Or { ps } => ps.iter().any(|p| every_over(p, z)),
        Pred::Cmp { l, r, .. } => val_has_every(l, z) || val_has_every(r, z),
        Pred::Found { source } | Pred::CountAtLeast { source, .. } => source_has_every(source, z),
        Pred::Follow { key, when, .. } => val_has_every(key, z) || every_over(when, z),
        _ => false,
    }
}

fn val_has_every(v: &Val, z: ReadId) -> bool {
    match v {
        Val::Ite { cond, t, f } => every_over(cond, z) || val_has_every(t, z) || val_has_every(f, z),
        Val::Bin { l, r, .. } => val_has_every(l, z) || val_has_every(r, z),
        Val::Apply { args, .. } => args.iter().any(|a| val_has_every(a, z)),
        Val::Among { v, .. } => val_has_every(v, z),
        Val::ListFold { joins, body, extra, .. } => {
            joins.iter().any(|j| source_has_every(&j.source, z) || j.on.iter().any(|(_, v)| val_has_every(v, z)))
                || val_has_every(body, z)
                || extra.iter().any(|v| val_has_every(v, z))
        }
        _ => false,
    }
}

fn source_has_every(s: &ReadSource, z: ReadId) -> bool {
    matches!(s, ReadSource::Query { q } if query_has_every(q, z))
}

fn query_has_every(q: &Query, z: ReadId) -> bool {
    match q {
        Query::Scan { when, .. } => when.as_deref().is_some_and(|p| every_over(p, z)),
        Query::Limit { inner, .. } => query_has_every(inner, z),
        Query::Filter { inner, when } => query_has_every(inner, z) || every_over(when, z),
        Query::AsWritten { inner, .. } => query_has_every(inner, z),
    }
}

fn writes_iterate(ws: &[Write], z: ReadId) -> bool {
    ws.iter().any(|w| match w {
        Write::Each { items, joins, cond, body } => {
            (joins.is_empty() && matches!(items, Items::Source { s: ReadSource::Top { read } } if *read == z))
                || cond.as_ref().is_some_and(|c| every_over(c, z))
                || writes_iterate(body, z)
        }
        Write::When { cond, body } => every_over(cond, z) || writes_iterate(body, z),
        Write::WhereOp { query, .. } => query_has_every(query, z),
        _ => false,
    })
}

// --------------------------------------------------------------------------- 3: Lean's, over the
// deed with its marks in place
// ---------------------------------------------------------------------------

fn arena_of_kind(d: &Design, kind: i64) -> Option<i64> {
    d.kinds.iter().find(|k| k.kind == kind).map(|k| k.arena)
}

fn is_proposal(dd: &Deed, z: ReadId) -> bool {
    dd.reads.get(z as usize).is_some_and(|r| r.proposal)
}

fn any_proposal(dd: &Deed, rs: &BTreeSet<ReadId>) -> bool {
    rs.iter().any(|z| is_proposal(dd, *z))
}

fn well_formed(d: &Design, j: usize) -> bool {
    let dd = &d.deeds[j];
    // (a) +(e) for each read
    for (z, r) in dd.reads.iter().enumerate() {
        if r.proposal {
            if !shape_ok(r) || !fields_fixed(d, dd, z as ReadId, r.kind) {
                return false;
            }
        } else if any_proposal(dd, &read_kind_reads(&r.spec)) {
            return false;
        }
    }
    if !protections_ok(dd) {
        return false;
    }
    // `dependent`
    if dd.staged.iter().any(|s| staged_has_proposal(dd, s)) {
        return false;
    }
    // `validations`
    if dd.notes.iter().any(|(_, v)| any_proposal(dd, &mithaq_ir::reads_of_val(v))) {
        return false;
    }
    // `compensatable`
    if dd.before.iter().any(|b| before_has_proposal(dd, b)) {
        return false;
    }
    if !dd.premises.iter().all(|p| pred_ok(dd, &p.holds)) {
        return false;
    }
    if !writes_ok(dd, &dd.writes) || !writes_ok(dd, &dd.owed) {
        return false;
    }
    // payloads
    if !payloads_ok(d, dd, &dd.payload) {
        return false;
    }
    // cases
    dd.cases.iter().all(|c| {
        !any_proposal(dd, &mithaq_ir::reads_of_pred(&c.when))
            && writes_ok(dd, &c.writes)
            && c.owed.as_deref().is_none_or(|ws| writes_ok(dd, ws))
            && c.before.as_deref().is_none_or(|bs| !bs.iter().any(|b| before_has_proposal(dd, b)))
            && payloads_ok(d, dd, &c.payload)
    })
}

fn shape_ok(r: &mithaq_ir::Read) -> bool {
    match &r.spec {
        ReadKind::Select { q } => mithaq_ir::reads_of_query(q).is_empty(),
        ReadKind::ByKey { .. } => false,
    }
}

fn read_kind_reads(spec: &ReadKind) -> BTreeSet<ReadId> {
    match spec {
        ReadKind::ByKey { key } => mithaq_ir::reads_of_val(key),
        ReadKind::Select { q } => mithaq_ir::reads_of_query(q),
    }
}

fn before_has_proposal(dd: &Deed, b: &mithaq_ir::BeforeMsg) -> bool {
    bundle_reads(b).iter().any(|z| is_proposal(dd, *z))
}

fn staged_has_proposal(dd: &Deed, s: &mithaq_ir::Staged) -> bool {
    if let Some(v) = &s.source {
        return any_proposal(dd, &mithaq_ir::reads_of_val(v));
    }
    if is_proposal(dd, s.read) {
        return true;
    }
    match &s.pick {
        None => false,
        Some(mithaq_ir::PickOp::Order(mithaq_ir::OrderStatisticOp::Nth { index })) => {
            any_proposal(dd, &mithaq_ir::reads_of_val(index))
        }
        Some(mithaq_ir::PickOp::Aggregate(agg)) => match agg {
            mithaq_ir::AggregateOp::Count
            | mithaq_ir::AggregateOp::Sum { .. }
            | mithaq_ir::AggregateOp::Max { .. }
            | mithaq_ir::AggregateOp::Min { .. } => false,
            mithaq_ir::AggregateOp::SumJoined { joins, body } => {
                any_proposal(dd, &mithaq_ir::reads_of_val(body))
                    || joins.iter().any(|j| {
                        let src_hit = match &j.source {
                            ReadSource::Top { read } => is_proposal(dd, *read),
                            ReadSource::Query { q } => any_proposal(dd, &mithaq_ir::reads_of_query(q)),
                        };
                        src_hit || j.on.iter().any(|(_, v)| any_proposal(dd, &mithaq_ir::reads_of_val(v)))
                    })
            }
        },
    }
}

fn bundle_reads(b: &mithaq_ir::BeforeMsg) -> BTreeSet<ReadId> {
    let mut out = BTreeSet::new();
    for w in &b.writes {
        out.extend(mithaq_ir::reads_of_write(w));
    }
    for (_, v) in &b.notes {
        out.extend(mithaq_ir::reads_of_val(v));
    }
    out
}

fn claim_reads(c: &Claim) -> BTreeSet<ReadId> {
    let mut out = BTreeSet::new();
    match &c.owner {
        ClaimOwner::Values { vals } => {
            for v in vals {
                out.extend(mithaq_ir::reads_of_val(v));
            }
        }
        ClaimOwner::PerRow { read, vals } => {
            out.insert(*read);
            for v in vals {
                out.extend(mithaq_ir::reads_of_val(v));
            }
        }
        ClaimOwner::GroupOf { key, set, .. } => {
            out.extend(mithaq_ir::reads_of_val(key));
            for (_, v) in set {
                out.extend(mithaq_ir::reads_of_val(v));
            }
        }
        ClaimOwner::GroupOfTarget { set, .. } => {
            for (_, v) in set {
                out.extend(mithaq_ir::reads_of_val(v));
            }
        }
        ClaimOwner::PerItem { .. } | ClaimOwner::Selected { .. } | ClaimOwner::GroupOfWhere { .. } => {}
    }
    out
}

fn protections_ok(dd: &Deed) -> bool {
    for (c, _) in dd.protections.all_claims() {
        if any_proposal(dd, &claim_reads(c)) {
            return false;
        }
        if let ClaimOwner::PerRow { read, .. } = &c.owner {
            if is_proposal(dd, *read) {
                return false;
            }
        }
    }
    for c in &dd.protections.optimistic {
        match c {
            OptimisticCheck::RowCas { read, .. } => {
                if is_proposal(dd, *read) {
                    return false;
                }
            }
            OptimisticCheck::LeaseCheck(cl) => {
                if any_proposal(dd, &claim_reads(cl)) {
                    return false;
                }
            }
            // a scan's `at` is a pointer into the deed: not resolved, so not claimed
            OptimisticCheck::ReadsSnapshot { scans } => {
                if !scans.is_empty() {
                    return false;
                }
            }
        }
    }
    true
}

fn pred_ok(dd: &Deed, p: &Pred) -> bool {
    if !any_proposal(dd, &mithaq_ir::reads_of_pred(p)) {
        return true;
    }
    match p {
        Pred::Every { items, joins, body } => {
            joins.is_empty()
                && matches!(items, Items::Source { s: ReadSource::Top { read } } if is_proposal(dd, *read))
                && !any_proposal(dd, &mithaq_ir::reads_of_pred(body))
        }
        _ => false,
    }
}

fn writes_ok(dd: &Deed, ws: &[Write]) -> bool {
    ws.iter().all(|w| match w {
        Write::Each { items, joins, cond, body } => {
            let proposal = joins.is_empty()
                && matches!(items, Items::Source { s: ReadSource::Top { read } } if is_proposal(dd, *read));
            if proposal {
                cond.as_ref().is_none_or(|c| !any_proposal(dd, &mithaq_ir::reads_of_pred(c)))
                    && !any_proposal(dd, &write_list_reads(body))
            } else {
                !any_proposal(dd, &mithaq_ir::reads_of_write(w))
            }
        }
        Write::When { cond, body } => {
            !any_proposal(dd, &mithaq_ir::reads_of_pred(cond)) && writes_ok(dd, body)
        }
        other => !any_proposal(dd, &mithaq_ir::reads_of_write(other)),
    })
}

fn write_list_reads(ws: &[Write]) -> BTreeSet<ReadId> {
    let mut out = BTreeSet::new();
    for w in ws {
        out.extend(mithaq_ir::reads_of_write(w));
    }
    out
}

fn payloads_ok(d: &Design, dd: &Deed, ps: &[Val]) -> bool {
    ps.iter().enumerate().all(|(x, v)| {
        tolerated(d, dd, x) || !any_proposal(dd, &mithaq_ir::reads_of_val(v))
    })
}

fn tolerated(d: &Design, dd: &Deed, x: usize) -> bool {
    d.windows.is_some() && d.payload.iter().any(|g| g.perm == dd.permission && g.field == x as i64)
}

// ---------------------------------------------------------------------------(e): the fields of a
// proposal read, key (`-1`) or fixed
// ---------------------------------------------------------------------------

fn kind_fixed(d: &Design, kind: i64, f: FieldId) -> bool {
    if f < 0 {
        return true;
    }
    match d.kinds.iter().find(|k| k.kind == kind) {
        Some(k) => !(k.raise.contains(&f) || k.lower.contains(&f) || k.clear.contains(&f) || k.fill.contains(&f)),
        None => false,
    }
}

fn fields_fixed(d: &Design, dd: &Deed, z: ReadId, kind: i64) -> bool {
    let mut used: Vec<(ReadId, FieldId)> = Vec::new();
    for p in &dd.premises {
        uses_pred(&p.holds, &mut Vec::new(), &mut used);
    }
    for w in dd.writes.iter().chain(&dd.owed) {
        uses_write(w, &mut Vec::new(), &mut used);
    }
    for c in &dd.cases {
        for w in c.writes.iter().chain(c.owed.iter().flatten()) {
            uses_write(w, &mut Vec::new(), &mut used);
        }
    }
    // a proposal read must be used by the shape the marking rests on; Lean's
    // `fieldsOfRead` is `some` only then, and the deed-wide checks above ensure the shapes
    used.iter().filter(|(r, _)| *r == z).all(|(_, f)| kind_fixed(d, kind, *f))
}

/// Every `(read, field)` a predicate reads, with the `every`/`each`/scan bindings in scope
/// (`depth` 0 is the innermost binding, as `Atom::Slot` counts).
fn uses_pred(p: &Pred, bind: &mut Vec<Option<ReadId>>, out: &mut Vec<(ReadId, FieldId)>) {
    match p {
        Pred::Cmp { l, op: _, r } => {
            uses_val(l, bind, out);
            uses_val(r, bind, out);
        }
        Pred::Holds { a } => uses_atom(a, bind, out),
        Pred::InList { v, .. } => uses_val(v, bind, out),
        Pred::InTuple { pairs, .. } => {
            for (v, _) in pairs {
                uses_val(v, bind, out);
            }
        }
        Pred::Not { p } => uses_pred(p, bind, out),
        Pred::And { ps } | Pred::Or { ps } => {
            for p in ps {
                uses_pred(p, bind, out);
            }
        }
        Pred::Found { source } | Pred::CountAtLeast { source, .. } => uses_source(source, bind, out),
        Pred::Follow { key, when, .. } => {
            uses_val(key, bind, out);
            bind.push(None);
            uses_pred(when, bind, out);
            bind.pop();
        }
        Pred::Diffs { key, terms, .. } => {
            uses_val(key, bind, out);
            for t in terms {
                if let mithaq_ir::DiffTerm::Val { v } = t {
                    uses_val(v, bind, out);
                }
            }
        }
        Pred::Unmarked { .. } => {}
        Pred::Every { items, joins, body } => {
            let bound = match items {
                Items::Source { s: ReadSource::Top { read } } => Some(*read),
                _ => None,
            };
            if let Items::Source { s } = items {
                uses_source(s, bind, out);
            }
            for j in joins {
                for (_, v) in &j.on {
                    uses_val(v, bind, out);
                }
                uses_source(&j.source, bind, out);
            }
            bind.push(bound);
            uses_pred(body, bind, out);
            bind.pop();
        }
    }
}

fn uses_source(s: &ReadSource, bind: &mut Vec<Option<ReadId>>, out: &mut Vec<(ReadId, FieldId)>) {
    if let ReadSource::Query { q } = s {
        uses_query(q, bind, out);
    }
}

fn uses_query(q: &Query, bind: &mut Vec<Option<ReadId>>, out: &mut Vec<(ReadId, FieldId)>) {
    match q {
        Query::Scan { when, .. } => {
            // the scan's own record is the innermost binding: no declared read
            bind.push(None);
            if let Some(p) = when {
                uses_pred(p, bind, out);
            }
            bind.pop();
        }
        Query::Limit { inner, order, n } => {
            uses_query(inner, bind, out);
            for o in order {
                let _ = o;
            }
            uses_val(n, bind, out);
        }
        Query::Filter { inner, when } => {
            uses_query(inner, bind, out);
            bind.push(None);
            uses_pred(when, bind, out);
            bind.pop();
        }
        Query::AsWritten { inner, .. } => uses_query(inner, bind, out),
    }
}

fn uses_atom(a: &Atom, bind: &[Option<ReadId>], out: &mut Vec<(ReadId, FieldId)>) {
    match a {
        Atom::Fact { read, field } => out.push((*read, *field)),
        Atom::KeyOf { read } => out.push((*read, -1)),
        Atom::Slot { depth, field } => {
            let d = *depth as usize;
            if d < bind.len() {
                if let Some(r) = bind[bind.len() - 1 - d] {
                    out.push((r, *field));
                }
            }
        }
        Atom::Input { .. } | Atom::Old => {}
    }
}

fn uses_val(v: &Val, bind: &mut Vec<Option<ReadId>>, out: &mut Vec<(ReadId, FieldId)>) {
    match v {
        Val::Const { .. } => {}
        Val::Atom { a } | Val::Holds { a } => uses_atom(a, bind, out),
        Val::Bin { l, r, .. } => {
            uses_val(l, bind, out);
            uses_val(r, bind, out);
        }
        Val::Ite { cond, t, f } => {
            uses_pred(cond, bind, out);
            uses_val(t, bind, out);
            uses_val(f, bind, out);
        }
        Val::Apply { args, .. } => {
            for a in args {
                uses_val(a, bind, out);
            }
        }
        Val::InList { v, .. } => uses_val(v, bind, out),
        Val::OpaqueRead { reads, list, .. } => {
            for r in reads {
                out.push((*r, -1));
            }
            if list.is_some() {
                // its inputs are call fields, not read fields
            }
        }
        Val::OpaqueFold { sources, args, fields, .. } => {
            for a in args {
                uses_val(a, bind, out);
            }
            for s in sources {
                match s {
                    ReadSource::Top { read } => {
                        if let Some(fs) = fields {
                            for f in fs {
                                out.push((*read, *f));
                            }
                        } else {
                            out.push((*read, -1));
                        }
                    }
                    ReadSource::Query { q } => uses_query(q, bind, out),
                }
            }
        }
        Val::OrderStatistic { source, field, .. } | Val::Aggregate { source, field, .. } => {
            if let ReadSource::Top { read } = source {
                out.push((*read, field.unwrap_or(-1)));
            } else {
                uses_source(source, bind, out);
            }
        }
        Val::Among { source, v } => {
            if let ReadSource::Top { read } = source {
                out.push((*read, -1));
            } else {
                uses_source(source, bind, out);
            }
            uses_val(v, bind, out);
        }
        Val::ListFold { joins, body, extra, .. } => {
            bind.push(None);
            for j in joins {
                uses_source(&j.source, bind, out);
                for (_, v) in &j.on {
                    uses_val(v, bind, out);
                }
                bind.push(None);
            }
            uses_val(body, bind, out);
            for v in extra {
                uses_val(v, bind, out);
            }
            for _ in 0..=joins.len() {
                bind.pop();
            }
        }
        Val::Carries { read, field, .. } => out.push((*read, field.unwrap_or(-1))),
    }
}

fn uses_write(w: &Write, bind: &mut Vec<Option<ReadId>>, out: &mut Vec<(ReadId, FieldId)>) {
    match w {
        Write::Insert { key, fields, .. } => {
            uses_val(key, bind, out);
            for (_, v) in fields {
                uses_val(v, bind, out);
            }
        }
        Write::Set { key, mode, if_absent, .. } => {
            uses_val(key, bind, out);
            let val = match mode {
                mithaq_ir::UpdateMode::Fixed { val, .. }
                | mithaq_ir::UpdateMode::Live { val }
                | mithaq_ir::UpdateMode::ValueCas { val, .. } => val,
            };
            uses_val(val, bind, out);
            if let Some(fs) = if_absent {
                for (_, v) in fs {
                    uses_val(v, bind, out);
                }
            }
        }
        Write::Delete { key, .. } | Write::Unset { key, .. } => uses_val(key, bind, out),
        Write::Fill { key, val, .. } => {
            uses_val(key, bind, out);
            uses_val(val, bind, out);
        }
        Write::WhereOp { query, action } => {
            uses_query(query, bind, out);
            if let mithaq_ir::WhereAction::Set { val, .. } = action {
                uses_val(val, bind, out);
            }
        }
        Write::When { cond, body } => {
            uses_pred(cond, bind, out);
            for w in body {
                uses_write(w, bind, out);
            }
        }
        Write::Each { items, joins, cond, body } => {
            let bound = match items {
                Items::Source { s: ReadSource::Top { read } } => Some(*read),
                _ => None,
            };
            if let Items::Source { s } = items {
                uses_source(s, bind, out);
            }
            for j in joins {
                uses_source(&j.source, bind, out);
                for (_, v) in &j.on {
                    uses_val(v, bind, out);
                }
            }
            if let Some(c) = cond {
                uses_pred(c, bind, out);
            }
            bind.push(bound);
            for w in body {
                uses_write(w, bind, out);
            }
            bind.pop();
        }
        Write::Message { payload, .. } => {
            for (_, v) in payload {
                uses_val(v, bind, out);
            }
        }
        Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use mithaq_ir::{Deed, Kind, PermId, Read, ReadSource};

    /// A design with one deed in arena 0, a second arena 1 holding kind 20.
    fn design(reads: Vec<Read>, premises: Vec<Pred>, writes: Vec<Write>) -> Design {
        let mut d = Design::empty(0, 0);
        d.kinds = vec![
            Kind {
                kind: 10,
                arena: 0,
                fields: vec![0, 1, 2],
                arrive: false,
                leave: true,
                raise: Vec::new(),
                lower: Vec::new(),
                optional: Vec::new(),
                clear: Vec::new(),
                fill: Vec::new(),
                groupings: Vec::new(),
                message: false,
                ids: None,
                uniques: Vec::new(),
            },
            Kind {
                kind: 20,
                arena: 1,
                fields: vec![0, 1, 2, 3],
                arrive: true,
                leave: true,
                raise: Vec::new(),
                lower: Vec::new(),
                optional: Vec::new(),
                clear: Vec::new(),
                fill: Vec::new(),
                groupings: Vec::new(),
                message: false,
                ids: None,
                uniques: Vec::new(),
            },
        ];
        d.arenas = Vec::new();
        d.deeds = vec![Deed {
            permission: 1 as PermId,
            claimed: true,
            decides_in: 0,
            protections: Default::default(),
            reads,
            premises: premises.into_iter().map(|holds| mithaq_ir::Premise { holds, code: 1 }).collect(),
            writes,
            payload: Vec::new(),
            notes: Vec::new(),
            staged: Vec::new(),
            cases: Vec::new(),
            before: Vec::new(),
            owed: Vec::new(),
            marks: Vec::new(),
            sagas: Vec::new(),
            ends: None,
            key: None,
        }];
        d
    }

    fn select(kind: i64) -> Read {
        Read { kind, spec: ReadKind::Select { q: Query::Scan { kind, when: None } }, proposal: false }
    }

    /// `every (top z) [] (slot 0 -1 == 0)`: the row's key, a body that references no read.
    fn every(z: ReadId) -> Pred {
        Pred::Every {
            items: Items::Source { s: ReadSource::Top { read: z } },
            joins: Vec::new(),
            body: Box::new(Pred::Cmp {
                l: Box::new(Val::Atom { a: Atom::Slot { depth: 0, field: -1 } }),
                op: mithaq_ir::CmpOp::Eq,
                r: Box::new(Val::constant(0)),
            }),
        }
    }

    #[test]
    fn cross_arena_select_iterated_is_marked() {
        let mut d = design(
            vec![select(20)],
            vec![every(0)],
            vec![Write::Each {
                items: Items::Source { s: ReadSource::Top { read: 0 } },
                joins: Vec::new(),
                cond: None,
                body: vec![Write::Delete {
                    kind: 20,
                    key: Val::Atom { a: Atom::Slot { depth: 0, field: -1 } },
                    if_present: true,
                }],
            }],
        );
        apply("test", &mut d);
        assert!(d.deeds[0].reads[0].proposal);
    }

    #[test]
    fn deciding_arena_read_stays_false() {
        let mut d = design(vec![select(10)], vec![every(0)], Vec::new());
        apply("test", &mut d);
        assert!(!d.deeds[0].reads[0].proposal);
    }

    #[test]
    fn payload_only_read_stays_false() {
        let mut d = design(vec![select(20)], Vec::new(), Vec::new());
        d.deeds[0].payload = vec![Val::Aggregate {
            source: ReadSource::Top { read: 0 },
            op: mithaq_ir::AggregateOp::Count,
            field: None,
        }];
        apply("test", &mut d);
        assert!(!d.deeds[0].reads[0].proposal);
    }

    #[test]
    fn locked_read_stays_false() {
        let mut d = design(vec![select(20)], vec![every(0)], Vec::new());
        d.deeds[0].protections.pessimistic = vec![Claim {
            arena: 1,
            kind: 20,
            grouping: 1,
            owner: ClaimOwner::PerRow { read: 0, vals: Vec::new() },
            shared: false,
            fields: None,
            intent: false,
        }];
        apply("test", &mut d);
        assert!(!d.deeds[0].reads[0].proposal);
    }

    #[test]
    fn mutable_field_use_stays_false() {
        let mut d = design(
            vec![select(20)],
            vec![Pred::Every {
                items: Items::Source { s: ReadSource::Top { read: 0 } },
                joins: Vec::new(),
                body: Box::new(Pred::Cmp {
                    l: Box::new(Val::Atom { a: Atom::Slot { depth: 0, field: 2 } }),
                    op: mithaq_ir::CmpOp::Eq,
                    r: Box::new(Val::constant(1)),
                }),
            }],
            Vec::new(),
        );
        d.kinds[1].raise = vec![2];
        apply("test", &mut d);
        assert!(!d.deeds[0].reads[0].proposal);
    }

    #[test]
    fn list_fold_extra_and_join_source_are_walked() {
        let list = mithaq_ir::ListSpec { count: 0, base: 100, width: 1 };
        let fold_with_extra = Val::ListFold {
            list: list.clone(),
            joins: vec![mithaq_ir::Join {
                source: ReadSource::Query {
                    q: Box::new(Query::scan(
                        20,
                        Some(Pred::Cmp {
                            l: Box::new(Val::fact(0, 1)),
                            op: mithaq_ir::CmpOp::Eq,
                            r: Box::new(Val::constant(1)),
                        }),
                    )),
                },
                on: vec![],
            }],
            body: Box::new(Val::constant(0)),
            summary: None,
            extra: vec![Val::fact(1, 2)],
        };
        let mut out = Vec::new();
        uses_val(&fold_with_extra, &mut Vec::new(), &mut out);
        assert!(out.contains(&(0, 1)), "expected join source read use (0, 1), got: {out:?}");
        assert!(out.contains(&(1, 2)), "expected extra read use (1, 2), got: {out:?}");

        let fold_with_every_in_extra = Val::ListFold {
            list,
            joins: vec![],
            body: Box::new(Val::constant(0)),
            summary: None,
            extra: vec![Val::Ite {
                cond: Box::new(every(0)),
                t: Box::new(Val::constant(1)),
                f: Box::new(Val::constant(0)),
            }],
        };
        assert!(val_has_every(&fold_with_every_in_extra, 0));
    }

    /// Regression tests for R2-P1-9:
    /// 1. `Staged` with `source: Some(..)` ignores dummy `read: 0`, and `source: None` inspects `pick`.
    /// 2. `fields_fixed` walks `cases[i].writes` and `cases[i].owed`.
    /// 3. `Follow`, `Filter`, and `ListFold` push binder frames so inner `Slot { depth: 0 }` is
    ///    not misattributed to an enclosing proposal read.
    #[test]
    fn staged_cases_and_inner_binders_are_checked_precisely() {
        // 1a. A `source`-form `Staged` entry with dummy `read: 0` must not block proposal read 0.
        let mut d = design(vec![select(20)], vec![every(0)], Vec::new());
        d.deeds[0].staged.push(mithaq_ir::Staged {
            input: 99,
            read: 0,
            field: 0,
            pick: None,
            source: Some(Val::constant(7)),
        });
        apply("test", &mut d);
        assert!(d.deeds[0].reads[0].proposal, "source-form Staged should ignore dummy read: 0");

        // 1b. A field-form `Staged` entry whose `pick` (`Nth { index }`) references proposal read 0
        // must block proposal marking.
        let mut d2 = design(vec![select(20), select(10)], vec![every(0)], Vec::new());
        d2.deeds[0].staged.push(mithaq_ir::Staged {
            input: 99,
            read: 1,
            field: 0,
            pick: Some(mithaq_ir::PickOp::Order(mithaq_ir::OrderStatisticOp::Nth {
                index: Box::new(Val::fact(0, 1)),
            })),
            source: None,
        });
        apply("test", &mut d2);
        assert!(!d2.deeds[0].reads[0].proposal, "pick index mentioning proposal read must block marking");

        // 2. Mutable field of proposal read used inside `cases[0].writes` must stay unmarked.
        let mut d3 = design(vec![select(20)], vec![], vec![]);
        d3.kinds[1].raise = vec![2];
        d3.deeds[0].cases.push(mithaq_ir::DeedCase {
            when: Pred::Cmp { l: Box::new(Val::input(0)), op: mithaq_ir::CmpOp::Eq, r: Box::new(Val::constant(1)) },
            writes: vec![Write::Each {
                items: Items::Source { s: ReadSource::Top { read: 0 } },
                joins: vec![],
                cond: None,
                body: vec![Write::Insert {
                    kind: 10,
                    key: Val::slot(0, 0),
                    fields: vec![(1, Val::slot(0, 2))],
                    on_conflict: mithaq_ir::InsertConflict::Refuse,
                }],
            }],
            payload: vec![],
            before: None,
            owed: None,
            sagas: vec![],
            ends: None,
        });
        apply("test", &mut d3);
        assert!(!d3.deeds[0].reads[0].proposal, "mutable field used in cases[0].writes must block marking");

        // 3. Inside `Every` over proposal read 0, inner `Follow`, `Filter`, and `ListFold` bind
        // their own `Slot { depth: 0 }`; field 2 (mutable on kind 20) at depth 0 inside those
        // binders belongs to the inner binder, NOT proposal read 0!
        let mut out = Vec::new();
        let mut bind = vec![Some(0u64)];
        let follow = Pred::Follow {
            kind: 10,
            key: Box::new(Val::slot(0, 0)), // outer proposal read 0, field 0
            when: Box::new(Pred::Cmp {
                l: Box::new(Val::slot(0, 2)), // inner followed record, NOT read 0!
                op: mithaq_ir::CmpOp::Eq,
                r: Box::new(Val::slot(1, 0)), // outer proposal read 0, field 0
            }),
        };
        uses_pred(&follow, &mut bind, &mut out);
        assert!(!out.contains(&(0, 2)), "Follow inner slot(0, 2) must not be attributed to read 0: {out:?}");
        assert!(out.contains(&(0, 0)));

        out.clear();
        let filter = Query::Filter {
            inner: Box::new(Query::scan(10, None)),
            when: Box::new(Pred::Cmp {
                l: Box::new(Val::slot(0, 2)), // inner filtered row
                op: mithaq_ir::CmpOp::Eq,
                r: Box::new(Val::constant(1)),
            }),
        };
        uses_query(&filter, &mut bind, &mut out);
        assert!(!out.contains(&(0, 2)), "Filter inner slot(0, 2) must not be attributed to read 0: {out:?}");

        out.clear();
        let fold = Val::ListFold {
            list: mithaq_ir::ListSpec { count: 0, base: 100, width: 1 },
            joins: vec![],
            body: Box::new(Val::slot(0, 2)), // list item slot(0, 2)
            summary: None,
            extra: vec![],
        };
        uses_val(&fold, &mut bind, &mut out);
        assert!(!out.contains(&(0, 2)), "ListFold body slot(0, 2) must not be attributed to read 0: {out:?}");
    }
}
