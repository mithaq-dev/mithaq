//! A deed deciding in an outside store that replaces, at the version it read, the one record it
//! read: the store's version match is the deed's read-set validation (`readSetValidation`).
//!
//! T1 the deed reads `File` at `k`, version v1; T2 another writer replaces it (v2); T3 the deed's
//! replace names v1, and the store refuses it (`VersionMismatch`): nothing lands. So where the
//! deed lands, the record stands as it read it, which is what `readSetValidation` asks (Lean
//! `validatedByItsReads`). The runtime sends that version (`mithaq_runtime::cx::land_fake`, where
//! the adapter's offer has the clause `VersionMismatch`).
//!
//! Credited only where all of these hold, in the deed's export:
//!
//! - it decides in an arena whose keeper has the clause `VersionMismatch` and no conditional
//!   landing of its own ([`versions_only`]): an outside store declared `version_match`;
//! - it reads exactly one record, by key, of that arena;
//! - every write of every path (its writes and each case's) is a plain `set` of a field of that
//!   record, at the key it read: one replace, landed whole or not at all;
//! - it sends, stages, marks and notes nothing.
//!
//! Every deed's locks in such an arena are dropped: the store takes none, and the runtime never
//! took them. Every other deed deciding in such an arena loses its `readSetValidation`, so the
//! checker judges it with neither a lock nor a validation: a delete (no conditional delete), two
//! records, a selection, a write the read does not name are each refused.
//!
//! ponytail: one read, one record replaced. Several records would need every replace to land
//! together, which an object store does not do; widen only with a store that does.

use mithaq_ir::{ArenaId, Atom, Deed, Design, OnRejection, OptimisticCheck, ReadKind, SagaVersion, SetOp, UpdateMode, Val, Write};

use crate::export::env::SharedIds;
use crate::{Deployment, Need, Offer};

/// An outside store's offer whose only optimistic means is its version match: the clause
/// `VersionMismatch`, and no conditional landing (a database's own re-check) beside it.
pub fn versions_only(offer: &Offer) -> bool {
    offer.clauses.iter().any(|c| c.code == "VersionMismatch") && !offer.realizes.contains_key(&Need::ConditionalLanding)
}

/// The arenas of `dep` kept by a store [`versions_only`].
fn arenas(dep: &Deployment, shared: &SharedIds) -> Vec<ArenaId> {
    shared.arenas.iter().filter(|(n, _)| dep.keepers.get(n.as_str()).is_some_and(|k| versions_only(&k.offer))).map(|(_, &id)| id).collect()
}

/// Is `d` the one shape credited (the module's list)?
pub fn replaces_what_it_read(design: &Design, d: &Deed) -> bool {
    let [read] = &d.reads[..] else { return false };
    let ReadKind::ByKey { key } = &read.spec else { return false };
    let in_arena = design.kinds.iter().any(|k| k.kind == read.kind && k.arena == d.decides_in);
    let plain_set = |w: &Write| matches!(w, Write::Set { kind, key: at, mode: UpdateMode::Fixed { op: SetOp::Assign, .. }, if_absent: None, .. } if *kind == read.kind && at == key);
    let quiet = d.owed.is_empty() && d.before.is_empty() && d.sagas.is_empty() && d.ends.is_none() && d.marks.is_empty() && d.staged.is_empty() && d.notes.is_empty();
    let cases_quiet = d.cases.iter().all(|c| c.writes.iter().all(plain_set) && c.owed.as_ref().is_none_or(Vec::is_empty) && c.before.as_ref().is_none_or(Vec::is_empty) && c.sagas.is_empty() && c.ends.is_none());
    in_arena && quiet && d.writes.iter().all(plain_set) && cases_quiet
}

/// The pass: drops every deed's locks in such an arena (the store takes none, and the runtime
/// never took them), credits each deed of the shape that rests on its reads (its
/// `readSetValidation` kept), and takes `readSetValidation` from every other deed deciding in such
/// an arena. Returns the deeds credited.
pub fn apply(design: &mut Design, dep: &Deployment, shared: &SharedIds) -> Vec<usize> {
    let arenas = arenas(dep, shared);
    if arenas.is_empty() {
        return Vec::new();
    }
    let mut credited = Vec::new();
    for i in 0..design.deeds.len() {
        let d = &design.deeds[i];
        let decides_here = arenas.contains(&d.decides_in);
        let ok = decides_here && d.protections.optimistic.iter().any(|c| matches!(c, OptimisticCheck::ReadsSnapshot { .. })) && replaces_what_it_read(design, d);
        let d = &mut design.deeds[i];
        if d.protections.pessimistic.iter().any(|c| arenas.contains(&c.arena)) {
            d.protections.pessimistic.retain(|c| !arenas.contains(&c.arena));
            d.claimed = d.protections.all_claims().next().is_some();
        }
        if ok {
            credited.push(i);
        } else if decides_here {
            d.protections.optimistic.retain(|c| !matches!(c, OptimisticCheck::ReadsSnapshot { .. }));
        }
    }
    credited
}

/// Conditions each step that replaces, at the version read, a record its deed read on that
/// version (`ifVersion: r<z>.<v> key .<k>`). Only where all hold, else the saga is left as it is
/// (and the checker asks the step's values to be kept to the commit):
///
/// - the saga's step is a message (an outbox entry of the deed's own branch) to an arena whose
///   keeper has the clause `VersionMismatch` (`version_match`);
/// - the saga is undone on a rejection (`onRejection: compensate`);
/// - the message carries, in the field `version` of a kind of that arena, the field `version` of a
///   read `z` by key of that kind, and in some field the key `z` was read by.
///
/// The checker credits it only for a snapshot read (`Mithaq.Check.outboxVersionKeptAt`); the
/// relay then sends the replace at that version (`mithaq_runtime::relay::landing`).
pub fn condition_steps(design: &mut Design, dep: &Deployment, shared: &SharedIds) {
    let matching: Vec<ArenaId> = shared.arenas.iter().filter(|(n, _)| dep.keepers.get(n.as_str()).is_some_and(|k| k.offer.clauses.iter().any(|c| c.code == "VersionMismatch"))).map(|(_, &id)| id).collect();
    if matching.is_empty() {
        return;
    }
    let version_of = |kind| shared.kinds.iter().find(|(_, &id)| id == kind).and_then(|(name, _)| shared.field_id(name, "version"));
    let kinds = design.kinds.clone();
    for d in &mut design.deeds {
        let (reads, owed) = (&d.reads, &d.owed);
        for s in d.sagas.iter_mut().filter(|s| s.on_rejection == OnRejection::Compensate && s.if_version.is_none()) {
            let Some(Write::Message { arena, payload, .. }) = usize::try_from(s.outbox).ok().and_then(|x| owed.get(x)) else { continue };
            if !matching.contains(arena) {
                continue;
            }
            s.if_version = payload.iter().find_map(|(f, v)| {
                let Val::Atom { a: Atom::Fact { read: z, field } } = v else { return None };
                let read = reads.get(usize::try_from(*z).ok()?)?;
                let ReadKind::ByKey { key } = &read.spec else { return None };
                let in_arena = kinds.iter().any(|k| k.kind == read.kind && k.arena == *arena);
                let key_field = payload.iter().find(|(_, kv)| kv == key)?.0;
                (in_arena && field == f && version_of(read.kind) == Some(*field)).then_some(SagaVersion { read: *z, field: *field, key_field })
            });
        }
    }
}
