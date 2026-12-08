# The Mithaq IR

`mithaq-ir 1.0` is the text format in which a design travels from the Rust kit to the Lean checker.

A *design* is everything the checker needs to judge an application:

- its record kinds;
- its arenas (consistency boundaries);
- every deed (command) as the reads, preconditions, locks and writes that were traced from its
  Rust body;
- what the stores offer.

The format is line-oriented text, written to be read in a diff. A file has the extension `.miq`.

```text
mithaq-ir 1.0
item "deposit_checking" design {
 time: 999999
 clock: 999999
 kinds: %d6e96c1748
 arenas: %16eb700442
 deeds: [
  deed {
   permission: 2
   locked: false
   decidesIn: 0
   protections: deedProtections()
   reads: [
    read k0 key in0
   ]
   cases: [
    deedCase {
     when: found r0
     writes: [
      set k1[r0.1].1 += in1
     ]
    }
   ]
  }
 ]
 ...
}
```

Reading the sample (SmallBank's deposit, from `tests/bench`):

- **The read:** read 0 (`r0`) fetches the record of kind 0 (`k0`, an account) whose key is the
  request's input 0 (`in0`).
- **The write:** where it is found, the deed adds input 1 to field 1 of the kind-1 record (the
  checking balance) keyed by the account's field 1.
- **The protection:** the deed declares no protection (`deedProtections()`), and the checker
  accepts it as it stands.
- **A definition:** `%d6e96c1748` is a *definition*: a value that appears at least twice is
  written once and referred to by name.

## One normative source

[`spec/mithaq-ir-1.0.ebnf`](../spec/mithaq-ir-1.0.ebnf) is the only definition of the format. Its
header (sections 1 to 5) explains the notation; each record and union carries both the abstract
syntax (fields and types) and the concrete syntax (a template).

Everything else is generated from it by a generator that is part of the checker's source (private
during the alpha):

| Generated file | What it is |
|---|---|
| the checker's Lean reader and printer | in the checker's source |
| `spec/generated/text_ir_gen.rs` | the Rust printer |
| `crates/mithaq-ir/src/text_ir/` | the same Rust printer, vendored for the crate |
| `crates/mithaq-ir/schema/mithaq-ir-1.0.ebnf` | the grammar, vendored for the crate |

Two gates keep the copies honest: the checker's gate fails if
a generated file differs from what the grammar generates, and a test of `mithaq-ir` fails if a
vendored copy differs from `spec/`.

The generator also proves two properties of the grammar before it writes anything: every template
names each field of its construct exactly once, and a reader can always choose by the next token
alone (the grammar is LL(1)). A grammar edit that breaks either is refused.

## What a file holds

A file is the header line, then definitions and items in any order. An item is one of three roots:

| Root | Written as | Used for |
|---|---|---|
| a design | `design { ... }` | `mithaq-check check` |
| a batch item | `item "id" design { ... } offers ...` | `mithaq-check batch`: many designs in one file |
| an envelope | `envelope design { ... } offers ... debugNames ...` | a design with what its stores offer and, optionally, the names behind its numbers |

The kit writes two batch files per application (see [TESTING.md](TESTING.md)):

- `whole.miq`: one item per catalog, every deed of it in one design: the one check. `miq check`
  prints a verdict per deed from it, by the deed each refusal is placed at;
- `controls.miq`: deliberately broken variants of the whole design (one deed's lock or validation
  removed, the other deeds as they are), which the checker must refuse. A control that passes
  means the check is vacuous for that deed.

## The checker's commands

```text
mithaq-check check [--all] [--json] [--no-locks] < design.miq
mithaq-check batch [--all] [--no-locks] < batch.miq
mithaq-check advisory < batch.miq
mithaq-check eval < input.json
mithaq-check incremental --cache <path> [--all] [--json] [--no-locks] < design.miq
mithaq-check text-ir [--flat] [--deed <N>] < input.miq
```

