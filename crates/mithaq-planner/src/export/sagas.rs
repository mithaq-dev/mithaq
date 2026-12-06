//! Sagas sent through the outbox, and their endings, as Mithaq declares them
//! (`mithaq::outbox::OutboxEntry`, written with `world.outbox::<O>(..)`): every outbox write keeps
//! its declaration (`mithaq::inspect::Party`: `saga`, `open`, `undetermined`, the lease, the absent
//! form, the endings). The pass reads them from the catalog's traces and writes, per branch of each
//! deed:
//!
//! - **an opener** (`sagas`): a branch of a deed that writes the entry, whose outbox has a
//!   top-level entry of the step's kind, and (a saga with a mark) whose deciding message inserts
//!   the mark's record. A branch that writes the entry on a record already there re-asks the
//!   provider for an open instance: forward recovery, not an opener.
//! - **an ending** (`ends`): a branch of a deed the declaration names (its endings, or its
//!   undetermined ending) that writes an instance: the mark's kind in the deciding message, or, for
//!   a saga with no mark, the step's kind in the outbox. `as`: undetermined for the undetermined
//!   deed; compensation where the branch deletes the mark's record; else completion (or
//!   compensation) as the declaration lists the deed.
//! - a `holds` precondition for each required call input an ending's open field is set from (Lean's
//!   `Check.presentVal`: how an input is required, the IR having no call schema).
//! - `Design.endings`: one entry per saga with an undetermined ending or a bounded ending
//!   (`Within`), its bound in µs.

use super::env::SharedIds;
use mithaq_ir::*;
use mithaq::inspect::{DeedTrace, Outcome, Step, W};
use std::collections::{BTreeMap, BTreeSet};

/// One `OutboxEntry` as the catalog's traces show it.
#[derive(Clone, Debug)]
pub struct SagaDecl {
    pub name: &'static str,
    pub step_kind: String,
    pub mark_kind: Option<String>,
    pub lease_us: Option<i64>,
    pub forward: bool,
    /// `give_up_after(d)`: the deadline (µs from the opener's commit) after which the store makes
    /// no first commit.
    pub deadline_us: Option<i64>,
    /// `cancel_first()`: on silence the relay sends a cancel by the key, which refuses a later
    /// create.
    pub cancel: bool,
    pub endings: Vec<mithaq::inspect::Ending>,
    pub open: &'static [&'static str],
    pub undetermined: Option<(&'static str, i64)>,
    pub openers: BTreeSet<&'static str>,
}

fn walk_ws<'a>(ws: &'a [W], out: &mut Vec<(&'a W, &'a [W])>) {
    for w in ws {
        out.push((w, ws));
        if let mithaq::inspect::Write::Each { branches, .. } = &w.write {
            for b in branches {
                walk_ws(&b.writes, out);
            }
        }
    }
}

/// Every declaration the catalog's deeds write, by name.
pub fn declarations(traces: &[DeedTrace]) -> Vec<SagaDecl> {
    let mut by: BTreeMap<&'static str, SagaDecl> = BTreeMap::new();
    for t in traces {
        for p in &t.paths {
            let Outcome::Done { writes } = &p.outcome else { continue };
            let mut all = Vec::new();
            walk_ws(writes, &mut all);
            for (w, siblings) in all {
                let Step::Outbox { endings, party, .. } = &w.step else { continue };
                if party.saga.is_empty() {
                    continue;
                }
                let mark_at = format!("{}/mark", w.at);
                let mark_kind = siblings.iter().find(|m| m.mark_of.is_some() && m.at == mark_at).map(|m| m.write.kind().to_string());
                let d = by.entry(party.saga).or_insert_with(|| SagaDecl {
                    name: party.saga,
                    step_kind: w.write.kind().to_string(),
                    mark_kind: None,
                    lease_us: party.lease_us,
                    forward: party.absent == Some(mithaq::inspect::Absent::DriveForward),
                    deadline_us: match party.absent {
                        Some(mithaq::inspect::Absent::Deadline(us)) => Some(us),
                        _ => None,
                    },
                    cancel: party.absent == Some(mithaq::inspect::Absent::Tombstone),
                    endings: endings.clone(),
                    open: party.open,
                    undetermined: party.undetermined,
                    openers: BTreeSet::new(),
                });
                if d.mark_kind.is_none() {
                    d.mark_kind = mark_kind;
                }
                d.openers.insert(t.name);
            }
        }
    }
    by.into_values().collect()
}

