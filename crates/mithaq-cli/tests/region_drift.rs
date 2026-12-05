//! A region (`mithaq_planner::regions`) is decided once, on the traces: the store then takes no
//! lock of the kept kind (`Index::build` drops it from `watched` and `row_held`; `sql.rs` `kept`),
//! and the export (`export/parent_region.rs`) declares the same region and leaves the kept kind's
//! claims out. It used to decide again on the IR, keeping the claims where one write was not
//! restated: a lock of the kept kind the store never takes, more locks claimed than taken, which
//! an export must never do.
//!
//! Each catalog below is a holder keeping its notes, with one writer of a shape the IR test reads
//! differently from the trace test. For the whole design, the test lists where the traces found the region but the design does not declare it or still claims a
//! lock of the kept kind: none, since the export declares the traces' region (the store's) and
//! claims no lock of the kept kind.

use mithaq::prelude::*;
use mithaq_pg::prelude::*;
use mithaq_ir::Design;
use mithaq_planner::export::{export_whole, trace_and_index, whole_shared};

macro_rules! holder_and_notes {
    () => {
        #[store(keeper = postgres)]
        pub struct Records;

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        pub struct HolderId(pub String);

        #[kind(in = Records, stored_as = "holders")]
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Holder {
            #[key]
            pub id: HolderId,
        }

        #[derive(Stored, Clone, Debug, PartialEq, Eq)]
        #[stored(fresh)]
        pub struct NoteId(pub String);

        #[kind(in = Records, stored_as = "notes", ids = fresh)]
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Note {
            #[key]
            pub id: NoteId,
            #[owner]
            #[reference(to = Holder)]
            pub holder: HolderId,
            pub title: String,
            pub rank: i64,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
        pub enum Refuse {
            Taken,
            Gone,
        }

        #[derive(Request)]
        pub struct AddNote {
            pub holder: HolderId,
            pub note: NoteId,
            pub title: String,
        }

        /// The guarded reader: no note of the holder has the title.
        #[deed]
        pub fn add_note(world: &World<Records>, req: AddNote) -> Result<(), Refuse> {
            let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
            world.ensure(notes.filter(|n| n.title == req.title).is_empty(), Refuse::Taken)?;
            notes.insert(Note::new().id(req.note).title(req.title).rank(0));
            Ok(())
        }

        #[derive(Request)]
        pub struct DeleteNote {
            pub holder: HolderId,
            pub note: NoteId,
        }

        #[deed]
        pub fn delete_note(world: &World<Records>, req: DeleteNote) -> Result<(), Refuse> {
            let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
            let found = notes.get(req.note).ok_or(Refuse::Gone)?;
            world.delete(found);
            Ok(())
        }
    };
}

/// The base shape: a by-key title change of the holder's note.
mod plain {
    use super::*;
    holder_and_notes!();

    #[derive(Request)]
    pub struct Retitle {
        pub holder: HolderId,
        pub note: NoteId,
        pub title: String,
    }

    #[deed]
    pub fn retitle(world: &World<Records>, req: Retitle) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        let found = notes.get(req.note).ok_or(Refuse::Gone)?;
        world.update(found, |n| n.title.set(req.title));
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Holder, Note],
            deeds: [add_note, delete_note, retitle],
        }
    }
}

/// (A) A write of a function of the field's value at the commit (IR `UpdateMode::Live`):
/// `Kept::restate` rewrites only `Fixed` sets.
mod live_set {
    use super::*;
    holder_and_notes!();

    #[derive(Request)]
    pub struct Double {
        pub holder: HolderId,
        pub note: NoteId,
    }

    #[deed]
    pub fn double_rank(world: &World<Records>, req: Double) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        let found = notes.get(req.note).ok_or(Refuse::Gone)?;
        world.write(found.set_with(Note::rank, |r| r.clone() + r));
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Holder, Note],
            deeds: [add_note, delete_note, double_rank],
        }
    }
}

/// (B) One deed holding two holders and writing a note of each: as another deed's body it has
/// two owner locks, and `apply` restates a body's writes only where it has one.
mod two_owners {
    use super::*;
    holder_and_notes!();

