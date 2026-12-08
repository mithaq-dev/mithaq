# `mithaq-cli`: `miq`

`miq` is Mithaq's command line. It exports a catalog of deeds, runs the checker on it, draws each
refusal on the Rust source, and runs the conformance suites.

```sh
cargo install --path crates/mithaq-cli     # install as `miq`
cargo run -q -p mithaq-cli -- <command>    # or run it in a checkout without installing
```

## Main commands

| command | what it does |
|---|---|
| `miq check <package \| DIR \| FILE.miq>` | export (for a package), then check: one `ok` / `REFUSED` line per deed, refusals drawn on your source |
| `miq explain [CODE]` | every diagnostic code, or one code's full page (`miq explain M0301`) |
| `miq show <package> <deed>` | a deed's traced paths: locks, questions, writes |
| `miq contention [DIR \| PACKAGE]` | predicted lock contention: waiting pairs, `HOT` keys, and `SAME` keys (reads `contention.txt`; defaults to the current package) |
| `miq inspect <DIR> --deed <name>` | one deed's exported IR |
| `miq repro <CODE>` | a deterministic race test that reproduces a refusal's timeline |
| `miq export <package> --out DIR` | export only |
| `miq emit [--keeper NAME] [DIR \| PACKAGE] [--out FILE]` | emit pre-deployable setup artifacts for a store keeper (e.g. `--keeper postgres` emits `land_<hash>` functions + runtime tables for `Connect::no_ddl()`; `--adapter` alias accepted) |
| `miq test` | every conformance suite against its recorded verdicts |
| `miq scrub <dir>` | the identifier check of a gap report |
| `miq bench` | the benchmark (`bench/run.sh`) |

`miq --help` lists everything. [docs/ONBOARDING.md](../../docs/ONBOARDING.md#the-miq-loop)
lists the common flags of `miq check`.

## Layout

| path | what it holds |
|---|---|
| `src/main.rs` | the command line |
| `src/lib.rs` | the library behind it, including `export_main`, which an application's `<package>-export` binary calls |
| `src/diag.rs` | what `miq` says about a refusal: a stable code per (rule, lack), its page, and the refusal drawn on the source |
| `src/parity.rs` | a byte-equality harness comparing two catalogs' exports |
| `examples/` | small runnable examples (`book_room` and `use_coupon` from the README) |
| `tests/` | the command line's tests: diagnostics, the lock grid, well-formedness matrices, the sharded pool |

## Notes

- **`miq` needs the checker.** Get it with `scripts/get-mithaq-check.sh`, or set `MITHAQ_CHECK` to
  its path, or put it on `PATH` ([docs/CHECKER.md](../../docs/CHECKER.md)).
- **The checker is a separate program,** licensed under BSL 1.1 (its license ships with the
  binary); this crate is MIT. `miq` only runs it, so the two licenses don't mix.
