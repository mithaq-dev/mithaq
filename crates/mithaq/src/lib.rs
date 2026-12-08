//! # `mithaq` — Write the Handler, Derive the Locks, Prove Concurrency Safety
//!
//! **Mithaq 0.2** is the Rust authoring kit for declaring data models, invariants, and
//! transactional **deeds** (commands) whose concurrency behaviour is statically checked by a
//! Lean 4 proof checker (`mithaq-check`) and executed against Postgres (`mithaq-pg`) or in memory
//! (`mithaq-runtime`).
//!
//! ## Core Authoring Surface
//!
//! Import everything with `use mithaq::prelude::*;`:
//!
//! - **Schema & Store:**
//!   - [`#[store]`](macro@store): declares the application's store (`#[store(keeper = postgres)]`).
//!   - [`#[kind]`](macro@kind): declares a stored record kind on a plain Rust struct (`#[key]`,
//!     `#[unique]`, `#[unique(by = fn(f))]`, `#[reference(to = K, enforced)]`, `#[owner]`,
//!     `#[group]`, `#[check(expr, refuses = Refuse::Var)]`, `ids = fresh | natural | store | counter(K::f)`).
//!   - [`app!`]: assembles the store's schema, catalog, constraints, and isolation guard.
//! - **Plain Boundary Types:**
//!   - [`#[derive(Stored)]`](macro@Stored): domain newtypes over `i64`, `String`, or [`Instant`]
//!     (`#[stored(fresh)]`, `#[stored(ordered)]`, `#[stored(arithmetic)]`).
//!   - [`#[derive(Request)]`](macro@Request): plain request structs (including nested structs,
//!     fixed arrays `[T; N]`, `Vec<I>` lists, and enums with data).
//!   - [`#[derive(Item)]`](macro@Item): element struct for a `Vec<I>` request list (`List<I>`).
//!   - [`#[derive(Answer)]`](macro@Answer): plain answer structs (with [`rec!`] and `A::new()`).
//!   - [`#[derive(Finite)]`](macro@Finite): unit-variant enums stored as `snake_case` text.
//!   - [`#[derive(Rejection)]`](macro@Rejection): deed refusal enums.
//! - **Deeds & Helpers:**
//!   - [`#[deed]`](macro@deed): transactional command on a plain `fn(world: &World<Store>, req: Req) -> Result<Ans, Rej>`.
//!   - [`#[deed_fn]`](macro@deed_fn): helper functions and typestate methods callable from `#[deed]`.
//!   - [`#[opaque]`](macro@opaque): pure Rust helpers whose bodies are opaque to the checker.
//! - **Four Handles & Five Verbs:**
//!   - Handles: [`Query`], [`Rec`], [`Sel`], and [`Group`] / [`Whole`] / [`Held`].
//!   - Verbs on [`World`]:
//!     - Read & decide: [`World::get`], `world.require(q, rej)?`, `world.ensure(cond, rej)?`,
//!       [`World::snapshot`].
//!     - Lock: [`World::lock`], [`World::lock_shared`], [`World::hold`].
//!     - Insert / upsert: [`World::insert`], [`World::insert_or_skip`], [`World::insert_or_same`],
//!       [`World::put`], [`World::insert_each`], [`World::put_each`], [`World::insert_into`],
//!       [`Group::replace_with`].
//!     - Update: [`World::update`] (`r.balance += amount` / `-=` applied at commit, `r.field.set(v)`).
//!     - Delete: [`World::delete`].
//!
//! ## What `#[deed]` and `#[deed_fn]` Rewrite
//!
//! Only these constructs of the function body are rewritten (preserving every source span); all
//! other Rust code is left untouched:
//!
//! | You write | Lowered to |
//! |---|---|
//! | `a == b`, `!=`, `<`, `<=`, `>`, `>=` | [`ops::eq`], [`ops::lt`], … (`bool` on plain values, lazy [`Cond`] on [`Val`]) |
//! | `!c` | [`ops::not`] |
//! | `a && b`, `a \|\| b` | [`ops::and`], [`ops::or`] |
//! | `if c { .. }`, `else if`, `match` guard | [`ops::decide`] (asked once at this line) |
//! | `match e`, `if let P = e`, `let P = e else` | [`ops::Scrutinee`] (asks once on `Val<Option<T>>`, `Val<Finite>`, tuples, request enums) |
//! | Value-position `if`/`else` & multi-arm `match` | [`ops::branch`] / [`ops::coalesce`] (heterogeneous `Val<T>` + plain `T` arms without closures) |
//! | `recv.method(None)` on builders & `Assign::set` | [`ops::SetterProbe`] (passes [`ops::NoneValue`] to Mithaq setters; `Option::None` to plain Rust) |
//! | `func(.., None)` on `#[opaque]` / `#[deed_fn]` calls | [`ops::CallProbe1`]..[`ops::CallProbe8`] (passes [`ops::NoneValue`] to Mithaq callees; `Option::None` to plain Rust) |
//! | `opt.unwrap_or(default)` | [`ops::unwrap_or`] (plain defaults like `.unwrap_or(0)` on `Option<Val<T>>`) |
//! | `.unwrap()`, `.expect(..)` | Compile-time error (use `world.require(..)?` or `.ok_or(..)?`) |
//!
//! ## Example
//!
//! ```
//! use mithaq::prelude::*;
//!
//! #[store(keeper = postgres)]
//! pub struct Bank;
//!
//! #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
//! pub struct AccountId(pub i64);
//!
//! #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
//! #[stored(arithmetic)]
//! pub struct Cents(pub i64);
//!
//! #[derive(Debug, PartialEq, Eq, Rejection)]
//! pub enum Refuse {
//!     NoAccount,
//!     Insufficient,
//! }
//!
//! #[kind(in = Bank, stored_as = "accounts")]
//! #[derive(Debug, Clone, PartialEq, Eq)]
//! pub struct Account {
//!     #[key]
//!     pub id: AccountId,
//!     pub balance: Cents,
//! }
//!
//! #[derive(Request)]
//! pub struct Withdraw {
//!     pub account: AccountId,
//!     pub amount: Cents,
//! }
//!
//! #[deed]
//! pub fn withdraw(world: &World<Bank>, req: Withdraw) -> Result<Cents, Refuse> {
//!     let acct = world.require(Account::key(req.account), Refuse::NoAccount)?;
//!     world.ensure(acct.balance >= req.amount, Refuse::Insufficient)?;
//!     world.update(acct, |a| a.balance -= req.amount);
//!     Ok(acct.balance - req.amount)
//! }
//!
//! app! {
//!     pub Bank {
//!         kinds: [Account],
//!         deeds: [withdraw],
//!     }
//! }
//! # fn main() {
//! #     let _ = Bank::catalog();
//! # }
//! ```

