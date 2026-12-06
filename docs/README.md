# `docs/`: the documentation

Where to start depends on what you're doing.

| you want to | read |
|---|---|
| learn Mithaq from zero: the mental model, the idioms, the first deeds | [ONBOARDING.md](ONBOARDING.md) |
| charge a payment gateway or keep files in an object store from a deed | [ONBOARDING.md §11](ONBOARDING.md#11-effects-in-another-store) |
| port such a call, case by case (a charge, a deadline, an avatar, a webhook, an adapter of your own) | [the effects recipes](PORTING-AND-GAP-REPORT.md#effects-in-another-store-recipes) |
| port an existing application, step by step, and report what doesn't fit | [PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md) |
| redesign a passing port, deed by deed, for lighter protection with the same behaviour | [DESIGNING-FOR-MITHAQ.md](DESIGNING-FOR-MITHAQ.md) |
| understand how the Rust kit and the Lean checker fit, and what is proved | [ARCHITECTURE.md](ARCHITECTURE.md) |
| know what the proof assumes about the store, and what each adapter must do | [ASSUMPTIONS.md](ASSUMPTIONS.md) |
| read or write the `.miq` format | [MITHAQ-IR.md](MITHAQ-IR.md) |
| know how each part is tested, and add a test | [TESTING.md](TESTING.md) |
| look up a term (deed, keeper, arena, fold, …) | [GLOSSARY.md](GLOSSARY.md) |
| install the checker, or find out why `miq` can't see it | [CHECKER.md](CHECKER.md) |
| see one command by hand and as a deed, which tests go, and how other tools compare | [COMPARED.md](COMPARED.md) |
| see why 0.2 refuses some correct shapes, and what 0.3 changes | [ROADMAP-0.3.md](ROADMAP-0.3.md) |

`neutral-vocabulary.txt` is the list of words a gap report's reproduction may use (checked by
`miq scrub`), so no private name leaks into a public issue.

## Notes

- **Where a doc and the `mithaq` crate's rustdoc disagree, the rustdoc is right.** Report the
  disagreement.
- **Each folder of the repository has its own `README.md`** with the details of that folder:
  [`crates/`](../crates/README.md), [`spec/`](../spec/README.md),
  [`tests/`](../tests/README.md), [`bench/`](../bench/README.md).