impl SagaDecl {
    fn instance_kind(&self) -> &str {
        self.mark_kind.as_deref().unwrap_or(&self.step_kind)
    }
    /// A saga with no mark, no open form and no forward recovery whose step lands in another arena
    /// than its opener decides in (FileSwept): its relay's landing is its ending.
    pub fn step_lands(&self, decides_in: &str) -> bool {
        self.mark_kind.is_none() && !self.forward && self.open.is_empty() && mithaq::inspect::kind_info(&self.step_kind).is_some_and(|i| i.arena != decides_in)
    }
    fn ends_by(&self, deed: &str) -> bool {
        self.endings.iter().any(|e| e.deed == deed) || self.undetermined.is_some_and(|(d, _)| d == deed)
    }
    /// The saga's bound (µs): its undetermined ending's, else its bounded endings' largest.
    fn bound_us(&self) -> Option<i64> {
        if let Some((_, s)) = self.undetermined {
            return Some(s * 1_000_000);
        }
        self.endings.iter().filter(|e| !e.observed && e.within_us > 0).map(|e| e.within_us).max()
    }
}

/// The kind a write writes (`when`/`each` through their bodies), each one met.
fn kinds_of(w: &Write, out: &mut Vec<KindId>) {
    match w {
        Write::Insert { kind, .. } | Write::Set { kind, .. } | Write::Delete { kind, .. } | Write::Unset { kind, .. } | Write::Fill { kind, .. } | Write::Message { kind, .. } => out.push(*kind),
        Write::WhereOp { query, .. } => out.push(query_kind(query)),
        Write::When { body, .. } | Write::Each { body, .. } => body.iter().for_each(|b| kinds_of(b, out)),
        Write::SetOneOf { .. } => unreachable!("the exporter writes a pool take as a set and an insert"),
    }
}

fn query_kind(q: &Query) -> KindId {
    match q {
        Query::Scan { kind, .. } => *kind,
        Query::Filter { inner, .. } | Query::Limit { inner, .. } | Query::AsWritten { inner, .. } => query_kind(inner),
    }
}

pub(super) fn touches(ws: &[Write], k: KindId) -> bool {
    ws.iter().any(|w| {
        let mut ks = Vec::new();
        kinds_of(w, &mut ks);
        ks.contains(&k)
    })
}

fn flat<'a>(ws: &'a [Write], out: &mut Vec<&'a Write>) {
    for w in ws {
        out.push(w);
        if let Write::When { body, .. } | Write::Each { body, .. } = w {
            flat(body, out);
        }
    }
}

fn inserts(ws: &[Write], k: KindId) -> bool {
    let mut f = Vec::new();
    flat(ws, &mut f);
    f.iter().any(|w| matches!(w, Write::Insert { kind, .. } if *kind == k))
}

fn deletes(ws: &[Write], k: KindId) -> bool {
    let mut f = Vec::new();
    flat(ws, &mut f);
    f.iter().any(|w| match w {
        Write::Delete { kind, .. } => *kind == k,
        Write::WhereOp { query, action: WhereAction::Delete } => query_kind(query) == k,
        _ => false,
    })
}

/// Some write of `ws` gives a field of `fs` of kind `k` a value (a fill, or a set from a value).
fn fills_open(ws: &[Write], k: KindId, fs: &[FieldId]) -> bool {
    let mut f = Vec::new();
    flat(ws, &mut f);
    f.iter().any(|w| matches!(w, Write::Fill { kind, field, .. } | Write::Set { kind, field, mode: UpdateMode::Fixed { .. }, .. } if *kind == k && fs.contains(field)))
}