#![warn(missing_docs)]

pub(crate) mod answer;
pub(crate) mod arena_predicate;
mod bridge;
pub(crate) mod concrete;
pub(crate) mod effect;
mod handles;
mod items;
pub(crate) mod machine;
pub(crate) mod model;
pub mod ops;
pub(crate) mod outbox;
pub(crate) mod registry;
mod reply;
mod run;
mod schema;
pub(crate) mod snapshot;
mod stored;
mod sym;
pub(crate) mod table;
pub(crate) mod trace;
mod val;
pub(crate) mod values;
pub(crate) mod world;

#[cfg(test)]
mod api_tests;

// ---------------------------------------------------------------------------
// Curated Mithaq 0.2 author-facing crate root (`mithaq::*`)
// ---------------------------------------------------------------------------

pub use mithaq_macros::{
    app, deed, deed_fn, kind, message, opaque, store, Answer, Finite, Item, Rejection, Request,
    Stored,
};

pub use handles::{
    All, AsSel, Assign, Direct, ExclusiveLock, FreeTarget, Get, Group, Grouped, Held, KindView,
    LockMode, LockShared, Many, One, Owned, OwnedSel, Pinned, Query, Rec, Sel, SharedLock,
    SharedPinned, Target, Whole, WrittenAsAWhole,
};
pub use items::Items;
pub use model::Value;
pub use reply::{Answer, IntoSym, Out, Tree};
pub use run::{ensure, require, Filter};
pub use schema::{
    AppSchema, AppSpec, DeedOf, EachDeed, Field, FieldProvided, IndexSchema, IntoRecord, KeeperKind, KindKey,
    KindSchema, KindSpec, MessageKind, NewRecord, Outside, Promises, RefMode, RefSchema, ReferenceTarget,
    SetSpec, StoreDef, UniqueSchema,
};
pub use snapshot::{ReadStale, SNAPSHOT};
pub use stored::{Arithmetic, Date, FreshId, Instant, Ordered, Stored};
pub use sym::{HasSym, Item, List, OptSym, Req, Request, Slot, Sym};
pub use table::with_run;
pub use val::{lit, CaseVal, Cond, IntoOptVal, IntoVal, OptValExt, Val};
pub use values::Finite;
pub use world::{
    Arena, Deed, Folded, Isolation, IsolationError, IsolationViolation, Kind, KindOps, Named, Never,
    Record as FoldRecord, RefPolicy, Rejection, StoredBy, World,
};