    #[derive(Request)]
    pub struct Swap {
        pub a: HolderId,
        pub b: HolderId,
        pub note_a: NoteId,
        pub note_b: NoteId,
        pub title: String,
    }

    #[deed]
    pub fn retitle_two(world: &World<Records>, req: Swap) -> Result<(), Refuse> {
        let first = world.hold(Holder::key(req.a)).owned::<Note>();
        let second = world.hold(Holder::key(req.b)).owned::<Note>();
        let x = first.get(req.note_a).ok_or(Refuse::Gone)?;
        let y = second.get(req.note_b).ok_or(Refuse::Gone)?;
        world.update(x, |n| n.title.set(req.title.clone()));
        world.update(y, |n| n.title.set(req.title));
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Holder, Note],
            deeds: [add_note, delete_note, retitle_two],
        }
    }
}

/// (C) A write of every note of the holder whose value reads the note itself: the trace admits
/// it (`writes_ok`: a set by the record's own key), the IR keeps the `each` (`mentions_slot`).
mod each_reads_record {
    use super::*;
    holder_and_notes!();

    #[derive(Request)]
    pub struct Bump {
        pub holder: HolderId,
    }

    #[deed]
    pub fn bump_all(world: &World<Records>, req: Bump) -> Result<(), Refuse> {
        let notes = world.hold(Holder::key(req.holder)).owned::<Note>();
        notes.filter(|n| n.rank >= 0).for_each(|n| {
            let next = n.rank + 1;
            world.update(n, |m| m.rank.set(next));
        });
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Holder, Note],
            deeds: [add_note, delete_note, bump_all],
        }
    }
}

/// What one design says of the kept kind: whether it declares the region, and its claims on it.
fn kept_claims(design: &Design, child: Option<mithaq_ir::KindId>) -> (bool, usize) {
    let Some(c) = child else { return (false, 0) };
    let declared = design.pessimistic.regions.iter().any(|r| r.target_kind == c);
    let n = design.deeds.iter().map(|d| d.protections.pessimistic.iter().filter(|l| l.kind == c).count()).sum::<usize>()
        + design.others.iter().map(|b| b.protections.pessimistic.iter().filter(|l| l.kind == c).count()).sum::<usize>();
    (declared, n)
}

