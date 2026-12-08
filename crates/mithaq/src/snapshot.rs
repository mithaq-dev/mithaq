//! `world.snapshot(q, "because")`: a read whose staleness the deed accepts. Its decisions and the
//! fields written from its record are declared tolerated (the deed's accepted anomalies), derived
//! while tracing: the call itself is the declaration.
//!
//! What is tolerated, in the IR's terms:
//! - the read's own decision (found or not) is a precondition named by the call's place, declared
//!   tolerated (`staleness`);
//! - each field a write fills from the snapshot's record (`Order.amount = plan.price`) is declared
//!   a tolerated written value (`written`);
//! - **except an optional field** (`Order.note = plan.note`, `Option` into `Option`): IR 1.0 has no
//!   tolerated spelling of an optional copy, so it is copied as any read value
//!   is, guarded by its presence and validated at the commit;
//! - **and except the answer** (`Ok(rec!(Ordered { amount: plan.price }))`): the checker makes no
//!   exception at an unlocked deed's declared payload positions, so an answer field read from a
//!   snapshot is validated at the commit too.
//!
//! A validated field validates the read it comes from, whole (`readSetValidation`): a deed that
//! copies an optional field or answers from its snapshot decides again where the record changed
//! between the read and the commit, `amount` included. Only a deed that copies plain fields and
//! answers nothing from the snapshot keeps the stale value (no lock, no check).

use std::cell::RefCell;
use std::ops::Deref;
use std::panic::Location;

use crate::model::{Atom, Expr, SelRef, Src, Write};
use crate::trace::{mode, site_text, Mode};
use crate::world::{Deed, ToleratedAnomaly, World};

use crate::handles::{All, Get, Grouped, KindView, Many, One, Query, Rec, Sel};

/// The start of a snapshot decision's name: `snapshot of Plan at src/deeds/order.rs:12:5`.
pub const SNAPSHOT: &str = "snapshot of ";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RawGap {
    precondition: String,
    kinds: Vec<&'static str>,
    because: &'static str,
}

thread_local! {
    /// The records the run read as snapshots, with why.
    static SNAPS: RefCell<Vec<(Src, &'static str, String)>> = const { RefCell::new(Vec::new()) };
    /// The selections the run read as snapshots: each one's base site, kind, decision name, and why.
    static SELS: RefCell<Vec<(String, &'static str, String, &'static str)>> = const { RefCell::new(Vec::new()) };
    /// The tolerances the trace found, over every run (owned until interned once per unique trace).
    static GAPS: RefCell<Vec<RawGap>> = const { RefCell::new(Vec::new()) };
}

fn gap_kinds(precondition: String, kinds: Vec<&'static str>, because: &'static str) {
    GAPS.with(|g| {
        let mut g = g.borrow_mut();
        if !g.iter().any(|x| x.precondition == precondition) {
            g.push(RawGap { precondition, kinds, because });
        }
    });
}

fn gap(precondition: String, because: &'static str) {
    gap_kinds(precondition, Vec::new(), because);
}

/// A trace starts: nothing read as a snapshot yet.
pub(crate) fn reset() {
    SNAPS.with(|s| s.borrow_mut().clear());
    SELS.with(|s| s.borrow_mut().clear());
    GAPS.with(|g| g.borrow_mut().clear());
}

/// The tolerances the trace found.
pub(crate) fn take() -> Vec<RawGap> {
    GAPS.with(|g| std::mem::take(&mut *g.borrow_mut()))
}

/// A write made while tracing: each field it fills from a snapshot's record, declared tolerated
/// (not an optional field: see the module documentation).
pub(crate) fn note_write(w: &Write) {
    if mode() != Mode::Trace || (SNAPS.with(|s| s.borrow().is_empty()) && SELS.with(|s| s.borrow().is_empty())) {
        return;
    }
    let (kind, fields): (&str, Vec<&(String, Expr)>) = match w {
        Write::Insert { kind, fields, .. } => (kind, fields.iter().collect()),
        Write::Set { kind, sets, if_absent, .. } => (kind, sets.iter().chain(if_absent.iter().flatten()).collect()),
        _ => return,
    };
    let optional = crate::world::kind_info(kind).map(|i| i.optional).unwrap_or(&[]);
    for (f, e) in fields {
        if optional.contains(&f.as_str()) {
            continue;
        }
        let label = format!("value of {kind}.{f}");
        if let Some(because) = from_snapshot(e) {
            gap(label, because);
        } else if let Some((i, pure, kinds)) = SELS.with(|s| snapped(&s.borrow(), &mut |f| visit_reads(e, f))).filter(|_| !picks(e)) {
            // a fold of a snapshot selection (`snap.len()`): its kinds let go, the rest held; a
            // record picked from one (`snap.first(..)`) is copied as any read value is
            let because = SELS.with(|s| s.borrow()[i].3);
            if pure {
                gap(label, because);
            } else {
                gap_kinds(label, kinds, because);
            }
        }
    }
}

/// The value reads a field of a record picked from a selection (`sel.first(K::f).f`).
fn picks(e: &Expr) -> bool {
    let mut found = false;
    visit_reads(e, &mut |x| found |= matches!(x, Expr::Field { src: Src::Aggregate { .. }, .. }));
    found
}

/// The snapshot a value is read from, if any: why it may be stale.
fn from_snapshot(e: &Expr) -> Option<&'static str> {
    let mut leaves = Vec::new();
    e.leaves(&mut leaves);
    SNAPS.with(|s| s.borrow().iter().find(|(src, ..)| leaves.iter().any(|l| matches!(l, Expr::Field { src: x, .. } if x == src))).map(|(_, b, _)| *b))
}