/// Advanced outbox, saga, state-machine, pool, and fencing-relay hooks.
///
/// Each hook integrates with the same [`World`] that a `#[deed]` receives; a [`Rec`] exposes its
/// underlying record with [`Rec::record`] and a [`Val`] bridges with [`Val::into_field`].
pub mod hooks {
    pub use crate::arena_predicate::{ArenaPredicate, ArenaPredicateDef, PredicateTrust};
    pub use crate::machine::{
        no_state, Illegal, Joint, Machine, MachineState, Moves, StateMachine,
    };
    pub use crate::model::Absent;
    pub use crate::effect::{
        CancelFirst, CancelWins, Effect, Ends, GiveUp, HonoursDeadline, KeepAsking, MarkedIn, MayUndo,
        NoEnding, NothingToUndo, OncePerKey, Plan, Planned, TellsAfterDeadline, Unplanned, WaitsUnbounded,
    };
    #[allow(deprecated)]
    pub use crate::outbox::{
        AbsentForm, Compensated, CompensationUnder, Deadline, Ended, EndingUnder, EndingsUnder,
        ForwardRecovery, FromEnded, MarkWrite, NoMark, NotCompensated, NotUndetermined, Observed,
        OnRejection, EndedAs, OutboxEntry, StepWrite, Tombstone, Undeclared, UndeterminedUnder, Within,
    };
    pub use crate::values::{Date, Day, Duration, FieldName, Few, Int, Key, Raw, Text};
    pub use crate::world::{FenceRelay, Lift, Mark, Marked, Pool, PoolParts, TokenQueue};
    pub use mithaq_macros::{message, state_machine, state_of, Payload};
}

/// Commonly used Mithaq 0.2 author-facing types, traits, and macros.
///
/// ```rust,ignore
/// use mithaq::prelude::*;
/// ```
pub mod prelude {
    pub use crate::{
        app, deed, deed_fn, hooks, kind, lit, message, opaque, rec, store, Answer, AppSchema, AppSpec,
        Arithmetic, AsSel, Cond, Date, Deed, Field, Filter, Finite, FoldRecord, Folded, FreshId,
        Group, HasSym, Held, Instant, IntoOptVal, IntoRecord, IntoVal, Isolation, IsolationError,
        Item, Items, KeeperKind, Kind, KindKey, KindOps, KindSchema, KindSpec, List, MessageKind,
        Never, NewRecord, OptSym, OptValExt, Ordered, Out, OwnedSel, Query, Rec, Rejection, Req,
        Request, Sel, SetSpec, StoreDef, Stored, Sym, Val, Whole, World, Arena,
    };
}

