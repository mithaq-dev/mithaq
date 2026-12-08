//! Run-scoped thread-local value table backing [`Val`](crate::Val).
//!
//! Every [`Val<T>`](crate::Val) holds a compact `u32` slot index into the active run's table.
//! Pushing a trace or concrete frame (`trace::run_planned`, `trace::run_once`, or [`with_run`])
//! enters a fresh scope; popping it truncates the table back to the outer scope's length and
//! retires the scope's generation id. In debug builds, dereferencing a `Val` whose scope is no
//! longer live panics immediately with a clear diagnostic instead of silently reading another
//! run's slot.

use std::cell::RefCell;

use crate::model::Expr;

struct Table {
    values: Vec<Expr>,
    /// The records a [`Rec`](super::Rec) handle names, by slot.
    recs: Vec<crate::world::RecRef>,
    #[cfg(debug_assertions)]
    live_scopes: Vec<u32>,
    #[cfg(debug_assertions)]
    next_scope: u32,
}

impl Table {
    const fn new() -> Self {
        Self {
            values: Vec::new(),
            recs: Vec::new(),
            #[cfg(debug_assertions)]
            live_scopes: Vec::new(),
            #[cfg(debug_assertions)]
            next_scope: 1,
        }
    }
}

thread_local! {
    static TABLE: RefCell<Table> = const { RefCell::new(Table::new()) };
}

/// RAII guard for a run-scoped value-table frame.
pub(crate) struct ScopeGuard {
    saved_len: usize,
    saved_recs: usize,
    #[cfg(debug_assertions)]
    scope_id: u32,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        TABLE.with(|t| {
            let mut t = t.borrow_mut();
            t.values.truncate(self.saved_len);
            t.recs.truncate(self.saved_recs);
            #[cfg(debug_assertions)]
            {
                let popped = t.live_scopes.pop();
                debug_assert_eq!(
                    popped,
                    Some(self.scope_id),
                    "mithaq value-table scopes must exit in LIFO order"
                );
            }
        });
    }
}

/// Saved value-table state across [`crate::trace::aside`].
pub(crate) struct AsideState {
    values: Vec<Expr>,
    recs: Vec<crate::world::RecRef>,
    #[cfg(debug_assertions)]
    live_scopes: Vec<u32>,
}

/// Enters a new run scope (nested scopes inherit outer slots and truncate their own on drop).
pub(crate) fn enter_scope() -> ScopeGuard {
    TABLE.with(|t| {
        #[allow(unused_mut)]
        let mut t = t.borrow_mut();
        let saved_len = t.values.len();
        let saved_recs = t.recs.len();
        #[cfg(debug_assertions)]
        let scope_id = {
            let id = t.next_scope;
            t.next_scope = id.wrapping_add(1);
            if t.next_scope == 0 {
                t.next_scope = 1;
            }
            t.live_scopes.push(id);
            id
        };
        ScopeGuard {
            saved_len,
            saved_recs,
            #[cfg(debug_assertions)]
            scope_id,
        }
    })
}

/// Swaps out the current thread-local value table for an isolated [`crate::trace::aside`] trace.
pub(crate) fn save_aside() -> AsideState {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        AsideState {
            values: std::mem::take(&mut t.values),
            recs: std::mem::take(&mut t.recs),
            #[cfg(debug_assertions)]
            live_scopes: std::mem::take(&mut t.live_scopes),
        }
    })
}

/// Restores the value table saved by [`save_aside`].
pub(crate) fn restore_aside(state: AsideState) {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        t.values = state.values;
        t.recs = state.recs;
        #[cfg(debug_assertions)]
        {
            t.live_scopes = state.live_scopes;
        }
    });
}

/// Allocates an [`Expr`] in the active run scope and returns `(slot, debug_scope)`.
pub(crate) fn alloc(expr: Expr) -> (u32, u32) {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        #[cfg(debug_assertions)]
        let scope = *t.live_scopes.last().unwrap_or_else(|| {
            panic!(
                "mithaq::Val created outside an active deed run; \
                 run deeds through the tracer/runtime or wrap standalone tests in `mithaq::with_run(...)`"
            )
        });
        #[cfg(not(debug_assertions))]
        let scope = 0;

        let slot = u32::try_from(t.values.len()).expect("mithaq value table overflow (u32)");
        t.values.push(expr);
        (slot, scope)
    })
}