/// The site a selection narrowed from another keeps (`<site>+<line>`): the first one's.
fn base(site: &str) -> &str {
    site.split('+').next().unwrap_or(site)
}

/// The snapshot selection `sel` is (or is narrowed from), and whether its predicate reads nothing
/// beyond its own records and request inputs (`own`).
fn sel_snapshot(sel: &SelRef, sels: &[(String, &'static str, String, &'static str)]) -> Option<(usize, bool)> {
    let i = sels.iter().position(|(b, ..)| b == base(&sel.site))?;
    let own = sel.all_lits().iter().all(|l| !matches!(l.atom, Atom::NonEmpty(_) | Atom::Exists { .. }) && l.atom.exprs().into_iter().all(|e| reads_only(e, &mut |x| matches!(x, Expr::Field { src: Src::Elem { depth, .. }, .. } if *depth == sel.depth))));
    Some((i, own))
}

/// Every read of `e` is one `ok` accepts (a literal, the request and `Old` read nothing).
fn reads_only(e: &Expr, ok: &mut dyn FnMut(&Expr) -> bool) -> bool {
    match e {
        Expr::Lit(_) | Expr::Input(_) | Expr::Old => true,
        Expr::Field { .. } | Expr::Agg { .. } => ok(e),
        Expr::Bin { l, r, .. } => reads_only(l, ok) && reads_only(r, ok),
        Expr::Call { args, .. } => args.iter().all(|a| reads_only(a, ok)),
        Expr::If { test, then, els } => atom_reads_only(test, ok) && reads_only(then, ok) && reads_only(els, ok),
    }
}

fn atom_reads_only(a: &Atom, ok: &mut dyn FnMut(&Expr) -> bool) -> bool {
    match a {
        // a selection's presence: as its count is
        Atom::NonEmpty(sel) => ok(&Expr::Agg { sel: Box::new(sel.clone()), op: crate::model::AggOp::Count, field: None, val: None }),
        Atom::Exists { .. } => false,
        a => a.exprs().into_iter().all(|e| reads_only(e, ok)),
    }
}

/// Visits every leaf read (`Expr::Field` or `Expr::Agg`) inside `e` (not descending into a
/// selection's own predicate).
fn visit_reads(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    match e {
        Expr::Lit(_) | Expr::Input(_) | Expr::Old => {}
        Expr::Field { .. } | Expr::Agg { .. } => f(e),
        Expr::Bin { l, r, .. } => {
            visit_reads(l, f);
            visit_reads(r, f);
        }
        Expr::Call { args, .. } => args.iter().for_each(|a| visit_reads(a, f)),
        Expr::If { test, then, els } => {
            visit_atom_reads(test, f);
            visit_reads(then, f);
            visit_reads(els, f);
        }
    }
}

