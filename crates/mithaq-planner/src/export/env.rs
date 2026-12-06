//! Deterministic ID allocator, lexical binder stack, grouping registry,
//! `ArenaOffer`, and `DebugNames` builders for `mithaq-ir 1.0`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use mithaq_ir::{
    ArenaId, ArenaOffer, BeforeMsg, CodeId, CostDefaults, DebugNames, FieldId, FnId, GroupingSpec,
    KindId, ListSpec, PermId, Query, Read, ReadId, ReadKind, Val, Write,
};
use mithaq::inspect::{kind_info, Branch, Expr, KindInfo, SelRef, Src, Value};

use crate::{Deployment, Need};

pub const TIME_KIND: KindId = 999_999;
pub const CLOCK_ARENA: ArenaId = 999_999;
pub const MARK_FIELD: FieldId = -14;
pub const OWED_KIND_NAME: &str = "(owed: mithaq_outbox)";
pub const OWED_FIELDS: usize = 12;
pub const LIST_WIDTH: i64 = 100;

pub const NOTES_CODE: CodeId = 1;
pub const POINTER_CODE: CodeId = 2;
pub const UNIQUE_CODE: CodeId = 3;
pub const RETEST_CODE: CodeId = 4;
pub const RAISES_CODE: CodeId = 5;
pub const PARENT_VERSION_CODE: CodeId = 6;
pub const FK_CODE: CodeId = 7;
pub const STAGED_CODE: CodeId = 8;

thread_local! {
    /// (1) The batch's numbering: every design one export thread writes (one batch file: its single
    /// designs, its whole designs, the bodies of their other actors) takes each kind's, arena's,
    /// text's and function's id from here, first come first numbered, so an id names the same thing
    /// in every line of the batch. A design still lists only what it uses (its own maps).
    static BATCH: std::cell::RefCell<SharedIds> = std::cell::RefCell::new(SharedIds::default());
}

/// (1) The batch's numbering so far, as JSON (`kinds`, `arenas`, `texts`, `fns`, `messageKinds`):
/// written beside a batch so a tool re-exporting its designs (`ir-diff`) numbers them as the file
/// does (`seed_batch_ids`).
pub fn batch_ids_json() -> serde_json::Value {
    BATCH.with(|b| {
        let b = b.borrow();
        serde_json::json!({"kinds": b.kinds, "arenas": b.arenas, "texts": b.texts, "fns": b.fns, "messageKinds": b.message_kinds})
    })
}

/// (1) Replaces this thread's batch numbering by one `batch_ids_json` wrote.
pub fn seed_batch_ids(j: &serde_json::Value) {
    fn m<T: serde::de::DeserializeOwned + Default>(j: &serde_json::Value, k: &str) -> T {
        serde_json::from_value(j.get(k).cloned().unwrap_or_default()).unwrap_or_default()
    }
    BATCH.with(|b| {
        *b.borrow_mut() = SharedIds { kinds: m(j, "kinds"), arenas: m(j, "arenas"), texts: m(j, "texts"), fns: m(j, "fns"), message_kinds: m(j, "messageKinds"), ..Default::default() }
    });
}

fn batch<T>(f: impl FnOnce(&mut SharedIds) -> T) -> Option<T> {
    (true).then(|| BATCH.with(|b| f(&mut b.borrow_mut())))
}

/// Deterministic numbering shared across one deed or across a whole catalog.
#[derive(Clone, Debug, Default)]
pub struct SharedIds {
    pub kinds: BTreeMap<String, KindId>,
    pub arenas: BTreeMap<String, ArenaId>,
    pub texts: BTreeMap<String, i64>,
    pub fns: BTreeMap<String, FnId>,
    pub kind_groupings: BTreeMap<String, Vec<GroupingSpec>>,
    /// The message kinds sent (`#[message]`), in first-sent order: kind `MESSAGE_KIND_BASE + i`,
    /// numbered apart so no stored kind's number moves.
    pub message_kinds: Vec<String>,
    /// (1) Each id this design took, by (`b'k'` kind, `b'm'` message kind, `b'a'` arena, `b't'`
    /// text, `b'f'` function) and batch id: the id the design's own numbering gives it, for lists
    /// kept in that numbering.
    pub own: BTreeMap<(u8, i64), i64>,
}

/// The first message kind's number (stored kinds count up from 0).
pub const MESSAGE_KIND_BASE: KindId = 10_000;

impl SharedIds {
    pub fn message_kind_id(&mut self, name: &str) -> KindId {
        fn pos(ms: &mut Vec<String>, name: &str) -> usize {
            ms.iter().position(|k| k == name).unwrap_or_else(|| {
                ms.push(name.to_string());
                ms.len() - 1
            })
        }
        let i = pos(&mut self.message_kinds, name);
        let id = MESSAGE_KIND_BASE + batch(|b| pos(&mut b.message_kinds, name)).unwrap_or(i) as KindId;
        self.own.insert((b'm', id), MESSAGE_KIND_BASE + i as KindId);
        id
    }

