//! Deployment configuration, keeper offers, and schema-derived constraints.

use crate::*;

// ---------------------------------------------------------------- deployment

/// The generic needs a protection can have; each keeper says which it realizes, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    /// The landing re-checks a premise and lands only if it holds.
    ConditionalLanding,
    /// The keeper refuses a second record with the same unique fields.
    Uniqueness,
    /// Writers of the same key wait for each other.
    ExclusionByKey,
    /// The inputs of a function the tracer can't see into are held as read.
    HoldInputs,
}

#[derive(Clone, Debug)]
pub struct Clause {
    pub test: String,
    pub after: bool,
    pub defers: bool,
    pub code: String,
}

/// A keeper's offer (`world/arena.rs`, `Offer`), and the needs it realizes.
#[derive(Clone, Debug)]
pub struct Offer {
    pub width: usize,
    pub clauses: Vec<Clause>,
    pub readable: bool,
    pub owed: Option<&'static str>,
    pub answers: Option<&'static str>,
    pub realizes: BTreeMap<Need, &'static str>,
    /// Unique field sets per kind besides the key (`field` or `where ...` conditions): each one a
    /// conflict target (a second record with the same values, every one present, is refused).
    pub uniques: BTreeMap<&'static str, Vec<Vec<&'static str>>>,
    /// The keys of `uniques` that keep "at most one record per key" only where every column holds a
    /// value (a nullable column, NULLs distinct). The others keep it for any value.
    pub nullable: BTreeMap<&'static str, Vec<Vec<&'static str>>>,
    /// References the keeper checks itself when a record naming one is inserted, and holds to the
    /// commit: (kind, its fields, the kind named, the fields named, checked at commit).
    pub foreign_keys: Vec<ForeignKey>,
    /// Bounds the keeper checks on every write of a field: (kind, field, `>=`/`>`/`<=`/`<`,
    /// number).
    pub bounds: Vec<(&'static str, &'static str, &'static str, i64)>,
    /// The mechanisms the keeper runs beyond those its `realizes` and its schema already give, per
    /// protection family, in the checker's names (`ArenaOffer`): e.g. `"parentVersionCas"`
    /// (optimistic), `"rises"` (structural), `"addUnique"` (a schema evolution). The export reads
    /// a keeper's mechanisms from its offer alone, never from its name.
    pub mechanisms: Mechanisms,
}

/// A keeper's declared mechanisms, per protection family ([`Offer::mechanisms`]).
#[derive(Clone, Debug, Default)]
pub struct Mechanisms {
    /// Lock forms (`key`, `tuple`, `wholeKind`, `fieldScoped`, `listPerItem`).
    pub pessimistic: Vec<&'static str>,
    /// Validations at the commit (`readSetValidation`, `versionCas`, `parentVersionCas`, ..).
    pub optimistic: Vec<&'static str>,
    /// Store invariants (`uniqueFiltered`, `referenceOnWrite`, `raises`, `rises`, ..).
    pub structural: Vec<&'static str>,
    /// Schema changes the keeper can make (`addUnique`, `addParentVersion`, `outbox`, ..).
    pub schema_evolutions: Vec<&'static str>,
}

pub type ForeignKey = (&'static str, &'static [&'static str], &'static str, &'static [&'static str], bool);

#[derive(Clone, Debug)]
pub struct Keeper {
    pub name: &'static str,
    pub offer: Offer,
    /// The store's name for each kind (Postgres: its table), given by the store's adapter.
    pub tables: BTreeMap<&'static str, &'static str>,
    /// The store's own view of a landing (its guards, its group writes), given by its adapter: what
    /// the lock plan the export claims is built with. `None`: a store with none
    /// ([`lockplan::Neutral`]).
    pub view: Option<StoreHook>,
}

/// A store adapter's [`lockplan::StoreView`] of its keeper.
pub type StoreHook = for<'a> fn(&'a Keeper) -> Box<dyn lockplan::StoreView + 'a>;

impl Keeper {
    /// The store's view of a landing, or a store with no guard of its own.
    pub fn store_view(&self) -> Box<dyn lockplan::StoreView + '_> {
        match self.view {
            Some(hook) => hook(self),
            None => Box::new(lockplan::Neutral),
        }
    }
}

/// Which keeper realizes each arena: deployment configuration, never in a deed.
#[derive(Clone, Debug, Default)]
pub struct Deployment {
    pub keepers: BTreeMap<&'static str, Keeper>,
}

impl Deployment {
    pub fn keeper(&self, arena: &str) -> Option<&Keeper> {
        self.keepers.get(arena)
    }
    pub fn arena_of(&self, kind: &str) -> String {
        kind_info(kind).map(|i| i.arena.to_string()).unwrap_or_else(|| "?".into())
    }
}