fn visit_atom_reads(a: &Atom, f: &mut dyn FnMut(&Expr)) {
    match a {
        Atom::NonEmpty(sel) => f(&Expr::Agg { sel: Box::new(sel.clone()), op: crate::model::AggOp::Count, field: None, val: None }),
        Atom::Exists { .. } => {}
        a => a.exprs().into_iter().for_each(|e| visit_reads(e, f)),
    }
}

/// A decision on fields of a record read by `world.snapshot(K::key(..))` (`p.cents >= 0`): its own
/// precondition beside the snapshot's found, declared tolerated; a decision reading other records
/// too lets go the snapshot's kind alone.
fn record_decision(atom: &Atom) -> Option<String> {
    SNAPS.with(|s| {
        let s = s.borrow();
        if s.is_empty() {
            return None;
        }
        let mut first: Option<usize> = None;
        let mut pure = true;
        let mut kinds: Vec<&'static str> = Vec::new();
        visit_atom_reads(atom, &mut |x| match x {
            Expr::Field { src, .. } => match s.iter().position(|(r, ..)| r == src) {
                Some(i) => {
                    if first.is_some_and(|f| f != i) {
                        pure = false;
                    }
                    first.get_or_insert(i);
                    if let Src::Rec { kind, .. } = src {
                        if let Some(k) = crate::world::kind_info(kind).map(|i| i.name) {
                            if !kinds.contains(&k) {
                                kinds.push(k);
                            }
                        }
                    }
                }
                None => pure = false,
            },
            _ => pure = false,
        });
        let i = first?;
        let (_, because, found) = &s[i];
        // its own precondition, apart from the snapshot's found
        let label = format!("{found} [{}]", kinds.join(","));
        if pure {
            gap(label.clone(), because);
        } else {
            gap_kinds(label.clone(), kinds, because);
        }
        Some(label)
    })
}

/// A snapshot selection: its base site, kind, decision name, and why.
type SnapSel = (String, &'static str, String, &'static str);

/// The snapshot selections the reads `visit` gives touch: the first one's index, whether every read
/// is that one snapshot's own (`pure`), and every snapshot kind read. `None`: no snapshot read.
fn snapped(s: &[SnapSel], visit: &mut dyn FnMut(&mut dyn FnMut(&Expr))) -> Option<(usize, bool, Vec<&'static str>)> {
    if s.is_empty() {
        return None;
    }
    let mut first_snap: Option<usize> = None;
    let mut snap_kinds: Vec<&'static str> = Vec::new();
    let mut pure_own = true;
    let mut seen_other_snap = false;
    visit(&mut |x| {
        let sel = match x {
            Expr::Agg { sel, .. } | Expr::Field { src: Src::Aggregate { sel, .. }, .. } => sel,
            _ => {
                pure_own = false;
                return;
            }
        };
        match sel_snapshot(sel, s) {
            Some((i, sel_own)) => {
                if first_snap.is_none() {
                    first_snap = Some(i);
                } else if first_snap != Some(i) {
                    seen_other_snap = true;
                }
                if !sel_own {
                    pure_own = false;
                }
                let kind = s[i].1;
                if !snap_kinds.contains(&kind) {
                    snap_kinds.push(kind);
                }
            }
            None => {
                pure_own = false;
            }
        }
    });
    first_snap.map(|i| (i, pure_own && !seen_other_snap, snap_kinds))
}

