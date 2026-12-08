# Security Policy

## Reporting a Vulnerability or Soundness Bypass

Please **do not open a public GitHub issue** for security vulnerabilities or concurrency soundness bypasses.

### What to report privately

1. **P0 soundness bypasses:** any Rust catalog or `.miq` design that `mithaq-check` accepts (`ok`) yet allows two concurrent requests to violate a declared invariant, `#[check]`, `#[unique]`, or serializability guarantee outside the documented [assumptions](docs/ASSUMPTIONS.md).
2. **Exporter / runtime mismatches:** a `#[deed]` whose compiled SQL (`mithaq-pg`), SQLite transaction (`mithaq-sqlite`), outbox relay, or `mithaq-objects` behavior diverges from what was exported and checked.
3. **Auth, injection, or PII leaks:** SQL escaping flaws in generated PL/pgSQL landings, unredacted `#[derive(Request)]` fields leaking to `Observer` without `#[logged]`, or `mithaq-objects` path-traversal/signing issues.
4. **Release artifact integrity:** checksum or signature mismatches for `mithaq-check` downloaded via `scripts/get-mithaq-check.sh`.

### How to report

- Use GitHub's **Private Vulnerability Reporting** ("Security" → "Report a vulnerability") on the repository.
- Include a minimal reproduction (preferably a neutral ≤60-line Rust snippet or `.miq` file, `mithaq-check` version, and observed vs. expected interleaving or output).
- We acknowledge reports within 72 hours and treat confirmed soundness bypasses (`P0`) as top-priority fixes ahead of feature work.

For **non-security** gaps, false refusals, usability bugs, and feature requests, open a public GitHub issue via [CONTRIBUTING.md](CONTRIBUTING.md).

---

## Trust Boundary Summary

Mithaq uses a **verified-validator** split ([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#4-trusted-computing-base--verification-matrix), [docs/FAQ.md](docs/FAQ.md#q7-proved-but-what-isnt-can-bugs-still-slip-through-outside-lean)):

- **Machine-proved in Lean 4:** soundness of `mithaq-check` (6,258 public theorems across 334 Lean modules, re-checked by `leanchecker` with axioms strictly `{propext, Quot.sound, Classical.choice}`) over unbounded concurrent histories, conditioned on the store contract (`valid` / `validCoop`) and the exact named assumptions printed on every pass ([docs/ASSUMPTIONS.md](docs/ASSUMPTIONS.md)).
- **Trusted Computing Base (unproved, fenced by tests & startup checks):**
  - Rust symbolic tracer, 3-phase lock synthesizer, and `.miq` exporter (`mithaq-planner`);
  - Store adapters (`mithaq-pg`, `mithaq-sqlite`), `mithaq-objects`, and the outbox relay (fenced by `pg_locks` contract tests, `Conn::pause` deterministic race tests, and `pg_catalog` schema verification at `Store::connect`);
  - Underlying database engines (PostgreSQL, SQLite) and external services keeping their declared `Promises` (`once_per_key`, `honours_deadline`, `cancel_wins`, `version_match`);
  - **Closed-world write boundary (`othersRunTheirBodies`):** advisory locks are cooperative—any external service or raw SQL client writing to Mithaq-managed tables without holding the design's locks must be blocked via database role permissions or declared under `others`.
  - **Prebuilt checker binary:** always fetch `mithaq-check` through `scripts/get-mithaq-check.sh`, which verifies the release archive's SHA-256 checksum.

## Supported Versions

Security and soundness fixes target the current **0.2 alpha** release line (`Cargo.toml` workspace version).