/// Keeps a record for a [`Rec`](super::Rec) handle in the active run scope; returns `(slot, debug_scope)`.
pub(crate) fn alloc_rec(r: crate::world::RecRef) -> (u32, u32) {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        #[cfg(debug_assertions)]
        let scope = *t.live_scopes.last().unwrap_or_else(|| {
            panic!(
                "mithaq::Rec created outside an active deed run; \
                 run deeds through the tracer/runtime or wrap standalone tests in `mithaq::with_run(...)`"
            )
        });
        #[cfg(not(debug_assertions))]
        let scope = 0;

        let slot = u32::try_from(t.recs.len()).expect("mithaq record table overflow (u32)");
        t.recs.push(r);
        (slot, scope)
    })
}

/// Verifies a [`Rec`](super::Rec) handle's `scope` is still active in debug builds.
#[cfg(debug_assertions)]
pub(crate) fn check_rec_scope(scope: u32) {
    TABLE.with(|t| {
        let t = t.borrow();
        if !t.live_scopes.contains(&scope) {
            panic!(
                "mithaq::Rec used outside the run that read it \
                 (rec scope #{scope}, active scopes: {:?}); \
                 do not store `Rec<K>` across runs or past the end of a deed",
                t.live_scopes
            );
        }
    });
}

/// The record a [`Rec`](super::Rec) handle names, verifying `scope` is still active in debug builds.
pub(crate) fn get_rec(slot: u32, #[allow(unused_variables)] scope: u32) -> crate::world::RecRef {
    TABLE.with(|t| {
        let t = t.borrow();
        #[cfg(debug_assertions)]
        {
            if !t.live_scopes.contains(&scope) {
                panic!(
                    "mithaq::Rec used outside the run that read it \
                     (rec scope #{scope}, active scopes: {:?}); \
                     do not store `Rec<K>` across runs or past the end of a deed",
                    t.live_scopes
                );
            }
        }
        t.recs
            .get(slot as usize)
            .cloned()
            .expect("mithaq::Rec used outside the run that read it")
    })
}

/// Reads the [`Expr`] stored at `slot`, verifying `scope` is still active in debug builds.
pub(crate) fn get(slot: u32, #[allow(unused_variables)] scope: u32) -> Expr {
    TABLE.with(|t| {
        let t = t.borrow();
        #[cfg(debug_assertions)]
        {
            if !t.live_scopes.contains(&scope) {
                panic!(
                    "mithaq::Val used outside the run that created it \
                     (val scope #{scope}, active scopes: {:?}); \
                     do not store `Val<T>` across runs or past the end of a deed",
                    t.live_scopes
                );
            }
        }
        t.values
            .get(slot as usize)
            .expect("mithaq::Val slot out of bounds (value escaped its run)")
            .clone()
    })
}

/// Non-panicking lookup used only by [`std::fmt::Debug`] so formatting a stale `Val` never
/// double-panics.
pub(crate) fn try_get(slot: u32, #[allow(unused_variables)] scope: u32) -> Option<Expr> {
    TABLE.with(|t| {
        let t = t.borrow();
        #[cfg(debug_assertions)]
        if !t.live_scopes.contains(&scope) {
            return None;
        }
        t.values.get(slot as usize).cloned()
    })
}

/// Runs `f` inside a fresh run-scoped value table.
///
/// Deed tracing (`trace::explore`) and concrete/real execution (`trace::run_once`) open a value
/// table scope automatically. Use `with_run` in standalone unit tests or helper scripts that
/// manipulate [`Val`](crate::Val) outside a full deed execution.
pub fn with_run<R>(f: impl FnOnce() -> R) -> R {
    let _guard = enter_scope();
    f()
}
