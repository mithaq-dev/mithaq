# Contributing to Mithaq

Mithaq is open source, but not open contribution: **we don't accept pull requests.**
Issues and ideas are very welcome, and they shape the project.

## What helps most

| you have | where it goes |
|---|---|
| **a security vulnerability or P0 soundness bypass**: the checker passes a broken design or an adapter/export mismatch breaks safety | **GitHub Private Vulnerability Reporting** ([SECURITY.md](SECURITY.md)) — never a public issue |
| **a correct command Mithaq refuses**, or a shape it can't express | Issues → New issue → **Gap Report**. Follow [docs/PORTING-AND-GAP-REPORT.md](docs/PORTING-AND-GAP-REPORT.md) |
| **a bug**: a crash, a wrong message, a command that doesn't work | Issues → New issue → **Bug** |
| **an idea**: a feature, an API change, a use case | **Discussions → Ideas**, or Issues → New issue → **Idea** |
| a question | Discussions |

A short, self-contained reproduction makes any report much faster to act on. Use the neutral
words of [docs/neutral-vocabulary.txt](docs/neutral-vocabulary.txt) (`Shop`, `Order`, `Room`, …),
never your own application's private names; `miq scrub` checks a report for you.

## Why no pull requests

The project is young and its core is still settling. One author keeps the design coherent and the
licensing simple.

If you know the fix, describe it in the issue: a sketch or a snippet is welcome as illustration.
The maintainer writes the change, and credits you in the changelog.

Pull requests are closed with thanks and a pointer to open an issue instead.

## The checker

`mithaq-check` ships as a prebuilt binary ([docs/CHECKER.md](docs/CHECKER.md)). Report its
behaviour like anything else, as an issue with a reproduction; fixes land in the next release.