`miq` (`crates/mithaq-cli`) is the command line over these for daily use: `miq check` takes a
file, an exported directory or a Cargo package, and `miq inspect` prints a deed by name. `miq --help`
lists its commands.

- `check` judges one design. It exits 0 on a pass. Without `--all` it stops at the first refusal;
  with `--all` it lists every one.
- `batch` judges every item and prints one JSON line per item.
- `advisory` lists, per item, every lock that other writers owe, and whether a store may bind it
  as an advisory lock (a lock that stops only the requests that ask for it).
- `incremental` is `check` with a cache file holding the last design that passed.
  - Where the new design is the cached one with exactly one deed replaced, only that edit is
    checked (a proved shortcut: the theorem `incrementalPass_sound`).
  - Otherwise it runs the full check. A refusal always comes from the full check.
- `text-ir` reads a file and prints it again in canonical form; `--flat` expands every definition,
  `--deed N` keeps one deed. Printing what it read byte for byte is the round-trip test.
- `eval` runs a body on given records; it is a test oracle, not part of a service.

A batch answer for a passing item names the assumptions the proof rests on, which locks each
conclusion relied on (and `bodyLocks` for declared `others` actors, omitted under `--no-locks`),
and `selectedIdSources` (naming the declared `ids` source per kind when `SelectedIdsFresh` is used):

```json
{"id":"enroll","ok":true,"refusals":[],
 "assumptions":["valid","runsTheData","ReadsAfterLocks", "..."],
 "locks":[{"deed":0,"lock":0,"reliedOnBy":["readLockedBy read 2 (case 0.when)"]}],
 "bodyLocks":[{"body":0,"lock":0,"reliedOnBy":["keyLocked (vs 0.0)"]}],
 "selectedIdSources":[{"kind":2,"source":"callerSupplied"}]}
```

and for a refused item says where, under which rule family, and what is lacking:

```json
{"id":"enroll: without its locks","ok":false,
 "refusal":{"rule":"Isolation","place":{"tag":"deed","idx":0},
            "item":{"tag":"case","idx":0},
            "lack":{"name":"notByKey","detail":"read 2"},
            "closestStrategy":"validated"}}
```

Read it as:

- in deed 0, case 0 depends on read 2;
- that read selects records by something other than their key;
- nothing protects it;
- the nearest strategy that would have covered it is a validation at commit.

[PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md) maps each `lack` to the Rust idiom that
clears it.

Where a deed's step is kept where it lands (below), the answer lists it, refused or not:
`"keptAtLanding":[{"deed":1,"outbox":0,"read":0}]`, and a passing answer names the assumption
`stepLandsOnlyAtItsVersion`.

## Shipped IR extensions, DAG hash-consing, and `@rust(...)` renames

### Shipped `mithaq-ir 1.0` forms

Beyond the core `kinds` / `arenas` / `deeds` / `others` fields, [`spec/mithaq-ir-1.0.ebnf`](../spec/mithaq-ir-1.0.ebnf) includes these additive constructs (defaulting to empty/`false`/`none` when unused):

| Construct | Field / Form | Purpose |
|---|---|---|
| `Design` | `recordBounds: [RecordBound]` | Difference-fragment per-record bounds (`DiffTerm`, `DiffRel`) verified by the pure-Lean solver |
| `Design` | `groupFolds: [GroupFold]` | Group-level aggregate bounds (`AggregateOp`, `CmpOp`, `FoldOther`) |
| `Design` | `tombs: [TombDecl]` | Tombed kinds (`tomb` field + `exempt` actor indices for `ExemptDeletesOnlyRefused`) |
| `Design` | `arenaPredicates: [ArenaPredicate]` | Arena-level predicates backed by `smtChecked(solver, digest)` or `storeAssumed(mechanism)` |
| `PessimisticPolicy` | `regions: [RegionDecl]` | Parent-owner region declarations (`lockKind`, `lockGranularity`, `targetKind`, `targetKeyField`, `fields`) |
| `Read` | `proposal: bool = false` | Decision-time candidate read (`"read k" ... " proposal"`) validated at commit (`ProposalCarriedToCommit`) |
| `GranularitySpec` | `byJoin(field, target, targetField)` | Child grouping pinned through an immutable foreign key to a parent record's immutable target field |
| `ScanEntry` | `as: "set" \| "value" \| "found"`, `when: Pred?` | Distinguishes set/value/found scan re-checks and attaches branch/decision predicates (`ScanEntry.when`) |
| `Kind` | `uniques: [[int]]` | Declared composite unique field lists carried on each kind |