    pub fn kind_id(&mut self, name: &str) -> KindId {
        if let Some(&id) = self.kinds.get(name) {
            return id;
        }
        let id = batch(|b| {
            let n = b.kinds.len() as KindId;
            *b.kinds.entry(name.to_string()).or_insert(n)
        })
        .unwrap_or(self.kinds.len() as KindId);
        self.own.insert((b'k', id), self.kinds.len() as KindId);
        self.kinds.insert(name.to_string(), id);
        self.kind_groupings
            .entry(name.to_string())
            .or_insert_with(|| vec![GroupingSpec::ByKey]);
        id
    }

    pub fn arena_id(&mut self, name: &str) -> ArenaId {
        if let Some(&id) = self.arenas.get(name) {
            return id;
        }
        let id = batch(|b| {
            let n = b.arenas.len() as ArenaId;
            *b.arenas.entry(name.to_string()).or_insert(n)
        })
        .unwrap_or(self.arenas.len() as ArenaId);
        self.own.insert((b'a', id), self.arenas.len() as ArenaId);
        self.arenas.insert(name.to_string(), id);
        id
    }

    pub fn text_id(&mut self, text: &str) -> i64 {
        if let Some(&id) = self.texts.get(text) {
            return id;
        }
        let id = batch(|b| {
            let n = 1000 + b.texts.len() as i64;
            *b.texts.entry(text.to_string()).or_insert(n)
        })
        .unwrap_or(1000 + self.texts.len() as i64);
        self.own.insert((b't', id), 1000 + self.texts.len() as i64);
        self.texts.insert(text.to_string(), id);
        id
    }

    pub fn fn_id(&mut self, name: &str) -> FnId {
        if let Some(&id) = self.fns.get(name) {
            return id;
        }
        let id = batch(|b| {
            let n = 1 + b.fns.len() as FnId;
            *b.fns.entry(name.to_string()).or_insert(n)
        })
        .unwrap_or(1 + self.fns.len() as FnId);
        self.own.insert((b'f', id as i64), 1 + self.fns.len() as i64);
        self.fns.insert(name.to_string(), id);
        id
    }

    /// Ensures `spec` exists in `kind`'s `GroupingSpec` table (index `0` is always `ByKey`)
    /// and returns its deterministic grouping index.
    pub fn grouping_idx(&mut self, kind: &str, spec: GroupingSpec) -> u64 {
        let _ = self.kind_id(kind);
        let gs = self
            .kind_groupings
            .entry(kind.to_string())
            .or_insert_with(|| vec![GroupingSpec::ByKey]);
        if let Some(pos) = gs.iter().position(|g| *g == spec) {
            return pos as u64;
        }
        let pos = gs.len() as u64;
        gs.push(spec);
        pos
    }

    pub fn field_id(&self, kind: &str, field: &str) -> Option<FieldId> {
        let info = kind_info(kind)?;
        info.fields
            .iter()
            .position(|(f, _)| *f == field)
            .map(|i| i as FieldId)
    }

    pub fn kind_arena_name(&self, kind: &str, fallback: &str) -> String {
        kind_info(kind)
            .map(|i| i.arena.to_string())
            .unwrap_or_else(|| fallback.to_string())
    }

    pub fn arena_of_kind(&mut self, kind: &str, fallback_arena: &str) -> ArenaId {
        let aname = self.kind_arena_name(kind, fallback_arena);
        self.arena_id(&aname)
    }

    pub fn build_debug_names(&self, deeds: &[(PermId, String)]) -> DebugNames {
        let mut dn = DebugNames::default();
        for (perm, name) in deeds {
            dn.deeds.insert(*perm, name.clone());
        }
        for (kname, &kid) in &self.kinds {
            dn.kinds.insert(kid, kname.clone());
            if let Some(info) = kind_info(kname) {
                dn.fields
                    .insert(kid, info.fields.iter().map(|(f, _)| (*f).to_string()).collect());
            } else if kname == OWED_KIND_NAME {
                dn.fields.insert(
                    kid,
                    (0..OWED_FIELDS).map(|i| format!("f{i}")).collect(),
                );
            }
        }
        dn
    }
}

fn cost_defaults() -> CostDefaults {
    CostDefaults {
        direction: 0,
        structural_invariant: 1,
        optimistic_cas: 5,
        narrow_claim: 20,
        field_claim: 40,
        shared_field_claim: 10,
        whole_kind_claim: 200,
    }
}

