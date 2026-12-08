//! What `miq` says about a refusal: a stable code per (rule, lack), its page (`miq explain`), the
//! refusal drawn on the Rust source (`miq check`), a deed's traced paths (`miq show`) and the
//! forced-order test of a refusal's timeline (`miq repro`).
//!
//! The positions come from `spans.json`, which an export writes beside its `.miq` files. The
//! checker never reads that file: a refusal's rule, lack, place and item are the checker's, and
//! everything drawn around them here is a picture of them. The timeline of a code is a template of
//! its rule filled with the two parties, never a run the checker found.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use mithaq_planner::spans::{DeedSpans, ExportError, Item, SourceMap, Span};
use serde_json::{json, Value};

/// One page of `miq explain`.
pub struct Page {
    pub code: &'static str,
    pub rule: &'static str,
    /// Empty for the page of a whole rule family: every lack of the family with no page of its own.
    pub lack: &'static str,
    /// One line; `{a}` is the deed at the refusal's place, `{b}` the other party, `{kind}` the
    /// kind of records.
    pub headline: &'static str,
    pub plain: &'static str,
    /// What the two parties do, in order; empty where one request alone shows the fault.
    pub timeline: &'static [&'static str],
    pub consequence: &'static str,
    /// In order of preference.
    pub fixes: &'static [&'static str],
}

const READ_FIXES: &[&str] = &[
    "read the record by its key: `world.get({K}::key(req.id))` or `world.require({K}::key(req.id), Refuse::NotFound)?`",
    "put the condition in `world.ensure(cond, Refuse::..)?`, so the condition is checked again where the write lands",
    "pin a selection by `==` to request values: `{K}::filter(|r| r.owner_id == req.owner && r.day == req.day)`; the group of those fields is locked, nothing is declared",
    "if the key comes from another record, read that record first, key the second read by its field, and declare the field `#[reference(to = Kind)]`",
    "if only a figure is used (`len`, `sum`, `is_empty`), use only the figure",
];

const WRITER_FIXES: &[&str] = &[
    "make {a} wait: read the record it writes (`world.get({K}::key(..))`) or lock it (`world.lock({K}::key(..))` / `world.hold({K}::key(..))`) before the write; a keyed `world.update({K}::key(..), ..)` alone holds no lock",
    "pin a bulk write's condition to the group {b} locks, or lock the group explicitly with `world.lock({K}::group(v))`",
    "if {a} writes only fields {b} never reads, read fewer fields in {b}",
    "for an insert, declare where the kind's ids come from: `#[kind(.., ids = fresh | natural | store | counter({K}::f))]`",
    "if {b} holds the lock only to check a bound on one record (`used <= cap`), declare the bound on the kind (`#[check(used <= cap, refuses = Refuse::BelowUsed)]`) and stop reading the field: then no writer owes the lock",
];

const NESTED_FIXES: &[&str] = &[
    "in a condition: hoist the read: bind `let x = world.get({K}::..);` before the condition, then use `x`",
    "per item of a list or of a selection: check the record by the item's key before the write, `for item in req.items { let k = world.require({K}::key(item.id), Refuse::..)?; .. }` (one shared lock per item), or copy from it with `world.insert_each_joined(src, |x| {K}::key(x.id), |x, k| ..)`",
    "a lookup per item by anything but the key of `{K}` is no join: lock its group first (`let g = world.lock({K}::group(v));`) and read through `g`",
];

/// Every code, in order. A code is never renumbered or reused: a new (rule, lack) page is added at
/// the end of its family, and a pair with no page of its own keeps its family's `M0x00`.
pub const PAGES: &[Page] = &[
    Page {
        code: "M0007",
        rule: "export",
        lack: "unreachedWrite",
        headline: "a write of `{a}` is never reached",
        plain: "A write of the deed is reached by no traced path, and it inserts a kind whose ids come from the call (`ids = fresh` or `store`). The exporter cannot see where that record's key would come from, so the deed is left out and the rest of the catalog is checked without it.",
        timeline: &[],
        consequence: "the deed is not checked; the verdicts of the other deeds are those of a catalog without it.",
        fixes: &[
            "remove the write, or the condition that makes it dead: a precondition above it that already refuses the case its `if` tests",
            "if it should run, compare the `if` around it with the `world.ensure(..)` before it: `miq show {a}` lists every path the trace found",
            "if the trace ran out of its budget (a deed of very many paths), split the deed",
        ],
    },
    Page {
        code: "M0008",
        rule: "export",
        lack: "noCommittingPath",
        headline: "`{a}` has no path that commits",
        plain: "Every traced path of the deed refuses or breaks, so there is nothing to check: a deed is exported from the paths that commit. (The exporter's own word for this was `no landing path`.)",
        timeline: &[],
        consequence: "the deed is left out; the rest of the catalog is checked without it.",
        fixes: &[
            "read the paths: `miq show {a}` gives each path's questions and how it ends",
            "a precondition that can never hold refuses every path: check its condition against the ones before it",
            "a path that breaks panicked while it was traced (an `unwrap` on a traced value): its message is the path's outcome",
        ],
    },
    Page {
        code: "M0009",
        rule: "export",
        lack: "failed",
        headline: "`{a}` could not be exported",
        plain: "The exporter refused the deed for a reason that has no page of its own. Its message says what it met.",
        timeline: &[],
        consequence: "nothing is checked until the export passes.",
        fixes: &["read the message: it names the kind, the write or the declaration it could not export", "docs/PORTING-AND-GAP-REPORT.md, steps 2 and 3, lists the forms a deed is exported from"],
    },
    Page {
        code: "M0010",
        rule: "export",
        lack: "checkNotKept",
        headline: "a `#[check]` of an outside store's kind is not kept",
        plain: "A deed writes a kind kept in an outside store (a payment gateway, an object store), and a `#[check]` on that kind reads other records than the one written. A check belongs to the store that holds the kind, and an outside store's keeper tests a check only on the record about to land, before its adapter is called: it cannot read other records at that moment. Whether the store is a database plays no part; what its keeper offers does.",
        timeline: &[],
        consequence: "the deed is left out; the rest of the catalog is checked without it.",
        fixes: &[
            "state the check on the record's own fields only (`#[check(amount > 0, refuses = Refuse::BadAmount)]`): the keeper then tests it as the record is written",
            "check what needs other records in the deed, before it sends the step: `world.ensure(cond, Refuse::..)?`",
        ],
    },
    Page {
        code: "M0100",
        rule: "WellFormedness",
        lack: "",
        headline: "`{a}` is not well formed",
        plain: "The design says something the checker can give no meaning to: a value used where it may be absent, an id with no declared source, an item in a place that takes none.",
        timeline: &[],
        consequence: "the design is refused before any rule about concurrency is tried.",
        fixes: &["`miq check --raw` names the item; `miq inspect DIR --deed {a}` prints the deed as the checker read it", "docs/PORTING-AND-GAP-REPORT.md, step 5"],
    },
    Page {
        code: "M0101",
        rule: "WellFormedness",
        lack: "unguardedRead",
        headline: "`{a}` uses a value that may be absent",
        plain: "A value that may be absent is used as if it were there: a nullable stored field, or the `max` or `min` of a selection that may be empty.",
        timeline: &["{a} runs for a record whose optional field holds nothing", "{a} uses the field as a key, or takes the `max` of no records", "the lock or the write that follows names no record"],
        consequence: "one request alone shows it: there is no value to lock, compare or write.",
        fixes: &[
            "use a nullable field only under its guard: `if let Some(id) = booking.coupon_id { .. }`",
            "read or lock the referenced record inside that guard: `if let Some(c) = world.get(Coupon::key(id)) { .. }`",
            "for an ordered pick (`sel.first(K::f)` / `sel.last(K::f)`), branch on `if let Some(r) = ..`",
        ],
    },
    Page {
        code: "M0102",
        rule: "WellFormedness",
        lack: "idsUndeclared",
        headline: "an inserted kind does not say where its ids come from",
        plain: "A kind that a deed inserts declares no id source, so nothing says a new record's key is fresh.",
        timeline: &[],
        consequence: "two inserts could be given one key.",
        fixes: &["declare it on the kind: `#[kind(in = Store, ids = fresh | natural | store | counter(Kind::field))]`"],
    },
    Page {
        code: "M0103",
        rule: "WellFormedness",
        lack: "counterNotKept",
        headline: "a counter that gives ids is not raised where they are taken",
        plain: "A kind takes its ids from `counter(Kind::field)`, and an insert of it is in a deed that does not raise that counter.",
        timeline: &[],
        consequence: "the next insert would be given the same id.",
        fixes: &["raise the counter by a positive constant in the same deed as the insert, and take a key field from the value read"],
    },
    Page {
        code: "M0200",
        rule: "InvariantPreservation",
        lack: "",
        headline: "a write of `{a}` can break a declared bound",
        plain: "A write can break a declared bound, or relies on a constraint nobody declared.",
        timeline: &["{a} reads a value within the bound and decides to write", "{b} writes the same record and commits", "{a} commits its write: together they leave the bound"],
        consequence: "the stored state leaves an invariant the design declares.",
        fixes: &[
            "guard the write with the matching precondition (`world.ensure(wallet.balance >= amount, Refuse::Insufficient)?`)",
            "declare the bound on the kind with `#[check(used <= cap, refuses = Refuse::BelowUsed)]`",
            "for a capped counter under contention: `hooks::Pool::parts` (`take` and `give_back`)",
        ],
    },
    Page {
        code: "M0300",
        rule: "LockingDiscipline",
        lack: "",
        headline: "a lock of `{a}` does not do what the design rests on",
        plain: "A lock the design relies on is not taken by everyone who must take it, names something a lock cannot name, or can be waited on in a cycle.",
        timeline: &["{b} takes its lock and decides", "{a} writes what the lock was meant to hold, without waiting", "{b} commits a decision made before that write"],
        consequence: "the lock gives no protection against the deed that skips it.",
        fixes: &["`miq check --raw` names the lock (`lock N of deed D`); `miq show {a}` lists the locks each path takes", "docs/PORTING-AND-GAP-REPORT.md, step 5"],
    },
    Page {
        code: "M0301",
        rule: "LockingDiscipline",
        lack: "writerNotLocked",
        headline: "`{a}` changes a `{kind}` while `{b}` decides on it",
        plain: "Another deed writes into what this deed locked, without taking the lock. The deed to change is the one at the refusal's place (the writer); the refusal's item is the lock it must honour.",
        timeline: &["{b} locks the {kind}, reads it and decides", "{a} writes that {kind} and commits, without waiting for the lock", "{b} commits a decision made on the value it read at T1"],
        consequence: "{b} decided on a value that changed before it committed. Whether that is harmful depends on the decision.",
        fixes: WRITER_FIXES,
    },
    Page {
        code: "M0302",
        rule: "LockingDiscipline",
        lack: "peerWriterUnlocked",
        headline: "`{a}` changes a `{kind}` while `{b}` decides on it",
        plain: "Another deed writes into what this deed locked, without taking the lock (the same fault as `writerNotLocked`, found from the reader's side).",
        timeline: &["{b} locks the {kind}, reads it and decides", "{a} writes that {kind} and commits, without waiting for the lock", "{b} commits a decision made on the value it read at T1"],
        consequence: "{b} decided on a value that changed before it committed.",
        fixes: WRITER_FIXES,
    },
    Page {
        code: "M0303",
        rule: "LockingDiscipline",
        lack: "keyReadsAFact",
        headline: "`{a}` locks one record per item of a request list",
        plain: "The deed locks (or reads) one record per item of a list of the request. A key that is a field of an item is no key of the call, so no lock and no validation can name the record.",
        timeline: &["{a} decides for item 1 on the record item 1 names", "{b} changes the record item 2 names and commits", "{a} writes for item 2 on a record it never held"],
        consequence: "the records of the later items are decided on without protection.",
        fixes: &[
            "put the condition into the write: `for line in req.lines { world.delete({K}::filter(|x| x.id == line.key && x.mark == line.mark)); }`",
            "for an insert or upsert per item: `world.insert_each(req.lines, |line| ..)` or `world.put_each(req.lines, |line| ..)`",
            "for a decision on the stored records (a count, a sum): read them once before the loop with one selection pinned by `==` to a request value, and loop over the list only to write",
        ],
    },
    Page {
        code: "M0304",
        rule: "LockingDiscipline",
        lack: "referenceNotStable",
        headline: "`{a}` follows a key that can be repointed",
        plain: "A key the deed follows from one record to another can be changed, or its target deleted, by another deed.",
        timeline: &["{a} reads the record and the key it holds", "{b} repoints that key, or deletes its target, and commits", "{a} locks or writes the record the old key named"],
        consequence: "{a} acts on a record the first one no longer names.",
        fixes: &["declare the field `#[reference(to = Kind)]`", "do not write the reference field in a deed that follows it"],
    },
    Page {
        code: "M0305",
        rule: "LockingDiscipline",
        lack: "cycleInWaits",
        headline: "`{a}` and `{b}` can wait on each other",
        plain: "Two deeds take the same locks in opposite orders.",
        timeline: &["{a} takes its first lock", "{b} takes its first lock, which is {a}'s second", "{a} waits for {b} and {b} waits for {a}"],
        consequence: "a deadlock: the store ends one of the two requests.",
        fixes: &["read (and so lock) in the same order in both deeds; the parent before the child"],
    },
    Page {
        code: "M0306",
        rule: "LockingDiscipline",
        lack: "dependentBeforeCallNamed",
        headline: "`{a}` lists a lock keyed by a read before a lock keyed by the call",
        plain: "A dependent lock (its key comes from a record the deed read: the runtime finds the key, carries it with the call, and a precondition pins it) is listed before a lock whose key is the call's own (a request field). The store takes every lock keyed by the call first and the dependent ones after them, so the order the design lists is not the order its locks are taken in, and the checker refuses to reason about an order that does not run. The refusal names the two locks: the dependent one first, then the call-named one listed after it.",
        timeline: &["{a} reads a record, finds the key it names and locks that record (the dependent lock, listed first)", "{b} takes the lock keyed by the call that {a} lists second", "{a} asks for that call-named lock and waits for {b}, while {b} may wait for the record {a} already holds"],
        consequence: "the locks are not taken in the order the design says: what the checker believes is held at each step is not what the store holds, and two requests can wait on each other.",
        fixes: &[
            "lock what the call names first: `world.lock(K::key(req.x))` / `world.lock(K::group(req.g))` before the read that finds the dependent key, and the dependent lock after it",
            "if the dependent key is known to the caller, pass it in the request and pin it: `world.ensure(rec.f == req.f, Refuse::Stale)?`; the lock is then keyed by the call",
            "`miq check` draws both locks; `miq inspect DIR --deed {a}` lists the deed's locks in the order the design gives them",
        ],
    },
    Page {
        code: "M0400",
        rule: "Isolation",
        lack: "",
        headline: "a decision of `{a}` rests on something that can change before it commits",
        plain: "The deed decides, writes or answers on a read, and nothing holds what was read until the deed commits: no lock, and no check where the write lands.",
        timeline: &["{a} reads and decides", "{b} changes what {a} read and commits", "{a} commits a decision made on what it read at T1"],
        consequence: "{a} acts on a state that is no longer there.",
        fixes: READ_FIXES,
    },
    Page {
        code: "M0401",
        rule: "Isolation",
        lack: "readNotLocked",
        headline: "`{a}` decides on a `{kind}` it does not hold until it commits",
        plain: "A read the decision uses can change before the commit: the deed holds locks, and none of them covers this read.",
        timeline: &["{a} reads the {kind} and decides", "{b} changes that {kind} and commits", "{a} commits a decision made on the value it read at T1"],
        consequence: "{a} decided on a value that changed before it committed.",
        fixes: READ_FIXES,
    },
    Page {
        code: "M0402",
        rule: "Isolation",
        lack: "readsFact",
        headline: "`{a}` decides on a `{kind}` and holds nothing",
        plain: "A read the decision uses can change before the commit: the deed takes no lock at all, and nothing checks the read again where the write lands.",
        timeline: &["{a} reads the {kind} and decides", "{b} changes that {kind} and commits", "{a} commits a decision made on the value it read at T1"],
        consequence: "{a} decided on a value that changed before it committed (a check-then-act race).",
        fixes: READ_FIXES,
    },
    Page {
        code: "M0403",
        rule: "Isolation",
        lack: "notByKey",
        headline: "`{a}` selects `{kind}` records that no lock can name",
        plain: "The selection is pinned to no key and no group, so no lock can name what it read.",
        timeline: &["{a} selects the {kind} records and decides on them", "{b} writes a {kind} the selection would have found, and commits", "{a} commits a decision made on the records it found at T1"],
        consequence: "{a} decided on a set of records that changed before it committed.",
        fixes: &[
            "pin the selection by `==` on request values or on fields of a record read earlier; a comparison other than `==` (a range) pins nothing",
            "for a lock keyed by a group field, mark it `#[group]` and lock with `world.lock({K}::group(v))`",
            "for children owned by a parent, mark the parent reference `#[owner]` and lock the owner with `world.hold(Owner::key(id))` or `world.lock(Owner::key(id))`",
        ],
    },
    Page {
        code: "M0404",
        rule: "Isolation",
        lack: "inlineKind",
        headline: "a condition of `{a}` reads `{kind}` records from inside another read",
        plain: "A query nested inside a condition reads another kind, so the read has no place of its own to be protected at.",
        timeline: &["{a} evaluates the condition, reading the {kind} inside it", "{b} changes that {kind} and commits", "{a} commits on the condition's old answer"],
        consequence: "the nested read is decided on and never held.",
        fixes: NESTED_FIXES,
    },
    Page {
        code: "M0405",
        rule: "Isolation",
        lack: "readNotLocal",
        headline: "a condition of `{a}` reads `{kind}` records from inside another read",
        plain: "A query nested inside a condition reads another kind (the same fault as `inlineKind`).",
        timeline: &["{a} evaluates the condition, reading the {kind} inside it", "{b} changes that {kind} and commits", "{a} commits on the condition's old answer"],
        consequence: "the nested read is decided on and never held.",
        fixes: NESTED_FIXES,
    },
    Page {
        code: "M0406",
        rule: "Isolation",
        lack: "recordsArrive",
        headline: "`{kind}` records can appear in the set `{a}` decided on",
        plain: "Records may appear in the set the deed counted or found empty.",
        timeline: &["{a} selects the {kind} records (say: finds none) and decides", "{b} inserts a {kind} the selection would have found, and commits", "{a} commits a decision made on the set it saw at T1"],
        consequence: "two requests can each find \"none yet\" and both go on.",
        fixes: &[
            "lock the group: pin the selection by `==` on request values (or use `world.lock({K}::group(v))`)",
            "for \"none exists yet\", declare `#[unique]` on the kind and let `world.insert_or_skip(..)` decide the race",
            "if the kind is never deleted, no deed should delete it",
        ],
    },
    Page {
        code: "M0407",
        rule: "Isolation",
        lack: "recordsLeave",
        headline: "`{kind}` records can vanish from the set `{a}` decided on",
        plain: "Records may vanish from the set the deed counted or found.",
        timeline: &["{a} selects the {kind} records and decides on them", "{b} deletes one of them and commits", "{a} commits a decision made on the set it saw at T1"],
        consequence: "{a} acts on a record that is gone.",
        fixes: &["lock the group: pin the selection by `==` on request values", "if the kind is never deleted, no deed should delete it"],
    },
    Page {
        code: "M0408",
        rule: "Isolation",
        lack: "readNotKept",
        headline: "`{a}` decides on a `{kind}` it does not hold until it commits",
        plain: "A read the decision uses is not kept until the commit.",
        timeline: &["{a} reads the {kind} and decides", "{b} changes that {kind} and commits", "{a} commits a decision made on the value it read at T1"],
        consequence: "{a} decided on a value that changed before it committed.",
        fixes: READ_FIXES,
    },
    Page {
        code: "M0500",
        rule: "DeclarationConformance",
        lack: "",
        headline: "`{a}` does not keep {decl}",
        plain: "The design declares something (a reference, a written field, an answer) and a deed does not do what the declaration promises.",
        timeline: &[],
        consequence: "what the declaration lets other deeds assume does not hold.",
        fixes: &[
            "`written N`: every branch of the deed writes one of the values declared for that field (`#[written]`, `world.snapshot`); write it on each branch, or drop the declaration",
            "`reference N`: every record the deed writes there holds a key of the declared target (`#[reference(to = ..)]`); write the target's key",
            "`payloadField N`: every answer the deed gives there is one of the declared values; answer one of them",
            "the declarations are numbered in the design's order (`miq inspect PKG --deed NAME` shows them); docs/PORTING-AND-GAP-REPORT.md, step 2",
        ],
    },
    Page {
        code: "M0501",
        rule: "DeclarationConformance",
        lack: "notNamed",
        headline: "`{a}` stores a key without finding the record it names",
        plain: "The deed copies a key into a reference field without finding the record that key names.",
        timeline: &["{b} deletes the record the key names, and commits", "{a} stores the key in its new record, never having looked for the target", "the stored reference names no record"],
        consequence: "a dangling reference.",
        fixes: &[
            "read the target by key inside a precondition: `world.require(Target::key(key), Refuse::NotFound)?`",
            "if the database enforces the foreign key, mark the field `#[reference(to = Target, enforced)]`",
            "if the target may be deleted independently, mark the field `#[reference(to = Target, may_be_gone)]`",
        ],
    },
    Page {
        code: "M0600",
        rule: "Idempotence",
        lack: "",
        headline: "a retried call of `{a}` could decide differently",
        plain: "A call repeated with the same key could be answered differently from the first time.",
        timeline: &["a client calls {a} and loses the answer", "the client calls {a} again with the same key", "the second call decides anew, on fields the comparison leaves out"],
        consequence: "one client request takes effect twice, or is answered two ways.",
        fixes: &["declare the request's key field", "do not read a request field that the comparison leaves out"],
    },
    Page {
        code: "M0700",
        rule: "Sagas",
        lack: "",
        headline: "an effect of `{a}` in another store has no mark, no ending or no undo",
        plain: "A deed owes an effect outside its own store, and the design does not say how that effect is marked, ended or undone.",
        timeline: &["{a} commits and owes the effect", "the effect is sent, and the process stops before it is marked", "nothing says whether to send it again, end it or undo it"],
        consequence: "an effect is lost or made twice.",
        fixes: &[
            "declare the effect once, `impl Effect for X { type Step; type Mark; fn plan(e) }`, and send it from the deed: `world.send(X, step, mark)`, the mark written with the decision",
            "start its plan with what happens on no answer: `e.keep_asking(lease)` (a store declared `once_per_key`), `.give_up_after(deadline)` or `.cancel_first()`; `.nothing_to_undo()` where nothing is undone",
            "name its endings by their deeds: `.done_by(deed)` or `.done_within(bound, deed)`, then `.undone_on_rejection_by(deed)` and `.stuck_after(bound, deed)`; see `Effect` in the rustdoc (`cargo doc -p mithaq --open`)",
        ],
    },
    Page {
        code: "M0800",
        rule: "ConstraintEnforcement",
        lack: "",
        headline: "a constraint `{a}` relies on is enforced by nothing",
        plain: "A deed relies on a constraint, and neither the store's offer nor a check where the write lands enforces it.",
        timeline: &["{a} checks the constraint on what it read", "{b} writes and commits", "{a} commits: the two writes together break the constraint"],
        consequence: "the constraint holds for each request alone and not for both.",
        fixes: &["declare it on the kind with `#[check(expr, refuses = Refuse::Variant)]`", "or declare `#[unique]` on the kind"],
    },
];