/// While tracing, the name of the snapshot a question is about:
/// - If every value read by the question (and the snapshot selection's own predicate) comes from
///   one selection read by `world.snapshot`, the whole question is declared tolerated (`kinds: &[]`).
/// - If the question (or the snapshot selection's predicate) also reads another record (e.g.
///   `uses < coupon.max_uses` where `uses` is a `Payment` snapshot and `coupon` is a protected
///   `Coupon`), only the snapshot's kind(s) are declared tolerated (`kinds: &[snap_kind]`), while
///   every other record in the question stays protected as usual.
pub(crate) fn decision_of(atom: &Atom) -> Option<String> {
    if mode() != Mode::Trace {
        return None;
    }
    if let Some(label) = record_decision(atom) {
        return Some(label);
    }
    SELS.with(|s| {
        let s = s.borrow();
        let (i, pure, snap_kinds) = snapped(&s, &mut |f| visit_atom_reads(atom, f))?;
        if pure {
            gap(s[i].2.clone(), s[i].3);
            Some(s[i].2.clone())
        } else {
            let label = format!("{} [{}]", s[i].2, snap_kinds.join(","));
            gap_kinds(label.clone(), snap_kinds, s[i].3);
            Some(label)
        }
    })
}

/// A query (`Query<K, One>`, `Query<K, Many>`, `Query<K, All>`, or `Query<K, Grouped>`) that
/// [`World::snapshot`](crate::World::snapshot) can read stale without locking or commit validation.
pub trait ReadStale {
    /// The answer.
    type Out;
    #[doc(hidden)]
    fn read_stale(self, loc: &'static Location<'static>, because: &'static str) -> Self::Out;
}

fn label_at(kind: &str, loc: &Location) -> String {
    format!("{SNAPSHOT}{kind} at {}", site_text(loc))
}

fn read_stale_sel<K: KindView>(
    q: impl Get<Out = Sel<K>>,
    loc: &'static Location<'static>,
    because: &'static str,
) -> Sel<K>
where
    K::Rec: Deref<Target = K::Fields>,
{
    let label = label_at(K::INFO.name, loc);
    let sel = crate::trace::precondition(&label, || q.fetch(loc));
    if mode() == Mode::Trace {
        // the decision is named where a question asks it (`decision_of`)
        SELS.with(|s| s.borrow_mut().push((base(&sel.0.sel.site).to_string(), K::INFO.name, label, because)));
    }
    sel
}

impl<K: KindView> ReadStale for Query<K, One>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Option<Rec<K>>;
    fn read_stale(self, loc: &'static Location<'static>, because: &'static str) -> Option<Rec<K>> {
        let label = label_at(K::INFO.name, loc);
        let found = crate::trace::precondition(&label, || self.fetch(loc));
        if mode() == Mode::Trace {
            gap(label.clone(), because);
            if let Some(r) = &found {
                SNAPS.with(|s| s.borrow_mut().push((r.src(), because, label)));
            }
        }
        found
    }
}

impl<K: KindView> ReadStale for Query<K, Many>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn read_stale(self, loc: &'static Location<'static>, because: &'static str) -> Sel<K> {
        read_stale_sel(self, loc, because)
    }
}

impl<K: KindView> ReadStale for Query<K, All>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn read_stale(self, loc: &'static Location<'static>, because: &'static str) -> Sel<K> {
        read_stale_sel(self, loc, because)
    }
}

impl<K: KindView> ReadStale for Query<K, Grouped>
where
    K::Rec: Deref<Target = K::Fields>,
{
    type Out = Sel<K>;
    fn read_stale(self, loc: &'static Location<'static>, because: &'static str) -> Sel<K> {
        read_stale_sel(self, loc, because)
    }
}