/// Support for code generated by `#[deed]`, `#[deed_fn]`, `#[kind]`, `#[store]`, `app!`, and the
/// derives. Never part of the public API.
#[doc(hidden)]
pub mod support {
    pub use crate::answer::{answer_record, AnswerValue};
    pub use crate::handles::{enter_verbs, V2_SITE};
    pub use crate::model::{Atom, Expr, Value};
    pub use crate::outbox::{EndedProbe, NotFromEnded, SpecOf, ViaFromEnded};
    pub use crate::reply::{scalar_decode, scalar_tree};
    pub use crate::run::{decide, enter_part};
    pub use crate::schema::{
        by_key_parts, collect_builder_slots, delete_parts, insert_or_nothing_record, insert_record,
        put_record, set_on, set_or_insert_record,
    };
    pub use crate::sym::{
        join, next_input, opt_scalar_build, opt_scalar_flatten, opt_scalar_slots, opt_sym_build,
        opt_sym_flatten, opt_sym_items, opt_sym_slots,
    };
    pub use crate::trace::{ask, Tracing};
    pub use crate::val::{opaque_call, opaque_call_val, opaque_concrete_args};
    pub use crate::values::Ty;
    pub use crate::world::{
        key_of_rec, select, ByKey, Catalog, CatalogBuilder, CommitsIn, Constraint, ConstraintDef,
        DeedRequest, Free, FromRef, Ids, IntoKey, Isolation, KindInfo, Named, NoPrecondition,
        RecRef, Select, Site, SiteWrite, StoredBy, ToleratedAnomaly, World,
    };

    /// Asks which of `names` a request enum's tag is, once at the caller's line.
    #[track_caller]
    pub fn variant_of(tag: crate::Val<String>, names: &[&str]) -> usize {
        crate::trace::here(std::panic::Location::caller());
        let atom = Atom::Variant {
            e: tag.to_expr(),
            of: names.iter().map(|s| s.to_string()).collect(),
        };
        let known = atom.eval();
        crate::trace::ask(atom, known)
    }

    /// A request enum's variant data, read where the variant is not the one given: absent.
    pub fn absent() -> Value {
        Value::Null
    }
}

/// Internal macro codegen hooks for `hooks` (`#[message]`, `#[state_machine]`, `#[derive(Finite)]`,
/// `#[derive(Payload)]`). Never part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::answer::{answer_at, answer_record, AnswerField, AnswerValue, ANSWER};
    pub use crate::machine::{
        declare_joints, declare_machines, derive, fixed, in_group, in_state, Is, Machine,
        MachineState, MoveData, Moved, Named as MachineNamed, SelectIn, Shape, State, StateMachine,
        StateOf, V,
    };
    pub use crate::model::{Expr, Value};
    pub use crate::outbox::SpecOf;
    pub use crate::trace::Tracing;
    pub use crate::values::{
        opaque, Carries, Few, FieldValue, Instant, Item, MultiField, Payload, Plain, Raw, Remap,
        Stored, SumOf, Ty, Val as KitVal,
    };
    pub use crate::world::{
        __marked, __same_field, by_key, declare_dependent, declare_ids, declare_marked,
        declare_relays, delete, delete_all, delete_each, delete_where,
        few_valued, insert, insert_all, insert_or_nothing, key_of_rec, marked, outside_domain, put,
        register, replace_all, select, send, set_on, set_or_insert,
        set_or_insert_all, token_queue, whole, CommitsIn, Constraint, DeedRequest, Free,
        FromRef, Ids, KindInfo, MarkPolicy, OnMark, RecRef,
        Select, SetSpec, Site, SiteWrite, Source, StoredBy, ToleratedAnomaly,
        UNIQUE_KEY, UNSET,
    };
}