/// The call inputs read by the values `ws` gives fields `fs` of kind `k`.
fn inputs_setting(ws: &[Write], k: KindId, fs: &[FieldId], out: &mut BTreeSet<FieldId>) {
    fn atoms(v: &Val, out: &mut BTreeSet<FieldId>) {
        let j = serde_json::to_value(v).unwrap_or_default();
        fn rec(j: &serde_json::Value, out: &mut BTreeSet<FieldId>) {
            match j {
                serde_json::Value::Object(m) => {
                    if m.get("tag").and_then(|t| t.as_str()) == Some("input") {
                        if let Some(f) = m.get("field").and_then(|f| f.as_i64()) {
                            out.insert(f);
                        }
                    }
                    m.values().for_each(|x| rec(x, out));
                }
                serde_json::Value::Array(a) => a.iter().for_each(|x| rec(x, out)),
                _ => {}
            }
        }
        rec(&j, out);
    }
    let mut f = Vec::new();
    flat(ws, &mut f);
    for w in f {
        match w {
            Write::Fill { kind, field, val, .. } if *kind == k && fs.contains(field) => atoms(val, out),
            Write::Set { kind, field, mode: UpdateMode::Fixed { val, .. }, .. } if *kind == k && fs.contains(field) => atoms(val, out),
            _ => {}
        }
    }
}

/// One deed of the design, as exported, and what the pass needs of its trace.
pub struct DeedOf<'a> {
    pub trace: &'a DeedTrace,
    /// Its call's inputs by name (`name?` an optional one).
    pub inputs: &'a BTreeMap<String, FieldId>,
}

/// What the pass wrote, for the step's log.
#[derive(Default, Debug)]
pub struct Applied {
    pub opened: Vec<String>,
    pub ended: Vec<String>,
    pub held: Vec<String>,
    pub left: Vec<String>,
}

