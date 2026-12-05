//! A region in the export (`crate::regions`): the design declares that an exclusive lock on the
//! owner's record keeps the records naming it, writes those records only *as the owner's*, and
//! takes no lock of the kept kind's own.
//!
//! Example (`tests/features/src/parent_lock_children.rs`): `replace_note` locks holder `in0`, reads
//! note `in1` by key and asks that its holder is `in0`, then sets its title. Exported:
//!
//! ```text
//! read k20 scan k20 where all [s0.0 == in1, s0.1 == in0]     (was: read k20 key in1)
//! require found r0                                           (was: require r0.1 == in0)
//! where (scan k20 where all [s0.0 == in1, s0.1 == in0]) set .2 = in2   (was: set k20[in1].2 = in2)
//! ```
//!
//! The two forms decide alike: the note is found and is the holder's in one, found with the
//! holder in the other, and the write changes the same record. The checker credits the second
//! (`keyedWriteRespects`: a write whose own condition pins the owner). The region itself is the
//! traces' (`Index::regions`, the one the store elides its locks by): a write of the kept kind
//! not of that form (a writer of another owner's records, an `each`, a message before the
//! commit) stays as it is and the checker refuses it; the design never claims a lock of the kept
//! kind the store does not take.

use mithaq::inspect::kind_info;
use mithaq_ir::{Atom, Claim, ClaimOwner, CmpOp, Deed, Design, FieldId, KindId, Pred, Query, ReadKind, ReadSource, RegionDecl, UpdateMode, Val, WhereAction, Write};

use crate::export::env::SharedIds;
use crate::Index;

fn input(v: &Val) -> bool {
    matches!(v, Val::Atom { a: Atom::Input { .. } })
}

/// The values of the exclusive by-key locks on `p` in `locks`.
fn owners(locks: &[Claim], p: KindId) -> Vec<Val> {
    locks
        .iter()
        .filter(|c| c.kind == p && c.grouping == 0 && !c.shared && !c.intent && c.fields.is_none())
        .filter_map(|c| match &c.owner {
            ClaimOwner::Values { vals } if vals.len() == 1 && input(&vals[0]) => Some(vals[0].clone()),
            _ => None,
        })
        .collect()
}

fn eq(l: Val, r: Val) -> Pred {
    Pred::Cmp {
        l: Box::new(l),
        op: CmpOp::Eq,
        r: Box::new(r),
    }
}

fn slot(f: FieldId) -> Val {
    Val::Atom { a: Atom::Slot { depth: 0, field: f } }
}

/// The record `key` of `c`, if its field `f` is `v`.
fn owned(c: KindId, key_field: FieldId, f: FieldId, key: &Val, v: &Val) -> Query {
    Query::Scan {
        kind: c,
        when: Some(Box::new(Pred::And {
            ps: vec![eq(slot(key_field), key.clone()), eq(slot(f), v.clone())],
        })),
    }
}

struct Kept {
    c: KindId,
    key_field: FieldId,
    f: FieldId,
}

impl Kept {
    /// A write by key of a record of `c` restated as a write of the record if it is `v`'s.
    fn restate(&self, w: &mut Write, v: &dyn Fn(&Val) -> Option<Val>) {
        let new = match w {
            Write::Set {
                kind,
                key,
                field,
                mode: UpdateMode::Fixed { op, val },
                if_absent: None,
            } if *kind == self.c && *field != self.f => v(key).map(|o| Write::WhereOp {
                query: owned(self.c, self.key_field, self.f, key, &o),
                action: WhereAction::Set {
                    field: *field,
                    op: op.clone(),
                    val: val.clone(),
                },
            }),
            Write::Delete { kind, key, .. } if *kind == self.c => v(key).map(|o| Write::WhereOp {
                query: owned(self.c, self.key_field, self.f, key, &o),
                action: WhereAction::Delete,
            }),
            Write::When { body, .. } => {
                body.iter_mut().for_each(|w| self.restate(w, v));
                None
            }
            _ => None,
        };
        if let Some(n) = new {
            *w = n;
        }
    }

    /// The condition `p` pins field `f` to one of `vs` (a conjunct `s0.f == v`).
    fn pins(&self, p: &Pred, vs: &[Val]) -> bool {
        let pin = |q: &Pred| matches!(q, Pred::Cmp { l, op: CmpOp::Eq, r } if (**l == slot(self.f) && vs.contains(r)) || (**r == slot(self.f) && vs.contains(l)));
        match p {
            Pred::And { ps } => ps.iter().any(pin),
            q => pin(q),
        }
    }

}