/// The checker's names of each protection family's mechanisms, in the order an offer lists them.
const PESSIMISTIC: [&str; 5] = ["key", "tuple", "wholeKind", "fieldScoped", "listPerItem"];
const OPTIMISTIC: [&str; 7] = ["readValidation", "preconditionValidation", "parentVersionCas", "readSetValidation", "versionCas", "granuleValidation", "versionMatch"];
const STRUCTURAL: [&str; 6] = ["unique", "uniqueFiltered", "referenceOnWrite", "referenceIntegrity", "raises", "rises"];

/// `have` without repeats: the names of `order` first, in its order, then the others as given.
fn ordered(have: &[&str], order: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = order.iter().filter(|o| have.contains(o)).map(|o| o.to_string()).collect();
    for h in have {
        if !out.iter().any(|o| o == h) {
            out.push(h.to_string());
        }
    }
    out
}

/// Builds `ArenaOffer` side metadata from a `Deployment` (used by Parts 2-4, ignored by `check`):
/// one offer per arena, in arena order, its mechanisms listed per protection family.
pub fn build_arena_offers(dep: &Deployment, shared: &SharedIds) -> Vec<ArenaOffer> {
    let mut offers = Vec::new();
    let mut by_id: Vec<(ArenaId, &String)> = shared.arenas.iter().map(|(n, &id)| (id, n)).collect();
    by_id.sort_by_key(|(id, _)| *id);
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for (arena, name) in by_id {
        let Some(keeper) = dep.keepers.get(name.as_str()) else {
            offers.push(ArenaOffer {
                arena,
                name: name.clone(),
                pessimistic: vec![],
                optimistic: vec![],
                structural: vec![],
                schema_evolutions: vec![],
                cost_defaults: cost_defaults(),
            });
            continue;
        };
        let offer = &keeper.offer;
        let m = &offer.mechanisms;
        // what the offer's needs and schema give, then what the keeper declares besides, in the
        // checker's order
        let locks = offer.realizes.contains_key(&Need::ExclusionByKey);
        let mut pessimistic = m.pessimistic.clone();
        if locks {
            pessimistic.extend(PESSIMISTIC);
        }
        let mut optimistic = m.optimistic.clone();
        if offer.realizes.contains_key(&Need::ConditionalLanding) {
            optimistic.extend(["readValidation", "preconditionValidation"]);
        }
        // an outside store's version match: the read-set validation of a deed that replaces, at
        // the version read, the record it read (each other deed's is taken away,
        // `outside_versions`)
        if super::outside_versions::versions_only(offer) {
            optimistic.extend(["readValidation", "readSetValidation"]);
        }
        // a write naming a version lands only while it is current: a step conditioned on a read's
        // version (`ifVersion`, `outside_versions::condition_steps`) is checked where it lands
        if offer.clauses.iter().any(|c| c.code == "VersionMismatch") {
            optimistic.push("versionMatch");
        }
        // A granule validation is a lock checked at commit: only a store that holds locks offers it.
        if locks {
            optimistic.push("granuleValidation");
        }
        let mut structural = m.structural.clone();
        if offer.realizes.contains_key(&Need::Uniqueness) || !offer.uniques.is_empty() {
            structural.push("unique");
            if !offer.nullable.is_empty() {
                structural.push("uniqueFiltered");
            }
        }
        if !offer.foreign_keys.is_empty() {
            structural.extend(["referenceOnWrite", "referenceIntegrity"]);
        }
        let pessimistic = ordered(&pessimistic, &PESSIMISTIC);
        let optimistic = ordered(&optimistic, &OPTIMISTIC);
        let structural = ordered(&structural, &STRUCTURAL);
        let schema_evolutions = strs(&m.schema_evolutions);
        offers.push(ArenaOffer {
            arena,
            name: format!("{name} ({})", keeper.name),
            pessimistic: pessimistic.into_iter().map(Into::into).collect(),
            optimistic,
            structural,
            schema_evolutions,
            cost_defaults: cost_defaults(),
        });
    }
    offers
}

/// Active lexical binder frame on the de Bruijn stack.
/// `binders.last()` is de Bruijn depth `0`; each enclosing frame adds `+1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binder {
    /// A record bound by `Query::Scan`, `Query::Filter`, `Write::Each` over a selection,
    /// `PickOp::SumJoined`, or `Pred::Every` over a selection.
    Elem { kind: String, kit_depth: u32 },
    /// A record bound by `Pred::Follow { kind, key, when }`.
    Follow { kind: String, key_canon: String },
    /// An item of a call list bound by `Write::Each` / `Pred::Every` / `Val::ListFold`.
    ListItem { list: String },
    /// An item of a computed/opaque list bound by `Write::Each` over `Items::Opaque`.
    OpaqueItem { list_prefix: String },
    /// A joined record attached to `Write::Each` / `Pred::Every` / `Val::ListFold`.
    Join { kind: String, elem_depth: Option<u32>, key_canon: Option<String> },
}

