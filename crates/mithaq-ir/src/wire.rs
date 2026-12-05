//! Wire envelope, side metadata (`ArenaOffer`, `DebugNames`), `mithaq-check` responses, structured
//! `Refusal` witnesses, and JSONL batch helpers.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write as IoWrite};

use serde::{Deserialize, Serialize};

use crate::ir::{ArenaId, Design, LockFormOffer, FieldId, FnId, KindId, PermId, ReadId};

pub const SCHEMA_VERSION: &str = "mithaq-ir 1.0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Envelope {
    pub schema_version: String,
    pub design: Design,
    #[serde(default)]
    pub offers: Vec<ArenaOffer>,
    #[serde(default)]
    pub debug_names: Option<DebugNames>,
}

impl Envelope {
    pub fn new(design: Design) -> Self {
        Self {
            schema_version: SCHEMA_VERSION.to_string(),
            design,
            offers: Vec::new(),
            debug_names: None,
        }
    }
}

/// What a store realizes, per protection family, and what it costs (ignored by `check`). Each list
/// names mechanisms by their IR tag: `pessimistic` claim shapes (`key`, `tuple`, `wholeKind`,
/// `fieldScoped`, `listPerItem`), `optimistic` constraints and checks (`readValidation`,
/// `preconditionValidation`, `parentVersionCas`, `granuleValidation`, `versionCas`,
/// `readSetValidation`), `structural` constraints (`unique`, `uniqueFiltered`,
/// `referenceIntegrity`, `referenceOnWrite`, `raises`, `steps`, `count`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArenaOffer {
    pub arena: ArenaId,
    pub name: String,
    pub pessimistic: Vec<LockFormOffer>,
    pub optimistic: Vec<String>,
    pub structural: Vec<String>,
    pub schema_evolutions: Vec<String>,
    pub cost_defaults: CostDefaults,
}

