//! Arena-level predicates (`impl ArenaPredicateDef`) backed by store enforcement or external SMT proofs.

use crate::world::KindInfo;
use crate::Arena;

const fn eq_str(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Explicit trust pricing for an [`ArenaPredicateDef`].
///
/// There is no `Default` impl: every arena predicate must explicitly state whether it is
/// discharged by an external SMT solver or enforced at commit time by a backing-store mechanism.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PredicateTrust {
    /// Discharged by an external SMT solver or proof checker.
    SmtChecked {
        /// Name and version of the solver or checker (e.g. `"z3-4.13.4"`).
        solver: &'static str,
        /// Certificate or proof digest (e.g. `"sha256:..."`).
        digest: &'static str,
    },
    /// Enforced at commit time by a named backing-store mechanism.
    StoreAssumed {
        /// Backing-store enforcement mechanism (e.g. `"postgres:EXCLUDE USING gist ..."`).
        mechanism: &'static str,
    },
}

/// Metadata for one declared arena predicate, collected into [`crate::inspect::Catalog`].
#[derive(Clone, Copy, Debug)]
pub struct ArenaPredicate {
    /// Unique snake_case identifier of this arena predicate.
    pub id: &'static str,
    /// Name of the [`crate::Arena`] whose records this predicate constrains.
    pub arena: &'static str,
    /// Stored [`crate::Kind`] metadata entries covered by this predicate.
    pub kinds: &'static [&'static KindInfo],
    /// Human-readable description of the invariant.
    pub label: &'static str,
    /// Explicit trust basis (`SmtChecked` or `StoreAssumed`).
    pub trust: PredicateTrust,
    /// Optional `Rejection` variant name emitted when a store-assumed predicate rejects.
    pub code: Option<&'static str>,
    /// Source file and line where the predicate was declared.
    pub at: &'static str,
}

impl ArenaPredicate {
    /// Constructs an [`ArenaPredicate`] at compile time, validating non-empty fields,
    /// arena membership for every kind in `kinds`, and non-empty trust metadata.
    pub const fn new<A: Arena>(
        id: &'static str,
        kinds: &'static [&'static KindInfo],
        label: &'static str,
        trust: PredicateTrust,
    ) -> Self {
        assert!(!id.is_empty(), "ArenaPredicate: id must be non-empty");
        assert!(!kinds.is_empty(), "ArenaPredicate: kinds must be non-empty");
        assert!(!label.is_empty(), "ArenaPredicate: label must be non-empty");
        let mut i = 0;
        while i < kinds.len() {
            assert!(
                eq_str(kinds[i].arena, A::NAME),
                "ArenaPredicate: kind arena does not match A::NAME"
            );
            i += 1;
        }
        match trust {
            PredicateTrust::StoreAssumed { mechanism } => {
                assert!(!mechanism.is_empty(), "ArenaPredicate: store_assumed mechanism must be non-empty");
            }
            PredicateTrust::SmtChecked { solver, digest } => {
                assert!(!solver.is_empty(), "ArenaPredicate: smt_checked solver must be non-empty");
                assert!(!digest.is_empty(), "ArenaPredicate: smt_checked digest must be non-empty");
            }
        }
        ArenaPredicate {
            id,
            arena: A::NAME,
            kinds,
            label,
            trust,
            code: None,
            at: "",
        }
    }

    /// Attaches a `Rejection` variant name emitted when a `StoreAssumed` predicate rejects.
    ///
    /// Panics at compile time if called on an `SmtChecked` predicate or with an empty `code`.
    pub const fn refuses(mut self, code: &'static str) -> Self {
        assert!(!code.is_empty(), "ArenaPredicate: refuses code must be non-empty");
        if matches!(self.trust, PredicateTrust::SmtChecked { .. }) {
            panic!("ArenaPredicate: SmtChecked predicates cannot declare refuses(code)");
        }
        self.code = Some(code);
        self
    }

    /// Records the source location (`file:line`) of this predicate.
    pub const fn at(mut self, at: &'static str) -> Self {
        self.at = at;
        self
    }
}

/// Trait implemented by arena predicate types for registration in a [`crate::inspect::Catalog`].
pub trait ArenaPredicateDef {
    /// Unique snake_case identifier of this arena predicate.
    const ID: &'static str;
    /// Compile-time metadata descriptor for this arena predicate.
    const DEF: ArenaPredicate;
    /// Returns the runtime metadata descriptor for this arena predicate.
    fn def() -> ArenaPredicate {
        Self::DEF
    }
}
