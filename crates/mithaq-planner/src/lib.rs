//! The planner and IR exporter of Mithaq.
//!
//! Given a catalog of [`mithaq`] deeds and a [`Deployment`] describing the backing store(s), the
//! planner:
//!
//! 1. **Traces every deed** across all reachable decision branches, recording every read,
//!    precondition (`world.require` / `world.ensure`), lock (`world.lock` / `world.hold`), and
//!    write (`world.insert` / `world.update` / `world.delete`).
//! 2. **Indexes every write** across the whole catalog ([`Index`]), tracking which kinds and
//!    fields can be written by each deed and detecting unreached writes or dead deeds.
//! 3. **Derives narrow protection** for every decision: key locks, group locks, parent-region
//!    locks (`#[owner]`), and commit-time validations, tailored to what the [`Keeper`]'s [`Offer`]
//!    realizes (unique indices, foreign keys, `#[check]` bounds, row/advisory locks).
//! 4. **Exports `mithaq-ir 1.0`** ([`export`]) together with a source map ([`spans`],
//!    `spans.json`) for `miq check` diagnostics, `miq show`, and `miq repro`.
//!
//! Most applications do not call `mithaq-planner` directly: `#[store]` + `app!` builds the
//! [`Deployment`] automatically, and `mithaq-cli` (`miq`) drives export and checking.

use mithaq::*; use mithaq::inspect::*;
use std::collections::{BTreeMap, BTreeSet};

/// Prints what an export pass did, to stderr, when the environment sets `MITHAQ_EXPORT_NOTES`.
macro_rules! note {
    ($($t:tt)*) => {
        if $crate::notes_on() {
            eprintln!($($t)*)
        }
    };
}

/// Whether the export prints its notes (`MITHAQ_EXPORT_NOTES` is set).
pub fn notes_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MITHAQ_EXPORT_NOTES").is_some())
}


pub mod canon;
pub mod checks;
/// contention predicted from the index
pub mod contention;
/// mermaid diagrams: a deed, and the waits across deeds
pub mod diagram;
pub mod difference;
/// the export to the kernel checker's form
pub mod export;
pub mod lockplan;
pub mod machines;
pub mod regions;
pub mod report;
/// the source map of an export (`spans.json`): where each item of a design is in the Rust source
pub mod spans;

pub use checks::pinned as checks_pinned;

/// A write of a kind the question reads (whether the landing tests a guarantee's clause).
pub fn checks_touches(_ix: &Index, atom: &Atom, _answer: usize, w: &W) -> bool {
    kinds_read(atom).contains(w.write.kind())
}


mod deployment;
mod index;
mod verdict;

pub use deployment::*;
pub use index::*;
pub use verdict::*;