/// The page of a refusal: the pair's own, else its rule family's.
pub fn page_of(rule: &str, lack: &str) -> Option<&'static Page> {
    PAGES.iter().find(|p| p.rule == rule && p.lack == lack).or_else(|| PAGES.iter().find(|p| p.rule == rule && p.lack.is_empty()))
}

fn page(code: &str) -> Option<&'static Page> {
    PAGES.iter().find(|p| p.code.eq_ignore_ascii_case(code))
}

/// The declaration an `M0500` names, from its item (`.other "written" "3"`): `` declaration `written 3`
/// (a written field) ``; `a declaration of the design` where the item names none.
fn declaration_words(item: &Value) -> String {
    let (Some(name), Some(n)) = (item["name"].as_str(), item["detail"].as_str().filter(|d| !d.is_empty())) else {
        return "a declaration of the design".into();
    };
    let what = match name {
        "written" => " (a field declared written)",
        "reference" => " (a reference to another kind)",
        "payloadField" => " (a declared answer)",
        _ => "",
    };
    format!("declaration `{name} {n}`{what}")
}

fn fill(text: &str, a: &str, b: &str, kind: &str) -> String {
    // `{K}` is a kind's name in code: the kind where it is known, `K` where it is not
    let k = if kind.is_empty() || kind == "record" { "K" } else { kind };
    // no kind is known (a code's page, the list of codes): `record records` is `records`
    let text = if kind == "record" { text.replace("`{kind}` records", "records").replace("{kind} records", "records") } else { text.to_string() };
    text.replace("{a}", a).replace("{b}", b).replace("{kind}", kind).replace("{K}", k).replace("{decl}", "a declaration of the design")
}

const SCHEMATIC: &str = "(schematic: built from the rule, not a recorded run)";

/// The timeline of `p` between `a` and `b`, one line per moment, each indented by `pad`.
fn timeline(p: &Page, a: &str, b: &str, kind: &str, pad: &str) -> String {
    let w = a.len().max(b.len());
    let mut out = String::new();
    for (i, line) in p.timeline.iter().enumerate() {
        // the moment's actor is the party its line names first
        let actor = match (line.find("{a}"), line.find("{b}")) {
            (Some(x), Some(y)) if y < x => b,
            (None, Some(_)) => b,
            _ => a,
        };
        let _ = writeln!(out, "{pad}T{}  {actor:w$}  {}", i + 1, fill(line, a, b, kind));
    }
    out
}

/// `miq explain [CODE]`.
pub fn explain(code: Option<&str>) -> Result<String, String> {
    let Some(code) = code else {
        let mut out = String::from("The codes of `miq check`. `miq explain CODE` prints a code's page.\n\n");
        for p in PAGES {
            let what = if p.lack.is_empty() { format!("{} / (any other lack)", p.rule) } else { format!("{} / {}", p.rule, p.lack) };
            let _ = writeln!(out, "  {}  {what:<42}  {}", p.code, fill(p.headline, "a deed", "another deed", "record").replace('`', ""));
        }
        out.push_str("\nA code is never renumbered. A (rule, lack) pair with no page of its own is shown under its\nrule's `M0x00`; `miq check --raw` prints every refusal as the checker gave it.\n");
        return Ok(out);
    };
    let p = page(code).ok_or_else(|| format!("explain: no code `{code}` (`miq explain` lists the codes)"))?;
    let (a, b, kind) = ("deed A", "deed B", "record");
    let mut out = format!("{}: {}\n", p.code, fill(p.headline, a, b, kind).replace('`', ""));
    let _ = writeln!(out, "rule: {}{}\n", p.rule, if p.lack.is_empty() { " (every lack with no page of its own)".to_string() } else { format!(" / {}", p.lack) });
    let _ = writeln!(out, "{}\n", fill(p.plain, a, b, kind));
    if p.timeline.is_empty() {
        out.push_str("No interleaving: one request alone shows it.\n");
    } else {
        let _ = write!(out, "Interleaving {SCHEMATIC}:\n{}", timeline(p, a, b, kind, "  "));
    }
    let _ = writeln!(out, "\nConsequence: {}\n\nWhat to try, in order of preference:", fill(p.consequence, a, b, kind));
    for (i, f) in p.fixes.iter().enumerate() {
        let _ = writeln!(out, "  {}. {}", i + 1, fill(f, a, b, kind));
    }
    if !p.timeline.is_empty() {
        let _ = writeln!(out, "\n`miq repro {}` prints a test that forces this order on Postgres.", p.code);
    }
    Ok(out)
}

/// A span to draw, with what to say under it and beside its position.
struct Label<'a> {
    span: Option<&'a Span>,
    /// `^` for the refusal's own place, `-` for what it is about.
    mark: char,
    text: String,
    head: String,
}

/// Source lines longer than this are cut when drawn.
const WIDTH: usize = 110;

