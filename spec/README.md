# `spec/`: the IR grammar

The formal grammar of `mithaq-ir 1.0`, the text format (`.miq`) the Rust kit exports and the Lean
checker reads. It is the single source of truth for both codecs.

| path | what it is |
|---|---|
| `mithaq-ir-1.0.ebnf` | the grammar, in EBNF |
| `generated/text_ir_core.rs`, `generated/text_ir_gen.rs` | the Rust codec generated from it, to copy into `crates/mithaq-ir/src/text_ir/` |

## Changing the format

1. Edit `mithaq-ir-1.0.ebnf`.
2. Regenerate: `(cd lean && lake exe gen-mithaq-ir --write)`. This writes the Lean codec
   (`lean/MithaqCli/TextIrGen.lean`) and the Rust codec here.
3. Copy `generated/*.rs` into `crates/mithaq-ir/src/text_ir/`, and the grammar into
   `crates/mithaq-ir/schema/` (an identical copy, shipped with the crate).
4. Update the IR's data model on both sides (`lean/Mithaq/IR/Ast.lean`, `crates/mithaq-ir/src/ir.rs`).
5. Run both gates (`lean/check.sh`, `cargo test --workspace`) and `miq test`.

## Notes

- **The gate checks the generated codecs against the grammar** (`gen-mithaq-ir --check`), so a
  hand edit to a generated file fails it.
- **The grammar is LL(1):** it parses without backtracking. The generator refuses a change that
  breaks that.
- **Licensed MIT,** like the rest of the Rust side: anyone may write tools that read or write `.miq`.
- **In words:** [docs/MITHAQ-IR.md](../docs/MITHAQ-IR.md).