/// Restates `Write::Each` over an owner-pinned `Select` read of `k.c` (such as
/// `world.update(notes.filter(..), |n| n.title.set(req.to))`) into owner-pinned `Write::WhereOp`
/// writes (`where (scan c where ..) set .f = v`).
fn restate_each_writes(k: &Kept, reads: &[mithaq_ir::Read], vs: &[Val], ws: &mut Vec<Write>) {
    let mentions_slot = |v: &Val| format!("{v:?}").contains("Slot");
    let mut out = Vec::with_capacity(ws.len());
    for w in ws.drain(..) {
        match w {
            Write::When { cond, mut body } => {
                restate_each_writes(k, reads, vs, &mut body);
                out.push(Write::When { cond, body });
            }
            Write::Each {
                items: mithaq_ir::Items::Source { s: ReadSource::Top { read } },
                joins,
                cond: None,
                body,
            } if joins.is_empty() => {
                let q_opt = reads.get(read as usize).and_then(|rd| match &rd.spec {
                    ReadKind::Select { q: q @ Query::Scan { kind, when: Some(p) } }
                        if *kind == k.c && k.pins(p, vs) =>
                    {
                        Some(q.clone())
                    }
                    _ => None,
                });
                let can_lower = q_opt.is_some()
                    && !body.is_empty()
                    && body.iter().all(|bw| match bw {
                        Write::Set {
                            kind,
                            key,
                            field,
                            mode: UpdateMode::Fixed { val, .. },
                            if_absent: None,
                        } => {
                            let own_key = matches!(
                                key,
                                Val::Atom { a: Atom::Slot { depth: 0, field: kf } }
                                    if *kf == -1 || *kf == k.key_field
                            );
                            *kind == k.c && *field != k.f && own_key && !mentions_slot(val)
                        }
                        _ => false,
                    });
                if let (true, Some(q)) = (can_lower, q_opt) {
                    for bw in body {
                        if let Write::Set {
                            field,
                            mode: UpdateMode::Fixed { op, val },
                            ..
                        } = bw
                        {
                            out.push(Write::WhereOp {
                                query: q.clone(),
                                action: WhereAction::Set { field, op, val },
                            });
                        }
                    }
                } else {
                    out.push(Write::Each {
                        items: mithaq_ir::Items::Source { s: ReadSource::Top { read } },
                        joins,
                        cond: None,
                        body,
                    });
                }
            }
            other => out.push(other),
        }
    }
    *ws = out;
}

/// Restates the deed's owner-checked by-key reads and writes of `c` (see the module).
fn restate_deed(k: &Kept, d: &mut Deed, vs: &[Val]) {
    let reads_snap = d.reads.clone();
    restate_each_writes(k, &reads_snap, vs, &mut d.writes);
    for c in &mut d.cases {
        restate_each_writes(k, &reads_snap, vs, &mut c.writes);
    }
    for r in 0..d.reads.len() {
        let ReadKind::ByKey { key } = &d.reads[r].spec else { continue };
        if d.reads[r].kind != k.c {
            continue;
        }
        let key = key.clone();
        let fact = Val::Atom {
            a: Atom::Fact { read: r as u64, field: k.f },
        };
        // the precondition "the record's owner is `v`"
        let Some((i, v)) = d.premises.iter().enumerate().find_map(|(i, p)| match &p.holds {
            Pred::Cmp { l, op: CmpOp::Eq, r } if **l == fact && vs.contains(r) => Some((i, (**r).clone())),
            Pred::Cmp { l, op: CmpOp::Eq, r } if **r == fact && vs.contains(l) => Some((i, (**l).clone())),
            _ => None,
        }) else {
            continue;
        };
        let mut e = d.clone();
        e.premises[i].holds = Pred::Found {
            source: ReadSource::Top { read: r as u64 },
        };
        e.reads[r].spec = ReadKind::Select {
            q: owned(k.c, k.key_field, k.f, &key, &v),
        };
        // the read is asked nothing else: its presence only
        let text = format!("{e:?}");
        if text.contains(&format!("Fact {{ read: {r},")) || text.contains(&format!("KeyOf {{ read: {r} }}")) {
            continue;
        }
        let of = |x: &Val| (*x == key).then(|| v.clone());
        e.writes.iter_mut().for_each(|w| k.restate(w, &of));
        for c in &mut e.cases {
            c.writes.iter_mut().for_each(|w| k.restate(w, &of));
        }
        *d = e;
    }
}

/// Declares every region of `ix` the design's writers keep, restates their writes, and leaves
/// out the kept kind's locks (see the module).
pub fn apply(design: &mut Design, shared: &SharedIds, ix: &Index) {
    for r in &ix.regions {
        let (Some(&p), Some(&c)) = (shared.kinds.get(&r.parent), shared.kinds.get(&r.child)) else {
            continue;
        };
        let Some(info) = kind_info(&r.child) else { continue };
        let pos = |n: &str| info.fields.iter().position(|(x, _)| *x == n).map(|i| i as FieldId);
        let (Some(f), Some(key_field)) = (pos(&r.field), pos(info.key[0])) else { continue };
        let k = Kept { c, key_field, f };
        let mut d = design.clone();
        for dd in &mut d.deeds {
            let vs = owners(&dd.protections.pessimistic, p);
            restate_deed(&k, dd, &vs);
        }
        for b in &mut d.others {
            // the trace found every write of the kind owner-checked against the one owner locked
            if let [v] = owners(&b.protections.pessimistic, p).as_slice() {
                let of = |_: &Val| Some(v.clone());
                b.writes.iter_mut().for_each(|w| k.restate(w, &of));
            }
        }
        // the region is the traces' (`ix.regions`, where the store takes no lock of the kept
        // kind): the design declares it and claims none of the kept kind's locks whether or not
        // every write is restated here. A write left in a form the checker does not credit under
        // the region is refused (`keyedWriteRespects`), never covered by a lock the store skips.
        for dd in &mut d.deeds {
            dd.protections.pessimistic.retain(|l| l.kind != c);
        }
        for b in &mut d.others {
            b.protections.pessimistic.retain(|l| l.kind != c);
        }
        let decl = RegionDecl {
            lock_kind: p,
            lock_granularity: 0,
            target_kind: c,
            target_key_field: Some(f),
            fields: None,
        };
        if !d.pessimistic.regions.contains(&decl) {
            d.pessimistic.regions.push(decl);
        }
        *design = d;
    }
}