/// AST, tracer, and runtime inspection items for tooling (`mithaq-planner`, `mithaq-runtime`,
/// `mithaq-pg`, `mithaq-cli`).
#[allow(missing_docs)]
pub mod inspect {
    pub use crate::trace::{MAX_NESTED_SELECTIONS, NESTED_SELECTIONS};
    pub use crate::answer::{value_units, AnswerValue, ANSWER};
    pub use crate::arena_predicate::{ArenaPredicate, ArenaPredicateDef, PredicateTrust};
    pub use crate::concrete::{run_concrete, CSnap, ConcreteRun};
    pub use crate::machine::{
        declare_joints, declare_machines, fixed, joints, machines, Illegal, Is, Joint, Machine,
        Moves, State, StateMachine, ABSENT, V,
    };
    pub use crate::model::{
        bin_val, Absent, AggOp, Asked, Atom, BinOp, Branch, CallFn, CmpOp, Ending, Expr, Lit,
        LockRef, Outcome, Over, Party, PathModel, ReadRef, SelRef, Src, Step, Value, Write, W,
    };
    #[allow(deprecated)]
    pub use crate::outbox::{AbsentForm, OutboxEntry, SpecOf};
    pub use crate::registry::{with_registry, Registry};
    pub use crate::trace::{
        brief_atom, entered, key_text, prof_on, prof_take, quiet_panics, reached, run_once,
        sel_sig, set_mode, take_fold_records, unindexed, written_folds, written_sels, Concrete,
        Domain, FoldRun, Miss, Mode, Prof, RecVals, Run, Snapshot, Trace, Tracing, PROF, SOURCE,
    };
    pub use crate::values::{
        list_key, opaque, Date, Duration, Few, Field as KitField, FieldValue, Instant as KitInstant,
        Int, Key, List as KitList, Raw, Remap, Stored as KitStored, Text, Ty,
    };
    pub use crate::world::{
        aggregate_of, anomaly_for, check_constraint, count, declare_dependent,
        declare_ids, declare_ref_policy, declared_fold_fields, declared_id_sources, declared_ids,
        declared_ref_policies, dependent, derivable, fence_relay, fences,
        few_valued, fig, fold_sites, fold_view, is_marked, key_of_rec, kind_info, marked,
        misses_ahead, register, register_fig, relays, run_real, sel_ready, site_admits,
        token_queue, trace, trace_constraint, trace_paths, Answer as RunAnswer, Catalog,
        CatalogBuilder, CommitsIn, Compensation, Completion, Constraint, ConstraintDef,
        DeedEntry, DeedTrace, Dependent, Enforces, Fig, FromRef, Guarantee, Ids, Isolation,
        IsolationError, IsolationViolation, KindInfo, Mark, MarkPolicy, Named,
        NoPrecondition, OnMark, Preconditions, RealRun, RecRef, RefPolicy,
        Request as RawRequest, Site, SiteWrite, StoredBy, ToleratedAnomaly, ANSWERS_KIND,
        ANSWERS_LIFETIME_SECONDS, IDEMPOTENCY_KEY_FIELD, UNIQUE_KEY, UNSET,
    };
}

