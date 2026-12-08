//! Kind write-classification helpers shared by post-plan export passes (`join_rows`,
//! `per_item_lookup`).

use std::collections::BTreeSet;

use mithaq_ir::{Deed, KindId, Write};

/// Returns `(inserted_kinds, non_insert_written_kinds)` across `d.writes`, `d.owed`, and all
/// `d.cases`.
pub(crate) fn written_kinds(d: &Deed) -> (BTreeSet<KindId>, BTreeSet<KindId>) {
    fn walk(w: &Write, ins: &mut BTreeSet<KindId>, other: &mut BTreeSet<KindId>) {
        match w {
            Write::Insert { kind, .. } => {
                ins.insert(*kind);
            }
            Write::Set { kind, .. }
            | Write::Delete { kind, .. }
            | Write::Unset { kind, .. }
            | Write::Fill { kind, .. } => {
                other.insert(*kind);
            }
            Write::WhereOp { query, .. } => {
                other.insert(mithaq_ir::analyze::query_root_kind(query));
            }
            Write::When { body, .. } | Write::Each { body, .. } => {
                body.iter().for_each(|b| walk(b, ins, other));
            }
            Write::Message { .. } => {}
            Write::SetOneOf { .. } => {
                unreachable!("the exporter writes a pool take as a set and an insert")
            }
        }
    }
    let mut ins = BTreeSet::new();
    let mut other = BTreeSet::new();
    for w in d.writes.iter().chain(d.owed.iter()) {
        walk(w, &mut ins, &mut other);
    }
    for c in &d.cases {
        for w in c.writes.iter().chain(c.owed.iter().flatten()) {
            walk(w, &mut ins, &mut other);
        }
    }
    (ins, other)
}
