# `docs/`: the documentation

Where to start depends on what you're doing.

| You want to | Read |
|---|---|
| Learn Mithaq from zero: first deed, authoring surface, lock ladder, idioms | [ONBOARDING.md](ONBOARDING.md) |
| Read direct answers to engineering objections & trade-offs | [FAQ.md](FAQ.md) |
| Understand the Lean 4 core, 3-phase lock planner, 2-trip Postgres & TCB | [ARCHITECTURE.md](ARCHITECTURE.md) |
| Charge a payment gateway, handle webhooks, or use `mithaq-objects` + relay | [MULTI-STORE-AND-OUTBOX.md](MULTI-STORE-AND-OUTBOX.md) |
| Use SQLite or build a new store adapter (`Offer`, `StoreView`, tests) | [KEEPERS-AND-ADAPTERS.md](KEEPERS-AND-ADAPTERS.md) |
| Port an existing application, fix refusals, or follow effects recipes | [PORTING-AND-GAP-REPORT.md](PORTING-AND-GAP-REPORT.md) |
| Redesign a passing port deed by deed for lighter protection | [DESIGNING-FOR-MITHAQ.md](DESIGNING-FOR-MITHAQ.md) |
| Audit every named store and relay assumption a pass can rest on | [ASSUMPTIONS.md](ASSUMPTIONS.md) |
| Read or write `mithaq-ir 1.0` and run `mithaq-check` directly | [MITHAQ-IR.md](MITHAQ-IR.md) |
| See which test guards what and how to run the gates | [TESTING.md](TESTING.md) |
| Look up a term (`deed`, `keeper`, `arena`, `fold`, …) | [GLOSSARY.md](GLOSSARY.md) |
| Install `mithaq-check`, configure `MITHAQ_CHECK`, or check platforms | [CHECKER.md](CHECKER.md) |
| Compare hand-written SQL, TLA+, `SERIALIZABLE`, and Temporal | [COMPARED.md](COMPARED.md) |
| Read 0.2 limits and the 0.3 plan (including verified concurrency PGO) | [ROADMAP-0.3.md](ROADMAP-0.3.md) |

`neutral-vocabulary.txt` is the list of words a gap report's reproduction may use (checked by `miq scrub`), so no private name leaks into a public issue.

## Notes

- **Where a doc and the `mithaq` crate's rustdoc disagree, the rustdoc is right.** Report the disagreement.
- **Each folder of the repository has its own `README.md`** with the details of that folder: [`crates/`](../crates/README.md), [`spec/`](../spec/README.md), [`tests/`](../tests/README.md), [`bench/`](../bench/README.md).