### DAG hash-consing constants (`text_ir_core` / `text_ir_gen`)

To keep `.miq` diffs compact and canonical across Rust and `mithaq-check text-ir`, the printer interns repeated sub-values into `%<hash>` definitions using fixed constants (`crates/mithaq-ir/src/text_ir/`):

- `POLY_BASE: u64 = 1099511628211` — polynomial hash multiplier over flat canonical text bytes.
- `SHARE_MIN_BYTES: usize = 48` — sub-values shorter than 48 flat bytes stay inline rather than creating a DAG node.
- `SHARE_MIN_USES: usize = 2` — interned nodes referenced at least twice are emitted once as `%name: Type = ...`.
- `LAYOUT_WRAP_BYTES: usize = 160` — comma-separated lists whose one-line text exceeds 160 bytes wrap one element per line.
- Reserved negative `slotField` indices: `key = -1`, `matched = -2`, `rank = -3`.

### `@rust(...)` rename table

Where `mithaq-ir` preserves internal Rust names that differ from the EBNF's literature vocabulary, [`spec/mithaq-ir-1.0.ebnf`](../spec/mithaq-ir-1.0.ebnf) maps them explicitly via `@rust(...)`:

| EBNF name | Rust (`mithaq_ir::ir`) | EBNF name | Rust (`mithaq_ir::ir`) |
|---|---|---|---|
| `PessimisticLock` | `Claim` (`granularity` → `grouping`, `granule` → `owner`) | `Precondition` / `preconditions` | `Premise` / `premises` |
| `Deed.locked` | `claimed` | `Deed.validations` / `BeforeMsg.validations` | `notes` |
| `Deed.dependent` | `staged` | `compensatable` / `outbox` | `before` / `owed` |
| `Kind.granularities` | `groupings` | `Guard.lockKind` / `ReferenceDecl.stored` | `claim_kind` / `keep` |
| `PessimisticPolicy.materializers` | `guards` | `Staleness` / `Design.staleness` | `Window` / `windows` |
| `CostDefaults.confluence` / `*Lock` | `direction` / `*_claim` | `Rest::atCommit` / `Rest::anomaly` | `AtLanding` / `Gap` |
| `GranularitySpec` / `LockGranule` | `GroupingSpec` / `ClaimOwner` | `ScanCheck` | `ScanAs` (`as` → `as_`) |
| `OptimisticCheck::versionCas` | `RowCas` | `granuleValidation` / `readSetValidation` | `LeaseCheck` / `ReadsSnapshot` |
| `ValidationTarget` | `RetestTarget` (`precondition` → `Premise`, `case` → `Kase`, `kase`) | `OptimisticConstraint` | `OptimisticClause` (`readValidation` → `Notes`, `preconditionValidation` → `PredicateCas`) |
| `StructuralConstraint` | `StructuralClause` (`referenceIntegrity` → `ForeignKey`, `referenceOnWrite` → `Pointer`, `val_note`, `bound_note`) | `Constraint` / `TargetKind` | `Clause` / `KeepKind` (`validation` → `Recheck`) |
| `DependentOp` / `Dependent` | `PickOp` (`orderStatistic` → `Order`) / `Staged` | `InsertConflict::abort` / `Policy::reject` | `Refuse` / `Refuse` |

## A step conditioned on a version (`ifVersion`)

A saga may condition its step on the version of a record the deed read. The field is optional and
written only where present, so a design without it reads and checks exactly as before:

