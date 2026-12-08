# `mithaq-ir`

The data model of a Mithaq design in Rust, and its `mithaq-ir 1.0` text printer: the one format the
Rust kit and the Lean checker share.

## Layout

| path | what it holds |
|---|---|
| `src/ir.rs` | the design as Rust types; each name and field order matches the wire |
| `src/wire.rs` | the envelope around a design, side metadata (`ArenaOffer`, debug names), the checker's responses, structured refusals, and batch helpers |
| `src/text_ir/` | the text codec. `text_ir_gen.rs` and `text_ir_core.rs` are **generated** from the grammar |
| `src/controls.rs` | negative controls: the design with one protection removed, and an audit that each control changes exactly what it names |
| `src/analyze/` | static analyses over a design (`mod.rs`, `canon.rs`, `reads.rs`, `scope.rs`, `scope_expr.rs`, `written.rs`): which reads, kinds and fields each part reads and writes |
| `schema/mithaq-ir-1.0.ebnf` | a copy of the grammar, shipped with the crate |

## Notes

- **Don't edit the generated codec by hand.** It is generated from
  [`spec/mithaq-ir-1.0.ebnf`](../../spec) by a tool in the checker's source, which is private during
  the alpha. To change the format, open an issue ([spec/README.md](../../spec/README.md)).
- **The Lean side reads exactly what this side prints.** Both codecs come from one grammar, and
  every exported file is round-tripped byte for byte in `miq test`.
- **The format is described** in [docs/MITHAQ-IR.md](../../docs/MITHAQ-IR.md).
