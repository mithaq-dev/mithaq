//! `world.snapshot` over a selection: the questions that read only the snapshot are its decision
//! (named `snapshot of <Kind> at <site>`, declared tolerated); a question that also reads another
//! record keeps its own name; `world.get` of the same selection declares nothing.

use mithaq::inspect::{trace_paths, Atom};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Yard;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupId(pub i64);
#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateId(pub i64);

#[kind(in = Yard, stored_as = "cleanups")]
pub struct Cleanup {
    #[key]
    pub id: CleanupId,
    pub tag: String,
    pub rank: i64,
    pub done_at: Option<i64>,
}

#[kind(in = Yard, stored_as = "gates")]
pub struct Gate {
    #[key]
    pub id: GateId,
    pub limit: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Owed,
    Busy,
    NoGate,
}

#[derive(Request)]
pub struct Sweep {
    pub tag: String,
    pub gate: GateId,
}

#[deed]
pub fn by_snapshot(world: &World<Yard>, req: Sweep) -> Result<(), Refuse> {
    let owed = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()), "an idempotent sweep");
    if owed.any(|r| r.tag == req.tag) {
        return Err(Refuse::Owed);
    }
    world.ensure(owed.len() < 3, Refuse::Busy)?;
    // reads the gate too: protected as usual
    let gate = world.require(Gate::key(req.gate), Refuse::NoGate)?;
    world.ensure(owed.len() < gate.limit, Refuse::Busy)?;
    Ok(())
}

#[deed]
pub fn by_get(world: &World<Yard>, req: Sweep) -> Result<(), Refuse> {
    let owed = world.get(Cleanup::filter(|r| r.done_at.is_none()));
    if owed.any(|r| r.tag == req.tag) {
        return Err(Refuse::Owed);
    }
    world.ensure(owed.len() < 3, Refuse::Busy)?;
    let gate = world.require(Gate::key(req.gate), Refuse::NoGate)?;
    world.ensure(owed.len() < gate.limit, Refuse::Busy)?;
    Ok(())
}

app! {
    pub Yard {
        kinds: [Cleanup, Gate],
        deeds: [by_snapshot, by_get],
    }
}

/// Each question of the trace that reads a `Cleanup` selection: whether it also reads a `Gate`,
/// and its name; plus each declared anomaly's `(precondition, kinds)`.
fn questions<D: mithaq::Deed>() -> (Vec<(bool, Option<String>)>, Vec<(&'static str, &'static [&'static str])>) {
    Yard::catalog().with_registry(|| {
        let t = trace_paths::<D>(64);
        let mut out = vec![];
        for a in t.paths.iter().flat_map(|p| &p.asked) {
            let text = format!("{:?}", a.atom);
            if text.contains("Cleanup") && !out.iter().any(|(t, ..): &(String, bool, Option<String>)| *t == text) {
                out.push((text.clone(), text.contains("Gate") || matches!(a.atom, Atom::Exists { .. }), a.label.clone()));
            }
        }
        (out.into_iter().map(|(_, g, l)| (g, l)).collect(), t.anomalies.iter().map(|g| (g.precondition, g.kinds)).collect())
    })
}

#[test]
fn a_question_on_the_snapshot_alone_is_its_decision() {
    let (qs, gaps) = questions::<by_snapshot>();
    // `any`, `len() < 3`, and `len() < gate.limit`
    assert_eq!(qs.len(), 3, "{qs:?}");
    for (reads_gate, label) in &qs {
        let lbl = label.as_deref().unwrap_or("");
        assert!(lbl.starts_with(mithaq::SNAPSHOT), "every question over the snapshot names it: {qs:?}");
        // a mixed-record decision (`len() < gate.limit`) is tagged with the snapshot's kind only
        assert_eq!(lbl.ends_with(" [Cleanup]"), *reads_gate, "{qs:?}");
    }
    // pure-snapshot tolerance (`kinds: &[]`) + per-kind tolerance (`kinds: &["Cleanup"]`, keeping `Gate` protected)
    assert_eq!(gaps.len(), 2, "{gaps:?}");
    assert!(gaps.iter().any(|(p, k)| p.starts_with("snapshot of Cleanup at ") && !p.ends_with(']') && k.is_empty()), "{gaps:?}");
    assert!(gaps.iter().any(|(p, k)| p.starts_with("snapshot of Cleanup at ") && p.ends_with(" [Cleanup]") && *k == ["Cleanup"]), "{gaps:?}");
}

#[test]
fn the_same_selection_read_by_get_declares_nothing() {
    let (qs, gaps) = questions::<by_get>();
    assert_eq!(qs.len(), 3, "{qs:?}");
    assert!(qs.iter().all(|(_, l)| !l.as_deref().is_some_and(|l| l.starts_with(mithaq::SNAPSHOT))), "{qs:?}");
    assert!(gaps.is_empty(), "{gaps:?}");
}