```text
outbox: [
 send a1 k10000 {.0 = in0, .1 = in1, .2 = 100, .3 = r0.3}
]
sagas: [
 saga {
  outbox: 0
  ...
  onRejection: compensate
  ifVersion: r0.3 key .0
 }
]
```

Read `ifVersion: r0.3 key .0` as: the step (outbox entry 0) replaces the record read 0 found; the
step's field `.0` is that record's key and its field `.3` that record's field 3 (its version) as
read; the receiving store lands it only while that version is current. The checker
(`outboxVersionKeptAt`) keeps the copied version where the step lands, and so asks nothing of that
outbox entry at the commit, only where all hold: read 0 is by key and read as a snapshot (every
precondition reading it rests on a declared gap), of a kind of the step's arena (not the deciding
one), whose offer lists `versionMatch`; the saga is compensated on a rejection; the step's key field
is read 0's key; every other field reads only kept reads. Otherwise the entry is judged as before.

The form is additive, so the header stays `mithaq-ir 1.0`, as for the earlier optional saga fields
(`open`, `endsWhenStepLands`): every existing text reads and prints unchanged.

## Site paths

A few constructs point at a place inside a design, for example the entry of a read-set validation
that names the scan it re-checks.

- **How:** with a slash-separated path such as `/reads/2/spec/q`, carried as a string
  (`ScanEntry.at`).
- **What the checker does:** it resolves the path against the design and refuses a file whose path
  leads nowhere.
- **A limit of 1.0:** the path is a string rather than a typed reference in 1.0; a typed form is a
  candidate for a later version of the format.

## Numbers, not names

Kinds, fields, inputs and reads are numbers in the IR (`k1`, `.1`, `in1`, `r2`). The kit assigns
them; the checker needs no names. Names travel beside the design:

- **`debugNames`:** an envelope may carry `debugNames` (deed, kind and field names) for tools.
- **A batch item's `id`** is the whole design's (`whole`, or `whole_<catalog>`) or a control's
  (`book_room: without its locks`).
- **`names.txt`:** an export also writes `names.txt` beside its files, one part per whole design
  (`# whole`), each with its lines `deed 2 = book_room` and `k4 = Coupon: .0 id, .1 cap`; a control
  is numbered as its deed's whole design.
  - `miq check` reads it to print `deed 2 (book_room)` and `kind 4 (Coupon)` in a refusal.
  - `miq inspect DIR --deed book_room` reads it to find a deed by its name.
- **`spans.json`:** the export's `spans.json` (`SourceMap` in `crates/mithaq-planner/src/spans.rs`) holds `version`, per-design `designs`, per-deed `deeds` (Rust source spans of each read, lock, precondition, and write, plus up to `MAX_PATHS = 64` traced `paths` and a `more` overflow count), `anomalies` (`world.snapshot` tolerances), and `errors` (`ExportError` records for deeds omitted from export):
  - `M0007`: a write/insert no path reaches whose id source comes from the call (`deed` omitted).
  - `M0008`: no path commits—including sub-second or lease-violating `#[effect]` bounds (`deed` omitted).
  - `M0009`: any other export failure (blocks checking until export succeeds).
  - `M0010`: an outside-kind `#[check]` reading other records that its keeper cannot check when writing the record (`deed` omitted).
  - `miq check` draws refusals and export errors on those lines; `miq show` prints the paths.

Neither file is part of a design, and `mithaq-check` reads neither.

## Changing the format

The format changes only together with the checker.

- **Why:** its codecs are generated from the grammar by a tool in the checker's source, which is
  private during the alpha.
- **To propose a change,** open an issue (Idea) with the grammar change
  ([spec/README.md](../spec/README.md)).
- **The drift test** of `mithaq-ir` (`cargo test -p mithaq-ir`) names any vendored file that
  differs from `spec/`.

A change that an existing reader would reject, or that changes the meaning of existing text, needs a
new version line. A reader refuses any other header (`mithaq-check` exits 2 with
`in the header: expected ...`).