impl ArenaOffer {
    pub fn offers_pessimistic(&self, cap: &str) -> bool {
        self.pessimistic.iter().any(|c| c.form == cap)
    }
    pub fn offers_optimistic(&self, cap: &str) -> bool {
        self.optimistic.iter().any(|c| c == cap)
    }
    pub fn offers_structural(&self, cap: &str) -> bool {
        self.structural.iter().any(|c| c == cap)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CostDefaults {
    #[serde(rename = "confluence")]
    pub direction: i64,
    pub structural_invariant: i64,
    pub optimistic_cas: i64,
    #[serde(rename = "narrowLock")]
    pub narrow_claim: i64,
    #[serde(rename = "fieldLock")]
    pub field_claim: i64,
    /// A shared claim narrowed to fields (`shared`, `fields: Some(_)`): never `whole_kind_claim`.
    #[serde(rename = "sharedFieldLock")]
    pub shared_field_claim: i64,
    #[serde(rename = "wholeKindLock")]
    pub whole_kind_claim: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugNames {
    #[serde(default)]
    pub deeds: BTreeMap<PermId, String>,
    #[serde(default)]
    pub kinds: BTreeMap<KindId, String>,
    #[serde(default)]
    pub fields: BTreeMap<KindId, Vec<String>>,
}

/// One `mithaq-check batch` line: `{"id", "design", "offers"}` — `offers` (one per arena of the
/// design) is side metadata beside the design, as in `Envelope`, ignored by the check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BatchItem {
    pub id: String,
    pub design: Design,
    #[serde(default)]
    pub offers: Vec<ArenaOffer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusals: Option<Vec<Refusal>>,
}

impl CheckResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            refusal: None,
            refusals: None,
        }
    }

    pub fn refused(refusal: Refusal) -> Self {
        Self {
            ok: false,
            refusal: Some(refusal),
            refusals: None,
        }
    }

    pub fn refused_all(refusals: Vec<Refusal>) -> Self {
        if refusals.is_empty() {
            Self::ok()
        } else {
            Self {
                ok: false,
                refusal: None,
                refusals: Some(refusals),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResponse {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusals: Option<Vec<Refusal>>,
}

impl BatchResponse {
    pub fn ok(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ok: true,
            refusal: None,
            refusals: None,
        }
    }

    pub fn refused(id: impl Into<String>, refusal: Refusal) -> Self {
        Self {
            id: id.into(),
            ok: false,
            refusal: Some(refusal),
            refusals: None,
        }
    }

    pub fn refused_all(id: impl Into<String>, refusals: Vec<Refusal>) -> Self {
        if refusals.is_empty() {
            Self::ok(id)
        } else {
            Self {
                id: id.into(),
                ok: false,
                refusal: None,
                refusals: Some(refusals),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub rule: String,
    pub place: Place,
    pub item: RefusalItem,
    #[serde(rename = "closestStrategy")]
    pub closest_way: Option<String>,
    pub lack: Lack,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Place {
    Design,
    Deed { idx: u64 },
    Kind { kind: KindId },
    Arena { arena: ArenaId },
    Body { idx: u64 },
    #[serde(rename = "staleness")]
    Window { idx: u64 },
    Other { name: String, detail: serde_json::Value },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RefusalItem {
    #[serde(rename = "precondition")]
    Premise {
        idx: u64,
    },
    Write {
        #[serde(rename = "case")]
        kase: Option<u64>,
        write_path: Vec<u64>,
    },
    #[serde(rename = "case")]
    Kase {
        idx: u64,
    },
    Payload {
        idx: u64,
    },
    #[serde(rename = "compensatable")]
    Before {
        idx: u64,
    },
    #[serde(rename = "outbox")]
    Owed {
        idx: u64,
    },
    Read {
        read: ReadId,
    },
    #[serde(rename = "lock")]
    Claim {
        idx: u64,
    },
    #[serde(rename = "constraint")]
    Clause {
        idx: u64,
    },
    Other {
        name: String,
        detail: serde_json::Value,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Lack {
    #[serde(rename = "readNotLocked")]
    ReadNotClaimed {
        read: ReadId,
    },
    #[serde(rename = "writeNotLocked")]
    WriteNotClaimed {
        kind: KindId,
    },
    FieldNotProtected {
        kind: KindId,
        field: FieldId,
    },
    #[serde(rename = "missingConstraint")]
    MissingClause {
        #[serde(rename = "constraint")]
        clause: String,
    },
    InvalidScope {
        detail: String,
    },
    CycleInWaits {
        arenas: Vec<ArenaId>,
    },
    /// Cross-deed culprit: peer deed `peer_deed` writes a conflicting record at `write_idx`
    /// without holding a matching peer claim.
    #[serde(rename = "peerWriterUnlocked")]
    PeerWriterUnclaimed {
        peer_deed: u64,
        write_idx: u64,
    },
    /// Cross-deed culprit: peer deed `peer_deed` holds a shared claim at `claim_idx`
    /// while performing a conflicting write.
    PeerSharedWrites {
        peer_deed: u64,
        #[serde(rename = "lockIdx")]
        claim_idx: u64,
    },
    /// Cross-deed culprit: peer deed `peer_deed` writes at `write_idx` without
    /// maintaining the required version / parent-version bump.
    PeerMissesVersion {
        peer_deed: u64,
        write_idx: u64,
    },
    Other {
        name: String,
        detail: serde_json::Value,
    },
}

/// (Appendix B, Lean) A refusal detail (`Place::Other`, `RefusalItem::Other`, `Lack::Other`) as
/// text: a JSON string is the detail itself (always a string, so `"0.10"` stays lock 0, entry 10);
/// a file written previously may hold a bare value, read as its compact JSON text.
pub fn detail_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Write `BatchItem`s as newline-delimited JSON (JSONL) for `mithaq-check batch`.
pub fn write_batch_jsonl<W: IoWrite>(mut writer: W, items: &[BatchItem]) -> io::Result<()> {
    for item in items {
        serde_json::to_writer(&mut writer, item)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        writer.write_all(b"\n")?;
    }
    writer.flush()
}

/// Read newline-delimited `BatchResponse` records returned by `mithaq-check batch`.
pub fn read_batch_responses_jsonl<R: BufRead>(reader: R) -> io::Result<Vec<BatchResponse>> {
    let mut out = Vec::new();
    for (line_idx, line) in reader.lines().enumerate() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp: BatchResponse = serde_json::from_str(trimmed).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("JSONL line {}: {}", line_idx + 1, e),
            )
        })?;
        out.push(resp);
    }
    Ok(out)
}

// --------------------------------------------------------------------------- `mithaq-check eval` /
// `ir_eval`: one deed evaluated over a concrete state. Every JSON name of the evaluator's input and
// output is defined here, once.
// ---------------------------------------------------------------------------

/// A value as the evaluator computes it: absent (SQL `NULL`), an integer, or a list (a hatch's
/// result, a fold's items).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum EvalValue {
    Null,
    Int { n: i64 },
    List { items: Vec<EvalValue> },
    /// A selection passed to an opaque function (`opaqueResults` arguments only): its records in
    /// the order the function receives them (ascending key where the IR names no order); a field a
    /// record lacks is left out, never 0.
    Records { items: Vec<EvalRecord> },
}

/// One stored record: its kind, its (packed) key, and its fields (`null` = absent; a field not
/// listed is absent too).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalRecord {
    pub kind: KindId,
    pub key: i64,
    pub fields: Vec<(FieldId, Option<i64>)>,
}

/// The evaluator's input: a design, the deed to run (its index in `design.deeds`), the call's
/// input map (`[field, value]` pairs; a call list laid out as its `ListSpec` says), and the
/// records the deed may read, in store order (an unordered scan meets them in this order).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalInput {
    pub design: Design,
    pub deed: u64,
    pub call: Vec<(FieldId, Option<i64>)>,
    pub state: Vec<EvalRecord>,
    /// The opaque functions' results, recorded from the Rust run of the same state: `[fnId,
    /// [argument,...], result]`. Exact match on (fnId, arguments in order); a miss is `unsupported
    /// "opaque <fnId> with these arguments"`; one key with two results is malformed. A
    /// possibly-absent argument is its (value, holds) pair; a selection is `records`. Evaluation
    /// input only, never in a design.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque_results: Vec<(FnId, Vec<EvalValue>, EvalValue)>,
}

/// What the deed decided.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum EvalOutcome {
    /// The first precondition (in order) that does not hold, and its code.
    #[serde(rename = "rejected")]
    Refused {
        #[serde(rename = "precondition")]
        premise: u64,
        code: i64,
    },
    /// The first case whose `when` holds (`idx`), or the deed's own writes (`idx: null`).
    Case { idx: Option<u64> },
    /// A write that cannot apply as written (an insert over a present key, a set or delete of
    /// an absent record): the deed decided, its writes do not land.
    Fault { why: String },
    /// A node the evaluator does not evaluate yet: never a guess.
    Unsupported { node: String },
}

/// One primitive effect, its values computed (a relative set is its resulting value).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tag", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum EvalEffect {
    Insert { kind: KindId, key: i64, fields: Vec<(FieldId, Option<i64>)> },
    Set { kind: KindId, key: i64, field: FieldId, value: Option<i64> },
    Delete { kind: KindId, key: i64 },
}

