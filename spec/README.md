# `spec/`: the IR grammar

The formal grammar of `mithaq-ir 1.0`, the text format (`.miq`) the Rust kit exports and the Lean
checker reads. It is the single source of truth for both codecs.

| path | what it is |
|---|---|
| `mithaq-ir-1.0.ebnf` | the grammar, in EBNF |
| `generated/text_ir_core.rs`, `generated/text_ir_gen.rs` | the Rust codec generated from it, to copy into `crates/mithaq-ir/src/text_ir/` |

## Changing the format

The codecs are generated from this grammar by a tool in the checker's source, which is private
during the alpha. To propose a change to the format, open an issue (Idea) with the grammar change;
don't edit the grammar or the generated files by hand, because the checker's gate compares them.

## Notes

- **The checker's gate checks the generated codecs against the grammar,** so a hand edit to a
  generated file fails it.
- **The grammar is LL(1):** it parses without backtracking. The generator refuses a change that
  breaks that.
- **Licensed MIT,** like the rest of the Rust side: anyone may write tools that read or write `.miq`.
- **In words:** [docs/MITHAQ-IR.md](../docs/MITHAQ-IR.md).