/// Writes the sagas, endings and `holds` preconditions of every deed (aligned with `deeds`), and
/// the design's endings.
pub fn apply(design: &mut Design, deeds: &[DeedOf], decls: &[SagaDecl], shared: &mut SharedIds) -> Applied {
    let mut log = Applied::default();
    let mut named = BTreeSet::new();
    let mut step_landing: BTreeSet<&'static str> = BTreeSet::new();
    for (dd, of) in design.deeds.iter_mut().zip(deeds) {
        let deed = of.trace.name;
        let mut required = BTreeSet::new();
        for s in decls {
            let opens = s.openers.contains(deed);
            let ends = s.ends_by(deed);
            if !opens && !ends {
                continue;
            }
            // a step sent as a message (an insert of a kind kept in another arena) is found by its
            // message kind
            let step_msg = shared.message_kinds.iter().any(|k| *k == s.step_kind).then(|| shared.message_kind_id(&s.step_kind));
            let (Some(&inst), Some(step)) = (shared.kinds.get(s.instance_kind()), step_msg.or_else(|| shared.kinds.get(s.step_kind.as_str()).copied())) else {
                log.left.push(format!("{deed}: {} names a kind this design lacks", s.name));
                continue;
            };
            let name = shared.text_id(s.name);
            let open: Vec<FieldId> = s.open.iter().filter_map(|f| shared.field_id(s.instance_kind(), f)).collect();
            if open.len() != s.open.len() {
                log.left.push(format!("{deed}: {}'s open fields not all fields of {}", s.name, s.instance_kind()));
            }
            // (5d) a saga with no mark, no open form and no forward recovery whose step lands in
            // another arena than the deed decides in (FileSwept: the File delete, Media): an
            // instance ends when its step lands (`endsWhenStepLands`), the relay's landing is its
            // ending (a body `ends`, below), the deed's own ending dropped
            let lands = s.step_lands(of.trace.decides_in);
            if lands {
                step_landing.insert(s.name);
            }
            let saga_at = |x: usize| Saga {
                outbox: x as u64,
                name,
                kind: inst,
                mark: false,
                lease: s.lease_us.unwrap_or(0),
                unreached: if s.forward { Unreached::ForwardRecovery } else { Unreached::None },
                on_rejection: if s.endings.iter().any(|e| !e.completion && e.observed) { OnRejection::Compensate } else { OnRejection::None },
                open: (!open.is_empty()).then(|| SagaOpen { absent: open.clone() }),
                ends_when_step_lands: lands,
                if_version: None,
            };
            let default_outbox = dd.owed.clone();
            let mut branches: Vec<(String, &Vec<Write>, &Vec<Write>, &mut Vec<Saga>, &mut Option<Ends>)> = Vec::new();
            branches.push(("default".into(), &dd.writes, &dd.owed, &mut dd.sagas, &mut dd.ends));
            for (i, c) in dd.cases.iter_mut().enumerate() {
                let ob = c.owed.as_ref().unwrap_or(&default_outbox);
                branches.push((format!("case {i}"), &c.writes, ob, &mut c.sagas, &mut c.ends));
            }
            let mut step_seen = false;
            for (at, writes, outbox, sagas, ends_slot) in branches {
                if opens {
                    // a step kind both put (a message) and deleted in one design: its delete is
                    // written by the kind itself
                    let by_kind = shared.kinds.get(s.step_kind.as_str()).copied();
                    let x = outbox.iter().position(|w| touches(std::slice::from_ref(w), step) || by_kind.is_some_and(|k| touches(std::slice::from_ref(w), k)));
                    step_seen |= x.is_some();
                    let instance = s.mark_kind.is_none() || inserts(writes, inst);
                    if let (Some(x), true) = (x, instance) {
                        sagas.push(saga_at(x));
                        // (5d; (1)) an absent-form opener's insert: the required call inputs it
                        // gives the instance's fields from are held
                        if !open.is_empty() {
                            inputs_inserting(writes, inst, s.instance_kind(), shared, &mut required);
                        }
                        log.opened.push(format!("{deed} {at}: {} outbox[{x}]", s.name));
                        named.insert(s.name);
                    }
                }
                let writes_instance = if s.mark_kind.is_some() { touches(writes, inst) } else { touches(outbox, inst) };
                if ends && writes_instance && !lands {
                    let fills = fills_open(writes, inst, &open);
                    let as_ = if s.undetermined.is_some_and(|(d, _)| d == deed) {
                        EndsAs::Undetermined
                    } else if fills && s.endings.iter().any(|e| e.deed == deed && e.completion) {
                        EndsAs::Completion
                    } else if s.mark_kind.is_some() && deletes(writes, inst) {
                        EndsAs::Compensation
                    } else if s.endings.iter().any(|e| e.deed == deed && e.completion) {
                        EndsAs::Completion
                    } else {
                        EndsAs::Compensation
                    };
                    *ends_slot = Some(Ends { saga: name, as_ });
                    log.ended.push(format!("{deed} {at}: {} {as_:?}", s.name));
                    named.insert(s.name);
                    // every ending's open field set from an input is held, a compensation's too:
                    // Lean's `closesAbsentW` asks the value present whatever the ending's `as`
                    inputs_setting(writes, inst, &open, &mut required);
                }
            }
            // the deed writes the entry, and no branch's outbox shows its step: exported, the saga
            // and its endings would be gone and the design checked without them
            if opens && !step_seen {
                log.left.push(format!("{deed}: {}'s step is in no outbox of the deed", s.name));
            }
        }
        // a required call input an ending sets an open field from: held by a precondition
        for f in required {
            let Some((n, _)) = of.inputs.iter().find(|(_, v)| **v == f) else { continue };
            if n.ends_with('?') || n.contains('[') {
                log.left.push(format!("{deed}: input {n} sets an open field and may be absent"));
                continue;
            }
            let p = Pred::Holds { a: Atom::Input { field: f } };
            if !dd.premises.iter().any(|q| q.holds == p) {
                dd.premises.push(Premise { holds: p, code: shared.text_id("RequiredInput") });
                log.held.push(format!("{deed}: holds {n}"));
            }
        }
    }
    externals(design, decls, &step_landing, shared, &mut log, &mut named);
    for s in decls.iter().filter(|s| named.contains(s.name)) {
        if let Some(bound) = s.bound_us() {
            let e = Ending { name: shared.text_id(s.name), compensation: false, bound };
            if !design.endings.contains(&e) {
                design.endings.push(e);
            }
        }
    }
    log
}