/// Helper macro for implementing [`Stored`] (and optionally [`Ordered`], [`Arithmetic`], and
/// left-hand [`ops::EqOp`]/[`ops::OrdOp`]) on single-field domain newtypes such as `RoomId(pub i64)`,
/// `Cents(pub i64)`, `BookingId(pub String)`, or `CreatedAt(pub Instant)`.
///
/// Prefer `#[derive(Stored)]` in application code; this macro is what the derive expands to.
///
/// ```
/// use mithaq::{self, Val};
///
/// #[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// pub struct RoomId(pub i64);
/// mithaq::stored_newtype!(RoomId(i64));
///
/// #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
/// pub struct Cents(pub i64);
/// mithaq::stored_newtype!(Cents(i64), arithmetic);
///
/// mithaq::with_run(|| {
///     let r: Val<RoomId> = mithaq::lit(RoomId(10));
///     let p: Val<Cents> = mithaq::lit(Cents(40));
///     let d: Val<Cents> = mithaq::lit(Cents(15));
///     assert_eq!((p - d).max(Cents(0)).concrete_value(), Some(Cents(25)));
///     assert_eq!(r.concrete_value(), Some(RoomId(10)));
/// });
/// ```
#[doc(hidden)]
#[macro_export]
macro_rules! stored_newtype {
    ($name:ident ( i64 )) => {
        impl $crate::Stored for $name {
            type Owned = $name;
            const TY: $crate::inspect::Ty = $crate::inspect::Ty::Int;

            fn to_value(&self) -> $crate::Value {
                $crate::Value::Int(self.0)
            }

            fn from_value(v: &$crate::Value) -> ::core::option::Option<$name> {
                v.as_int().map($name)
            }
        }

        impl $crate::ops::EqOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$name) -> $crate::Cond {
                self.equals(*rhs)
            }
            fn op_ne(&self, rhs: &$name) -> $crate::Cond {
                self.not_equals(*rhs)
            }
        }

        impl $crate::ops::EqOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).equals(*rhs)
            }
            fn op_ne(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).not_equals(*rhs)
            }
        }
    };
    ($name:ident ( i64 ), ordered) => {
        $crate::stored_newtype!($name(i64));
        impl $crate::Ordered for $name {}

        impl $crate::ops::OrdOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_lt(&self, rhs: &$name) -> $crate::Cond {
                self.less(*rhs)
            }
            fn op_le(&self, rhs: &$name) -> $crate::Cond {
                self.less_eq(*rhs)
            }
            fn op_gt(&self, rhs: &$name) -> $crate::Cond {
                self.greater(*rhs)
            }
            fn op_ge(&self, rhs: &$name) -> $crate::Cond {
                self.greater_eq(*rhs)
            }
        }

        impl $crate::ops::OrdOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_lt(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).less(*rhs)
            }
            fn op_le(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).less_eq(*rhs)
            }
            fn op_gt(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).greater(*rhs)
            }
            fn op_ge(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).greater_eq(*rhs)
            }
        }
    };
    ($name:ident ( i64 ), arithmetic) => {
        $crate::stored_newtype!($name(i64), ordered);
        impl $crate::Arithmetic for $name {}
    };
    ($name:ident ( Instant )) => {
        impl $crate::Stored for $name {
            type Owned = $name;
            const TY: $crate::inspect::Ty = $crate::inspect::Ty::Instant;

            fn to_value(&self) -> $crate::Value {
                $crate::Value::Int((self.0).0)
            }

            fn from_value(v: &$crate::Value) -> ::core::option::Option<$name> {
                v.as_int().map(|us| $name($crate::Instant(us)))
            }
        }

        impl $crate::Ordered for $name {}

        impl $crate::ops::EqOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$name) -> $crate::Cond {
                self.equals(*rhs)
            }
            fn op_ne(&self, rhs: &$name) -> $crate::Cond {
                self.not_equals(*rhs)
            }
        }

        impl $crate::ops::EqOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).equals(*rhs)
            }
            fn op_ne(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).not_equals(*rhs)
            }
        }

        impl $crate::ops::OrdOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_lt(&self, rhs: &$name) -> $crate::Cond {
                self.less(*rhs)
            }
            fn op_le(&self, rhs: &$name) -> $crate::Cond {
                self.less_eq(*rhs)
            }
            fn op_gt(&self, rhs: &$name) -> $crate::Cond {
                self.greater(*rhs)
            }
            fn op_ge(&self, rhs: &$name) -> $crate::Cond {
                self.greater_eq(*rhs)
            }
        }

        impl $crate::ops::OrdOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_lt(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).less(*rhs)
            }
            fn op_le(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).less_eq(*rhs)
            }
            fn op_gt(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).greater(*rhs)
            }
            fn op_ge(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).greater_eq(*rhs)
            }
        }
    };
    ($name:ident ( Date )) => {
        impl $crate::Stored for $name {
            type Owned = $name;
            const TY: $crate::inspect::Ty = $crate::inspect::Ty::Date;

            fn to_value(&self) -> $crate::Value {
                $crate::Value::Int((self.0).0)
            }

            fn from_value(v: &$crate::Value) -> ::core::option::Option<$name> {
                v.as_int().map(|us| $name($crate::Date(us)))
            }
        }

        impl $crate::Ordered for $name {}

        impl $crate::ops::EqOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$name) -> $crate::Cond {
                self.equals(*rhs)
            }
            fn op_ne(&self, rhs: &$name) -> $crate::Cond {
                self.not_equals(*rhs)
            }
        }

        impl $crate::ops::EqOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).equals(*rhs)
            }
            fn op_ne(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).not_equals(*rhs)
            }
        }

        impl $crate::ops::OrdOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_lt(&self, rhs: &$name) -> $crate::Cond {
                self.less(*rhs)
            }
            fn op_le(&self, rhs: &$name) -> $crate::Cond {
                self.less_eq(*rhs)
            }
            fn op_gt(&self, rhs: &$name) -> $crate::Cond {
                self.greater(*rhs)
            }
            fn op_ge(&self, rhs: &$name) -> $crate::Cond {
                self.greater_eq(*rhs)
            }
        }

        impl $crate::ops::OrdOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_lt(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).less(*rhs)
            }
            fn op_le(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).less_eq(*rhs)
            }
            fn op_gt(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).greater(*rhs)
            }
            fn op_ge(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::lit(*self).greater_eq(*rhs)
            }
        }
    };
    ($name:ident ( String )) => {
        $crate::stored_newtype!(@string $name, $crate::inspect::Ty::Text);
    };
    ($name:ident ( String ), key) => {
        $crate::stored_newtype!(@string $name, $crate::inspect::Ty::Key);
    };
    (@string $name:ident, $ty:expr) => {
        impl $crate::Stored for $name {
            type Owned = $name;
            const TY: $crate::inspect::Ty = $ty;

            fn to_value(&self) -> $crate::Value {
                $crate::Value::Text(self.0.clone())
            }

            fn from_value(v: &$crate::Value) -> ::core::option::Option<$name> {
                match v {
                    $crate::Value::Text(s) => ::core::option::Option::Some($name(s.clone())),
                    _ => ::core::option::Option::None,
                }
            }
        }

        impl $crate::ops::EqOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$name) -> $crate::Cond {
                self.equals($crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(rhs),
                )))
            }
            fn op_ne(&self, rhs: &$name) -> $crate::Cond {
                self.not_equals($crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(rhs),
                )))
            }
        }

        impl $crate::ops::EqOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(self),
                ))
                .equals(*rhs)
            }
            fn op_ne(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(self),
                ))
                .not_equals(*rhs)
            }
        }
    };
    ($name:ident ( uuid: $inner:ty )) => {
        impl $crate::Stored for $name {
            type Owned = $name;
            const TY: $crate::inspect::Ty = $crate::inspect::Ty::Key;

            fn to_value(&self) -> $crate::Value {
                <$inner as $crate::Stored>::to_value(&self.0)
            }

            fn from_value(v: &$crate::Value) -> ::core::option::Option<$name> {
                <$inner as $crate::Stored>::from_value(v).map($name)
            }
        }

        impl $crate::ops::EqOp<$name> for $crate::Val<$name> {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$name) -> $crate::Cond {
                self.equals($crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(rhs),
                )))
            }
            fn op_ne(&self, rhs: &$name) -> $crate::Cond {
                self.not_equals($crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(rhs),
                )))
            }
        }

        impl $crate::ops::EqOp<$crate::Val<$name>> for $name {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(self),
                ))
                .equals(*rhs)
            }
            fn op_ne(&self, rhs: &$crate::Val<$name>) -> $crate::Cond {
                $crate::Val::<$name>::from_expr($crate::inspect::Expr::Lit(
                    $crate::Stored::to_value(self),
                ))
                .not_equals(*rhs)
            }
        }
    };
}

