# The checker: `mithaq-check`

`mithaq-check` is the program that judges an exported design (`.miq`): it passes it, or refuses it
and says why. It is written and proved sound in Lean 4. It ships as a **prebuilt binary**, under the
Business Source License 1.1, separately from this repository's MIT code.

You rarely run it yourself: `miq check` exports your Rust catalog and runs it for you. `miq` only
needs to find it.

## Get it

```sh
scripts/get-mithaq-check.sh                  # the version matching this checkout, into ~/.local/bin
scripts/get-mithaq-check.sh --dir ./bin      # somewhere else
scripts/get-mithaq-check.sh --version 0.2.0-alpha.3
```

The script downloads the release archive and its SHA-256 checksum, verifies the checksum, and
installs `mithaq-check` plus its `LICENSE`. It uses `gh` (GitHub's command line) when it is
installed and logged in, and `curl` otherwise.

| platform | binary |
|---|---|
| Linux x86_64 | yes |
| macOS arm64, Windows x86_64 | not yet |

### Other platforms

- **The kit is Rust;** only the checker is a prebuilt binary, for Linux x86_64.
- **`miq check` and `miq test` run it,** so they need a Linux x86_64 machine for now.
- **The workaround,** until other binaries ship, is to run those two commands in a Linux container
  or in a CI job.
- **We have not tested that workaround ourselves;** if it fails for you, please open an issue.

## How `miq` finds it

The first that exists of:

1. `$MITHAQ_CHECK`, the path you set;
2. a checker built locally from its source, at or above the current directory (the source is
   private during the alpha, so this applies to maintainers only);
3. `mithaq-check` in the same folder as the `miq` binary;
4. `mithaq-check` on `PATH`.

The script installs into `~/.local/bin` unless you pass `--dir`. If that folder isn't on your
`PATH`, the script says so, and gives the `MITHAQ_CHECK=` line to use instead.

If none exists, `miq` stops with a message pointing here. Tests that need the checker are skipped,
and say so.

## Versions

The checker and the kit share one version number (the `version` in the root `Cargo.toml`). Use the checker of the same
version as your checkout: the text format between them (`mithaq-ir 1.0`) can change between alpha
versions. `scripts/get-mithaq-check.sh` picks that version for you.

## Notes

- **Its license is in the archive** (`LICENSE`). In short: you may run it to check your own
  applications, in CI and in production; you may not offer it as a hosted or commercial
  verification service, or in a competing product.
- **What it proves, and under which assumptions:** [ARCHITECTURE.md](ARCHITECTURE.md) and
  [ASSUMPTIONS.md](ASSUMPTIONS.md).