/// Metadata kept alongside each registered top-level `Read` in a deed.
#[derive(Clone, Debug)]
pub struct ReadMeta {
    pub kind: String,
    pub arena: String,
    pub by_key: bool,
    pub key_val: Option<Val>,
    pub sel: Option<SelRef>,
    /// Exact equality fields -> translated values (for selection claims).
    pub sel_eqs: Vec<(String, Val)>,
}

/// Per-deed translation environment.
pub struct DeedEnv<'a> {
    pub shared: &'a mut SharedIds,
    pub decides_arena_name: String,
    pub decides_arena: ArenaId,
    pub inputs: BTreeMap<String, FieldId>,
    /// Call list name -> (ListSpec, ordered part field names).
    pub lists: BTreeMap<String, (ListSpec, Vec<String>)>,
    /// Top-level `Deed.reads` (deduplicated by structural signature).
    pub reads: Vec<Read>,
    pub read_meta: Vec<ReadMeta>,
    read_index: BTreeMap<String, ReadId>,
    /// Active lexical binder stack (`last()` = de Bruijn depth 0).
    pub binders: Vec<Binder>,
    /// Whether `Atom::Old` is currently permitted (strictly inside `UpdateMode::Live`).
    pub allow_old: bool,
    /// `ReadRef::Elems` stand-ins (`rows()` mapped outside `Write::Each`).
    pub stand_ins: BTreeMap<(String, u32), SelRef>,
    /// Recovered `Write::Each` branches by write site (`w.at`), with the originating path's picks.
    pub each_branches: BTreeMap<String, (BTreeMap<String, Src>, Vec<Branch>)>,
    /// Current path's top-level unambiguous `Src::Aggregate` per kind (for `each_branches` pick substitution).
    pub cur_path_picks: BTreeMap<String, Src>,
    /// Non-negative fields from keeper `CHECK` bounds.
    pub nonneg: BTreeSet<(String, String)>,
    /// State machines expressible in the IR: kind -> (field_name, vec![(state_name, i64_val)]).
    pub machines: BTreeMap<String, (String, Vec<(&'static str, i64)>)>,
    /// Pinned machine fields on the current path: (kind, key_canon, field, value).
    pub pinned_machine: Vec<(String, String, String, Value)>,
    /// The variants the trace resolved a request input to on the current path (variant text -> the
    /// input's value; `None` where two inputs resolved to it): a read pinned to one of them is
    /// pinned to that input (`pins_as_inputs`), not to the constant.
    pub resolved: BTreeMap<String, Option<Val>>,
    /// Each read a path used, by the tie its pins stand on: `Some` of (slot field, the constant's
    /// code, the input) when every path using it says the same, `None` where one does not
    /// (`note_pin`); `pins_as_inputs` rewrites and merges the `Some`s.
    pub pinned_reads: BTreeMap<ReadId, Option<Vec<(FieldId, i64, FieldId)>>>,
    /// Foreign keys exercised via `Pred::Follow` (src_kind, fk_field, dst_kind).
    pub followed_fks: BTreeSet<(String, String, String)>,
    /// Unique keys referenced by `InsertConflict::Nothing` (kind, fields, by_fn, nullable).
    pub used_uniques: BTreeSet<(String, Vec<FieldId>, Option<FnId>, bool)>,
    /// Memoized collapsed `Write::Each` lowering keyed by `(site, sel_sig, binders_sig, repl_sig)`.
    pub each_cache: HashMap<(String, String, String, String), (Vec<Write>, Vec<BeforeMsg>, Vec<Write>)>,
    /// Errors collected during lowering (always empty for valid exports).
    pub errors: Vec<String>,
    /// The request's call lists (`List<T>` inputs, iterated as `name[*]`): a whole list
    /// used as a value is the list of its items, not a scalar input.
    pub call_lists: BTreeSet<String>,
    /// The records this path reads as its own writes leave them
    /// (`ByKey::as_written`): `(kind, canon key)`.
    pub written_keys: BTreeSet<(String, String)>,
}

impl<'a> DeedEnv<'a> {
    pub fn new(shared: &'a mut SharedIds, decides_in: &str, dep: &Deployment, ix: &crate::Index) -> Self {
        let decides_arena = shared.arena_id(decides_in);
        let mut nonneg = BTreeSet::new();
        for keeper in dep.keepers.values() {
            for (k, f, op, n) in &keeper.offer.bounds {
                if (*op == ">=" && *n >= 0) || (*op == ">" && *n >= -1) {
                    nonneg.insert(((*k).to_string(), (*f).to_string()));
                }
            }
        }
        let mut machines = BTreeMap::new();
        let (in_form, _) = crate::canon::machines_in_form();
        // Only this catalog's machines (the kinds its deeds write): the machines another
        // catalog registered in the same process must not number this design's texts first
        for m in in_form.iter().filter(|m| ix.writes.contains_key(m.kind)) {
            let f = m.fields[0].0.to_string();
            let vals: Vec<(&'static str, i64)> = m
                .states
                .iter()
                .map(|st| {
                    let mithaq::inspect::Is::Eq(v) = st.when[0].1 else {
                        unreachable!()
                    };
                    let n = match v {
                        mithaq::inspect::V::Text(s) => shared.text_id(s),
                        mithaq::inspect::V::Bool(b) => i64::from(b),
                        mithaq::inspect::V::Int(i) => i,
                        mithaq::inspect::V::Null | mithaq::inspect::V::Some => 0,
                    };
                    (st.name, n)
                })
                .collect();
            machines.insert(m.kind.to_string(), (f, vals));
        }
        Self {
            shared,
            decides_arena_name: decides_in.to_string(),
            decides_arena,
            inputs: BTreeMap::new(),
            lists: BTreeMap::new(),
            reads: Vec::new(),
            read_meta: Vec::new(),
            read_index: BTreeMap::new(),
            binders: Vec::new(),
            allow_old: false,
            stand_ins: BTreeMap::new(),
            each_branches: BTreeMap::new(),
            cur_path_picks: BTreeMap::new(),
            nonneg,
            machines,
            pinned_machine: Vec::new(),
            resolved: BTreeMap::new(),
            pinned_reads: BTreeMap::new(),
            followed_fks: BTreeSet::new(),
            used_uniques: BTreeSet::new(),
            each_cache: HashMap::new(),
            errors: Vec::new(),
            call_lists: BTreeSet::new(),
            written_keys: BTreeSet::new(),
        }
    }

    pub fn input_id(&mut self, name: &str) -> FieldId {
        if let Some(&id) = self.inputs.get(name) {
            return id;
        }
        let id = self.inputs.len() as FieldId;
        self.inputs.insert(name.to_string(), id);
        id
    }

    pub fn list_spec(&mut self, list_name: &str) -> ListSpec {
        if let Some((spec, _)) = self.lists.get(list_name) {
            return *spec;
        }
        let count = self.input_id(&format!("{list_name}.len"));
        let idx = self.lists.len() as i64;
        let base = 10_000 + idx * 100_000;
        let spec = ListSpec {
            count,
            base,
            width: LIST_WIDTH,
        };
        self.lists.insert(list_name.to_string(), (spec, Vec::new()));
        spec
    }

    /// Allocates or retrieves the part offset (`0..LIST_WIDTH`) for a part of a call list.
    /// `part_name` is `""` for the whole/key item (`list[*]`) or `"field"` for `list[*].field`.
    pub fn list_part(&mut self, list_name: &str, part_name: &str) -> FieldId {
        let _ = self.list_spec(list_name);
        let (_, parts) = self.lists.get_mut(list_name).unwrap();
        if let Some(pos) = parts.iter().position(|p| p == part_name) {
            return pos as FieldId;
        }
        let pos = parts.len() as FieldId;
        parts.push(part_name.to_string());
        pos
    }

    /// Parses `"list[*].field"` -> `Some(("list", "field"))` or `"list[*]"` -> `Some(("list", ""))`.
    pub fn split_list_input(name: &str) -> Option<(&str, &str)> {
        let (list, rest) = name.split_once("[*]")?;
        if rest.is_empty() {
            Some((list, ""))
        } else if let Some(field) = rest.strip_prefix('.') {
            Some((list, field))
        } else {
            None
        }
    }

    pub fn push_binder(&mut self, b: Binder) {
        self.binders.push(b);
    }

    pub fn pop_binder(&mut self) {
        self.binders.pop();
    }

    /// Looks up de Bruijn depth (`0` = innermost) for `Src::Elem { kind, depth }`.
    pub fn lookup_elem_depth(&self, kind: &str, kit_depth: u32) -> Option<u64> {
        let len = self.binders.len();
        for (i, b) in self.binders.iter().enumerate().rev() {
            match b {
                Binder::Elem { kind: k, kit_depth: d } if *d == kit_depth && k == kind => {
                    return Some((len - 1 - i) as u64);
                }
                Binder::Join { kind: k, elem_depth: Some(d), .. } if *d == kit_depth && k == kind => {
                    return Some((len - 1 - i) as u64);
                }
                _ => {}
            }
        }
        None
    }

    /// Looks up de Bruijn depth for a followed record `(kind, key_canon)`.
    pub fn lookup_follow_depth(&self, kind: &str, key_canon: &str) -> Option<u64> {
        let len = self.binders.len();
        for (i, b) in self.binders.iter().enumerate().rev() {
            match b {
                Binder::Follow { kind: k, key_canon: kc } if k == kind && kc == key_canon => {
                    return Some((len - 1 - i) as u64);
                }
                Binder::Join { kind: k, key_canon: Some(kc), .. } if k == kind && kc == key_canon => {
                    return Some((len - 1 - i) as u64);
                }
                _ => {}
            }
        }
        None
    }

    /// Looks up de Bruijn depth for a call-list or opaque-list item binder.
    pub fn lookup_list_depth(&self, list_name: &str) -> Option<u64> {
        let len = self.binders.len();
        for (i, b) in self.binders.iter().enumerate().rev() {
            match b {
                Binder::ListItem { list } if list == list_name => {
                    return Some((len - 1 - i) as u64);
                }
                Binder::OpaqueItem { list_prefix } if list_prefix == list_name => {
                    return Some((len - 1 - i) as u64);
                }
                _ => {}
            }
        }
        None
    }

    /// Returns whether `e` references any currently active lexical binder.
    pub fn expr_mentions_active_binder(&self, e: &Expr) -> bool {
        if self.binders.is_empty() {
            return false;
        }
        match e {
            Expr::Lit(_) | Expr::Old => false,
            Expr::Input(name) => Self::split_list_input(name)
                .is_some_and(|(list, _)| self.lookup_list_depth(list).is_some()),
            Expr::Field { src, .. } => self.src_mentions_active_binder(src),
            Expr::Agg { sel, .. } => self.sel_mentions_active_binder(sel),
            Expr::Bin { l, r, .. } => {
                self.expr_mentions_active_binder(l) || self.expr_mentions_active_binder(r)
            }
            Expr::Call { args, .. } => args.iter().any(|a| self.expr_mentions_active_binder(a)),
            Expr::If { test, then, els } => {
                self.atom_mentions_active_binder(test)
                    || self.expr_mentions_active_binder(then)
                    || self.expr_mentions_active_binder(els)
            }
        }
    }

    pub fn src_mentions_active_binder(&self, src: &Src) -> bool {
        match src {
            Src::Elem { kind, depth } => self.lookup_elem_depth(kind, *depth).is_some(),
            Src::Rec { kind, key } => {
                let kc = canon_key_exprs(key);
                self.lookup_follow_depth(kind, &kc).is_some()
                    || key.iter().any(|(_, e)| self.expr_mentions_active_binder(e))
            }
            Src::Aggregate { sel, .. } => self.sel_mentions_active_binder(sel),
        }
    }

    pub fn atom_mentions_active_binder(&self, a: &mithaq::inspect::Atom) -> bool {
        match a {
            mithaq::inspect::Atom::NonEmpty(sel) => self.sel_mentions_active_binder(sel),
            mithaq::inspect::Atom::Exists { kind, key } => {
                let kc = canon_key_exprs(key);
                self.lookup_follow_depth(kind, &kc).is_some()
                    || key.iter().any(|(_, e)| self.expr_mentions_active_binder(e))
            }
            other => other.exprs().iter().any(|e| self.expr_mentions_active_binder(e)),
        }
    }

    pub fn sel_mentions_active_binder(&self, sel: &SelRef) -> bool {
        if self.binders.is_empty() {
            return false;
        }
        if let Some(w) = &sel.within {
            if self.sel_mentions_active_binder(w) {
                return true;
            }
        }
        if let Some(lim) = &sel.limit {
            if self.expr_mentions_active_binder(lim) {
                return true;
            }
        }
        // Any literal referencing a binder OTHER than `sel`'s own `(sel.kind, sel.depth)`
        // (note: if an outer binder happens to have the same `(kind, depth)`, `sel` shadows it).
        for lit in sel.pred.iter().flatten() {
            if self.atom_mentions_binder_except(&lit.atom, &sel.kind, sel.depth) {
                return true;
            }
        }
        false
    }

    fn atom_mentions_binder_except(&self, a: &mithaq::inspect::Atom, skip_kind: &str, skip_depth: u32) -> bool {
        match a {
            mithaq::inspect::Atom::NonEmpty(sel) => {
                if sel.kind == skip_kind && sel.depth == skip_depth {
                    return false;
                }
                self.sel_mentions_binder_except(sel, skip_kind, skip_depth)
            }
            mithaq::inspect::Atom::Exists { key, .. } => key
                .iter()
                .any(|(_, e)| self.expr_mentions_binder_except(e, skip_kind, skip_depth)),
            other => other
                .exprs()
                .iter()
                .any(|e| self.expr_mentions_binder_except(e, skip_kind, skip_depth)),
        }
    }

    fn sel_mentions_binder_except(&self, sel: &SelRef, skip_kind: &str, skip_depth: u32) -> bool {
        if let Some(w) = &sel.within {
            if self.sel_mentions_binder_except(w, skip_kind, skip_depth) {
                return true;
            }
        }
        if let Some(lim) = &sel.limit {
            if self.expr_mentions_binder_except(lim, skip_kind, skip_depth) {
                return true;
            }
        }
        for lit in sel.pred.iter().flatten() {
            if self.atom_mentions_binder_except(&lit.atom, skip_kind, skip_depth) {
                // Unless it's `sel`'s own element
                if !atom_only_elem(&lit.atom, &sel.kind, sel.depth) {
                    return true;
                }
            }
        }
        false
    }

    fn expr_mentions_binder_except(&self, e: &Expr, skip_kind: &str, skip_depth: u32) -> bool {
        match e {
            Expr::Lit(_) | Expr::Old => false,
            Expr::Input(name) => Self::split_list_input(name)
                .is_some_and(|(list, _)| self.lookup_list_depth(list).is_some()),
            Expr::Field { src: Src::Elem { kind, depth }, .. } => {
                if kind == skip_kind && *depth == skip_depth {
                    false
                } else {
                    self.lookup_elem_depth(kind, *depth).is_some()
                }
            }
            Expr::Field { src: Src::Rec { kind, key }, .. } => {
                let kc = canon_key_exprs(key);
                self.lookup_follow_depth(kind, &kc).is_some()
                    || key
                        .iter()
                        .any(|(_, x)| self.expr_mentions_binder_except(x, skip_kind, skip_depth))
            }
            Expr::Field { src: Src::Aggregate { sel, .. }, .. } | Expr::Agg { sel, .. } => {
                self.sel_mentions_binder_except(sel, skip_kind, skip_depth)
            }
            Expr::Bin { l, r, .. } => {
                self.expr_mentions_binder_except(l, skip_kind, skip_depth)
                    || self.expr_mentions_binder_except(r, skip_kind, skip_depth)
            }
            Expr::Call { args, .. } => args
                .iter()
                .any(|a| self.expr_mentions_binder_except(a, skip_kind, skip_depth)),
            Expr::If { test, then, els } => {
                self.atom_mentions_binder_except(test, skip_kind, skip_depth)
                    || self.expr_mentions_binder_except(then, skip_kind, skip_depth)
                    || self.expr_mentions_binder_except(els, skip_kind, skip_depth)
            }
        }
    }

    /// Registers a top-level `ReadKind::ByKey` read (deduplicated) and returns its `ReadId`.
    pub fn register_key_read(&mut self, kind_name: &str, key_val: Val) -> ReadId {
        let kind = self.shared.kind_id(kind_name);
        let read = Read {
            kind,
            spec: ReadKind::ByKey { key: key_val.clone() },
            proposal: false,
        };
        let sig = format!("key:{kind}:{key_val:?}");
        if let Some(&id) = self.read_index.get(&sig) {
            return id;
        }
        let id = self.reads.len() as ReadId;
        let arena = self.shared.kind_arena_name(kind_name, &self.decides_arena_name);
        let _ = self.shared.arena_id(&arena);
        self.reads.push(read);
        self.read_meta.push(ReadMeta {
            kind: kind_name.to_string(),
            arena,
            by_key: true,
            key_val: Some(key_val),
            sel: None,
            sel_eqs: Vec::new(),
        });
        self.read_index.insert(sig, id);
        id
    }

    /// Registers a top-level `ReadKind::Select` read (deduplicated) and returns its `ReadId`.
    pub fn register_sel_read(
        &mut self,
        kind_name: &str,
        q: Query,
        sel: Option<SelRef>,
        sel_eqs: Vec<(String, Val)>,
    ) -> ReadId {
        let kind = self.shared.kind_id(kind_name);
        let read = Read {
            kind,
            spec: ReadKind::Select { q: q.clone() },
            proposal: false,
        };
        let sig = format!("sel:{kind}:{q:?}");
        if let Some(&id) = self.read_index.get(&sig) {
            // Merge any newly discovered sel_eqs if the existing read didn't have them
            if self.read_meta[id as usize].sel_eqs.is_empty() && !sel_eqs.is_empty() {
                self.read_meta[id as usize].sel_eqs = sel_eqs;
            }
            return id;
        }
        let id = self.reads.len() as ReadId;
        let arena = self.shared.kind_arena_name(kind_name, &self.decides_arena_name);
        let _ = self.shared.arena_id(&arena);
        self.reads.push(read);
        self.read_meta.push(ReadMeta {
            kind: kind_name.to_string(),
            arena,
            by_key: false,
            key_val: None,
            sel,
            sel_eqs,
        });
        self.read_index.insert(sig, id);
        id
    }

    pub fn field_id_or_0(&self, kind: &str, field: &str) -> FieldId {
        self.shared.field_id(kind, field).unwrap_or(0)
    }

    /// Records the variants this path's questions resolved a request input to (`self.resolved`):
    /// the read whose predicate pins this variant pins `input f` instead (`pins_as_inputs`).
    pub fn note_resolved<'q>(&mut self, asked: impl Iterator<Item = &'q mithaq::inspect::Asked>) {
        self.resolved.clear();
        for a in asked {
            let mithaq::inspect::Atom::Variant { e: mithaq::inspect::Expr::Input(name), of } = &a.atom else { continue };
            if name.contains('[') {
                continue;
            }
            let (Some(txt), Some(&field)) = (of.get(a.answer), self.inputs.get(name)) else { continue };
            let v = Val::input(field);
            match self.resolved.entry(txt.to_string()) {
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(Some(v));
                }
                std::collections::btree_map::Entry::Occupied(mut e) => {
                    if e.get().as_ref() != Some(&v) {
                        e.insert(None);
                    }
                }
            }
        }
    }


    pub fn kind_info_opt(kind: &str) -> Option<&'static KindInfo> {
        kind_info(kind)
    }
}


