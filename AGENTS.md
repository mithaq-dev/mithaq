# Working in this repository

Mithaq checks that an application's commands (deeds) stay correct under concurrency. Rust deeds are
exported as text (`mithaq-ir 1.0`) and judged by a checker written and proved sound in Lean.

## Where to go

- Writing deeds for the first time: `docs/ONBOARDING.md` (the model, the idioms, the pitfalls).
  Why 0.2 refuses some correct shapes, and what 0.3 changes: `docs/ROADMAP-0.3.md`.
- Porting an application, or a refusal you cannot clear: `docs/PORTING-AND-GAP-REPORT.md`. Follow
  its loop in order; rustdoc (`cargo doc -p mithaq --open`) is authoritative over the guide.
- What a word means: `docs/GLOSSARY.md`.
- What a pass assumes: `docs/ASSUMPTIONS.md`.
- How the parts fit, what is proved and what is only tested: `docs/ARCHITECTURE.md`.
- The text format and the checker's commands: `docs/MITHAQ-IR.md`; the grammar is
  `spec/mithaq-ir-1.0.ebnf`.
- Which test guards what, and how to add one: `docs/TESTING.md`.

## Gates

A change is done when the gates for what it touched exit 0.

There is no hosted CI. The `pre-push` hook in `.githooks/` runs these gates for what a push touches
(the full Lean gate for any tag). Enable it once per clone: `git config core.hooksPath .githooks`.

| You changed | Run |
|---|---|
| anything under `lean/Mithaq/` | `cd lean && ./check.sh` |
| `lean/MithaqCli/`, `lean/tools/` | `cd lean && ./check.sh --quick` |
| `spec/mithaq-ir-1.0.ebnf` | `cd lean && lake exe gen-mithaq-ir`, copy the generated files into `crates/mithaq-ir/`, then both gates |
| any Rust | `cargo test --workspace` and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` |
| a deed, the planner or the exporter | also `cargo run -q -p mithaq-cli -- test` |

`miq` is the command line of `crates/mithaq-cli`: `cargo run -q -p mithaq-cli --` in a checkout, or
`miq` after `cargo install --path crates/mithaq-cli`. `miq check <package | DIR | FILE.miq>` gives
the verdicts and draws each refusal on the Rust source (`--raw`: the checker's own line),
`miq explain <CODE>` prints a refusal code's page, `miq show <DIR> <deed>` a deed's traced paths,
`miq inspect <DIR> --deed <name>` a deed as the checker read it.

A changed verdict shows as a diff of an `expect.json`. Re-bless (`miq test --bless <suite>`)
only when the new verdict is the intended one, and say why in the commit.

## Rules of the proof library

- `lean/Mithaq/` imports only `Init` and `Std`. Every module is reachable from `Mithaq.lean`.
- A statement is proved or absent: the gate refuses `sorry`, `admit`, `axiom` and `native_decide`.
- The check is one executable function (`Mithaq/Check/`), and the soundness theorems (`Mithaq/Sound/`)
  are about that function. A rule is added by extending the function and its proof together.
- JSON, the command line and tests live in `lean/MithaqCli/`, never under `lean/Mithaq/`.
- After moving, renaming or deleting a `.lean` module, run `lake clean` before the gate.
- Run Lean with `ulimit -c 0`; a crash of `leanchecker` with exit 139 is a toolchain race, so run
  the gate again.

## Rules of the Rust kit

- `mithaq-planner` and `mithaq-runtime` know no store, and a test fails on a store's name in the
  planner. Postgres-specific code lives in `mithaq-pg`, SQLite-specific code in `mithaq-sqlite`;
  what a store can do enters only through its keeper's `Offer`.
- The files under `crates/mithaq-ir/src/text_ir/` and `crates/mithaq-ir/schema/` are generated or
  vendored; edit the grammar instead.
- Use the words of `docs/GLOSSARY.md` in new names and comments.
- A reproduction or example uses only neutral domain words (`docs/neutral-vocabulary.txt`);
  `miq scrub <dir>` checks it.
