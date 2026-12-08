//! A whole design's own preconditions: a request input whose type is a few-valued enum is one of
//! its type's values, the message's own precondition, not a claim on the store (the value is
//! unrepresentable otherwise). Emitted only for the whole design, whose arenas are the ones that
//! carry `parentVersionCas` (`alwaysInsertedIn`, `Deed/Check/Raises.lean`) whose arms the bound
//! partitions.

use std::collections::BTreeMap;

use mithaq_ir::{CmpOp, Deed, FieldId, Pred, Premise, Val, Write};
use mithaq::inspect::DeedTrace;

use crate::export::env::SharedIds;

/// Whether a `when` guard of `ws` compares input `f` with a constant (`cmp eq`/`ne`, either side),
/// at any depth (`when`/`each` bodies and their conditions, a `whereOp`'s query).
fn writes_test_input(ws: &[Write], f: FieldId) -> bool {
    use mithaq_ir::{visit::walk_pred, Atom, Visit};
    struct InputCmp {
        target: FieldId,
        found: bool,
    }
    impl Visit for InputCmp {
        fn visit_pred(&mut self, pred: &Pred) {
            if let Pred::Cmp { l, op: CmpOp::Eq | CmpOp::Ne, r } = pred {
                let is_input = |v: &Val| matches!(v, Val::Atom { a: Atom::Input { field } } if *field == self.target);
                if is_input(l) || is_input(r) {
                    self.found = true;
                    return;
                }
            }
            walk_pred(self, pred);
        }
    }
    let mut v = InputCmp { target: f, found: false };
    for w in ws {
        v.visit_write(w);
    }
    v.found
}

/// The precondition `in_f` is one of its type's values, for every few-valued enum request input a
/// `when` of the deed tests. Called by the whole design's export (`export_whole_inner`), where the
/// deed's input names and its writes are both at hand.
pub fn domain_preconditions(d: &mut Deed, t: &DeedTrace, inputs: &BTreeMap<String, FieldId>, shared: &mut SharedIds) -> Vec<String> {
    let mut made = Vec::new();
    if t.domains.is_empty() {
        return made;
    }
    if d.premises.is_empty() {
        return made;
    }
    // the code is a text id for reports only (`Raises.lean` never reads it); a fresh text would
    // shift the batch numbering of every design exported after the whole one
    let code = d.premises[0].code;
    let cases: Vec<Vec<Write>> = d.cases.iter().map(|c| c.writes.clone()).collect();
    for (label, values) in &t.domains {
        // an optional's domain holds the null too, which no `cmp eq` names
        if label.ends_with('?') {
            continue;
        }
        let Some(&f) = inputs.get(*label) else { continue };
        if values.len() < 2 {
            continue;
        }
        let Some(ps) = values
            .iter()
            .map(|v| match v {
                mithaq::inspect::Value::Text(s) => Some(Pred::cmp(Val::input(f), CmpOp::Eq, Val::Const { n: shared.text_id(s) })),
                _ => None,
            })
            .collect::<Option<Vec<Pred>>>()
        else {
            continue;
        };
        // only where a `when` of the deed tests the input: a bound nothing branches on is not the
        // deed's own guarantee, and claiming it everywhere would be unmeasured
        if !writes_test_input(&d.writes, f) && !cases.iter().any(|c| writes_test_input(c, f)) {
            continue;
        }
        let holds = Pred::Or { ps };
        if d.premises.iter().any(|p| p.holds == holds) {
            continue;
        }
        d.premises.push(Premise { holds, code });
        made.push(format!("input {f} ({label}) one of {} values", values.len()));
    }
    made
}

// ---------------------------------------------------------------------------
// the whole design's locks
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------: a lock nothing leans
// on is a writer-only holder
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------: a writer of a kind
// some deed holds whole takes the whole name in intent
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// the pass
// ---------------------------------------------------------------------------