/// Draws labels as a compiler does: `-->` for the first position, `:::` for each other, the
/// source line and an underline with the label's words. A label with no line is a `= note:`.
/// Returns the drawing and the indent of the `= ..` lines that follow it.
fn draw(labels: &[Label]) -> (String, String) {
    let gutter = labels.iter().filter_map(|l| l.span).map(|s| s.line.to_string().len()).max().unwrap_or(0).max(2);
    let bar = format!("{:gutter$} |", "");
    let mut out = String::new();
    let mut prev: Option<&Span> = None;
    let mut notes = Vec::new();
    for l in labels {
        let Some(s) = l.span.filter(|s| !s.text.is_empty()) else {
            let at = l.span.map(|s| format!(" ({}:{})", s.file, s.line)).unwrap_or_default();
            notes.push(format!("{}{at}", l.text));
            continue;
        };
        let code = s.text.trim();
        let shown: String = if code.chars().count() > WIDTH { code.chars().take(WIDTH - 3).chain("...".chars()).collect() } else { code.to_string() };
        if !prev.is_some_and(|p| p.file == s.file && p.line == s.line) {
            let arrow = if prev.is_none() { "-->" } else { ":::" };
            if prev.is_some() {
                let _ = writeln!(out, "{bar}");
            }
            let _ = writeln!(out, "{:gutter$}{arrow} {}:{}:{}      {}", "", s.file, s.line, s.col, l.head);
            let _ = writeln!(out, "{bar}\n{:>gutter$} | {shown}", s.line);
        }
        let _ = writeln!(out, "{bar} {} {}", l.mark.to_string().repeat(shown.chars().count()), l.text);
        prev = Some(s);
    }
    if prev.is_some() {
        let _ = writeln!(out, "{bar}");
    }
    let pad = " ".repeat(gutter + 1);
    for n in notes {
        let _ = writeln!(out, "{pad}= note: {n}");
    }
    (out, pad)
}

/// What `--since FILE` knows of the last run: each design's verdict and each deed's writes.
pub struct Since {
    pub file: String,
    designs: BTreeMap<String, bool>,
    writes: BTreeMap<String, BTreeSet<String>>,
}

fn write_words(i: &Item) -> String {
    if i.fields.is_empty() { format!("{} {}", i.what, i.kind) } else { format!("{} {}.{{{}}}", i.what, i.kind, i.fields.join(",")) }
}

impl Since {
    pub fn read(file: &str) -> Result<Since, String> {
        let v: Value = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}")).and_then(|t| serde_json::from_str(&t).map_err(|e| format!("{file}: {e}")))?;
        let designs = v["designs"].as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect()).ok_or_else(|| format!("{file}: not a verdicts file (`miq check --write-verdicts FILE` writes one)"))?;
        let writes = v["writes"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_array().into_iter().flatten().filter_map(|w| w.as_str().map(str::to_string)).collect())).collect()).unwrap_or_default();
        Ok(Since { file: file.to_string(), designs, writes })
    }

    /// Did `id` pass in the last run?
    pub fn passed(&self, id: &str) -> Option<bool> {
        self.designs.get(id).copied()
    }

    /// The writes of other deeds that are new since the last run, as (deed, is the deed new, the
    /// write): every one of them when `kinds` is empty, else those of a kind in `kinds`.
    fn new_writes<'a>(&self, map: &'a SourceMap, not: &str, kinds: &BTreeSet<String>) -> Vec<(&'a str, bool, &'a Item)> {
        let mut out = Vec::new();
        for (deed, d) in map.deeds.iter().filter(|(deed, _)| deed.as_str() != not) {
            let before = self.writes.get(deed);
            for w in &d.writes {
                if !before.is_some_and(|b| b.contains(&write_words(w))) && (kinds.is_empty() || kinds.contains(&w.kind)) {
                    out.push((deed.as_str(), before.is_none(), w));
                }
            }
        }
        out
    }
}

/// The verdicts of a run, as `--write-verdicts FILE` keeps them.
#[derive(Default)]
pub struct Verdicts {
    designs: BTreeMap<String, bool>,
    writes: BTreeMap<String, BTreeSet<String>>,
}

impl Verdicts {
    pub fn note(&mut self, id: &str, passes: bool) {
        self.designs.insert(id.to_string(), passes);
    }

    pub fn note_writes(&mut self, map: &SourceMap) {
        for (deed, d) in &map.deeds {
            self.writes.entry(deed.clone()).or_default().extend(d.writes.iter().map(write_words));
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&json!({"version": 1, "designs": self.designs, "writes": self.writes})).expect("plain data") + "\n"
    }
}

/// What a refusal is drawn from.
pub struct Ctx<'a> {
    /// The source map beside the checked file, where there is one.
    pub map: Option<&'a SourceMap>,
    /// The checked item's id.
    pub id: &'a str,
    /// A kind's name in this item, by its number.
    pub kind: &'a dyn Fn(u64) -> Option<String>,
    /// A field's name in this item, by its kind's name and its number (`names.txt`).
    pub field: &'a dyn Fn(&str, u64) -> Option<String>,
    /// The keeper's display name for a kind (e.g., `"Postgres"`, `"SQLite"`), from the design's
    /// arena offers; `None` falls back to `"the store"`.
    pub keeper: &'a dyn Fn(&str) -> Option<String>,
    pub since: Option<&'a Since>,
    /// The refusal as one line of numbers, for an item with no source map.
    pub raw: &'a dyn Fn(&Value) -> String,
    /// `--compact`: each group of refusals as one line (code, line, deed, what), nothing drawn.
    pub compact: bool,
}

impl<'a> Ctx<'a> {
    /// The deeds of the checked design: its own, or for a control (`book_room: without its
    /// locks`) those of the whole design its deed is one of.
    fn deeds(&self) -> &'a [DeedSpans] {
        let own = self.id.split(':').next().unwrap_or(self.id);
        self.map.and_then(|m| m.designs.get(self.id).or_else(|| m.designs.values().find(|ds| ds.iter().any(|d| d.name == own)))).map(Vec::as_slice).unwrap_or(&[])
    }

    fn is_control(&self) -> bool {
        self.map.is_some_and(|m| !m.designs.contains_key(self.id))
    }
}

/// What a run of `miq check` has drawn so far: a code's timeline and fixes are printed with its
/// first refusal and pointed at after that, and a line drawn in full for one deed is pointed at
/// when another deed (a shared helper) is refused at it for the same code.
#[derive(Default)]
pub struct Said {
    codes: BTreeSet<&'static str>,
    /// (code, file, line) -> the deed it was drawn in full for
    lines: BTreeMap<(&'static str, String, u32), String>,
    /// Per deed (or design id), where its first drawn refusal is: `file:line`.
    pub at: BTreeMap<String, String>,
}

fn number(s: &str) -> Option<u64> {
    s.trim().parse().ok()
}

/// The `N` of a detail `word N`.
fn detail_of(detail: &str, word: &str) -> Option<u64> {
    number(detail.strip_prefix(word)?)
}

/// The `N` after the first `word` in a detail: `read 0 field 2` has `field ` 2.
fn after(detail: &str, word: &str) -> Option<u64> {
    let rest = &detail[detail.find(word)? + word.len()..];
    number(&rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())])
}

fn lack_name(r: &Value) -> &str {
    r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?")
}

/// The code of a refusal (`M0401`), or its `rule / lack` where it has no page.
pub fn code(r: &Value) -> String {
    let (rule, lack) = (r["rule"].as_str().unwrap_or("?"), lack_name(r));
    page_of(rule, lack).map_or_else(|| format!("{rule} / {lack}"), |p| p.code.to_string())
}

/// The refusals of one design, drawn. Refusals that lack the same thing at the same place are one
/// message with each item as a label, and each item's coordinates in its `= at:` line.
pub fn render(refusals: &[Value], ctx: &Ctx, said: &mut Said) -> String {
    let mut groups: Vec<(String, Vec<&Value>)> = Vec::new();
    for r in refusals {
        // with no source map a refusal's own line is all there is to show: each is its own
        let item = if ctx.deeds().is_empty() { r["item"].to_string() } else { String::new() };
        let key = format!("{}|{}|{}|{item}", r["rule"], r["lack"], r["place"]);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => g.push(r),
            None => groups.push((key, vec![r])),
        }
    }
    groups.iter().map(|(_, group)| render_group(group, ctx, said)).collect()
}

/// How many fields a label names before `+N more`.
const FIELDS_SHOWN: usize = 4;
/// How many deeds a note names before `+N more`.
const DEEDS_SHOWN: usize = 5;
/// How many numbers an `= at:` part names before `+N more`.
const AT_SHOWN: usize = 8;

/// `{a, b, c, d, +2 more}`.
fn field_list(fields: &[String]) -> String {
    let mut shown: Vec<String> = fields.iter().take(FIELDS_SHOWN).cloned().collect();
    if fields.len() > FIELDS_SHOWN {
        shown.push(format!("+{} more", fields.len() - FIELDS_SHOWN));
    }
    format!("{{{}}}", shown.join(", "))
}

/// `a, b, c, +N more` of a list of words.
fn capped(words: &[String], n: usize) -> String {
    let mut shown: Vec<String> = words.iter().take(n).cloned().collect();
    if words.len() > n {
        shown.push(format!("+{} more", words.len() - n));
    }
    shown.join(", ")
}

/// Numbers as runs: `1, 2, 5..9`, the first [`AT_SHOWN`] runs then `+N more`.
fn runs(nums: &mut Vec<u64>) -> String {
    nums.sort_unstable();
    nums.dedup();
    let mut parts: Vec<(u64, u64)> = Vec::new();
    for &n in nums.iter() {
        match parts.last_mut() {
            Some((_, hi)) if *hi + 1 == n => *hi = n,
            _ => parts.push((n, n)),
        }
    }
    // a run of two is two numbers
    let mut words: Vec<(String, usize)> = Vec::new();
    for (lo, hi) in parts {
        match hi - lo {
            0 => words.push((lo.to_string(), 1)),
            1 => words.extend([(lo.to_string(), 1), (hi.to_string(), 1)]),
            d => words.push((format!("{lo}..{hi}"), d as usize + 1)),
        }
    }
    let rest: usize = words.iter().skip(AT_SHOWN).map(|(_, n)| n).sum();
    let mut out: Vec<String> = words.into_iter().take(AT_SHOWN).map(|(w, _)| w).collect();
    if rest > 0 {
        out.push(format!("+{rest} more"));
    }
    out.join(", ")
}

/// `lock 5, 10 of a`, deeds with the same numbers together: `lock 8 of a, b; lock 3 of c`.
fn lock_owners(xs: &[(&str, usize)]) -> String {
    let mut by_deed: Vec<(&str, Vec<usize>)> = Vec::new();
    for &(d, x) in xs {
        match by_deed.iter_mut().find(|(n, _)| *n == d) {
            Some((_, v)) => v.push(x),
            None => by_deed.push((d, vec![x])),
        }
    }
    let mut by_locks: Vec<(String, Vec<&str>)> = Vec::new();
    for (d, mut v) in by_deed {
        v.sort_unstable();
        v.dedup();
        let locks = v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ");
        match by_locks.iter_mut().find(|(k, _)| *k == locks) {
            Some((_, ds)) => ds.push(d),
            None => by_locks.push((locks, vec![d])),
        }
    }
    let parts: Vec<String> = by_locks.iter().map(|(locks, ds)| format!("lock {locks} of {}", capped(&ds.iter().map(|d| d.to_string()).collect::<Vec<_>>(), DEEDS_SHOWN))).collect();
    let mut shown: Vec<String> = parts.iter().take(DEEDS_SHOWN).cloned().collect();
    if parts.len() > DEEDS_SHOWN {
        shown.push(format!("+{} more", parts.len() - DEEDS_SHOWN));
    }
    shown.join("; ")
}

/// The `= at:` line of a group: each item's coordinates, by kind of item, with runs of numbers.
fn at_line(group: &[&Value], deeds: &[DeedSpans]) -> Option<String> {
    // a kind of item -> its numbers; the words of items with no number; the locks skipped, by deed
    let mut parts: Vec<(String, Vec<u64>)> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut locks: Vec<(&str, usize)> = Vec::new();
    for r in group {
        let item = &r["item"];
        let (key, n) = match item["tag"].as_str().unwrap_or("") {
            "write" => {
                let w = item["case"].as_u64().map_or("write".to_string(), |c| format!("case {c} write"));
                (w, item["writePath"][0].as_u64())
            }
            "other" => {
                let (name, detail) = (item["name"].as_str().unwrap_or("?"), item["detail"].as_str().unwrap_or(""));
                match detail.split_once('.').and_then(|(d, x)| Some((number(d)?, number(x)?))).filter(|_| name == "dependentLock") {
                    Some((d, x)) => {
                        locks.push((deeds.get(d as usize).map_or("another deed", |d| d.name.as_str()), x as usize));
                        continue;
                    }
                    None => {
                        let w = if detail.is_empty() { name.to_string() } else { format!("{name} {detail}") };
                        if !words.contains(&w) {
                            words.push(w);
                        }
                        continue;
                    }
                }
            }
            "" => continue,
            tag => (tag.to_string(), item["idx"].as_u64()),
        };
        let Some(n) = n else {
            if !words.contains(&key) {
                words.push(key);
            }
            continue;
        };
        match parts.iter_mut().find(|(k, _)| *k == key) {
            Some((_, ns)) => ns.push(n),
            None => parts.push((key, vec![n])),
        }
    }
    let mut out: Vec<String> = parts.into_iter().map(|(what, mut ns)| format!("{what} {}", runs(&mut ns))).collect();
    if !locks.is_empty() {
        out.push(lock_owners(&locks));
    }
    out.extend(words);
    if out.is_empty() {
        return None;
    }
    let count = if group.len() > 1 { format!("   ({} refusals)", group.len()) } else { String::new() };
    Some(format!("{}{count}", out.join("; ")))
}

fn item_words(i: &Item) -> String {
    match (i.kind.is_empty(), i.fields.is_empty()) {
        (true, _) => i.what.clone(),
        (false, true) => format!("{} of `{}`", i.what, i.kind),
        (false, false) => format!("{} of `{}` {}", i.what, i.kind, field_list(&i.fields)),
    }
}

/// The store's reason for a lock the IR omits, on one line: a value the planner describes by its
/// own structure (`Field { src: Aggregate { .. } }`) is said by its kind, function and site.
fn tidy_why(why: &str) -> String {
    let quoted = |s: &str, key: &str| -> Option<String> {
        let rest = &s[s.find(&format!("{key}: \""))? + key.len() + 3..];
        Some(rest[..rest.find('"')?].to_string())
    };
    let mut out = why.to_string();
    // the first `(Upper { .. })` is a value as the planner holds it
    if let Some(open) = why.find(" (").filter(|i| why[i + 2..].starts_with(|c: char| c.is_ascii_uppercase()) && why[i + 2..].split(')').next().is_some_and(|w| w.contains('{') || w.contains('('))) {
        let mut depth = 0i32;
        let close = why[open + 1..].char_indices().find_map(|(j, c)| {
            depth += match c {
                '(' | '{' | '[' => 1,
                ')' | '}' | ']' => -1,
                _ => 0,
            };
            (depth == 0).then_some(open + 1 + j)
        });
        let blob = &why[open + 2..close.unwrap_or(why.len())];
        let mut what = Vec::new();
        if let Some(f) = quoted(blob, "name").filter(|_| blob.starts_with("Call")) {
            what.push(format!("`{f}(..)`"));
        }
        if let Some(k) = quoted(blob, "kind") {
            what.push(format!("from `{k}`"));
        }
        if let Some(s) = quoted(blob, "site") {
            what.push(format!("at {s}"));
        }
        if what.is_empty() {
            what.push("a computed value".into());
        }
        out = format!("{} ({}){}", &why[..open], what.join(" "), close.map_or("", |c| &why[c + 1..]));
    }
    if out.chars().count() > WIDTH {
        out = out.chars().take(WIDTH - 3).chain("...".chars()).collect();
    }
    out
}