impl Deployment {
    /// Adds a keeper for each outside store a kind of `kinds` is kept in (`#[store(keeper =
    /// gateway, once_per_key)]`), its offer what the store's declaration promises ([`promised`]).
    /// An arena the deployment already keeps is left as it is.
    pub fn declare_outside(&mut self, kinds: &[&'static mithaq::inspect::KindInfo]) {
        for k in kinds {
            if let Some(o) = k.outside {
                self.keepers.entry(k.arena).or_insert_with(|| Keeper { name: o.keeper, offer: promised(o.promises), tables: BTreeMap::new(), view: None });
            }
        }
    }
}

/// The offer an outside store's declaration promises: one write per message, and per property
///
/// | property | in the offer |
/// |---|---|
/// | `once_per_key` | clause `Duplicate` (a second create with the key returns the first); realizes `Uniqueness` by the idempotency key |
/// | `readable` | `readable` |
/// | `written_once` | clause `ObjectExists` (a put over an existing key is refused); realizes `Uniqueness`, written once by key |
/// | `honours_deadline` | clause `PastDeadline` (no first commit after the deadline a request names) |
/// | `cancel_wins` | clause `Cancelled` (a cancel by the key refuses a later create) |
/// | `version_match` | clause `VersionMismatch`; it realizes no need (no conditional landing) |
///
/// `version_match` is credited in two shapes only ([`export::outside_versions`]):
///
/// - a deed deciding in the store that reads one record by key and replaces that record, which
///   the runtime sends at the version it read (`mithaq_runtime::cx::land_fake`). The arena then
///   runs and offers `readValidation` and `readSetValidation`, and every other deed deciding there
///   is exported without its `readSetValidation`;
/// - a step sent from a deed deciding elsewhere that replaces a record the deed read as a
///   snapshot, at the version read, under an effect compensated on rejection: the step is
///   conditioned on that version (`ifVersion`), and the checker keeps the version where the step
///   lands (`keptAtLanding`). Any other step is checked only when the relay sends it, after the
///   deed's commit: no protection of the deed's reads.
pub fn promised(p: mithaq::Promises) -> Offer {
    let clause = |test: &str, code: &str| Clause { test: test.into(), after: false, defers: false, code: code.into() };
    let mut o = Offer {
        width: 1,
        clauses: vec![],
        readable: p.readable,
        owed: None,
        answers: None,
        realizes: BTreeMap::new(),
        uniques: BTreeMap::new(),
        nullable: BTreeMap::new(),
        foreign_keys: vec![],
        bounds: vec![],
        mechanisms: Mechanisms::default(),
    };
    if p.once_per_key {
        o.clauses.push(clause("idempotency key: a second create with the key returns the first", "Duplicate"));
        o.realizes.entry(Need::Uniqueness).or_insert("idempotency key");
    }
    if p.written_once {
        o.clauses.push(clause("written once: a put over an existing key", "ObjectExists"));
        o.realizes.entry(Need::Uniqueness).or_insert("written once, by key");
    }
    if p.honours_deadline {
        o.clauses.push(clause("deadline: no first commit after the deadline a request names", "PastDeadline"));
    }
    if p.cancel_wins {
        o.clauses.push(clause("cancel first: a cancel by the key refuses a later create", "Cancelled"));
    }
    if p.version_match {
        o.clauses.push(clause("version match: the version a write names is the stored one", "VersionMismatch"));
    }
    o
}

/// The properties of `p` an adapter's `offer` does not give: each one's clauses (by code), its
/// `readable` and the needs it realizes must all be in the offer. Empty: the offer keeps the
/// declaration.
pub fn lacks(p: mithaq::Promises, offer: &Offer) -> Vec<&'static str> {
    p.names()
        .into_iter()
        .filter(|n| {
            let one = mithaq::Promises {
                once_per_key: *n == "once_per_key",
                readable: *n == "readable",
                written_once: *n == "written_once",
                honours_deadline: *n == "honours_deadline",
                cancel_wins: *n == "cancel_wins",
                version_match: *n == "version_match",
            };
            let need = promised(one);
            (need.readable && !offer.readable) || need.clauses.iter().any(|c| !offer.clauses.iter().any(|o| o.code == c.code)) || need.realizes.keys().any(|k| !offer.realizes.contains_key(k))
        })
        .collect()
}

/// Populates a [`Keeper`]'s `tables`, `offer.uniques`, `offer.nullable`, and `offer.foreign_keys`
/// from a Mithaq 0.2 [`AppSchema`]: the kinds kept in the store's own arena (an outside store's
/// kinds are its adapter's).
pub fn populate_keeper_from_schema(schema: &mithaq::AppSchema, keeper: &mut Keeper) {
    for k in schema.kinds.iter().filter(|k| k.arena == schema.arena) {
        keeper.tables.insert(k.name, k.stored_as);
        for u in k.uniques {
            let cols = u.offer_cols.to_vec();
            keeper.offer.uniques.entry(k.name).or_default().push(cols.clone());
            if u.nullable {
                keeper.offer.nullable.entry(k.name).or_default().push(cols);
            }
        }
        for r in k.references {
            if let mithaq::RefMode::Enforced { deferred } = r.mode {
                keeper.offer.foreign_keys.push((
                    k.name,
                    r.field_slice,
                    r.target_kind,
                    r.target_key,
                    deferred,
                ));
            }
        }
    }
}