/// The call inputs read by the values `ws`'s inserts of kind `k` give.
fn inputs_inserting(ws: &[Write], k: KindId, kind: &str, shared: &SharedIds, out: &mut BTreeSet<FieldId>) {
    let instant = |f: FieldId| mithaq::inspect::kind_info(kind).and_then(|i| i.fields.get(f as usize)).is_some_and(|x| matches!(x.1, mithaq::inspect::Ty::Instant));
    let _ = shared;
    let mut f = Vec::new();
    flat(ws, &mut f);
    for w in f {
        if let Write::Insert { kind, fields, .. } = w {
            if *kind == k {
                for (f, v) in fields {
                    if !instant(*f) {
                        continue;
                    }
                    if let Val::Atom { a: Atom::Input { field } } = v {
                        out.insert(*field);
                    }
                }
            }
        }
    }
}

/// (5d) What the design's deeds do not declare in full:
/// - a step-landing saga a deed opens: the relay's landing of its step as an other actor's body,
///   `delete <step kind> (input 0) ifPresent` with `"ends"`;
/// - a single design's sagas its deed only opens or only ends, and those its bodies open but no
///   deed declares: declared at the design (`"sagas"`), in full as the whole design declares them;
/// - a body's `opens` is kept only for a saga the design declares (else it would be undeclared).
fn externals(design: &mut Design, decls: &[SagaDecl], step_landing: &BTreeSet<&'static str>, shared: &mut SharedIds, log: &mut Applied, named: &mut BTreeSet<&'static str>) {
    let declared_by_deeds: BTreeMap<i64, Saga> = design
        .deeds
        .iter()
        .flat_map(|d| d.sagas.iter().chain(d.cases.iter().flat_map(|c| c.sagas.iter())))
        .map(|s| (s.name, s.clone()))
        .collect();
    let ended_by_deeds: BTreeSet<i64> = design.deeds.iter().flat_map(|d| d.ends.iter().chain(d.cases.iter().filter_map(|c| c.ends.as_ref()))).map(|e| e.saga).collect();
    // the relay body ending each step-landing saga a deed opens
    for s in decls.iter().filter(|s| step_landing.contains(s.name)) {
        let name = shared.text_id(s.name);
        let (Some(&step), Some(info)) = (shared.kinds.get(s.step_kind.as_str()), mithaq::inspect::kind_info(&s.step_kind)) else { continue };
        if !declared_by_deeds.contains_key(&name) {
            continue;
        }
        let Some(&arena) = shared.arenas.get(info.arena) else { continue };
        let body = Body { arena, writes: vec![Write::Delete { kind: step, key: Val::input(0), if_present: true }], ends: Some(name), ..Default::default() };
        if !design.others.contains(&body) {
            design.others.push(body);
            log.ended.push(format!("relay body: {} (step lands)", s.name));
        }
    }
    let single = design.deeds.len() == 1;
    let mut external: BTreeSet<i64> = BTreeSet::new();
    // a relay body that ends a saga no deed of the design declares carries its declaration
    let body_ends: BTreeSet<i64> = design.others.iter().filter_map(|b| b.ends).filter(|n| !declared_by_deeds.contains_key(n)).collect();
    external.extend(body_ends.iter().copied());
    if single {
        let opened: BTreeSet<i64> = declared_by_deeds.keys().copied().collect();
        external.extend(opened.symmetric_difference(&ended_by_deeds).copied());
    }
    let body_opens: BTreeSet<i64> = design.others.iter().filter_map(|b| b.opens).collect();
    for nm in &body_opens {
        if single && !declared_by_deeds.contains_key(nm) && ended_by_deeds.contains(nm) {
            external.insert(*nm);
        }
    }
    for nm in external {
        let Some(s) = decls.iter().find(|s| shared.text_id(s.name) == nm) else { continue };
        let full = match declared_by_deeds.get(&nm) {
            Some(x) => x.clone(),
            None => {
                let (Some(&inst), Some(_)) = (shared.kinds.get(s.instance_kind()), shared.kinds.get(s.step_kind.as_str())) else { continue };
                let open: Vec<FieldId> = s.open.iter().filter_map(|f| shared.field_id(s.instance_kind(), f)).collect();
                Saga {
                    outbox: 0,
                    name: nm,
                    kind: inst,
                    mark: false,
                    lease: s.lease_us.unwrap_or(0),
                    unreached: if s.forward { Unreached::ForwardRecovery } else { Unreached::None },
                    on_rejection: if s.endings.iter().any(|e| !e.completion && e.observed) { OnRejection::Compensate } else { OnRejection::None },
                    open: (!open.is_empty()).then(|| SagaOpen { absent: open }),
                    ends_when_step_lands: step_landing.contains(s.name) || body_ends.contains(&nm),
                    if_version: None,
                }
            }
        };
        log.opened.push(format!("design declares {} externally", s.name));
        if body_ends.contains(&nm) {
            named.insert(s.name);
        }
        design.sagas.push(full);
    }
    let declared: BTreeSet<i64> = declared_by_deeds.keys().copied().chain(design.sagas.iter().map(|s| s.name)).collect();
    for b in design.others.iter_mut() {
        if b.opens.is_some_and(|n| !declared.contains(&n)) {
            b.opens = None;
        }
    }
}