/// What the writer `d` of an `M0301` holds on `kind`, beside what the locks it skips (`skipped`)
/// are on: `no lock on `Coupon`; the lock it skips is on group (owner_id)`. A lock it holds on the
/// same thing is said so: the refusal is then about a write that is not under it.
fn writer_holds(d: &DeedSpans, kind: &str, skipped: &[&Item]) -> String {
    let on = |l: &Item| if l.on.is_empty() { String::new() } else { format!(" on {}", l.on) };
    let own: Vec<String> = d.locks.iter().enumerate().filter(|(_, l)| l.kind == kind).map(|(n, l)| format!("lock {n} ({}{}{})", l.what, on(l), l.span.as_ref().map(|s| format!(", {}:{}", s.file, s.line)).unwrap_or_default())).collect();
    let mut theirs: Vec<&str> = skipped.iter().map(|l| l.on.as_str()).filter(|o| !o.is_empty()).collect();
    theirs.sort_unstable();
    theirs.dedup();
    let same = d.locks.iter().any(|l| l.kind == kind && theirs.contains(&l.on.as_str()));
    let mut out = if own.is_empty() { format!("no lock on `{kind}`") } else { format!("on `{kind}`: {}", capped(&own, DEEDS_SHOWN)) };
    if !theirs.is_empty() {
        out.push_str(&format!("; the lock it skips is on {}", theirs.join(", or on ")));
    }
    if same {
        out.push_str(" (it holds a lock on the same, and the checker does not count it for this write)");
    }
    out
}

/// A loop writing the kind record by record (`sel.for_each(|r| world.delete(r))`, an `each` write)
/// in a deed that holds a lock on the same group as the lock it skips: the one-call write of the
/// selection, which the checker reads as a scan of the group and credits the lock to.
fn loop_tip(d: &DeedSpans, kind: &str, skipped: &[&Item]) -> Option<String> {
    let looped = d.writes.iter().chain(d.cases.iter().flatten()).any(|w| w.kind == kind && w.what == "each");
    let same = skipped.iter().any(|s| !s.on.is_empty() && d.locks.iter().any(|l| l.kind == kind && l.on == s.on));
    (looped && same).then(|| format!("tip: the write is a loop over `{kind}` records (`sel.for_each(|r| world.delete(r))`), and the group's lock is not counted for a write per record: write the selection in one call, `world.delete(sel)` (or `world.update(sel, ..)`), which is checked as a scan of the group under its lock"))
}

/// A read by key that no precondition decides on, used only by a write: where the write copies the
/// key read back (`coupon.id`), the request's value is the same key, and using it reads nothing.
fn key_copy_tip(read: &Item, group: &[&Value]) -> Option<String> {
    let only_writes = group.iter().all(|r| r["item"]["tag"] == "write");
    if read.what != "read by key" || read.fields.len() != 1 || !only_writes {
        return None;
    }
    // the value the read was keyed by, from its source line: `K::key(req.coupon)`
    let keyed_by = read.span.as_ref().and_then(|s| {
        let rest = s.text.split_once("::key(")?.1;
        let mut depth = 1;
        let end = rest.char_indices().find_map(|(i, c)| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            (depth == 0).then_some(i)
        })?;
        Some(rest[..end].trim().to_string()).filter(|a| !a.is_empty())
    });
    let (f, k) = (&read.fields[0], &read.kind);
    let instead = keyed_by.map_or("the value the read was keyed by".to_string(), |a| format!("`{a}`"));
    Some(format!("tip: the write uses only `{f}` of the `{k}` it read. If `{f}` is the key of `{k}`, write {instead} instead of the field read back: it is the same value, a key never changes, and the write then rests on no read"))
}

fn render_group(group: &[&Value], ctx: &Ctx, said: &mut Said) -> String {
    let r = group[0];
    let (rule, lack) = (r["rule"].as_str().unwrap_or("?"), lack_name(r));
    let page = page_of(rule, lack);
    let deeds = ctx.deeds();
    let place = r["place"]["idx"].as_u64().filter(|_| r["place"]["tag"] == "deed").and_then(|i| deeds.get(i as usize));
    // a refusal on the design or one of its arenas (a constraint): no deed runs in its timeline
    let on_design = matches!(r["place"]["tag"].as_str(), Some("arena" | "design"));
    let detail = r["lack"]["detail"].as_str().unwrap_or("");
    let read_no = r["lack"]["read"].as_u64().or_else(|| after(detail, "read "));
    let read = read_no.and_then(|n| Some((n, place?.reads.get(n as usize)?)));
    let kind_no = detail_of(detail, "kind ").or_else(|| number(detail).filter(|_| lack == "writerNotLocked"));
    // `lockPair (x, y)`: two locks of the deed at the place
    let pair = |r: &Value| -> Option<(usize, usize)> {
        let (x, y) = r["item"]["detail"].as_str().filter(|_| r["item"]["name"] == "lockPair")?.trim_matches(|c| c == '(' || c == ')').split_once(',')?;
        Some((number(x)? as usize, number(y)? as usize))
    };
    let pair_kind = pair(r).and_then(|(x, _)| place?.locks.get(x)).map(|l| l.kind.clone()).filter(|k| !k.is_empty());
    let kind = read.map(|(_, i)| i.kind.clone()).or_else(|| kind_no.and_then(|k| (ctx.kind)(k))).or(pair_kind).unwrap_or_else(|| "record".into());
    // the other party: the deed whose lock a `dependentLock D.N` names
    let dependent = |r: &Value| r["item"]["detail"].as_str().filter(|_| r["item"]["name"] == "dependentLock")?.split_once('.').and_then(|(d, x)| Some((number(d)? as usize, number(x)? as usize)));
    let other = group.iter().find_map(|r| dependent(r)).and_then(|(d, _)| deeds.get(d));
    let a = place.map_or_else(|| "this deed".to_string(), |d| d.name.clone());
    // a deed races with itself too: the other party is then another request of it
    let b = match other {
        Some(d) if d.name != a => d.name.clone(),
        Some(_) => format!("another {a}"),
        None => "another request".into(),
    };

    let mut labels: Vec<Label> = Vec::new();
    // the place: what the deed at the refusal's place does wrong
    if let Some((n, item)) = read {
        let text = match after(detail, "field ").filter(|_| lack == "unguardedRead") {
            Some(f) => {
                let name = (ctx.field)(&item.kind, f).map_or(format!("field {f}"), |f| format!("`{}.{f}`", item.kind));
                format!("read {n}: {}: {name} may be absent, and is used unguarded", item_words(item))
            }
            None => format!("read {n}: {}, not held until the commit", item_words(item)),
        };
        labels.push(Label { span: item.span.as_ref(), mark: '^', text, head: format!("deed {a}") });
    } else if let (Some(d), "writerNotLocked" | "peerWriterUnlocked") = (place, lack) {
        let writes: Vec<&Item> = d.writes.iter().chain(d.cases.iter().flatten()).filter(|w| w.kind == kind).collect();
        let mut seen = BTreeSet::new();
        for w in writes.into_iter().filter(|w| seen.insert(w.span.as_ref().map(|s| (s.file.as_str(), s.line)))) {
            labels.push(Label { span: w.span.as_ref(), mark: '^', text: format!("{} without waiting for the lock on it", item_words(w)), head: format!("deed {a}") });
        }
    }
    // a refusal placed at another actor names no deed: every other deed that writes the kind is
    // one that may owe the lock
    if let (None, "writerNotLocked" | "peerWriterUnlocked", Some(map)) = (place, lack, ctx.map) {
        for (deed, w) in writers_of(map, &kind).into_iter().filter(|(deed, _)| other.is_none_or(|o| o.name != *deed)) {
            labels.push(Label { span: w.span.as_ref(), mark: '^', text: format!("{}: a write that may owe the lock on it", item_words(w)), head: format!("deed {deed}") });
        }
    }
    // the holders of a lock a writer skips: one label per line, with each deed's lock numbers
    let mut holders: Vec<(usize, &Item, Vec<(&str, usize)>, &'static str)> = Vec::new();
    // the items: what rests on it
    for r in group {
        let item = &r["item"];
        let n = item["idx"].as_u64().map(|i| i as usize);
        let found: Option<(Option<&Span>, String, String)> = match (item["tag"].as_str().unwrap_or(""), place) {
            ("precondition", Some(d)) => n.and_then(|i| d.preconditions.get(i)).filter(|p| !p.what.is_empty()).map(|p| {
                let which = after(detail, "disjunct ").filter(|_| lack == "disjunctNotKept").map(|q| format!(" (its disjunct {q} is not kept)")).unwrap_or_default();
                (p.span.as_ref(), format!("precondition {} `{}` decides on it{which}", n.unwrap_or(0), p.what), format!("precondition {}", p.what))
            }),
            ("write", Some(d)) => {
                let top = item["writePath"][0].as_u64().unwrap_or(0) as usize;
                let list = match item["case"].as_u64() {
                    Some(c) => d.cases.get(c as usize),
                    None => Some(&d.writes),
                };
                list.and_then(|l| l.get(top)).map(|w| (w.span.as_ref(), format!("this {} uses it", item_words(w)), format!("write {top}")))
            }
            ("lock", Some(d)) => n.and_then(|i| d.locks.get(i)).map(|l| (l.span.as_ref(), format!("the {} on `{}` is taken here", l.what, l.kind), format!("lock {}", n.unwrap_or(0)))),
            ("other", Some(d)) if item["name"] == "lockPair" => {
                // both locks: the dependent one listed first, then the call-named one after it
                if let Some((x, y)) = pair(r) {
                    for (n, role) in [(x, "keyed by a read (dependent)"), (y, "keyed by the call")] {
                        let Some(l) = d.locks.get(n) else { continue };
                        let fields = if l.fields.is_empty() { String::new() } else { format!(" {}", field_list(&l.fields)) };
                        let when = if n == x { "listed first" } else { "listed after it" };
                        let text = format!("lock {n}: the {} on `{}`{fields}, {role}, {when}", l.what, l.kind);
                        labels.push(Label { span: l.span.as_ref(), mark: if labels.is_empty() { '^' } else { '-' }, text, head: format!("deed {}, lock {n}", d.name) });
                    }
                }
                None
            }
            ("other", _) if item["name"] == "dependentLock" => {
                if let Some((d, x)) = dependent(r) {
                    if let Some(deed) = deeds.get(d) {
                        // a control has locks taken away, so its numbers are not the deed's: by kind there
                        let l = deed.locks.get(x).filter(|l| l.kind == kind || !ctx.is_control()).or_else(|| deed.locks.iter().find(|l| l.kind == kind));
                        if let Some(l) = l {
                            let line = |l: &Item| l.span.as_ref().map(|s| (s.file.clone(), s.line));
                            match holders.iter_mut().find(|(_, h, _, _)| line(h) == line(l) && h.kind == l.kind && h.what == l.what) {
                                Some((_, _, xs, _)) => xs.push((&deed.name, x)),
                                None => {
                                    holders.push((labels.len(), l, vec![(&deed.name, x)], if l.derived { " (the lock is derived from this line)" } else { "" }));
                                    labels.push(Label { span: l.span.as_ref(), mark: if labels.is_empty() { '^' } else { '-' }, text: String::new(), head: format!("deed {}", deed.name) });
                                }
                            }
                        }
                    }
                }
                None
            }
            _ => None,
        };
        match found {
            Some((span, text, head)) => {
                let same = labels.iter().any(|l| l.text == text && l.span.map(|s| (&s.file, s.line)) == span.map(|s| (&s.file, s.line)));
                if !same {
                    labels.push(Label { span, mark: if labels.is_empty() { '^' } else { '-' }, text, head });
                }
            }
            // an answer, a case: the deed as a whole
            None if labels.is_empty() => {
                if let Some(d) = place {
                    labels.push(Label { span: d.at.as_ref(), mark: '^', text: format!("deed `{}`", d.name), head: format!("deed {}", d.name) });
                }
            }
            None => {}
        }
    }
    let skipped: Vec<&Item> = holders.iter().map(|(_, l, _, _)| *l).collect();
    for (i, l, xs, how) in holders {
        let fields = if l.fields.is_empty() { String::new() } else { format!(" {}", field_list(&l.fields)) };
        let whose = lock_owners(&xs);
        labels[i].text = format!("{whose}: holds this `{}`{fields} ({}) from here to its commit{how}", l.kind, l.what);
    }
    // the answers to "I locked it: why is it refused?", under the drawing and on a compact line
    let mut notes: Vec<String> = Vec::new();
    // (a control's deed has protections taken away: the source map's locks are not its own)
    if let (Some(d), "writerNotLocked" | "peerWriterUnlocked", false) = (place, lack, ctx.is_control()) {
        notes.push(format!("writer holds: {}", writer_holds(d, &kind, &skipped)));
        if let Some(t) = loop_tip(d, &kind, &skipped) {
            notes.push(t);
        }
    }
    // a write that copies a key read back: the request's value is the same key
    if let (Some((_, item)), "readsFact", false) = (read, lack, ctx.is_control()) {
        notes.extend(key_copy_tip(item, group));
    }
    // a lock the store takes on the kind that the IR could not name: the checker never saw it
    if let (Some(d), "writerNotLocked" | "readNotLocked") = (place, lack) {
        let mut seen = BTreeSet::new();
        for u in d.unnamed_locks.iter().filter(|u| u.kind == kind && seen.insert((&u.what, &u.why))) {
            let store = (ctx.keeper)(&kind).unwrap_or_else(|| "the store".to_string());
            notes.push(format!("note: {store} takes a lock on `{kind}` here that the IR omits ({}): {}", u.what, tidy_why(&u.why)));
        }
    }
    // a nested read: what it is read inside of, which says the fix
    if let (Some(d), "inlineKind" | "readNotLocal") = (place, lack) {
        let item = &r["item"];
        let n = item["idx"].as_u64().or(item["writePath"][0].as_u64()).unwrap_or(0) as usize;
        let list = match item["case"].as_u64() {
            Some(c) => d.cases.get(c as usize),
            None => Some(&d.writes),
        };
        match item["tag"].as_str() {
            Some("write") => {
                let w = list.and_then(|l| l.get(n)).map(|w| format!(" ({} of `{}`)", w.what, w.kind)).unwrap_or_default();
                notes.push(format!("nested read: `{kind}` is read inside write {n}{w}, once per record it writes: name `{kind}` per item by its key (fix 2), or lock its group and read through it (fix 3)"));
            }
            Some("precondition") => {
                let p = d.preconditions.get(n).filter(|p| !p.what.is_empty()).map(|p| format!(" `{}`", p.what)).unwrap_or_default();
                notes.push(format!("nested read: `{kind}` is read inside precondition {n}{p}: hoist it (fix 1), or check it per item by its key (fix 2)"));
            }
            _ => {}
        }
    }
    // a nested read: where the deed reads the kind, where it does at the top level too
    if let (Some(d), "inlineKind" | "readNotLocal") = (place, lack) {
        if let Some(rd) = d.reads.iter().find(|i| i.kind == kind && i.span.is_some()) {
            labels.push(Label { span: rd.span.as_ref(), mark: '-', text: format!("{} (the condition reads `{kind}` again, nested)", item_words(rd)), head: format!("deed {a}, a read of {kind}") });
        }
    }
    // a verdict that changed since the last run (the deed's, where the last run has it, else the
    // design's), and the writes that are new since then
    let who = place.map(|d| d.name.as_str()).filter(|n| ctx.since.is_some_and(|s| s.passed(n).is_some())).unwrap_or(ctx.id);
    let newly = ctx.since.filter(|s| s.passed(who) == Some(true));
    if let (Some(since), Some(map)) = (newly, ctx.map) {
        let mut kinds: BTreeSet<String> = place.iter().flat_map(|d| d.reads.iter().chain(&d.locks)).map(|i| i.kind.clone()).collect();
        if kind != "record" {
            kinds = BTreeSet::from([kind.clone()]);
        }
        for (deed, new, w) in since.new_writes(map, &a, &kinds) {
            let age = if new { "new" } else { "changed" };
            labels.push(Label { span: w.span.as_ref(), mark: '-', text: format!("now: {}", item_words(w)), head: format!("deed {deed} ({age} since {})", since.file) });
        }
    }

    let mut out = String::new();
    // the page's words where the deed is known by name; the checker's own line otherwise
    let headline = match (page, place) {
        (Some(p), Some(_)) => fill(&p.headline.replace("{decl}", &declaration_words(&r["item"])), &a, &b, &kind).replace("`another request`", "another request"),
        _ => (ctx.raw)(r),
    };
    let error = page.map_or("error".to_string(), |p| format!("error[{}]", p.code));
    match newly {
        Some(since) => {
            let _ = writeln!(out, "{error}: `{who}` is newly refused (it passed in {}): {headline}", since.file);
        }
        None => {
            let _ = writeln!(out, "{error}: {headline}");
        }
    }
    // the footer: the rule with the lack's detail, the closest strategy, and every item's place
    let what = match (read_no, kind_no.and_then(|k| (ctx.kind)(k))) {
        (Some(n), _) if !detail.contains("field") => format!(" (read {n})"),
        (_, Some(k)) => format!(" (kind {k})"),
        _ if !detail.is_empty() => format!(" ({detail})"),
        _ => String::new(),
    };
    let closest = r["closestStrategy"].as_str().map(|s| format!("   closest strategy: {s}")).unwrap_or_default();
    let explain = page.map_or("    raw: `miq check --raw`".to_string(), |p| format!("   `miq explain {}`", p.code));
    let footer = |out: &mut String, pad: &str| {
        let _ = writeln!(out, "{pad}= rule: {rule} / {lack}{what}{closest}{explain}");
        if let Some(at) = at_line(group, deeds) {
            let _ = writeln!(out, "{pad}= at:   {at}");
        }
    };
    let first = labels.iter().find_map(|l| l.span.map(|s| (s.file.clone(), s.line, s.col)));
    if let Some((file, line, _)) = &first {
        said.at.entry(place.map_or(ctx.id.to_string(), |d| d.name.clone())).or_insert_with(|| format!("{file}:{line}"));
    }
    if ctx.compact {
        let code = page.map_or("error", |p| p.code);
        let at = first.as_ref().map_or("-".to_string(), |(file, line, _)| format!("{file}:{line}"));
        let who = place.map_or(ctx.id, |d| d.name.as_str());
        let coords = at_line(group, deeds).map(|a| format!(" [{}]", a.replace("   (", " (")));
        let notes: String = notes.iter().map(|n| format!("; {n}")).collect();
        return format!("{code}  {at}  {who}  {headline}{}{notes}\n", coords.unwrap_or_default());
    }
    // a line drawn in full for another deed: pointed at
    if let (Some(p), Some(d), Some((file, line, col))) = (page, place, &first) {
        match said.lines.get(&(p.code, file.clone(), *line)) {
            Some(drawn) if *drawn != d.name => {
                let pad = " ".repeat(line.to_string().len().max(2) + 1);
                let _ = writeln!(out, "{}--> {file}:{line}:{col}      deed {}", &pad[1..], d.name);
                let _ = writeln!(out, "{pad}= note: same line as `{drawn}` (drawn in full above)");
                for n in notes.iter().filter(|n| !n.starts_with("note: ")) {
                    let _ = writeln!(out, "{pad}= {n}");
                }
                footer(&mut out, &pad);
                return out;
            }
            Some(_) => {}
            None => {
                said.lines.insert((p.code, file.clone(), *line), d.name.clone());
            }
        }
    }
    let (drawn, pad) = draw(&labels);
    out.push_str(&drawn);
    // who else writes the kind: the candidates for the other request of the timeline
    if let (Some(map), true, Some(_)) = (ctx.map, kind != "record" && lack != "unguardedRead", read) {
        let writers: Vec<String> = writers_of(map, &kind).into_iter().map(|(deed, w)| format!("{deed} ({})", at(&w.span))).collect();
        if !writers.is_empty() {
            let _ = writeln!(out, "{pad}= note: the deeds of this catalog that write `{kind}`: {}", capped(&writers, DEEDS_SHOWN));
        }
    }
    for n in &notes {
        let _ = writeln!(out, "{pad}= {n}");
    }
    if let Some(p) = page {
        if !said.codes.insert(p.code) {
            let _ = writeln!(out, "{pad}= (timeline & fixes: see the first {} above, or `miq explain {}`)", p.code, p.code);
        } else {
            if on_design {
                let _ = writeln!(out, "{pad}= note: refused on the design itself (an arena's constraint), not at a deed");
            } else if !p.timeline.is_empty() {
                let _ = write!(out, "{pad}= interleaving {SCHEMATIC}\n{}", timeline(p, &a, &b, &kind, &format!("{pad}    ")));
            }
            let _ = writeln!(out, "{pad}= consequence: {}", fill(p.consequence, &a, &b, &kind));
            let _ = writeln!(out, "{pad}= help, in order of preference:");
            for (i, f) in p.fixes.iter().enumerate() {
                let _ = writeln!(out, "{pad}    {}. {}", i + 1, fill(f, &a, &b, &kind));
            }
        }
    }
    footer(&mut out, &pad);
    out
}

/// Each deed's first write of `kind`.
fn writers_of<'a>(map: &'a SourceMap, kind: &str) -> Vec<(&'a str, &'a Item)> {
    map.deeds.iter().filter_map(|(deed, d)| Some((deed.as_str(), d.writes.iter().find(|w| w.kind == kind)?))).collect()
}

