//! The lock plan's types: one value per lock, read by both renderers (the IR's claims and the
//! store's landing). No store text and no IR numbering: a lock names kinds, fields and trace
//! expressions; each renderer turns it into its own form with an exhaustive `match`.
//!
//! Example: a deed that guards "no booking of room R on day D" and a writer that inserts a booking
//! give two `PlannedLock`s of kind `Booking`, granularity `Fields { cols: [day, room] }`, target
//! `Values([day, room])`: the reader's `Exclusive` (role `Holder`), the writer's `Intent` (role
//! `Writer`). The IR renders them as `byFields` claims; Postgres as one advisory key taken
//! exclusive by the reader and shared by the writer.

use std::collections::BTreeSet;

use mithaq::inspect::{Expr, SelRef};

/// A trace write site of a deed: what the store and the export both index a writer's lock by.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WriteRef {
    pub deed: String,
    /// The write's trace site (`W::at`).
    pub at: String,
    /// The write's position among the path's writes (for the landing's per-write forms).
    pub index: usize,
}

/// The grouping a lock names, by field names (the IR renderer numbers them; the store needs the
/// names). One-to-one with `mithaq_ir::GroupingSpec`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Granularity {
    /// One record by its key (`GroupingSpec::ByKey`).
    Key,
    /// Every record of the kind (`GroupingSpec::WholeKind`).
    WholeKind,
    /// The records sharing these fields' values, or the value of a call over them
    /// (`GroupingSpec::ByFields`, `by_fn`): `call` is the unique key's text (`lower(code)`).
    Fields { cols: Vec<String>, call: Option<String> },
    /// The records whose `col` names a record of `target` with one `target_col` value
    /// (`GroupingSpec::ByJoin`).
    Join { col: String, target: String, target_col: String },
}

/// The lock's mode. `Intent` is a writer's shared lock that names no field: it conflicts only with
/// an exclusive lock. The illegal "intent but not shared" cannot be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LockMode {
    Exclusive,
    Shared,
    Intent,
}

/// A value a lock is named by.
#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    /// Known before the landing takes its locks: a request value, a constant, or a value the path
    /// read (the trace expression; its value where the path is concrete).
    Given(Expr),
    /// A join pin's value for a record whose join field holds this value: the target's field,
    /// through the target record (as this landing inserts it, else as stored).
    Through(Expr),
    /// A key over a call (`lower(code)`), applied to these arguments (one per call field).
    Call { name: String, args: Vec<Expr> },
}

/// What the lock covers. One-to-one with `mithaq_ir::ClaimOwner`, except `SelectionKey` (a
/// `Values` claim whose values the selection's own predicate pins) and `TakeParts` (a pool's take,
/// which the IR names as its writes).
#[derive(Clone, Debug, PartialEq)]
pub enum LockTarget {
    /// The named values (`Values`).
    Values(Vec<Term>),
    /// One record by its key, column by column (`Values` of the key; a row lock needs the
    /// columns).
    Record { key: Vec<(String, Expr)> },
    /// A guarded selection's own key: the values its equality fields are pinned to, the value of
    /// its join pin, or of the call a unique key is over (`Values`).
    SelectionKey(SelRef),
    /// Each record a selection holds, by its key (`Selected` where `write` deletes them).
    SelectionRows { sel: SelRef, write: Option<WriteRef> },
    /// The group of each record a selection's delete deletes, from its own values (`GroupOfWhere`).
    SelectionGroups { sel: SelRef, write: WriteRef },
    /// The group of the record a write targets, as stored when the lock is taken; with `set` the
    /// new group too (the fields the write sets, at their new values) (`GroupOf`/`GroupOfTarget`).
    StoredGroup { write: WriteRef, key: Vec<(String, Expr)>, set: Vec<(String, Expr)> },
    /// Each record a write per item of a list writes (`PerItem`): the item values by column.
    PerItem { write: Option<WriteRef>, list: Option<String>, cols: Vec<(String, Expr)> },
    /// The parts of a pool a take may pick (each part's group), `among` the pool it names.
    TakeParts { write: WriteRef, among: Vec<(String, Expr)>, vals: Vec<(Term, bool)> },
}

/// When the store takes the lock, relative to the landing's other statements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LockPhase {
    /// The one sorted advisory pass: known keys, and per-record keys of a selection.
    Sorted,
    /// The row-lock pass: `FOR <mode>` on rows, by table, in key order.
    Rows,
}

/// A row lock's strength, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowStrength {
    Share,
    NoKeyUpdate,
    Update,
}

/// The advisory label a store lock is named under (`K`, `K#row`, `K@call(cols)`, `K@f>T.tf`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Label {
    Kind,
    Row,
    Call(String),
    Join { col: String, target: String, target_col: String },
}