impl<D: Deed> World<D> {
    /// Reads a record, or a selection, whose staleness the deed accepts, `because`: no lock is
    /// held and no commit-time check is made for it. `miq check` lists it under "accepted
    /// anomalies", and `miq check --deny-anomalies <Kind>` refuses it. Everything else the deed
    /// reads is protected as usual; only the read's decisions and the plain fields written from
    /// it are exempt.
    ///
    /// The answer is `world.get`'s: `Option<Rec<K>>` for one record (`K::key(..)`, `.first()`),
    /// [`Sel<K>`] for a selection (`K::filter(..)`, `.order_by(..).limit(..)`), the same records
    /// at request time.
    ///
    /// Of a selection, a decision that reads only the snapshot (`owed.is_empty()`,
    /// `owed.any(|r| r.tag == item.tag)`, `owed.len() > 0`, a field of `owed.first(K::f)`) is
    /// tolerated whole (`kinds: &[]`). A decision (or filter predicate) that also reads another
    /// stored record (`owed.len() < gate.limit`) tolerates only the snapshot's kind (`kinds:
    /// &[K]`), keeping every other record in the decision protected as usual.
    ///
    /// A field copied into a write from a record picked out of a snapshot selection
    /// (`owed.first(K::f)`) is protected, not tolerated: the export guards the write by the pick's
    /// own read (`when found r1`), and IR 1.0 has no tolerated form of a guarded write. Read the
    /// one record as a snapshot instead (`world.snapshot(K::filter(..).order_by(K::f).first(),
    /// ..)`): its plain fields are then copied stale, as of any one-record snapshot.
    ///
    /// **Writes per record of a snapshot selection are not tolerated** (`batch.for_each(|a| ..)`,
    /// exported `each(source(r0), ..)`): IR 1.0 has no tolerated form of them. Its `staleness`
    /// excuses a precondition, and its `written` declarations excuse a plain write's non-key
    /// field; neither covers which records an `each` ranges over, the keys it writes, nor an
    /// insert that skips a present record. Such a read is protected as any read a write depends
    /// on (a lock on the selection, the whole kind for a limited one), and is not listed as an
    /// accepted anomaly.
    ///
    /// Two uses are still validated at the commit, because IR 1.0 has no tolerated form of them:
    /// an optional field copied from the snapshot (`Order.note = plan.note`), and an answer field
    /// read from it. Either validates the whole read (`readSetValidation`): such a deed decides
    /// again where the record changed before its commit. A deed that copies plain fields only and
    /// answers nothing from the snapshot keeps the stale values.
    ///
    /// ```text
    /// let plan = world.snapshot(Plan::key(req.plan), "an order keeps the terms it saw").ok_or(Refuse::NoPlan)?;
    /// let owed = world.snapshot(Cleanup::filter(|r| r.done_at.is_none()), "an idempotent sweep");
    /// if owed.is_empty() { return Ok(()) }
    /// ```
    #[track_caller]
    pub fn snapshot<Q: ReadStale>(&self, q: Q, because: &'static str) -> Q::Out {
        q.read_stale(Location::caller(), because)
    }
}

/// Interns a string once across the process (never allocates again for repeated traces).
fn intern_str(s: String) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static STRS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut set = STRS.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap();
    if let Some(&existing) = set.get(s.as_str()) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.into_boxed_str());
    set.insert(leaked);
    leaked
}

/// Interns a slice of kind names once across the process.
fn intern_kinds(ks: Vec<&'static str>) -> &'static [&'static str] {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    if ks.is_empty() {
        return &[];
    }
    static KINDS: OnceLock<Mutex<HashMap<Vec<&'static str>, &'static [&'static str]>>> = OnceLock::new();
    let mut map = KINDS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    if let Some(&existing) = map.get(&ks) {
        return existing;
    }
    let leaked: &'static [&'static str] = Box::leak(ks.clone().into_boxed_slice());
    map.insert(ks, leaked);
    leaked
}

/// The snapshot tolerances of a deed's trace: one interned slice per `(deed, content)`, so
/// re-tracing the same deed reuses the cached `&'static` slice without allocating or leaking.
pub(crate) fn interned(name: &'static str, v: Vec<RawGap>) -> &'static [ToleratedAnomaly] {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    if v.is_empty() {
        return &[];
    }
    static ALL: OnceLock<Mutex<HashMap<(&'static str, Vec<RawGap>), &'static [ToleratedAnomaly]>>> = OnceLock::new();
    let mut map = ALL.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    let key = (name, v);
    if let Some(&existing) = map.get(&key) {
        return existing;
    }
    let anomalies: Vec<ToleratedAnomaly> = key
        .1
        .iter()
        .map(|g| ToleratedAnomaly {
            precondition: intern_str(g.precondition.clone()),
            kinds: intern_kinds(g.kinds.clone()),
            because: g.because,
        })
        .collect();
    let leaked: &'static [ToleratedAnomaly] = Box::leak(anomalies.into_boxed_slice());
    map.insert(key, leaked);
    leaked
}