/// The two parties of a refusal's timeline for `miq repro`: the deed at its place, and a deed that
/// can be the other request (the holder of the lock it names, else a writer of the kind it reads).
pub fn parties(r: &Value, ctx: &Ctx) -> (Option<String>, Option<String>) {
    let deeds = ctx.deeds();
    let place = r["place"]["idx"].as_u64().and_then(|i| deeds.get(i as usize));
    let detail = r["lack"]["detail"].as_str().unwrap_or("");
    let holder = r["item"]["detail"].as_str().filter(|_| r["item"]["name"] == "dependentLock").and_then(|d| number(d.split('.').next()?)).and_then(|d| deeds.get(d as usize)).map(|d| d.name.clone());
    let read = r["lack"]["read"].as_u64().or_else(|| detail_of(detail, "read ")).and_then(|n| place?.reads.get(n as usize));
    let writer = read.zip(ctx.map).and_then(|(read, map)| {
        let ws = writers_of(map, &read.kind);
        // another deed where there is one; the same deed races with itself otherwise
        ws.iter().find(|(d, _)| Some(*d) != place.map(|p| p.name.as_str())).or(ws.first()).map(|(d, _)| d.to_string())
    });
    (place.map(|d| d.name.clone()), holder.or(writer))
}

/// Distinct panic messages from breaking paths of `deed`, in first-seen order.
fn break_messages<'a>(map: &'a SourceMap, deed: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let Some(dp) = map.deeds.get(deed) else {
        return out;
    };
    for p in &dp.paths {
        if let Some(msg) = p.outcome.strip_prefix("broken: ") {
            if !out.contains(&msg) {
                out.push(msg);
            }
        }
    }
    out
}

/// A deed left out of an export, drawn (without source-map context).
#[cfg(test)]
pub fn render_export_error(e: &ExportError) -> String {
    render_export_error_with_map(e, None)
}

/// A deed left out of an export, drawn; for `M0008`, surfaces distinct panic messages from any
/// breaking paths recorded in `map`.
pub fn render_export_error_with_map(e: &ExportError, map: Option<&SourceMap>) -> String {
    let mut out = format!("error[{}]: {}\n", e.code, e.message);
    let (drawn, pad) = draw(&[Label { span: e.span.as_ref(), mark: '^', text: e.label.clone(), head: format!("deed {}", e.deed) }]);
    out.push_str(&drawn);
    if e.code == "M0008" {
        if let Some(m) = map {
            for msg in break_messages(m, &e.deed) {
                let mut lines = msg.lines();
                if let Some(first) = lines.next() {
                    let _ = writeln!(out, "{pad}= note: breaking path panicked with: {first}");
                    for cont in lines {
                        let _ = writeln!(out, "{pad}        {cont}");
                    }
                }
            }
        }
    }
    let _ = writeln!(out, "{pad}= note: `{}` is left out of the export; the rest of the catalog is checked without it", e.deed);
    if let Some(p) = page(&e.code) {
        let _ = writeln!(out, "{pad}= help, in order of preference:");
        for (i, f) in p.fixes.iter().enumerate() {
            let _ = writeln!(out, "{pad}    {}. {}", i + 1, fill(f, &e.deed, "", ""));
        }
    }
    let _ = writeln!(out, "{pad}= rule: export    `miq explain {}`", e.code);
    out
}

fn at(span: &Option<Span>) -> String {
    span.as_ref().map(|s| format!("{}:{}", s.file, s.line)).unwrap_or_default()
}

/// `miq show`: the deed's paths as traced, and the locks its design takes.
pub fn show(map: &SourceMap, deed: &str) -> Result<String, String> {
    let d = map.deeds.get(deed).ok_or_else(|| format!("show: no deed `{deed}` in this export (its deeds: {})", map.deeds.keys().cloned().collect::<Vec<_>>().join(", ")))?;
    let mut out = format!("deed {deed}    {}\n", at(&d.at));
    if let Some(design) = map.designs.values().flatten().find(|d| d.name == deed) {
        out.push_str("\nlocks its commit takes (in the whole design; a derived lock comes from the read at its line):\n");
        for l in &design.locks {
            let _ = writeln!(out, "  {:<12} {:<16} {}{}", l.what, l.kind, at(&l.span), if l.derived { "  (derived)" } else { "" });
        }
        if design.locks.is_empty() {
            out.push_str("  none\n");
        }
    }
    if let Some(design) = map.designs.values().flatten().find(|d| d.name == deed).filter(|d| !d.versioned_steps.is_empty()) {
        out.push_str("\nsteps checked where they land (the checker credits one only for a snapshot read):\n");
        for l in &design.versioned_steps {
            let _ = writeln!(out, "  {l}");
        }
    }
    let total = d.paths.len() + d.more;
    for (i, p) in d.paths.iter().enumerate() {
        let _ = writeln!(out, "\npath {} of {total}: {}", i + 1, p.outcome);
        for s in &p.steps {
            let _ = writeln!(out, "  {:<6} {}", s.op, s.text);
            if let Some(span) = s.span.as_ref().filter(|s| !s.text.is_empty()) {
                let _ = writeln!(out, "         {}:{} | {}", span.file, span.line, span.text.trim());
            }
        }
    }
    if d.more > 0 {
        let _ = writeln!(out, "\n({} more paths are not kept in spans.json)", d.more);
    }
    out.push_str("\nEach path lists the locks the deed asked for, then its questions (reads and guards), then its\nwrites, each in the order the trace recorded them. The statements a store runs for them are its\nadapter's.\n");
    Ok(out)
}

