//! Wire format convention:
//! - Every `enum` uses `#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields =
//!   "camelCase")]` with unit or named-struct variants only (zero positional tuple enum variants).
//! - Single-constructor Lean structures (`Join`, `DiffRel`) are plain JSON objects.

use serde::{Deserialize, Serialize};

pub type ArenaId = i64;
pub type KindId = i64;
pub type FieldId = i64;
pub type PermId = i64;
pub type CodeId = i64;
pub type FnId = u64;
pub type ReadId = u64;


#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase")]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Pair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase")]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// A list carried in the call's input map: length at `count`,
/// item `u` part `w` at `base + u * width + w`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSpec {
    pub count: FieldId,
    pub base: FieldId,
    pub width: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSpec {
    pub field: FieldId,
    pub desc: bool,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Atom {
    Input { field: FieldId },
    Fact { read: ReadId, field: FieldId },
    KeyOf { read: ReadId },
    /// Bound record/item field (`depth = 0` innermost; `field = -1` key, `-2` matched flag, `-3` rank).
    Slot { depth: u64, field: FieldId },
    /// Live stored field value at landing (for relative `UpdateMode::Live`).
    Old,
}

/// Composable selection pipeline over a single kind.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Query {
    Scan {
        kind: KindId,
        when: Option<Box<Pred>>,
    },
    Limit {
        inner: Box<Query>,
        order: Vec<OrderSpec>,
        n: Box<Val>,
    },
    Filter {
        inner: Box<Query>,
        when: Box<Pred>,
    },
    AsWritten {
        inner: Box<Query>,
        up_to: u64,
    },
}

/// A record-level lookup join attached to an `each`, `every`, or `fold` stream.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Join {
    pub source: ReadSource,
    /// Target field (`-1` = key) == value over enclosing slots.
    pub on: Vec<(FieldId, Val)>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ReadSource {
    Top { read: ReadId },
    Query { q: Box<Query> },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum OrderStatisticOp {
    Nth { index: Box<Val> },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AggregateOp {
    Count,
    Sum { field: FieldId },
    Max { field: FieldId },
    Min { field: FieldId },
    SumJoined { joins: Vec<Join>, body: Box<Val> },
}

/// Either op family (`Dependent.op`): the op tags of the two families are distinct, so the
/// wire is the bare op, decoded by its tag.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PickOp {
    Order(OrderStatisticOp),
    Aggregate(AggregateOp),
}

impl OrderStatisticOp {
    pub fn first() -> Self {
        Self::Nth { index: Box::new(Val::Const { n: 0 }) }
    }
    pub fn index(&self) -> &Val {
        match self {
            Self::Nth { index } => index,
        }
    }
    /// Whether this is `nth (const 0)`.
    pub fn is_first(&self) -> bool {
        matches!(self.index(), Val::Const { n: 0 })
    }
}

/// Unified value algebra (replaces `Expr`, `Change`, and `PerRecord`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Val {
    Const {
        n: i64,
    },
    Atom {
        a: Atom,
    },
    /// 1 if present (non-NULL), 0 if absent.
    Holds {
        a: Atom,
    },
    Bin {
        op: BinOp,
        l: Box<Val>,
        r: Box<Val>,
    },
    Ite {
        cond: Box<Pred>,
        t: Box<Val>,
        f: Box<Val>,
    },
    Apply {
        #[serde(rename = "fn")]
        fn_id: FnId,
        args: Vec<Val>,
    },
    InList {
        v: Box<Val>,
        list: ListSpec,
    },
    OpaqueRead {
        #[serde(rename = "fn")]
        fn_id: FnId,
        reads: Vec<ReadId>,
        inputs: Vec<FieldId>,
        list: Option<ListSpec>,
    },
    OpaqueFold {
        #[serde(rename = "fn")]
        fn_id: FnId,
        sources: Vec<ReadSource>,
        args: Vec<Val>,
        /// The fields the fold reads from each row of each source (besides its key): the runtime
        /// hands it only these. Absent = the whole record.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fields: Option<Vec<FieldId>>,
    },
    OrderStatistic {
        source: ReadSource,
        op: OrderStatisticOp,
        field: Option<FieldId>,
    },
    Aggregate {
        source: ReadSource,
        op: AggregateOp,
        field: Option<FieldId>,
    },
    Among {
        source: ReadSource,
        v: Box<Val>,
    },
    ListFold {
        list: ListSpec,
        joins: Vec<Join>,
        body: Box<Val>,
        summary: Option<FnId>,
        /// Further bodies folded over the same items, each summed on its own.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra: Vec<Val>,
    },
    Carries {
        read: ReadId,
        field: Option<FieldId>,
        list: ListSpec,
        scope: Vec<(ReadId, FieldId)>,
    },
}