/// A message sent before the deciding one (`Deed.before` / `DeedCase.before`), its effects
/// computed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalMessage {
    pub arena: ArenaId,
    pub effects: Vec<EvalEffect>,
    #[serde(rename = "validations")]
    pub notes: Vec<(FieldId, EvalValue)>,
}

/// A `message` the outbox sends, its payload computed over the state as read. Reported only when
/// the plan commits (an accepted case), as Lean's `Meaning.sentMessages`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalSent {
    pub arena: ArenaId,
    pub kind: KindId,
    pub payload: Vec<(FieldId, EvalValue)>,
}

/// The evaluator's output. `writes` land in the transaction; `owed` (wire `outbox`) are computed
/// over the input state and land later; `sent` are the outbox's `message`s, on an accepted plan
/// only; `answer` is the chosen branch's payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalOutput {
    pub outcome: EvalOutcome,
    pub writes: Vec<EvalEffect>,
    pub messages: Vec<EvalMessage>,
    #[serde(rename = "outbox")]
    pub owed: Vec<EvalEffect>,
    pub sent: Vec<EvalSent>,
    pub answer: Vec<EvalValue>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detail_is_read_as_a_string() {
        let r: Refusal = serde_json::from_str(r#"{"rule":"LockingDiscipline","place":{"tag":"deed","idx":0},"item":{"tag":"other","name":"dependentLock","detail":"0.10"},"lack":{"tag":"other","name":"writerNotLocked","detail":"2"}}"#).unwrap();
        let RefusalItem::Other { detail, .. } = &r.item else { panic!("item") };
        assert_eq!(detail_text(detail), "0.10");
        let Lack::Other { detail, .. } = &r.lack else { panic!("lack") };
        assert_eq!(detail_text(detail), "2");
        // a pre- bare number: its compact JSON text
        assert_eq!(detail_text(&serde_json::json!(0.1)), "0.1");
    }
}