/// `miq repro`: the forced-order Postgres test of a code's timeline, to adapt.
pub fn repro(code: &str, a: Option<&str>, b: Option<&str>) -> Result<String, String> {
    let p = page(code).ok_or_else(|| format!("repro: no code `{code}` (`miq explain` lists the codes)"))?;
    if p.timeline.is_empty() {
        return Err(format!("repro: {} needs no second request (one request alone shows it): `miq explain {}`", p.code, p.code));
    }
    // the paused request is the one that decides first and commits last
    let first_is_b = p.timeline[0].find("{b}").is_some_and(|y| p.timeline[0].find("{a}").is_none_or(|x| y < x));
    let (a, b) = (a.unwrap_or("deed_a"), b.unwrap_or("deed_b"));
    let (paused, whole) = if first_is_b { (b, a) } else { (a, b) };
    let mut out = format!("// {}: {} / {}\n// {}\n//\n// The order below {SCHEMATIC}:\n", p.code, p.rule, if p.lack.is_empty() { "(any lack)" } else { p.lack }, fill(p.headline, a, b, "record").replace('`', ""));
    for l in timeline(p, a, b, "record", "//   ").lines() {
        let _ = writeln!(out, "{l}");
    }
    let self_race = paused == whole;
    let deed_decls = if self_race {
        format!(
            "//   #[deed]\n\
             //   fn {paused}(world: &World<App>, req: PausedReq) -> Result<(), Refuse> {{ /* ... */ }}\n\
             //\n\
             //   app! {{\n\
             //       App {{\n\
             //           kinds: [Record],\n\
             //           deeds: [{paused}],\n\
             //       }}\n\
             //   }}\n\
             //\n\
             // The `#[deed]` function `{paused}` also generates a marker type of the same name for\n\
             // `execute::<{paused}>`."
        )
    } else {
        format!(
            "//   #[deed]\n\
             //   fn {paused}(world: &World<App>, req: PausedReq) -> Result<(), Refuse> {{ /* ... */ }}\n\
             //\n\
             //   #[deed]\n\
             //   fn {whole}(world: &World<App>, req: WholeReq) -> Result<(), Refuse> {{ /* ... */ }}\n\
             //\n\
             //   app! {{\n\
             //       App {{\n\
             //           kinds: [Record],\n\
             //           deeds: [{paused}, {whole}],\n\
             //       }}\n\
             //   }}\n\
             //\n\
             // Each `#[deed]` function `{paused}` / `{whole}` also generates a marker type of the same name for\n\
             // `execute::<{paused}>` and `execute::<{whole}>`."
        )
    };
    let _ = write!(
        out,
        r#"//
// `Conn::pause` of `mithaq-pg` (enable `mithaq-pg = {{ ..., features = ["test-hooks"] }}` in
// `[dev-dependencies]`) holds one request between its decision and its commit while the other runs
// whole. Under `Strategy::Unprotected` the order above happens and the invariant breaks; under
// `Strategy::Planned` the paused request must answer as if it had run second.
//
// Fill in every `todo!()` below using your Mithaq 0.2 store, kinds, and deeds:
//
//   use mithaq::prelude::*;
//
//   #[store(keeper = postgres)]
//   struct App;
//
//   #[kind(in = App, stored_as = "records", ids = natural)]
//   struct Record {{
//       #[key]
//       id: RecordId,
//       // ...
//   }}
//
{deed_decls}

use mithaq::Req;
use mithaq_pg::pg::{{execute, Conn, Cx, Strategy}};
use mithaq_pg::PostgresStore as _;

const KEY: i64 = 4_242_424_242; // any advisory key of the test's own

async fn forced_order(url: &str, strategy: Strategy) -> Result<(), Box<dyn std::error::Error>> {{
    let (test, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls).await?;
    tokio::spawn(driver);
    test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await?;

    // the two requests, each on its own connection
    // e.g. `let cx = std::sync::Arc::new(mithaq_pg::context(&App::catalog(), App::deployment()));`
    let (cx, mut paused, mut whole): (std::sync::Arc<Cx>, Conn, Conn) = todo!("the context (`App::catalog()`, `App::deployment()`) and two `Conn`s on `url`");
    let req_paused = todo!("the request of `{paused}`");
    let req_whole = todo!("the request of `{whole}`, on the same record");

    // T1: `{paused}` reads and decides; its commit waits on the key
    paused.pause = Some((0, KEY));
    let cx1 = cx.clone();
    let first = tokio::task::spawn_local(async move {{ execute::<{paused}>(&cx1, &mut paused, &Req::new(req_paused), strategy).await }});
    let waiting = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted";
    tokio::time::timeout(std::time::Duration::from_secs(10), async {{
        while test.query_one(waiting, &[]).await?.get::<_, i64>(0) == 0 {{
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }}
        Ok::<_, tokio_postgres::Error>(())
    }})
    .await
    .map_err(|_| "timed out waiting for `{paused}` to pause before commit")??;

    // T2: `{whole}` runs whole
    let second = execute::<{whole}>(&cx, &mut whole, &Req::new(req_whole), strategy).await;

    // T3: `{paused}` commits
    test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await?;
    let first = first.await?;

    // Under `Strategy::Unprotected`: assert the broken state here, to see that this order is the
    // dangerous one. Under `Strategy::Planned`: assert `first` is the answer of a run after
    // `second`, and that the invariant holds.
    todo!("assert on `first`, `second` and the stored records")
}}

#[tokio::test(flavor = "current_thread")]
async fn the_order_breaks_unprotected_and_holds_planned() {{
    let pg = mithaq_pg::pg::Pg::start_temp("repro", false);
    let schema: &str = todo!("your CREATE TABLE statements and initial seed rows");
    pg.fresh_db("unprotected", schema);
    let url_unprotected = pg.url("unprotected");
    pg.fresh_db("planned", schema);
    let url_planned = pg.url("planned");
    tokio::task::LocalSet::new()
        .run_until(async {{
            forced_order(&url_unprotected, Strategy::Unprotected).await.unwrap();
            forced_order(&url_planned, Strategy::Planned).await.unwrap();
        }})
        .await;
}}

// The recipe in full: docs/PORTING-AND-GAP-REPORT.md ("force its order"); as a test of this
// repository: `paused` in tests/races/tests/nullable_lock.rs.
"#
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `M0500` names the declaration it is about, from the refusal's item, not `--raw`.
    #[test]
    fn a_declaration_refusal_names_its_declaration() {
        let item = serde_json::json!({"tag": "other", "name": "reference", "detail": "9"});
        assert_eq!(declaration_words(&item), "declaration `reference 9` (a reference to another kind)");
        let item = serde_json::json!({"tag": "other", "name": "written", "detail": "3"});
        assert_eq!(declaration_words(&item), "declaration `written 3` (a field declared written)");
        assert_eq!(declaration_words(&serde_json::json!({"tag": "design"})), "a declaration of the design");
        let p = page_of("DeclarationConformance", "notGiven").expect("M0500's page");
        assert_eq!(p.code, "M0500");
        assert!(!p.fixes.iter().any(|f| f.contains("--raw")), "the page says the declaration itself");
        assert_eq!(fill(p.headline, "a", "b", "record"), "`a` does not keep a declaration of the design");
    }

    fn span(file: &str, line: u32, col: u32, text: &str) -> Option<Span> {
        Some(Span { file: file.into(), line, col, text: text.into() })
    }

    /// Two deeds of a whole design: `cancel_booking` writes a coupon `set_coupon_cap` locks.
    fn map() -> SourceMap {
        let cancel = DeedSpans {
            name: "cancel_booking".into(),
            at: span("src/lib.rs", 80, 1, "#[deed(name = cancel_booking)]"),
            reads: vec![Item { kind: "Booking".into(), what: "read by key".into(), fields: vec!["paid".into()], derived: false, idle: false, on: String::new(), span: span("src/lib.rs", 84, 9, "        let b = world.read(Booking::by_key(&self.booking)).ok_or(NoBooking)?;") }],
            preconditions: vec![Item { what: "Found".into(), span: span("src/lib.rs", 85, 9, "        world.ensure(P::Found, || b.paid() > 0, Unpaid)?;"), ..Default::default() }],
            writes: vec![Item { kind: "Coupon".into(), what: "set".into(), fields: vec!["used".into()], derived: false, idle: false, on: String::new(), span: span("src/lib.rs", 88, 13, "            world.write(Coupon::at(&id).set_with(Coupon::used, |u| u - 1));") }],
            ..Default::default()
        };
        let set_cap = DeedSpans {
            name: "set_coupon_cap".into(),
            locks: vec![Item { kind: "Coupon".into(), what: "lock".into(), fields: vec![], derived: true, idle: false, on: String::new(), span: span("src/coupon.rs", 14, 9, "        let c = world.read(Coupon::by_key(&self.coupon)).ok_or(NoCoupon)?;") }],
            ..Default::default()
        };
        let mut m = SourceMap::new();
        m.designs.insert("whole".into(), vec![cancel.clone(), set_cap]);
        m.deeds.insert("cancel_booking".into(), mithaq_planner::spans::DeedPaths { writes: cancel.writes.clone(), ..Default::default() });
        m.deeds.insert("add_coupon".into(), mithaq_planner::spans::DeedPaths { writes: vec![Item { kind: "Booking".into(), what: "delete".into(), fields: vec![], derived: false, idle: false, on: String::new(), span: span("src/coupon.rs", 40, 9, "        world.write(Booking::delete(&self.booking));") }], ..Default::default() });
        m
    }

    fn ctx<'a>(map: Option<&'a SourceMap>, id: &'a str, since: Option<&'a Since>) -> Ctx<'a> {
        Ctx { map, id, kind: &|k| (k == 4).then(|| "Coupon".to_string()), field: &|k, f| (k == "Booking" && f == 2).then(|| "coupon_id".to_string()), keeper: &|_| Some("Postgres".to_string()), since, raw: &|r| format!("{} / {}", r["rule"].as_str().unwrap_or("?"), lack_name(r)), compact: false }
    }

    #[test]
    fn every_code_is_one_page_and_every_family_has_its_own() {
        let codes: BTreeSet<&str> = PAGES.iter().map(|p| p.code).collect();
        assert_eq!(codes.len(), PAGES.len(), "a code is one page");
        assert!(PAGES.iter().all(|p| p.code.len() == 5 && p.code.starts_with("M0") && !p.fixes.is_empty()));
        // any lack of any rule the checker has resolves: to its page, or to its family's
        for (rule, family) in [("WellFormedness", "M0100"), ("InvariantPreservation", "M0200"), ("LockingDiscipline", "M0300"), ("Isolation", "M0400"), ("DeclarationConformance", "M0500"), ("Idempotence", "M0600"), ("Sagas", "M0700"), ("ConstraintEnforcement", "M0800")] {
            assert_eq!(page_of(rule, "aLackWithNoPage").map(|p| p.code), Some(family));
        }
        for (rule, lack, code) in [("LockingDiscipline", "writerNotLocked", "M0301"), ("LockingDiscipline", "dependentBeforeCallNamed", "M0306"), ("Isolation", "readNotLocked", "M0401"), ("Isolation", "readsFact", "M0402"), ("Isolation", "readNotKept", "M0408"), ("WellFormedness", "unguardedRead", "M0101"), ("export", "unreachedWrite", "M0007"), ("export", "noCommittingPath", "M0008")] {
            assert_eq!(page_of(rule, lack).map(|p| p.code), Some(code), "{rule} / {lack}");
        }
        assert!(page_of("NoSuchRule", "x").is_none());
    }

    /// Every pair the conformance suites expect a refusal with has a code.
    #[test]
    fn every_refusal_the_suites_expect_has_a_code() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut seen = 0;
        for suite in ["tests/bench", "bench/mithaq-app", "tests/features"] {
            let Ok(text) = std::fs::read_to_string(root.join(suite).join("expect.json")) else { continue };
            let v: Value = serde_json::from_str(&text).unwrap();
            for pair in v.as_object().unwrap().values().flat_map(|part| part.as_object().unwrap().values()).flat_map(|a| a["refusals"].as_array().cloned().unwrap_or_default()) {
                let (rule, lack) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
                assert!(page_of(rule, lack).is_some(), "{rule} / {lack} has no code");
                seen += 1;
            }
        }
        assert!(seen > 0 || !root.join("tests/bench").exists(), "the suites expect refusals");
    }

    #[test]
    fn a_write_that_copies_a_key_read_back_is_told_to_use_the_request_value() {
        let read = Item { kind: "Coupon".into(), what: "read by key".into(), fields: vec!["id".into()], span: span("src/lib.rs", 56, 5, "let coupon = world.require(Coupon::key(req.coupon), Refuse::NoCoupon)?;"), ..Item::default() };
        let (write, precondition) = (json!({"item": {"tag": "write", "writePath": [0]}}), json!({"item": {"tag": "precondition", "idx": 1}}));
        let tip = key_copy_tip(&read, &[&write]).expect("a tip");
        assert!(tip.starts_with("tip: the write uses only `id` of the `Coupon` it read.") && tip.contains("write `req.coupon` instead of the field read back"), "{tip}");
        // a precondition decides on the read, or the read is of more than one field: no tip
        assert_eq!(key_copy_tip(&read, &[&write, &precondition]), None);
        assert_eq!(key_copy_tip(&Item { fields: vec!["used".into(), "cap".into()], ..read.clone() }, &[&write]), None);
        // no source line to read the key from: said in words
        assert!(key_copy_tip(&Item { span: None, ..read }, &[&write]).unwrap().contains("write the value the read was keyed by instead"));
    }

    #[test]
    fn a_page_with_no_kind_known_says_records_once() {
        let (list, page) = (explain(None).unwrap(), explain(Some("M0406")).unwrap());
        assert!(!list.contains("record records") && !page.contains("record records"), "{list}{page}");
        assert!(list.contains("a deed selects records that no lock can name") && page.starts_with("M0406: records can appear in the set deed A decided on\n"), "{list}{page}");
    }

    #[test]
    fn explain_lists_the_codes_and_prints_a_page() {
        let list = explain(None).unwrap();
        assert!(PAGES.iter().all(|p| list.contains(p.code)), "{list}");
        let page = explain(Some("m0301")).unwrap();
        assert!(page.starts_with("M0301: deed A changes a record while deed B decides on it\nrule: LockingDiscipline / writerNotLocked\n"), "{page}");
        assert!(page.contains("Interleaving (schematic: built from the rule, not a recorded run):\n  T1  deed B  deed B locks the record, reads it and decides\n  T2  deed A  deed A writes that record and commits, without waiting for the lock\n  T3  deed B  "), "{page}");
        assert!(page.contains("What to try, in order of preference:\n  1. make deed A wait") && page.contains("`miq repro M0301`"), "{page}");
        assert!(explain(Some("M0101")).unwrap().contains("T1  deed A"));
        assert!(explain(Some("M0007")).unwrap().contains("No interleaving: one request alone shows it."));
        assert!(explain(Some("M9999")).unwrap_err().contains("no code `M9999`"));
    }

    #[test]
    fn a_writer_that_skips_a_lock_is_drawn_on_both_deeds() {
        let m = map();
        let r = json!({"rule": "LockingDiscipline", "closestStrategy": null, "place": {"tag": "deed", "idx": 0},
            "item": {"tag": "other", "name": "dependentLock", "detail": "1.0"}, "lack": {"tag": "other", "name": "writerNotLocked", "detail": "4"}});
        let got = render(&[r], &ctx(Some(&m), "whole", None), &mut Said::default());
        let (write, read) = ("world.write(Coupon::at(&id).set_with(Coupon::used, |u| u - 1));", "let c = world.read(Coupon::by_key(&self.coupon)).ok_or(NoCoupon)?;");
        let want = format!(
            "\
error[M0301]: `cancel_booking` changes a `Coupon` while `set_coupon_cap` decides on it
  --> src/lib.rs:88:13      deed cancel_booking
   |
88 | {write}
   | {} set of `Coupon` {{used}} without waiting for the lock on it
   |
  ::: src/coupon.rs:14:9      deed set_coupon_cap
   |
14 | {read}
   | {} lock 0 of set_coupon_cap: holds this `Coupon` (lock) from here to its commit (the lock is derived from this line)
   |
   = writer holds: no lock on `Coupon`
   = interleaving (schematic: built from the rule, not a recorded run)
       T1  set_coupon_cap  set_coupon_cap locks the Coupon, reads it and decides
       T2  cancel_booking  cancel_booking writes that Coupon and commits, without waiting for the lock
       T3  set_coupon_cap  set_coupon_cap commits a decision made on the value it read at T1
   = consequence: set_coupon_cap decided on a value that changed before it committed. Whether that is harmful depends on the decision.
   = help, in order of preference:
       1. make cancel_booking wait: read the record it writes (`world.get(Coupon::key(..))`) or lock it (`world.lock(Coupon::key(..))` / `world.hold(Coupon::key(..))`) before the write; a keyed `world.update(Coupon::key(..), ..)` alone holds no lock
",
            "^".repeat(write.len()),
            "-".repeat(read.len())
        );
        assert!(got.starts_with(&want), "{got}");
        assert!(got.ends_with("   = rule: LockingDiscipline / writerNotLocked (kind Coupon)   `miq explain M0301`\n   = at:   lock 0 of set_coupon_cap\n"), "{got}");
        assert!(!got.contains("--raw"), "the footer carries the coordinates: {got}");
    }

    /// `= writer holds:` answers "I locked it: why is it refused?": what the writer holds on the
    /// kind, beside what the lock it skips is on.
    #[test]
    fn a_skipped_lock_says_what_the_writer_holds() {
        let mut m = map();
        let r = json!({"rule": "LockingDiscipline", "closestStrategy": null, "place": {"tag": "deed", "idx": 0},
            "item": {"tag": "other", "name": "dependentLock", "detail": "1.0"}, "lack": {"tag": "other", "name": "writerNotLocked", "detail": "4"}});
        let design = m.designs.get_mut("whole").unwrap();
        design[1].locks[0].on = "group (owner_id)".into();
        // no lock of the writer's on the kind
        let got = render(&[r.clone()], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("   = writer holds: no lock on `Coupon`; the lock it skips is on group (owner_id)\n"), "{got}");
        // a lock on another granule, then one on the same: said, since the write is not under it
        let design = m.designs.get_mut("whole").unwrap();
        design[0].locks = vec![Item { kind: "Booking".into(), what: "lock".into(), on: "key".into(), ..Default::default() }, Item { kind: "Coupon".into(), what: "lock".into(), on: "key".into(), span: span("src/lib.rs", 86, 9, "world.lock(Coupon::key(id));"), ..Default::default() }];
        let got = render(&[r.clone()], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("   = writer holds: on `Coupon`: lock 1 (lock on key, src/lib.rs:86); the lock it skips is on group (owner_id)\n"), "{got}");
        m.designs.get_mut("whole").unwrap()[0].locks[1].on = "group (owner_id)".into();
        m.designs.get_mut("whole").unwrap()[0].unnamed_locks = vec![mithaq_planner::spans::UnnamedLock { kind: "Coupon".into(), what: "shared intent (owner_id) group lock".into(), why: "the records a loop writes: no scan to name".into() }];
        let got = render(&[r.clone()], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("lock 1 (lock on group (owner_id), src/lib.rs:86); the lock it skips is on group (owner_id) (it holds a lock on the same, and the checker does not count it for this write)\n   = note: Postgres takes a lock on `Coupon` here that the IR omits (shared intent (owner_id) group lock): the records a loop writes: no scan to name\n"), "{got}");
        // --compact: the same on one line, with the code, the line, the deed and the coordinates
        let compact = Ctx { compact: true, ..ctx(Some(&m), "whole", None) };
        let got = render(&[r.clone(), r.clone()], &compact, &mut Said::default());
        assert_eq!(got, "M0301  src/lib.rs:88  cancel_booking  `cancel_booking` changes a `Coupon` while `set_coupon_cap` decides on it [lock 0 of set_coupon_cap (2 refusals)]; writer holds: on `Coupon`: lock 1 (lock on group (owner_id), src/lib.rs:86); the lock it skips is on group (owner_id) (it holds a lock on the same, and the checker does not count it for this write); note: Postgres takes a lock on `Coupon` here that the IR omits (shared intent (owner_id) group lock): the records a loop writes: no scan to name\n");
        // the write a loop over the group's records: the one-call write is named
        m.designs.get_mut("whole").unwrap()[0].writes = vec![Item { kind: "Coupon".into(), what: "each".into(), ..Default::default() }];
        let got = render(&[r], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("(it holds a lock on the same, and the checker does not count it for this write)\n   = tip: the write is a loop over `Coupon` records (`sel.for_each(|r| world.delete(r))`), and the group's lock is not counted for a write per record: write the selection in one call, `world.delete(sel)`"), "{got}");
    }

    /// `M0404`: what the nested read is inside of, and the fix that goes with it.
    #[test]
    fn a_nested_read_says_what_it_is_inside_of() {
        let m = map();
        let inline = |item: Value| json!({"rule": "Isolation", "closestStrategy": "locked", "place": {"tag": "deed", "idx": 0}, "item": item, "lack": {"tag": "other", "name": "inlineKind", "detail": "kind 4"}});
        let got = render(&[inline(json!({"tag": "write", "writePath": [0]}))], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("   = nested read: `Coupon` is read inside write 0 (set of `Coupon`), once per record it writes: name `Coupon` per item by its key (fix 2), or lock its group and read through it (fix 3)\n"), "{got}");
        assert!(got.contains("       2. per item of a list or of a selection: check the record by the item's key before the write, `for item in req.items { let k = world.require(Coupon::key(item.id), Refuse::..)?; .. }`"), "{got}");
        let got = render(&[inline(json!({"tag": "precondition", "idx": 0}))], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("   = nested read: `Coupon` is read inside precondition 0 `Found`: hoist it (fix 1), or check it per item by its key (fix 2)\n"), "{got}");
    }

    /// A refusal placed at another actor (a body, which has no name): the refusal's own line, the
    /// lock it names, and each other deed that writes the kind.
    #[test]
    fn a_refusal_placed_at_another_actor_names_the_writers_of_the_kind() {
        let m = map();
        let r = json!({"rule": "LockingDiscipline", "place": {"tag": "body", "idx": 0},
            "item": {"tag": "other", "name": "dependentLock", "detail": "1.0"}, "lack": {"tag": "other", "name": "writerNotLocked", "detail": "4"}});
        let got = render(&[r], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.starts_with("error[M0301]: LockingDiscipline / writerNotLocked\n  --> src/lib.rs:88:13      deed cancel_booking\n"), "{got}");
        assert!(got.contains("^ set of `Coupon` {used}: a write that may owe the lock on it\n") && got.contains("  ::: src/coupon.rs:14:9      deed set_coupon_cap\n"), "{got}");
    }

    #[test]
    fn refusals_of_one_read_are_one_message_with_each_item() {
        let m = map();
        let lack = json!({"tag": "readNotLocked", "read": 0});
        let place = json!({"tag": "deed", "idx": 0});
        let rs = [
            json!({"rule": "Isolation", "place": place, "lack": lack, "item": {"tag": "precondition", "idx": 0}}),
            json!({"rule": "Isolation", "place": place, "lack": lack, "item": {"tag": "write", "case": null, "writePath": [0]}}),
            json!({"rule": "Isolation", "place": place, "lack": lack, "item": {"tag": "payload", "idx": 0}}),
            json!({"rule": "Isolation", "place": place, "lack": {"tag": "other", "name": "readsFact", "detail": "read 0"}, "item": {"tag": "case", "idx": 0}}),
        ];
        // a control reads its deed's spans
        let got = render(&rs, &ctx(Some(&m), "cancel_booking: without its locks", None), &mut Said::default());
        assert_eq!(got.matches("error[").count(), 2, "{got}");
        assert!(got.starts_with("error[M0401]: `cancel_booking` decides on a `Booking` it does not hold until it commits\n  --> src/lib.rs:84:9      deed cancel_booking\n"), "{got}");
        assert!(got.contains("^ read 0: read by key of `Booking` {paid}, not held until the commit\n"), "{got}");
        assert!(got.contains("  ::: src/lib.rs:85:9      precondition Found\n") && got.contains("- precondition 0 `Found` decides on it\n"), "{got}");
        assert!(got.contains("- this set of `Coupon` {used} uses it\n"), "{got}");
        assert!(got.contains("   = rule: Isolation / readNotLocked (read 0)   `miq explain M0401`\n   = at:   precondition 0; write 0; payload 0   (3 refusals)\n"), "{got}");
        assert!(got.contains("T2  another request  another request changes that Booking and commits\n"), "{got}");
        assert!(got.contains("error[M0402]: `cancel_booking` decides on a `Booking` and holds nothing\n"), "{got}");
    }

    /// `lockPair (x, y)`: both locks drawn, each at its line, with its kind.
    #[test]
    fn a_dependent_lock_before_a_call_named_one_draws_both_locks() {
        let mut m = map();
        let deed = DeedSpans {
            name: "move_item".into(),
            locks: vec![
                Item { kind: "Section".into(), what: "lock".into(), span: span("src/lib.rs", 20, 9, "        let held = world.lock(Section::key(req.section));"), ..Default::default() },
                Item { kind: "SectionItem".into(), what: "lock".into(), derived: true, span: span("src/lib.rs", 22, 9, "        let item = world.lock(SectionItem::key(found.item));"), ..Default::default() },
                Item { kind: "Shelf".into(), what: "shared lock".into(), fields: vec!["open".into()], span: span("src/lib.rs", 25, 9, "        let shelf = world.lock_shared(Shelf::key(req.shelf));"), ..Default::default() },
            ],
            ..Default::default()
        };
        m.designs.insert("move_item".into(), vec![deed]);
        let r = json!({"rule": "LockingDiscipline", "place": {"tag": "deed", "idx": 0}, "item": {"tag": "other", "name": "lockPair", "detail": "1,2"}, "lack": {"tag": "other", "name": "dependentBeforeCallNamed", "detail": ""}});
        let got = render(&[r], &ctx(Some(&m), "move_item", None), &mut Said::default());
        assert!(got.starts_with("error[M0306]: `move_item` lists a lock keyed by a read before a lock keyed by the call\n  --> src/lib.rs:22:9      deed move_item, lock 1\n"), "{got}");
        assert!(got.contains("^ lock 1: the lock on `SectionItem`, keyed by a read (dependent), listed first\n"), "{got}");
        assert!(got.contains("  ::: src/lib.rs:25:9      deed move_item, lock 2\n") && got.contains("- lock 2: the shared lock on `Shelf` {open}, keyed by the call, listed after it\n"), "{got}");
        assert!(got.contains("T1  move_item") && got.ends_with("= rule: LockingDiscipline / dependentBeforeCallNamed   `miq explain M0306`\n   = at:   lockPair 1,2\n"), "{got}");
        assert!(explain(Some("M0306")).unwrap().contains("What to try, in order of preference:\n  1. lock what the call names first"));
    }

    #[test]
    fn a_refusal_with_no_source_map_is_its_line_and_its_code() {
        let r = json!({"rule": "Isolation", "place": {"tag": "deed", "idx": 0}, "lack": {"tag": "readNotLocked", "read": 3}, "item": {"tag": "precondition", "idx": 6}});
        let got = render(&[r.clone()], &ctx(None, "book_room", None), &mut Said::default());
        assert!(got.starts_with("error[M0401]: Isolation / readNotLocked\n   = interleaving"), "{got}");
        assert!(got.contains("T1  this deed") && got.ends_with("   = rule: Isolation / readNotLocked (read 3)   `miq explain M0401`\n   = at:   precondition 6\n"), "{got}");
        // a lack with no page of its own: its family's code; a rule nobody knows: no code, its line
        let other = json!({"rule": "Isolation", "place": {"tag": "deed", "idx": 0}, "lack": {"tag": "other", "name": "disjunctNotKept", "detail": "disjunct 0"}, "item": {"tag": "precondition", "idx": 4}});
        assert!(render(&[other], &ctx(None, "book_room", None), &mut Said::default()).starts_with("error[M0400]: Isolation / disjunctNotKept\n"));
        let unknown = json!({"rule": "NewRule", "place": {"tag": "design"}, "lack": {"tag": "other", "name": "x", "detail": ""}, "item": {"tag": "other", "name": "y", "detail": ""}});
        assert_eq!(render(&[unknown], &ctx(None, "whole", None), &mut Said::default()), "error: NewRule / x\n   = rule: NewRule / x    raw: `miq check --raw`\n   = at:   y\n");
    }

    #[test]
    fn a_newly_refused_design_points_at_the_writes_new_since_the_last_run() {
        let m = map();
        let mut before = Verdicts::default();
        before.note("cancel_booking", true);
        before.writes.insert("cancel_booking".into(), BTreeSet::from(["set Coupon.{used}".to_string()]));
        let file = std::env::temp_dir().join(format!("miq-verdicts-{}", std::process::id()));
        std::fs::write(&file, before.to_json()).unwrap();
        let since = Since::read(file.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&file);
        assert_eq!((since.passed("cancel_booking"), since.passed("whole")), (Some(true), None));
        let r = json!({"rule": "Isolation", "place": {"tag": "deed", "idx": 0}, "lack": {"tag": "readNotLocked", "read": 0}, "item": {"tag": "precondition", "idx": 0}});
        // a deed of the whole design: its own verdict of the last run, not the design's
        let got = render(&[r], &ctx(Some(&m), "whole", Some(&since)), &mut Said::default());
        assert!(got.starts_with(&format!("error[M0401]: `cancel_booking` is newly refused (it passed in {}): `cancel_booking` decides on a `Booking`", since.file)), "{got}");
        assert!(got.contains(&format!("  ::: src/coupon.rs:40:9      deed add_coupon (new since {})\n", since.file)), "{got}");
        assert!(got.contains("- now: delete of `Booking`\n"), "{got}");
        // a verdicts file is read back as written, and anything else is said not to be one
        let mut now = Verdicts::default();
        now.note("whole", false);
        now.note_writes(&m);
        assert!(now.to_json().contains("\"add_coupon\": [\n      \"delete Booking\"\n    ]"), "{}", now.to_json());
        assert!(Since::read("/no/such/file").is_err());
    }

    #[test]
    fn a_deed_left_out_of_the_export_is_drawn_at_its_write() {
        let e = ExportError { code: "M0007".into(), deed: "archive_item".into(), message: "this insert of `Change` is never reached".into(), span: span("src/item.rs", 63, 9, "        world.write(Change::insert(rec!(Change { id: &self.change })));"), label: "no explored path reaches this write".into() };
        let got = render_export_error(&e);
        assert!(got.starts_with("error[M0007]: this insert of `Change` is never reached\n  --> src/item.rs:63:9      deed archive_item\n   |\n63 | world.write(Change::insert(rec!(Change { id: &self.change })));\n   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ no explored path reaches this write\n"), "{got}");
        assert!(got.contains("= note: `archive_item` is left out of the export; the rest of the catalog is checked without it\n") && got.ends_with("   = rule: export    `miq explain M0007`\n"), "{got}");
    }

    #[test]
    fn m0008_surfaces_distinct_breaking_panic_messages() {
        let mut m = SourceMap::new();
        m.deeds.insert(
            "advance_item".into(),
            mithaq_planner::spans::DeedPaths {
                paths: vec![
                    mithaq_planner::spans::PathSpans { outcome: "refuses BadInput".into(), steps: vec![] },
                    mithaq_planner::spans::PathSpans { outcome: "broken: rank missing for state (at item.rs:42)".into(), steps: vec![] },
                    mithaq_planner::spans::PathSpans { outcome: "broken: rank missing for state (at item.rs:42)".into(), steps: vec![] },
                    mithaq_planner::spans::PathSpans { outcome: "broken: assertion failed\n  left: 1\n right: 2".into(), steps: vec![] },
                ],
                ..Default::default()
            },
        );
        let e = ExportError {
            code: "M0008".into(),
            deed: "advance_item".into(),
            message: "`advance_item` has no path that commits".into(),
            span: span("src/item.rs", 20, 1, "pub fn advance_item(world: &World<App>, req: Advance) -> Result<(), Refuse> {"),
            label: "4 path(s) traced: 1 refuse, 3 break".into(),
        };
        let got = render_export_error_with_map(&e, Some(&m));
        assert!(got.contains("= note: breaking path panicked with: rank missing for state (at item.rs:42)\n"), "{got}");
        assert_eq!(got.matches("rank missing for state").count(), 1, "duplicate panic messages should be deduplicated:\n{got}");
        assert!(got.contains("= note: breaking path panicked with: assertion failed\n"), "{got}");
        assert!(got.contains("           left: 1\n"), "{got}");
        assert!(!got.contains("__"), "no generated `__` leakage:\n{got}");
    }

    #[test]
    fn show_and_repro_are_in_rust_names() {
        let mut m = map();
        m.deeds.get_mut("cancel_booking").unwrap().paths = vec![mithaq_planner::spans::PathSpans { outcome: "commits".into(), steps: vec![mithaq_planner::spans::Step { op: "write".into(), text: "set Coupon {used}".into(), span: span("src/lib.rs", 88, 13, "    world.write(x);") }] }];
        let got = show(&m, "cancel_booking").unwrap();
        assert!(got.starts_with("deed cancel_booking    \n\nlocks its commit takes") && got.contains("\npath 1 of 1: commits\n  write  set Coupon {used}\n         src/lib.rs:88 | world.write(x);\n"), "{got}");
        assert!(show(&m, "nope").unwrap_err().contains("its deeds: add_coupon, cancel_booking"));
        let test = repro("M0301", Some("cancel_booking"), Some("set_coupon_cap")).unwrap();
        assert!(test.contains("//   T1  set_coupon_cap  set_coupon_cap locks the record") && test.contains("paused.pause = Some((0, KEY));") && test.contains("todo!(\"the request of `set_coupon_cap`\")") && test.contains("Strategy::Unprotected"), "{test}");
        // Mithaq 0.2 DSL (not 0.1 struct-deed syntax)
        assert!(test.contains("#[store(keeper = postgres)]"), "{test}");
        assert!(test.contains("#[kind(in = App,"), "{test}");
        assert!(test.contains("#[deed]"), "{test}");
        assert!(test.contains("app! {"), "{test}");
        assert!(test.contains("execute::<set_coupon_cap>(&cx1, &mut paused, &Req::new(req_paused), strategy)"), "{test}");
        assert!(test.contains("execute::<cancel_booking>(&cx, &mut whole, &Req::new(req_whole), strategy)"), "{test}");
        assert!(!test.contains("#[deed(name =") && !test.contains("PausedDeed") && !test.contains("WholeDeed"), "must not emit 0.1 struct-deed syntax:\n{test}");
        assert!(test.contains("pg.fresh_db(\"unprotected\", schema)") && test.contains("pg.fresh_db(\"planned\", schema)"), "must isolate unprotected vs planned DBs:\n{test}");
        assert!(test.contains("tokio::time::timeout(std::time::Duration::from_secs(10)"), "must bound pg_locks wait loop with timeout:\n{test}");
        assert!(repro("M0007", None, None).unwrap_err().contains("needs no second request"));
    }

    #[test]
    fn repro_handles_self_race_without_duplicate_deed_decl() {
        let test = repro("M0401", Some("book_room"), Some("book_room")).unwrap();
        assert_eq!(test.matches("fn book_room(").count(), 1, "self-race must emit fn book_room once:\n{test}");
        assert!(test.contains("deeds: [book_room],"), "self-race must list book_room once in app!:\n{test}");
        assert!(!test.contains("deeds: [book_room, book_room]"), "self-race must not duplicate deed in app!:\n{test}");
        assert!(test.contains("pg.fresh_db(\"unprotected\", schema)"));
        assert!(test.contains("pg.fresh_db(\"planned\", schema)"));
        assert!(test.contains("tokio::time::timeout(std::time::Duration::from_secs(10)"));
    }

    #[test]
    fn unnamed_lock_note_uses_keeper_name_or_falls_back_to_the_store() {
        let mut m = map();
        let r = json!({"rule": "LockingDiscipline", "closestStrategy": null, "place": {"tag": "deed", "idx": 0},
            "item": {"tag": "other", "name": "dependentLock", "detail": "1.0"}, "lack": {"tag": "other", "name": "writerNotLocked", "detail": "4"}});
        m.designs.get_mut("whole").unwrap()[0].unnamed_locks = vec![mithaq_planner::spans::UnnamedLock { kind: "Coupon".into(), what: "shared intent group lock".into(), why: "no scan to name".into() }];
        let sqlite_ctx = Ctx { keeper: &|_| Some("SQLite".to_string()), ..ctx(Some(&m), "whole", None) };
        let got_sqlite = render(&[r.clone()], &sqlite_ctx, &mut Said::default());
        assert!(got_sqlite.contains("note: SQLite takes a lock on `Coupon` here that the IR omits"), "{got_sqlite}");
        let unknown_ctx = Ctx { keeper: &|_| None, ..ctx(Some(&m), "whole", None) };
        let got_unknown = render(&[r], &unknown_ctx, &mut Said::default());
        assert!(got_unknown.contains("note: the store takes a lock on `Coupon` here that the IR omits"), "{got_unknown}");
        assert!(!got_unknown.contains("Postgres"), "{got_unknown}");
    }

    /// A code's timeline and fixes are printed once; a second deed refused at a line already drawn
    /// for the same code is a pointer; the holder label names the lock's fields and numbers.
    #[test]
    fn a_code_is_explained_once_and_a_shared_line_is_drawn_once() {
        let mut m = map();
        let design = m.designs.get_mut("whole").unwrap();
        design[1].locks[0].fields = vec!["used".into(), "cap".into()];
        let held = design[1].locks[0].clone();
        design[1].locks.push(held);
        let mut twin = design[0].clone();
        twin.name = "cancel_twin".into();
        design.push(twin);
        let writer = |at: u64, lock: &str| json!({"rule": "LockingDiscipline", "closestStrategy": null, "place": {"tag": "deed", "idx": at},
            "item": {"tag": "other", "name": "dependentLock", "detail": lock}, "lack": {"tag": "other", "name": "writerNotLocked", "detail": "4"}});
        let mut said = Said::default();
        let first = render(&[writer(0, "1.0"), writer(0, "1.1")], &ctx(Some(&m), "whole", None), &mut said);
        assert!(first.contains("- lock 0, 1 of set_coupon_cap: holds this `Coupon` {used, cap} (lock) from here to its commit"), "{first}");
        assert!(first.contains("= interleaving") && first.contains("= help, in order of preference:"), "{first}");
        assert!(first.ends_with("   = at:   lock 0, 1 of set_coupon_cap   (2 refusals)\n"), "{first}");
        // the same helper line, another deed: one pointer, its own footer
        let twin = render(&[writer(2, "1.0")], &ctx(Some(&m), "whole", None), &mut said);
        assert_eq!(twin, "error[M0301]: `cancel_twin` changes a `Coupon` while `set_coupon_cap` decides on it\n  --> src/lib.rs:88:13      deed cancel_twin\n   = note: same line as `cancel_booking` (drawn in full above)\n   = writer holds: no lock on `Coupon`\n   = rule: LockingDiscipline / writerNotLocked (kind Coupon)   `miq explain M0301`\n   = at:   lock 0 of set_coupon_cap\n");
        // the same code at another line: drawn, and the timeline and fixes pointed at
        m.designs.get_mut("whole").unwrap()[2].writes[0].span = span("src/lib.rs", 99, 13, "world.write(other);");
        let again = render(&[writer(2, "1.0")], &ctx(Some(&m), "whole", None), &mut said);
        assert!(again.contains("99 | world.write(other);") && !again.contains("= interleaving") && !again.contains("= consequence"), "{again}");
        assert!(again.contains("   = (timeline & fixes: see the first M0301 above, or `miq explain M0301`)\n"), "{again}");
        assert_eq!((said.at.get("cancel_booking").map(String::as_str), said.at.get("cancel_twin").map(String::as_str)), (Some("src/lib.rs:88"), Some("src/lib.rs:88")));
    }

    /// `unguardedRead` names the field by its name; `disjunctNotKept` its disjunct; a refusal on an
    /// arena tells no deed's timeline; the closest strategy is in the footer.
    #[test]
    fn a_lack_names_its_missing_piece() {
        let m = map();
        let unguarded = json!({"rule": "WellFormedness", "closestStrategy": null, "place": {"tag": "deed", "idx": 0}, "item": {"tag": "write", "case": null, "writePath": [0]}, "lack": {"tag": "other", "name": "unguardedRead", "detail": "read 0 field 2"}});
        let got = render(&[unguarded], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("^ read 0: read by key of `Booking` {paid}: `Booking.coupon_id` may be absent, and is used unguarded\n"), "{got}");
        assert!(!got.contains("the deeds of this catalog that write"), "no race, no writers: {got}");
        let disjunct = json!({"rule": "Isolation", "closestStrategy": "or", "place": {"tag": "deed", "idx": 0}, "item": {"tag": "precondition", "idx": 0}, "lack": {"tag": "other", "name": "disjunctNotKept", "detail": "disjunct 1"}});
        let got = render(&[disjunct], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("^ precondition 0 `Found` decides on it (its disjunct 1 is not kept)\n") && got.contains("= rule: Isolation / disjunctNotKept (disjunct 1)   closest strategy: or   `miq explain M0400`\n"), "{got}");
        let arena = |i: u64| json!({"rule": "WellFormedness", "place": {"tag": "arena", "idx": 0}, "item": {"tag": "constraint", "idx": i}, "lack": {"tag": "other", "name": "unguardedRead", "detail": "read 0 field 2"}});
        let rs: Vec<Value> = (54..60).chain([70, 72]).map(arena).collect();
        let got = render(&rs, &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(!got.contains("T1") && got.contains("= note: refused on the design itself (an arena's constraint), not at a deed\n"), "{got}");
        assert!(got.ends_with("= at:   constraint 54..59, 70, 72   (8 refusals)\n"), "{got}");
    }

    #[test]
    fn long_lists_are_capped() {
        let fields: Vec<String> = ["a", "b", "c", "d", "e", "f"].map(String::from).to_vec();
        assert_eq!(field_list(&fields), "{a, b, c, d, +2 more}");
        assert_eq!(runs(&mut (0..30).filter(|n| n % 2 == 0).collect()), "0, 2, 4, 6, 8, 10, 12, 14, +7 more");
        assert_eq!(runs(&mut vec![7, 3, 4, 5, 9, 10]), "3..5, 7, 9, 10");
        assert_eq!(lock_owners(&[("a", 5), ("a", 10), ("b", 5), ("b", 10), ("c", 3)]), "lock 5, 10 of a, b; lock 3 of c");
        // a value as the planner holds it is said by its kind and site, on one line
        let why = r#"a value the deed read (Field { src: Aggregate { sel: SelRef { kind: "Item", depth: 1, site: "items.rs:321", pred: [[Lit { atom: Cmp { l: Field { src: Elem { kind: "Item", depth: 1 }, field: "owner_id", val: None }, op: Eq, r: Input("owner") }, answer: 0 }]] } }, field: "rank", val: None }): no read of the deed's carries it"#;
        assert_eq!(tidy_why(why), "a value the deed read (from `Item` at items.rs:321): no read of the deed's carries it");
        let call = r#"a value the deed read (Call { name: "next_version", args: [Field { src: Rec { kind: "Item", key: [("id", Input("item"))] }, field: "version", val: None }], val: None, f: Some(fn) }): no read of the deed's carries it"#;
        assert_eq!(tidy_why(call), "a value the deed read (`next_version(..)` from `Item`): no read of the deed's carries it");
        assert_eq!(tidy_why("the records a loop writes: no scan to name (`selectedMisplaced`)"), "the records a loop writes: no scan to name (`selectedMisplaced`)");
        // the writers of a kind: five, then how many more
        let mut m = map();
        for i in 0..7 {
            m.deeds.insert(format!("w{i}"), mithaq_planner::spans::DeedPaths { writes: vec![Item { kind: "Booking".into(), what: "set".into(), span: span("src/w.rs", i, 1, "x"), ..Default::default() }], ..Default::default() });
        }
        let r = json!({"rule": "Isolation", "place": {"tag": "deed", "idx": 0}, "lack": {"tag": "readNotLocked", "read": 0}, "item": {"tag": "precondition", "idx": 0}});
        let got = render(&[r], &ctx(Some(&m), "whole", None), &mut Said::default());
        assert!(got.contains("= note: the deeds of this catalog that write `Booking`: add_coupon (src/coupon.rs:40), w0 (src/w.rs:0), w1 (src/w.rs:1), w2 (src/w.rs:2), w3 (src/w.rs:3), +3 more\n"), "{got}");
    }
}