/// A stored scalar's impls: its symbolic twin `Val<T>`, one request input, one answer value.
/// Written by `#[derive(Stored)]` and `#[derive(Finite)]`.
#[doc(hidden)]
#[macro_export]
macro_rules! mithaq_scalar {
    ($t:ty) => {
        impl $crate::HasSym for $t {
            type Sym = $crate::Val<$t>;
            type OptSym = $crate::Val<::core::option::Option<$t>>;
        }
        impl $crate::Request for $t {
            fn slots(name: &str, out: &mut ::std::vec::Vec<$crate::Slot>) {
                out.push($crate::Slot {
                    name: name.to_string(),
                    ty: <$t as $crate::Stored>::TY,
                    domain: <$t as $crate::Stored>::domain(),
                    logged: false,
                });
            }
            fn flatten(&self, out: &mut ::std::vec::Vec<$crate::Value>) {
                out.push($crate::Stored::to_value(self));
            }
            fn build(
                src: &mut dyn ::core::iter::Iterator<Item = $crate::support::Expr>,
            ) -> $crate::Val<$t> {
                $crate::Val::from_expr($crate::support::next_input(src))
            }
            fn opt_slots(name: &str, out: &mut ::std::vec::Vec<$crate::Slot>) {
                $crate::support::opt_scalar_slots::<$t>(name, out);
            }
            fn opt_flatten(opt: &::core::option::Option<$t>, out: &mut ::std::vec::Vec<$crate::Value>) {
                $crate::support::opt_scalar_flatten(opt, out);
            }
            fn opt_build(
                src: &mut dyn ::core::iter::Iterator<Item = $crate::support::Expr>,
            ) -> $crate::Val<::core::option::Option<$t>> {
                $crate::support::opt_scalar_build::<$t>(src)
            }
        }
        impl $crate::Answer for $t {
            fn tree(v: &$crate::Val<$t>) -> $crate::Tree {
                $crate::support::scalar_tree(v)
            }
            fn decode(t: &$crate::Tree) -> ::core::option::Option<$t> {
                $crate::support::scalar_decode(t)
            }
        }
        impl $crate::Item for $t {}
    };
}

/// `==` / `!=` between a stored value and its `Val` (a `#[derive(Finite)]` enum's variant:
/// `status == Status::Open`). Written by `#[derive(Finite)]`.
#[doc(hidden)]
#[macro_export]
macro_rules! mithaq_eq_plain {
    ($t:ty) => {
        impl $crate::ops::EqOp<$t> for $crate::Val<$t> {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$t) -> $crate::Cond {
                self.equals($crate::lit(::core::clone::Clone::clone(rhs)))
            }
            fn op_ne(&self, rhs: &$t) -> $crate::Cond {
                self.not_equals($crate::lit(::core::clone::Clone::clone(rhs)))
            }
        }
        impl $crate::ops::EqOp<$crate::Val<$t>> for $t {
            type Output = $crate::Cond;
            fn op_eq(&self, rhs: &$crate::Val<$t>) -> $crate::Cond {
                $crate::lit(::core::clone::Clone::clone(self)).equals(*rhs)
            }
            fn op_ne(&self, rhs: &$crate::Val<$t>) -> $crate::Cond {
                $crate::lit(::core::clone::Clone::clone(self)).not_equals(*rhs)
            }
        }
    };
}