/// How the store realizes the lock: the closed set of lock families the landing has.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreForm {
    /// An advisory key: `hashtext(concat_ws('|', label, parts…))`.
    Advisory { label: Label },
    /// A row lock in this strength (`ordered`: several rows, in key order).
    RowLock { strength: RowStrength, ordered: bool },
    /// A group realized by its members' `K#row` holds: sound only for fixed membership.
    MemberHolds,
}

/// Why the store takes a lock the IR does not claim.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreOnlyWhy {
    /// A row lock that holds a re-check's record to the landing.
    RecheckHold,
    /// The rows of a multi-row write of a kind no `K#row` lock serializes, locked in key order.
    UnheldBulkOrder,
    /// A region owner's key, held while the owner's record is absent.
    RegionOwnerKey,
    /// The IR cannot name it (no claim form, or its value is no call value): taken, not claimed.
    Unnameable(String),
}

/// Whether the IR claims the lock. The store may take more than the IR claims, never less.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Exported {
    Claim,
    StoreOnly(StoreOnlyWhy),
}

/// Whose lock it is: a holder protects this deed's reads; a writer's is owed to other holders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Holder,
    Writer,
}

/// The obligation a lock discharges: for reports.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// `world.lock(..)` at this site.
    Explicit(String),
    /// A guarded question's selection or key (its label).
    Guard(String),
    /// A guarded question's record, held by its key (its label).
    Hold(String),
    /// A write that owes a lock to a holder.
    Write(WriteRef),
    /// A region's owner.
    Region,
}

/// One lock, as both renderers read it.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedLock {
    pub arena: String,
    pub kind: String,
    pub granularity: Granularity,
    pub target: LockTarget,
    pub mode: LockMode,
    pub phase: LockPhase,
    pub store: StoreForm,
    pub exported: Exported,
    /// Lean's `rowOnFound`.
    pub row_on_found: bool,
    /// The traced paths whose landing takes it (a deed's plan is their union).
    pub branches: BTreeSet<usize>,
    pub role: Role,
    pub origin: Origin,
}

impl PlannedLock {
    /// A canonical sort key: arena, kind, top-down granularity (`WholeKind` -> coarser `Fields`
    /// -> finer `Fields` -> `Join` -> `Key`), target kind, mode, values (§5 of the architecture:
    /// Lean's `rankedPair` tie-break order and `coarseCredit` top-down order).
    pub fn sort_key(&self) -> String {
        let g_rank = match &self.granularity {
            Granularity::WholeKind => "0".to_string(),
            Granularity::Fields { cols, call: None } => format!("1:{:04}:{}", cols.len(), cols.join(",")),
            Granularity::Fields { cols, call: Some(c) } => format!("2:{:04}:{c}:{}", cols.len(), cols.join(",")),
            Granularity::Join { col, target, target_col } => format!("3:{col}:{target}:{target_col}"),
            Granularity::Key => "4".to_string(),
        };
        let rank = match &self.target {
            LockTarget::Values(_) | LockTarget::Record { .. } => 0,
            LockTarget::SelectionKey(_) => 1,
            LockTarget::PerItem { .. } => 2,
            LockTarget::StoredGroup { .. } => 3,
            LockTarget::SelectionRows { .. } => 4,
            LockTarget::SelectionGroups { .. } => 5,
            LockTarget::TakeParts { .. } => 6,
        };
        format!("{}\u{1}{}\u{1}{g_rank}\u{1}{rank}\u{1}{:?}\u{1}{:?}\u{1}{:?}", self.arena, self.kind, self.mode, self.target, self.store)
    }
}

/// A traced path's locks, in canonical order: what one landing takes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathLockPlan {
    pub deed: String,
    pub path: usize,
    pub locks: Vec<PlannedLock>,
    /// Region declarations the path's elisions rest on: (parent, child, field).
    pub regions: Vec<(String, String, String)>,
    /// Obligations no lock form could discharge: the landing refuses the path.
    pub refusals: Vec<String>,
}

/// A deed's locks, the union over its traced paths (each lock's `branches` names them): what the
/// deed claims in `whole.miq`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeedLockPlan {
    pub deed: String,
    pub locks: Vec<PlannedLock>,
    /// Groupings the claims use, which the kind must declare: (kind, granularity).
    pub groupings: Vec<(String, Granularity)>,
    pub regions: Vec<(String, String, String)>,
}

/// Every deed's plan, in trace order (index = deed index in `whole.miq`).
#[derive(Clone, Debug, Default)]
pub struct CatalogLockPlan {
    pub deeds: Vec<DeedLockPlan>,
}

/// (D1) Two locks of one landing a total order does not place: the landing takes them in statement
/// order, so two landings taking them in opposite orders can deadlock (caught by `40P01`,
/// retried). A report, not a gate.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnorderedPair {
    pub deed: String,
    pub path: usize,
    pub first: String,
    pub second: String,
    pub why: String,
}