/// Unified predicate algebra (replaces `Cond`, `Filter`, `PickFilter`, and `EachCond`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Pred {
    Cmp {
        l: Box<Val>,
        op: CmpOp,
        r: Box<Val>,
    },
    Holds {
        a: Atom,
    },
    InList {
        v: Box<Val>,
        list: ListSpec,
    },
    InTuple {
        pairs: Vec<(Val, FieldId)>,
        list: ListSpec,
    },
    Not {
        p: Box<Pred>,
    },
    And {
        ps: Vec<Pred>,
    },
    Or {
        ps: Vec<Pred>,
    },
    Found {
        source: ReadSource,
    },
    CountAtLeast {
        source: ReadSource,
        n: Box<Val>,
    },
    Follow {
        kind: KindId,
        key: Box<Val>,
        when: Box<Pred>,
    },
    Diffs {
        read: ReadId,
        kind: KindId,
        key: Box<Val>,
        terms: Vec<DiffTerm>,
        rels: Vec<DiffRel>,
    },
    Unmarked {
        read: ReadId,
    },
    Every {
        items: Items,
        joins: Vec<Join>,
        body: Box<Pred>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Items {
    List { l: ListSpec },
    Source { s: ReadSource },
    Opaque { v: Box<Val> },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DiffTerm {
    Field { f: FieldId },
    Val { v: Box<Val> },
}

/// Difference relation: `term[x] - term[y] <= c`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRel {
    pub x: u64,
    pub y: u64,
    pub c: i64,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase")]
pub enum SetOp {
    Assign,
    Add,
    Sub,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum UniqueFilter {
    All,
    WhereHeld,
    WherePred { when: Pred },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum InsertConflict {
    #[serde(rename = "abort")]
    Refuse,
    Same,
    Nothing {
        unique_fields: Vec<FieldId>,
        by_fn: Option<FnId>,
        filter: UniqueFilter,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum UpdateMode {
    Fixed {
        op: SetOp,
        val: Val,
    },
    Live {
        val: Val,
    },
    /// Lands only if `guard_field = guard_val`.
    ValueCas {
        guard_field: FieldId,
        guard_val: i64,
        op: SetOp,
        val: Val,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum WhereAction {
    Delete,
    Set {
        field: FieldId,
        op: SetOp,
        val: Val,
    },
}

/// Unified write algebra (8 variants).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Write {
    Insert {
        kind: KindId,
        key: Val,
        fields: Vec<(FieldId, Val)>,
        on_conflict: InsertConflict,
    },
    Set {
        kind: KindId,
        key: Val,
        field: FieldId,
        mode: UpdateMode,
        if_absent: Option<Vec<(FieldId, Val)>>,
    },
    Delete {
        kind: KindId,
        key: Val,
        if_present: bool,
    },
    Unset {
        kind: KindId,
        key: Val,
        field: FieldId,
    },
    Fill {
        kind: KindId,
        key: Val,
        field: FieldId,
        val: Val,
    },
    WhereOp {
        query: Query,
        action: WhereAction,
    },
    When {
        cond: Pred,
        body: Vec<Write>,
    },
    Each {
        items: Items,
        joins: Vec<Join>,
        cond: Option<Pred>,
        body: Vec<Write>,
    },
    Message {
        arena: ArenaId,
        kind: KindId,
        payload: Vec<(FieldId, Val)>,
    },
    /// Changes `field` on exactly one record of `kind` among those matching `among`, chosen by
    /// the store (any one that keeps the kind's bounds), and optionally records the choice.
    SetOneOf {
        kind: KindId,
        among: Pred,
        field: FieldId,
        change: Val,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pick_into: Option<PickInto>,
    },
}


#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum GroupingSpec {
    ByKey,
    WholeKind,
    ByFields {
        fields: Vec<FieldId>,
        by_fn: Option<FnId>,
    },
    /// (Lean `byJoin`) Join-pinned grouping: the group of a record through the foreign key `field`
    /// to `target.target_field`, i.e. one lock per joined target record (Mithaq emits no such
    /// grouping yet; the exporter's claims stay `byFields`).
    ByJoin {
        field: FieldId,
        target: KindId,
        target_field: FieldId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ClaimOwner {
    Values { vals: Vec<Val> },
    PerItem { list: ListSpec, parts: Vec<FieldId> },
    /// The group, under grouping `grouping` of kind `kind`, of the record at `key` as stored when
    /// the landing takes the lock (with each field of `set` at its value). On an other actor's body
    /// only (`mithaq-pg/src/sql.rs` `stored_lock`).
    GroupOf {
        kind: KindId,
        key: Val,
        grouping: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        set: Vec<(FieldId, Val)>,
    },
    /// By key, each record the scan of the body's top-level write `write` (a `whereOp`) selects, as
    /// stored when the landing takes the lock: the store's captured keys. On an other actor's body
    /// only.
    Selected { write: u64 },
    /// (Lean `groupOfWhere`) The group, under grouping `grouping` of `kind`, of each record the
    /// scan of the body's top-level write `write` (a bare-scan `whereOp` that deletes `kind`)
    /// selects, from the record's own values at the landing: the group names the store's captured
    /// rows take in its lock pass (`mithaq-pg/src/sql.rs` `writer_locks`'s delete-of-a-selection
    /// arm, `PERFORM.. concat_ws(..) FROM.. d WHERE <pred>`) before the `recheck:selection`. The
    /// grouping's fields are fixed (no write moves a record among its groups), which is what lets
    /// Lean read the selection's rows as the group's rows. On an other actor's body only. A decoder
    /// without refuses the line.
    GroupOfWhere {
        write: u64,
        grouping: u64,
    },
    /// (Lean `perRow`) One granule per row returned by top-level read `read`, each valued from
    /// `vals` (using `slot 0 w`, `-1` for key, `w >= 0` for field, or call-only).
    PerRow {
        read: ReadId,
        vals: Vec<Val>,
    },
    /// (Lean `groupOfTarget`) Read-free target group of the record updated by top-level write
    /// `write` of kind `kind` under grouping `grouping`, with optional call-only `set` field
    /// overrides for post-write groups.
    GroupOfTarget {
        kind: KindId,
        write: u64,
        grouping: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        set: Vec<(FieldId, Val)>,
    },
}

/// The region a claim covers: the shape of a `PessimisticClaim` and of an
/// `OptimisticCheck::LeaseCheck` (no family flag: the family is where the claim sits).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Claim {
    pub arena: ArenaId,
    pub kind: KindId,
    #[serde(rename = "granularity")]
    pub grouping: u64,
    #[serde(rename = "granule")]
    pub owner: ClaimOwner,
    pub shared: bool,
    pub fields: Option<Vec<FieldId>>,
    /// An intent lock: a writer's shared lock naming no fields (the store's shared writer key,
    /// `writers_share`): it conflicts only with a reader's exclusive lock and blocks no writer.
    /// Written only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub intent: bool,
    /// The landing also row-locks the record the deed reads `found` at this lock's key, before its
    /// validation. Written only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub row_on_found: bool,
}

/// Blocks conflicting peers up front.
pub type PessimisticClaim = Claim;

/// Nothing blocks up front; a concurrent change is detected at landing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum OptimisticCheck {
    #[serde(rename = "versionCas")]
    RowCas { read: ReadId, field: FieldId },
    #[serde(rename = "granuleValidation")]
    LeaseCheck(Claim),
    #[serde(rename = "readSetValidation")]
    ReadsSnapshot {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scans: Vec<ScanEntry>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScanEntry {
    pub at: String,
    #[serde(rename = "as")]
    pub as_: ScanAs,
    /// (Lean) The branch guard: the keeper re-checks this entry only where the guard holds on the
    /// decision's facts (`ScanEntry.when`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Pred>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScanAs {
    Set,
    Value,
    Found,
}

/// A deed's own protections, by family (structural protection lives on `Arena`).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeedProtections {
    pub pessimistic: Vec<PessimisticClaim>,
    pub optimistic: Vec<OptimisticCheck>,
}

impl DeedProtections {
    /// Whether the deed rests on its reads (`ReadsSnapshot` present).
    pub fn reads_snapshot(&self) -> bool {
        self.optimistic
            .iter()
            .any(|c| matches!(c, OptimisticCheck::ReadsSnapshot { .. }))
    }

    /// Every `RowCas` as `(read, field)`.
    pub fn row_cas(&self) -> impl Iterator<Item = (ReadId, FieldId)> + '_ {
        self.optimistic.iter().filter_map(|c| match c {
            OptimisticCheck::RowCas { read, field } => Some((*read, *field)),
            _ => None,
        })
    }

    /// Every `LeaseCheck` claim.
    pub fn lease_checks(&self) -> impl Iterator<Item = &Claim> + '_ {
        self.optimistic.iter().filter_map(|c| match c {
            OptimisticCheck::LeaseCheck(cl) => Some(cl),
            _ => None,
        })
    }

    /// Every claim of either family, with `true` for an optimistic `LeaseCheck`.
    pub fn all_claims(&self) -> impl Iterator<Item = (&Claim, bool)> + '_ {
        self.pessimistic
            .iter()
            .map(|c| (c, false))
            .chain(self.lease_checks().map(|c| (c, true)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ReadKind {
    ByKey { key: Val },
    Select { q: Query },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Read {
    pub kind: KindId,
    pub spec: ReadKind,
    /// (Lean) Proposal read: a `.select` read whose returned rows act as a past-state candidate
    /// list carried into the deciding transaction, rather than re-observed live at commit. Written
    /// only where true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub proposal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "StagedWire", from = "StagedWire")]
pub struct Staged {
    pub input: FieldId,
    pub read: ReadId,
    pub field: FieldId,
    pub pick: Option<PickOp>,
    pub source: Option<Val>,
}

/// The two wire forms of a dependent entry: `{input, source}` or `{input, read, field, op}`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum StagedWire {
    Source { input: FieldId, source: Val },
    Field { input: FieldId, read: ReadId, field: FieldId, op: Option<PickOp> },
}

impl From<Staged> for StagedWire {
    fn from(s: Staged) -> Self {
        match s.source {
            Some(source) => StagedWire::Source { input: s.input, source },
            None => StagedWire::Field { input: s.input, read: s.read, field: s.field, op: s.pick },
        }
    }
}

impl From<StagedWire> for Staged {
    fn from(w: StagedWire) -> Self {
        match w {
            StagedWire::Source { input, source } => Staged { input, read: 0, field: 0, pick: None, source: Some(source) },
            StagedWire::Field { input, read, field, op } => Staged { input, read, field, pick: op, source: None },
        }
    }
}

pub type Dependent = Staged;

/// The value a dependent entry stands for (Lean's `Meaning.dependentValue`): its source, else the
/// read's field, or its op over the read's records.
pub fn dependent_value(s: &Staged) -> Val {
    if let Some(v) = &s.source {
        return v.clone();
    }
    let source = ReadSource::Top { read: s.read };
    match &s.pick {
        None => Val::Atom { a: Atom::Fact { read: s.read, field: s.field } },
        Some(PickOp::Order(op)) => Val::OrderStatistic { source, op: op.clone(), field: Some(s.field) },
        Some(PickOp::Aggregate(op)) => Val::Aggregate { source, op: op.clone(), field: Some(s.field) },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Premise {
    pub holds: Pred,
    pub code: CodeId,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeforeMsg {
    pub arena: ArenaId,
    pub writes: Vec<Write>,
    #[serde(rename = "validations")]
    pub notes: Vec<(FieldId, Val)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Policy {
    #[serde(rename = "reject")]
    Refuse,
    Wait { bound: Option<i64> },
    Proceed,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkRule {
    #[serde(rename = "precondition")]
    pub premise: u64,
    pub policy: Policy,
    pub scope: Vec<ReadId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeedCase {
    pub when: Pred,
    pub writes: Vec<Write>,
    pub payload: Vec<Val>,
    #[serde(rename = "compensatable")]
    pub before: Option<Vec<BeforeMsg>>,
    #[serde(rename = "outbox")]
    pub owed: Option<Vec<Write>>,
    /// The case's sagas and ending, as its writes are its own; written only where not empty, as
    /// Lean's encoder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sagas: Vec<Saga>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<Ends>,
}

/// What the relay does while a saga's provider is not reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Unreached {
    ForwardRecovery,
    None,
}

/// What a definite refusal by the provider asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnRejection {
    Compensate,
    None,
}

/// The outcome an ending declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EndsAs {
    Completion,
    Compensation,
    Undetermined,
}

/// An instance open while its record lacks every listed field.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SagaOpen {
    pub absent: Vec<FieldId>,
}

/// A branch's outbox entry `outbox` is saga `name`; each record of `kind` the deciding message
/// writes is one instance. `lease` in µs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Saga {
    pub outbox: u64,
    pub name: i64,
    pub kind: KindId,
    pub mark: bool,
    pub lease: i64,
    pub unreached: Unreached,
    pub on_rejection: OnRejection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<SagaOpen>,
    /// An instance ends when its cross-arena step lands; written only where true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ends_when_step_lands: bool,
    /// The step is conditioned on the version of a read (`ifVersion`); written only where present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_version: Option<SagaVersion>,
}

/// A saga's step conditioned on the version of read `read`: the step replaces the record `read`
/// found, its payload field `key_field` holding that record's key and its payload field `field`
/// the record's version field `field` as read. The receiving keeper lands it only while that
/// version is current (`version_match`). Text: `ifVersion: r0.3 key .0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SagaVersion {
    pub read: u64,
    pub field: i64,
    pub key_field: i64,
}

/// The branch ends the instances of saga `saga` whose records it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ends {
    pub saga: i64,
    #[serde(rename = "as")]
    pub as_: EndsAs,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Deed {
    pub permission: PermId,
    #[serde(rename = "locked")]
    pub claimed: bool,
    pub decides_in: ArenaId,
    pub protections: DeedProtections,
    pub reads: Vec<Read>,
    #[serde(rename = "preconditions")]
    pub premises: Vec<Premise>,
    pub writes: Vec<Write>,
    pub payload: Vec<Val>,
    #[serde(rename = "validations")]
    pub notes: Vec<(FieldId, Val)>,
    #[serde(rename = "dependent")]
    pub staged: Vec<Staged>,
    pub cases: Vec<DeedCase>,
    #[serde(rename = "compensatable")]
    pub before: Vec<BeforeMsg>,
    #[serde(rename = "outbox")]
    pub owed: Vec<Write>,
    pub marks: Vec<MarkRule>,
    /// The default branch's sagas and ending; written only where not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sagas: Vec<Saga>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<Ends>,
    /// The call input field carrying the client's idempotency key; absent = unkeyed (written only
    /// where present, as Lean's encoder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<FieldId>,
}

/// An arena's answers store: the kind its keeper stores each decision and refusal in under the
/// request's key, and how long a key lives (seconds).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Answers {
    pub kind: KindId,
    pub lifetime: i64,
}

// ---------------------------------------------------------------------------
// Kinds, Clauses, Arenas & Side Declarations
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kind {
    pub kind: KindId,
    pub arena: ArenaId,
    pub fields: Vec<FieldId>,
    pub arrive: bool,
    pub leave: bool,
    pub raise: Vec<FieldId>,
    pub lower: Vec<FieldId>,
    pub optional: Vec<FieldId>,
    pub clear: Vec<FieldId>,
    pub fill: Vec<FieldId>,
    #[serde(rename = "granularities")]
    pub groupings: Vec<GroupingSpec>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub message: bool,
    /// Where the kind's record ids come from; written only when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<IdSource>,
    /// the kind's declared composite uniques, each a list of field ids; inert in the kernel
    /// (enforcement parked); written only when non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uniques: Vec<Vec<FieldId>>,
}

/// `generated` the runtime mints each id (fresh); `callerSupplied` the caller gives each, unique to
/// its insert; `derived` computed from other values (a natural key: two inserts may meet on one);
/// `counter` the id embeds a field of a record the deed read and raised in the same message
/// (TPC-C's new-order number is its district's `d_next_o_id`).
///
/// The wire keeps the three old values as plain strings and writes `counter` as an object:
/// `"derived"` / `{"tag":"counter","kind":8,"field":5}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdSource {
    Generated,
    CallerSupplied,
    Derived,
    Counter { kind: KindId, field: FieldId },
}

impl Serialize for IdSource {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct CounterRef {
            tag: &'static str,
            kind: KindId,
            field: FieldId,
        }
        match self {
            IdSource::Generated => s.serialize_str("generated"),
            IdSource::CallerSupplied => s.serialize_str("callerSupplied"),
            IdSource::Derived => s.serialize_str("derived"),
            IdSource::Counter { kind, field } => CounterRef { tag: "counter", kind: *kind, field: *field }.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for IdSource {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Plain(String),
            Counter { tag: String, kind: KindId, field: FieldId },
        }
        match Repr::deserialize(d)? {
            Repr::Plain(s) => match s.as_str() {
                "generated" => Ok(IdSource::Generated),
                "callerSupplied" => Ok(IdSource::CallerSupplied),
                "derived" => Ok(IdSource::Derived),
                other => Err(D::Error::custom(format!("unknown id source {other:?}"))),
            },
            Repr::Counter { tag, kind, field } if tag == "counter" => Ok(IdSource::Counter { kind, field }),
            Repr::Counter { tag, .. } => Err(D::Error::custom(format!("unknown id source tag {tag:?}"))),
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RetestTarget {
    #[serde(rename = "precondition")]
    Premise {
        idx: u64,
    },
    #[serde(rename = "case")]
    Kase {
        idx: u64,
    },
    Value {
        v: Val,
    },
    Write {
        #[serde(rename = "case")]
        kase: Option<u64>,
        write_path: Vec<u64>,
    },
    /// (Lean `outbox`) Validation target naming an outbox write at `write_path` of own branch
    /// (`None`) or case `Some(c)` (inheriting `deed.owed` when `case.owed` is `None`).
    Outbox {
        #[serde(rename = "case")]
        kase: Option<u64>,
        write_path: Vec<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepBound {
    pub field: FieldId,
    pub delta: i64,
}

/// Optimistic arena clauses: the landing re-checks and refuses with `code` on a concurrent change.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum OptimisticClause {
    #[serde(rename = "readValidation")]
    Notes {
        code: CodeId,
    },
    #[serde(rename = "preconditionValidation")]
    PredicateCas {
        perm: PermId,
        target: RetestTarget,
        code: CodeId,
    },
    ParentVersionCas {
        child_kind: KindId,
        parent_key_field: FieldId,
        parent_kind: KindId,
        version_field: FieldId,
        code: CodeId,
    },
}

/// Structural arena clauses: an invariant the store itself keeps on every write.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StructuralClause {
    Unique {
        kind: KindId,
        fields: Vec<FieldId>,
        code: CodeId,
        by_fn: Option<FnId>,
        filter: UniqueFilter,
    },
    #[serde(rename = "referenceIntegrity")]
    ForeignKey {
        kind: KindId,
        field: FieldId,
        target: KindId,
        code: CodeId,
    },
    #[serde(rename = "referenceOnWrite")]
    Pointer {
        kind: KindId,
        field: FieldId,
        target: KindId,
        code: CodeId,
    },
    Raises {
        kind: KindId,
        field: FieldId,
        code: CodeId,
    },
    /// (Lean) A parent version that only rises: every writer of the kind either inserts the record
    /// or raises the field by a positive amount, and no writer deletes it. Weaker than `raises`,
    /// which the store must show as the exact increment each writer makes.
    Rises {
        kind: KindId,
        field: FieldId,
        code: CodeId,
    },
    Steps {
        kind: KindId,
        fields: Vec<FieldId>,
        bounds: Vec<Vec<StepBound>>,
        code: CodeId,
    },
    Count {
        kind: KindId,
        group_field: FieldId,
        cond: Vec<(FieldId, CmpOp, i64)>,
        #[serde(rename = "valueValidation")]
        val_note: FieldId,
        #[serde(rename = "boundValidation")]
        bound_note: FieldId,
        code: CodeId,
    },
}

/// An arena clause, by family: `{"tag": "optimistic", "mech": {...}}` or
/// `{"tag": "structural", "mech": {...}}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Clause {
    Optimistic { mech: OptimisticClause },
    Structural { mech: StructuralClause },
}

impl Clause {
    /// The `PredicateCas` parts `(perm, target, code)`, if this is one.
    pub fn as_predicate_cas(&self) -> Option<(PermId, &RetestTarget, CodeId)> {
        match self {
            Clause::Optimistic {
                mech: OptimisticClause::PredicateCas { perm, target, code },
            } => Some((*perm, target, *code)),
            _ => None,
        }
    }

    /// The mechanism's wire tag (`readValidation`, `preconditionValidation`, `unique`, ...).
    pub fn mech_tag(&self) -> &'static str {
        match self {
            Clause::Optimistic { mech } => match mech {
                OptimisticClause::Notes { .. } => "readValidation",
                OptimisticClause::PredicateCas { .. } => "preconditionValidation",
                OptimisticClause::ParentVersionCas { .. } => "parentVersionCas",
            },
            Clause::Structural { mech } => match mech {
                StructuralClause::Unique { .. } => "unique",
                StructuralClause::ForeignKey { .. } => "referenceIntegrity",
                StructuralClause::Pointer { .. } => "referenceOnWrite",
                StructuralClause::Raises { .. } => "raises",
                StructuralClause::Rises { .. } => "rises",
                StructuralClause::Steps { .. } => "steps",
                StructuralClause::Count { .. } => "count",
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Arena {
    pub arena: ArenaId,
    pub readable: bool,
    pub required: Vec<Clause>,
    pub runs: Vec<Clause>,
    #[serde(rename = "outbox")]
    pub owed: Option<KindId>,
    /// Written only where present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Answers>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    pub arena: ArenaId,
    pub writes: Vec<Write>,
    #[serde(default, skip_serializing_if = "BodyProtections::is_empty")]
    pub protections: BodyProtections,
    /// The body opens saga `opens` / ends saga `ends`; the inputs its source deed's preconditions
    /// hold. Each written only where present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<FieldId>,
    /// (Lean) The outbox entries the body's commit sends, a deed's `outbox` shape; written only
    /// where non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Write>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BodyProtections {
    #[serde(default)]
    pub pessimistic: Vec<PessimisticClaim>,
}

impl BodyProtections {
    pub fn is_empty(&self) -> bool {
        self.pessimistic.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitRank {
    pub arena: ArenaId,
    pub kind: KindId,
    pub rank: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guard {
    pub kind: KindId,
    pub field: FieldId,
    pub arena: ArenaId,
    #[serde(rename = "lockKind")]
    pub claim_kind: KindId,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrittenDecl {
    pub perm: PermId,
    pub kind: KindId,
    pub field: FieldId,
    pub value: Val,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayloadDecl {
    pub perm: PermId,
    pub field: FieldId,
    pub value: Val,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum KeepKind {
    MayBeGone,
    KeeperRule { code: CodeId },
    #[serde(rename = "validation")]
    Recheck { code: CodeId },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceDecl {
    pub perm: PermId,
    pub kind: KindId,
    pub field: FieldId,
    pub value: Val,
    pub target: KindId,
    #[serde(rename = "stored")]
    pub keep: KeepKind,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub kind: KindId,
    pub field: Option<FieldId>,
    pub steps: Vec<(i64, i64)>,
    /// The state a record is in while the field holds nothing; a step from it is a first fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_absent: Option<i64>,
    /// The state standing for "no record": a step from it is an insert, a step to it a delete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_absent: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tie {
    pub one: Machine,
    pub other: Machine,
    pub x: Vec<i64>,
    pub y: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Deadline {
    pub machine: Machine,
    pub lasts: Vec<(i64, i64, i64)>,
    pub entered: Option<FieldId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimedTie {
    pub one: Deadline,
    pub other: Deadline,
    pub x: Vec<i64>,
    pub y: Vec<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ending {
    pub name: i64,
    pub compensation: bool,
    pub bound: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase")]
pub enum Rest {
    #[serde(rename = "atCommit")]
    AtLanding,
    #[serde(rename = "anomaly")]
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub perm: PermId,
    pub sealed: i64,
    pub rests: Vec<Rest>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PessimisticPolicy {
    #[serde(rename = "materializers")]
    pub guards: Vec<Guard>,
    pub wait_ranks: Vec<WaitRank>,
    /// (Lean) Keyed region locks, written only where not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<RegionDecl>,
}

/// (Lean) A region lock declaration: a non-intent lock on `lock_kind` at `lock_granularity` with
/// key `v` protects records of `target_kind` whose immutable foreign-key field `target_key_field`
/// equals `v`, optionally restricted to the watched `fields`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegionDecl {
    pub lock_kind: KindId,
    pub lock_granularity: u64,
    pub target_kind: KindId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_key_field: Option<FieldId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<FieldId>>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Design {
    pub time: KindId,
    pub clock: ArenaId,
    pub kinds: Vec<Kind>,
    pub arenas: Vec<Arena>,
    pub deeds: Vec<Deed>,
    pub others: Vec<Body>,
    pub pessimistic: PessimisticPolicy,
    pub written: Vec<WrittenDecl>,
    pub payload: Vec<PayloadDecl>,
    pub references: Vec<ReferenceDecl>,
    pub machines: Vec<Machine>,
    pub ties: Vec<Tie>,
    pub deadlines: Vec<Deadline>,
    pub timed_ties: Vec<TimedTie>,
    pub endings: Vec<Ending>,
    #[serde(rename = "staleness")]
    pub windows: Option<Vec<Window>>,
    pub compared: Option<Vec<FieldId>>,
    /// Sagas declared externally: opened or ended here, declared in full in the whole design.
    /// Written only where not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sagas: Vec<Saga>,
    /// (Lean) Tombed kinds: deleted only by a relay after a tombstone committed, or by an exempt
    /// body. Written only where not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tombs: Vec<TombDecl>,
    /// Bounds every record of a kind keeps between its own fields (`used <= cap`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub record_bounds: Vec<RecordBound>,
    /// Bounds a fold over each group of a kind keeps against a field or a constant
    /// (the parts of one pool sum to at most its cap).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_folds: Vec<GroupFold>,
    /// (Lean /) Declared arena predicates (store-assumed or SMT-checked). Omitted when empty for
    /// backward compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arena_predicates: Vec<ArenaPredicate>,
}

/// (Lean /) Explicit trust pricing for an [`ArenaPredicate`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", deny_unknown_fields)]
pub enum PredicateTrust {
    SmtChecked { solver: String, digest: String },
    StoreAssumed { mechanism: String },
}

/// (Lean /) A declared arena-level predicate over an arena and its kinds.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArenaPredicate {
    pub id: String,
    pub arena: ArenaId,
    pub kinds: Vec<KindId>,
    pub label: String,
    pub trust: PredicateTrust,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
}

/// (Lean) Kind `kind` is deleted only by relays whose openers first insert a `tomb` record (which
/// never leaves) at the deleted key, or by the bodies `exempt` (indices into `others`) under the
/// named assumption `ExemptDeletesOnlyRefused`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TombDecl {
    pub kind: KindId,
    pub tomb: KindId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt: Vec<u64>,
}

/// A bound each record of `kind` keeps: difference relations `terms[x] - terms[y] <= c` over the
/// record's own fields and constants.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordBound {
    pub kind: KindId,
    pub terms: Vec<DiffTerm>,
    pub rels: Vec<DiffRel>,
}

/// A bound each group of `kind` keeps: `fold` over the group's records stands in relation `rel`
/// to `other`. The group is the records that agree on granularity `grouping` of the kind.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupFold {
    pub kind: KindId,
    pub grouping: i64,
    pub fold: AggregateOp,
    pub rel: CmpOp,
    pub other: FoldOther,
}

/// The right-hand side of a [`GroupFold`]: a field of the group's owning record, or a constant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FoldOther {
    Field { kind: KindId, field: FieldId },
    Const { n: i64 },
}

/// Where a [`Write::SetOneOf`] records which record it picked: field `field` of the record of
/// `kind` at `key`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PickInto {
    pub kind: KindId,
    pub key: Val,
    pub field: FieldId,
}

/// Whom a lock form offered by a store stops: every writer of the granule, or only the requests
/// that ask for the lock themselves (an advisory lock).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LockBinding {
    EveryWriter,
    #[default]
    LockersOnly,
}

/// One lock form a store offers on an arena, with whom it stops.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LockFormOffer {
    pub form: String,
    #[serde(default)]
    pub binds: LockBinding,
}

impl From<&str> for LockFormOffer {
    fn from(form: &str) -> Self {
        Self { form: form.to_string(), binds: LockBinding::default() }
    }
}

impl From<String> for LockFormOffer {
    fn from(form: String) -> Self {
        Self { form, binds: LockBinding::default() }
    }
}

// ---------------------------------------------------------------------------
// Ergonomic Builders
// ---------------------------------------------------------------------------

impl Design {
    pub fn empty(time: KindId, clock: ArenaId) -> Self {
        Self {
            time,
            clock,
            kinds: Vec::new(),
            arenas: Vec::new(),
            deeds: Vec::new(),
            others: Vec::new(),
            pessimistic: PessimisticPolicy::default(),
            written: Vec::new(),
            payload: Vec::new(),
            references: Vec::new(),
            machines: Vec::new(),
            ties: Vec::new(),
            deadlines: Vec::new(),
            timed_ties: Vec::new(),
            endings: Vec::new(),
            windows: None,
            compared: None,
            sagas: Vec::new(),
            tombs: Vec::new(),
            record_bounds: Vec::new(),
            group_folds: Vec::new(),
            arena_predicates: Vec::new(),
        }
    }
}

impl Kind {
    /// Creates a `Kind` with default primary-key grouping (`GroupingSpec::ByKey` at index 0).
    pub fn new(kind: KindId, arena: ArenaId, fields: Vec<FieldId>) -> Self {
        Self {
            kind,
            arena,
            fields,
            arrive: false,
            leave: false,
            raise: Vec::new(),
            lower: Vec::new(),
            optional: Vec::new(),
            clear: Vec::new(),
            fill: Vec::new(),
            groupings: vec![GroupingSpec::ByKey],
            message: false,
            ids: None,
            uniques: Vec::new(),
        }
    }
}

impl Deed {
    pub fn new(permission: PermId, decides_in: ArenaId) -> Self {
        Self {
            permission,
            claimed: false,
            decides_in,
            protections: DeedProtections::default(),
            reads: Vec::new(),
            premises: Vec::new(),
            writes: Vec::new(),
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
        }
    }
}

impl Arena {
    pub fn new(arena: ArenaId, readable: bool) -> Self {
        Self {
            arena,
            readable,
            required: Vec::new(),
            runs: Vec::new(),
            owed: None,
            answers: None,
        }
    }
}

impl Query {
    pub fn scan(kind: KindId, when: Option<Pred>) -> Self {
        Self::Scan {
            kind,
            when: when.map(Box::new),
        }
    }

    pub fn limit(inner: Query, order: Vec<OrderSpec>, n: Val) -> Self {
        Self::Limit {
            inner: Box::new(inner),
            order,
            n: Box::new(n),
        }
    }

    pub fn filter(inner: Query, when: Pred) -> Self {
        Self::Filter {
            inner: Box::new(inner),
            when: Box::new(when),
        }
    }
}

impl Val {
    pub fn constant(n: i64) -> Self {
        Self::Const { n }
    }

    pub fn input(field: FieldId) -> Self {
        Self::Atom {
            a: Atom::Input { field },
        }
    }

    pub fn fact(read: ReadId, field: FieldId) -> Self {
        Self::Atom {
            a: Atom::Fact { read, field },
        }
    }

    pub fn key_of(read: ReadId) -> Self {
        Self::Atom {
            a: Atom::KeyOf { read },
        }
    }

    pub fn slot(depth: u64, field: FieldId) -> Self {
        Self::Atom {
            a: Atom::Slot { depth, field },
        }
    }

    pub fn old() -> Self {
        Self::Atom { a: Atom::Old }
    }

    pub fn bin(op: BinOp, l: Val, r: Val) -> Self {
        Self::Bin {
            op,
            l: Box::new(l),
            r: Box::new(r),
        }
    }
}

impl Pred {
    pub fn cmp(l: Val, op: CmpOp, r: Val) -> Self {
        Self::Cmp {
            l: Box::new(l),
            op,
            r: Box::new(r),
        }
    }

    pub fn and(ps: Vec<Pred>) -> Self {
        Self::And { ps }
    }

    pub fn or(ps: Vec<Pred>) -> Self {
        Self::Or { ps }
    }

    pub fn negate(p: Pred) -> Self {
        Self::Not { p: Box::new(p) }
    }
}