fn atom_only_elem(a: &mithaq::inspect::Atom, kind: &str, depth: u32) -> bool {
    a.exprs().iter().all(|e| match e {
        Expr::Field { src: Src::Elem { kind: k, depth: d }, .. } => k == kind && *d == depth,
        Expr::Lit(_) => true,
        _ => false,
    })
}

pub fn canon_key_exprs(key: &[(String, Expr)]) -> String {
    if let [(c, e)] = key {
        let mut out = String::with_capacity(c.len() + 32);
        out.push_str(c);
        out.push('=');
        crate::canon::write_canon_expr(e, &mut out);
        return out;
    }
    let mut parts: Vec<String> = key
        .iter()
        .map(|(c, e)| {
            let mut s = String::with_capacity(c.len() + 32);
            s.push_str(c);
            s.push('=');
            crate::canon::write_canon_expr(e, &mut s);
            s
        })
        .collect();
    parts.sort();
    parts.join("&")
}

#[cfg(test)]
mod keeper_generality {
    use super::*;
    use crate::{Keeper, Mechanisms, Offer};

    /// No store's name decides anything in the planner: its source names no store.
    #[test]
    fn the_planner_names_no_store() {
        fn walk(dir: &std::path::Path, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, hits);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    // this module's own list below is the one place the names are spelled
                    let prod = text.split("#[cfg(test)]").next().unwrap_or("");
                    for name in ["postgres", "sqlite", "mysql"] {
                        if prod.contains(&format!("\"{name}\"")) {
                            hits.push(format!("{}: \"{name}\"", p.display()));
                        }
                    }
                }
            }
        }
        let mut hits = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut hits);
        assert!(hits.is_empty(), "a store's name in the planner: {hits:#?}");
    }

    /// A keeper that offers a conditional landing alone gets no lock, and no mechanism it did
    /// not declare.
    #[test]
    fn a_weak_keeper_gets_only_what_it_declares() {
        let keeper = Keeper {
            name: "kv_cas",
            offer: Offer {
                width: usize::MAX,
                clauses: vec![],
                readable: true,
                owed: None,
                answers: None,
                realizes: BTreeMap::from([(Need::ConditionalLanding, "compare-and-set on the key")]),
                uniques: BTreeMap::new(),
                nullable: BTreeMap::new(),
                foreign_keys: vec![],
                bounds: vec![],
                mechanisms: Mechanisms::default(),
            },
            tables: BTreeMap::new(),
            view: None,
        };
        let mut dep = Deployment::default();
        dep.keepers.insert("Records", keeper.clone());
        let mut shared = SharedIds::default();
        shared.arenas.insert("Records".into(), 0);
        let offers = build_arena_offers(&dep, &shared);
        assert_eq!(offers.len(), 1);
        let o = &offers[0];
        assert!(o.pessimistic.is_empty(), "{:?}", o.pessimistic);
        assert_eq!(o.optimistic, ["readValidation", "preconditionValidation"]);
        assert!(o.structural.is_empty() && o.schema_evolutions.is_empty(), "{o:?}");

        // declared mechanisms come through, in the checker's order, and nothing else
        let mut declared = keeper;
        declared.offer.mechanisms.optimistic = vec!["versionCas"];
        declared.offer.mechanisms.schema_evolutions = vec!["outbox"];
        dep.keepers.insert("Records", declared);
        let o = &build_arena_offers(&dep, &shared)[0];
        assert!(o.pessimistic.is_empty());
        assert_eq!(o.optimistic, ["readValidation", "preconditionValidation", "versionCas"]);
        assert_eq!(o.schema_evolutions, ["outbox"]);
    }
}