/// Every design of the catalog where the traces found the `Note` region: `(design, declared,
/// claims on Note)`; `None` where the traces found no region.
fn probe(cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> Option<Vec<(String, bool, usize)>> {
    cat.with_registry(|| {
        let (traces, ix) = trace_and_index(cat, dep);
        if !ix.regions.iter().any(|r| r.child == "Note" && r.parent == "Holder") {
            return None;
        }
        // the store's side (`sql.rs` reads these): no key lock, no `Note#row` hold, no selection
        // key lock of the kept kind
        assert!(!ix.watched.contains_key("Note") && !ix.row_held.contains("Note"), "the store keeps no lock of Note");
        let mut out = Vec::new();
        let (design, _) = export_whole(&ix, dep, &traces).expect("the whole design exports");
        let shared = whole_shared(&traces).expect("the whole design's numbering");
        let (d, n) = kept_claims(&design, shared.kinds.get("Note").copied());
        if let Some(c) = shared.kinds.get("Note") {
            for (l, t) in design.deeds.iter().zip(&traces).flat_map(|(d, t)| d.protections.pessimistic.iter().map(move |l| (l, t))).filter(|(l, _)| l.kind == *c) {
                eprintln!("  whole: {} claims {l:?}", t.name);
            }
        }
        out.push(("whole".into(), d, n));
        Some(out)
    })
}

/// The designs that keep the kept kind (no region declared, or a claim on it): `design (claims)`.
fn drift(name: &str, cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> Vec<String> {
    let designs = probe(cat, dep).unwrap_or_else(|| panic!("{name}: the traces find the region"));
    for (design, declared, claims) in &designs {
        eprintln!("{name}: {design}: region declared {declared}, claims on the kept kind {claims}");
    }
    designs.into_iter().filter(|(_, d, n)| !d || *n > 0).map(|(design, _, n)| format!("{design} ({n})")).collect()
}

#[test]
fn the_plain_region_is_declared_everywhere() {
    assert_eq!(drift("plain", &plain::Records::catalog(), &plain::Records::deployment()), Vec::<String>::new());
}

// The three shapes below drifted before the lock plan's Stage 3: `regions.rs` admitted the region
// (so `Index::build` dropped `Note` from `watched`/`row_held` and `sql.rs` takes no `Note` lock)
// while `parent_region::apply` found one IR write it did not restate and kept every `Note` claim,
// a lock id the store never takes. The region is now the traces' on both sides: every design
// declares it and claims no `Note` lock; a write the checker does not credit under the region is
// refused, never covered by a lock the store skips.

/// Each deed's verdict in the whole design (no refusal placed at it), then the whole design's:
/// `(id, accepted)`.
fn verdicts(cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> Option<Vec<(String, bool)>> {
    let checker = mithaq_cli::checker_path()?;
    let x = cat.with_registry(|| mithaq_cli::export(cat, dep)).expect("exports");
    let a = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, _) = mithaq_cli::refusals_by_deed(&a, x.deeds.len());
    let mut out: Vec<(String, bool)> = x.deeds.iter().zip(&by_deed).map(|(d, rs)| (d.clone(), rs.is_empty())).collect();
    out.push(("whole".into(), a["ok"] == serde_json::Value::Bool(true)));
    Some(out)
}

/// (A) `double_rank` sets `rank` to a function of its value at the commit (IR `Live`), a form
/// `Kept::restate` does not restate.
#[test]
fn a_live_set_keeps_no_lock_of_the_kept_kind() {
    let (cat, dep) = (live_set::Records::catalog(), live_set::Records::deployment());
    assert_eq!(drift("live_set", &cat, &dep), Vec::<String>::new());
    // before the plan, the whole design passed on a `Note` claim the store does not take; under
    // the region, every deed's read of its holder (precondition 0) is now refused `readNotLocked`
    if let Some(v) = verdicts(&cat, &dep) {
        let want: Vec<(String, bool)> = [("add_note", false), ("delete_note", false), ("double_rank", false), ("whole", false)].iter().map(|(d, ok)| (d.to_string(), *ok)).collect();
        assert_eq!(v, want);
    }
}

/// (B) `retitle_two` holds two holders: as `add_note`'s and `delete_note`'s body it has two owner
/// locks, and `apply` restates a body only where it has one.
#[test]
fn two_owners_keep_no_lock_of_the_kept_kind() {
    let (cat, dep) = (two_owners::Records::catalog(), two_owners::Records::deployment());
    assert_eq!(drift("two_owners", &cat, &dep), Vec::<String>::new());
    // every deed passes in the whole design, with no `Note` claim the store does not take
    if let Some(v) = verdicts(&cat, &dep) {
        let want: Vec<(String, bool)> = [("add_note", true), ("delete_note", true), ("retitle_two", true), ("whole", true)].iter().map(|(d, ok)| (d.to_string(), *ok)).collect();
        assert_eq!(v, want);
    }
}

/// (C) `bump_all` writes each note of the holder with a value read from the note: the trace admits
/// it (a set by the record's own key), the IR keeps the `each`.
#[test]
fn an_each_reading_its_record_keeps_no_lock_of_the_kept_kind() {
    let (cat, dep) = (each_reads_record::Records::catalog(), each_reads_record::Records::deployment());
    assert_eq!(drift("each_reads_record", &cat, &dep), Vec::<String>::new());
    // `bump_all` passes now that no `Note` claim stands beside the region; `add_note` and
    // `delete_note` decide on a holder read (precondition 0) `bump_all`'s writes leave unordered
    if let Some(v) = verdicts(&cat, &dep) {
        let want: Vec<(String, bool)> = [("add_note", false), ("delete_note", false), ("bump_all", true), ("whole", false)].iter().map(|(d, ok)| (d.to_string(), *ok)).collect();
        assert_eq!(v, want);
    }
}
