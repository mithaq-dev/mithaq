# `mithaq-macros`

Procedural macros for `mithaq` 0.2:

- **Schema & application:** `#[store]`, `#[kind]`, `app!`, `rec!`
- **Deeds & helpers:** `#[deed]`, `#[deed_fn]`, `#[opaque]`
- **Derives:** `#[derive(Stored)]`, `#[derive(Request)]`, `#[derive(Answer)]`, `#[derive(Item)]`,
  `#[derive(Finite)]`, `#[derive(Rejection)]`
- **Hooks:** `#[message]`, `#[derive(Payload)]`, `#[state_machine]`, `state_of!`

- **MSRV:** Rust 1.82 (`rust-version = "1.82"`).