fn on_input(v: &Val) -> Option<FieldId> {
    match v {
        Val::Atom { a: Atom::Input { field } } => Some(*field),
        _ => None,
    }
}

/// A one-record write (no `when`, `each` or selection), or one `when` around such writes (Lean's `flatWrite`).
fn flat_write(w: &Write) -> bool {
    let one = |w: &Write| matches!(w, Write::Insert { .. } | Write::Set { .. } | Write::Delete { .. } | Write::Unset { .. } | Write::Fill { .. } | Write::Message { .. });
    match w {
        Write::When { body, .. } => body.iter().all(one),
        w => one(w),
    }
}

/// Body `b` relays a delete of `k`: it ends a saga, opens none, sends nothing, and its one write is
/// `delete k[<call input>] ifPresent` (Lean's `tombRelay`).
fn relay_of(b: &Body, k: KindId) -> Option<i64> {
    match (&b.opens, &b.ends, &b.writes[..]) {
        (None, Some(nm), [Write::Delete { kind, key, if_present: true }]) if *kind == k && on_input(key).is_some() && b.sends.is_empty() => Some(*nm),
        _ => None,
    }
}

/// Body `b` opens as a tomb `t` of `k` asks (Lean's `tombOpener`): it lands in `t`'s arena, its writes
/// and sends are flat, its writes write no `k`, one write is an aborting insert of `t` at a call key
/// `tkey` with no write of `t` after it, and every step it sends naming `k` is at `tkey`.
fn opens_as_tomb(b: &Body, k: KindId, t: KindId, t_arena: ArenaId) -> bool {
    if b.arena != t_arena || !b.writes.iter().chain(&b.sends).all(flat_write) || touches(&b.writes, k) {
        return false;
    }
    let sends: Vec<&Write> = b.sends.iter().flat_map(|w| match w {
        Write::When { body, .. } => body.iter().collect::<Vec<_>>(),
        w => vec![w],
    }).collect();
    b.writes.iter().enumerate().any(|(i, w)| match w {
        Write::Insert { kind, key, on_conflict: InsertConflict::Refuse, .. } if *kind == t && on_input(key).is_some() => {
            !touches(&b.writes[i + 1..], t)
                && sends.iter().all(|s| match s {
                    Write::Delete { kind, key: sk, .. } if *kind == k => sk == key,
                    s => !touches(std::slice::from_ref(*s), k),
                })
        }
        _ => false,
    })
}

/// No deed of the design writes or sends `k`.
pub fn tombs(design: &mut Design, shared: &SharedIds) -> Vec<String> {
    let name_of: BTreeMap<KindId, &str> = shared.kinds.iter().map(|(n, k)| (*k, n.as_str())).collect();
    let relayed: BTreeSet<KindId> = design.others.iter().filter_map(|b| match &b.writes[..] {
        [Write::Delete { kind, .. }] if b.ends.is_some() => Some(*kind),
        _ => None,
    }).collect();
    let mut log = Vec::new();
    for k in relayed {
        let kname = name_of.get(&k).copied().unwrap_or("?");
        match tomb_of(design, k, kname) {
            Ok(td) => {
                log.push(format!("{kname}: tomb {} exempt {:?}", name_of.get(&td.tomb).copied().unwrap_or("?"), td.exempt));
                design.tombs.push(td);
            }
            Err(why) => log.push(format!("{kname}: none: {why}")),
        }
    }
    log
}

fn tomb_of(d: &Design, k: KindId, kname: &str) -> Result<TombDecl, String> {
    for (i, dd) in d.deeds.iter().enumerate() {
        let mut ws: Vec<&Write> = dd.writes.iter().chain(&dd.owed).chain(dd.before.iter().flat_map(|m| &m.writes)).collect();
        for c in &dd.cases {
            ws.extend(c.writes.iter().chain(c.owed.iter().flatten()).chain(c.before.iter().flatten().flat_map(|m| &m.writes)));
        }
        if ws.iter().any(|w| touches(std::slice::from_ref(*w), k)) {
            return Err(format!("deed {i} writes or sends {kname}"));
        }
    }
    let deed_sagas: BTreeSet<i64> = d.deeds.iter().flat_map(|dd| dd.sagas.iter().chain(dd.cases.iter().flat_map(|c| &c.sagas))).map(|s| s.name).collect();
    let saga_kind = |nm: i64| d.deeds.iter().flat_map(|dd| dd.sagas.iter().chain(dd.cases.iter().flat_map(|c| &c.sagas))).chain(&d.sagas).find(|s| s.name == nm).map(|s| s.kind);
    let mut tomb: Option<KindId> = None;
    for (x, b) in d.others.iter().enumerate() {
        // a body's `sends` are outbox records (Lean's `bodyWrites`), not writes of `k`: openers are checked below
        if !touches(&b.writes, k) {
            continue;
        }
        if let Some(nm) = relay_of(b, k) {
            if saga_kind(nm) != Some(k) {
                return Err(format!("body {x} relays saga {nm}, not of kind {kname}"));
            }
            if deed_sagas.contains(&nm) {
                return Err(format!("a deed opens saga {nm}"));
            }
            for (o, ob) in d.others.iter().enumerate().filter(|(_, ob)| ob.opens == Some(nm)) {
                // the tomb: the kind the opener inserts, aborting, at its step's key
                let t = ob.writes.iter().find_map(|w| match w {
                    Write::Insert { kind, on_conflict: InsertConflict::Refuse, .. } if *kind != k && d.kinds.iter().any(|kd| kd.kind == *kind && !kd.leave && kd.arena == ob.arena) && opens_as_tomb(ob, k, *kind, ob.arena) => Some(*kind),
                    _ => None,
                });
                match (t, tomb) {
                    (None, _) => return Err(format!("opener body {o} of saga {nm} inserts no tomb before its step")),
                    (Some(t), Some(t0)) if t != t0 => return Err(format!("opener bodies insert two tomb kinds ({t0}, {t})")),
                    (Some(t), _) => tomb = Some(t),
                }
            }
            continue;
        }
        // no direct deleter is exempt: a body that writes `k` other than as its relay has no tomb
        return Err(format!("body {x} writes {kname} other than as its relay"));
    }
    let Some(t) = tomb else { return Err(format!("no body opens the {kname} relay's saga")) };
    let tk = d.kinds.iter().find(|kd| kd.kind == t);
    if t == d.time || k == d.time || d.arenas.iter().any(|a| a.owed == Some(t) || a.owed == Some(k) || a.answers.as_ref().is_some_and(|x| x.kind == t || x.kind == k)) || tk.is_none_or(|kd| kd.message) {
        return Err(format!("tomb kind {t} is the time, an outbox, answers or message kind"));
    }
    Ok(TombDecl { kind: k, tomb: t, exempt: Vec::new() })
}
