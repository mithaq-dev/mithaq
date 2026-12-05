//! Isolated metadata registry and thread-local scoping for `mithaq`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use crate::machine::{Joint, Machine};
use crate::world::{Dependent, FenceDecl, Fig, Ids, KindInfo, RefPolicy, TokenRelay};

#[derive(Default)]
struct RegistryInner {
    kinds: Mutex<HashMap<&'static str, &'static KindInfo>>,
    ids: Mutex<HashMap<&'static str, Ids>>,
    ref_policies: Mutex<Vec<RefPolicy>>,
    figs: Mutex<BTreeMap<String, Fig>>,
    fold_fields: Mutex<HashMap<String, BTreeSet<String>>>,
    staged: Mutex<Vec<Dependent>>,
    relays: Mutex<Vec<TokenRelay>>,
    fences: Mutex<Vec<FenceDecl>>,
    marked: Mutex<BTreeSet<&'static str>>,
    machines: Mutex<Vec<Machine>>,
    joints: Mutex<Vec<Joint>>,
    list_keys: Mutex<BTreeMap<String, Option<String>>>,
}

/// Isolated metadata registry holding all kind, id-source, figure, fold, relay, fence, mark,
/// state-machine, joint, and list-key declarations for a single [`Catalog`](crate::inspect::Catalog).
///
/// Use [`Registry::new`] + [`with_registry`] (or [`Catalog::builder`](crate::inspect::Catalog::builder))
/// to isolate independent catalogs in the same process. Callers that do not install a scoped
/// registry fall back to [`Registry::global`].
#[derive(Clone, Default)]
pub struct Registry {
    inner: Arc<RegistryInner>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("kinds", &self.inner.kinds.lock().map(|m| m.len()).unwrap_or(0))
            .finish_non_exhaustive()
    }
}

static GLOBAL: OnceLock<Registry> = OnceLock::new();

thread_local! {
    static ACTIVE: RefCell<Option<Registry>> = const { RefCell::new(None) };
}

impl Registry {
    /// Creates a new, empty, isolated [`Registry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the process-wide fallback [`Registry`] used when no scoped registry is active.
    pub fn global() -> &'static Registry {
        GLOBAL.get_or_init(Registry::new)
    }

    /// Returns the currently active thread-local [`Registry`], or a clone of [`Registry::global`]
    /// if no scoped registry is installed on the current thread.
    pub fn active() -> Registry {
        active_registry()
    }

    pub(crate) fn register_kind(&self, info: &'static KindInfo) {
        self.inner.kinds.lock().unwrap().insert(info.name, info);
    }

    pub(crate) fn kind_info(&self, name: &str) -> Option<&'static KindInfo> {
        self.inner.kinds.lock().unwrap().get(name).copied()
    }

    pub(crate) fn declare_ids(&self, name: &'static str, ids: Ids) {
        self.inner.ids.lock().unwrap().insert(name, ids);
    }

    pub(crate) fn declared_ids(&self, name: &str) -> Option<Ids> {
        self.inner.ids.lock().unwrap().get(name).copied()
    }

    pub(crate) fn declared_id_sources(&self) -> Vec<(&'static str, Ids)> {
        let mut v: Vec<_> = self
            .inner
            .ids
            .lock()
            .unwrap()
            .iter()
            .map(|(k, i)| (*k, *i))
            .collect();
        v.sort();
        v
    }

    pub(crate) fn declare_ref_policy(&self, policy: RefPolicy) {
        let mut v = self.inner.ref_policies.lock().unwrap();
        if !v.contains(&policy) {
            v.push(policy);
        }
    }

    pub(crate) fn declared_ref_policies(&self) -> Vec<RefPolicy> {
        self.inner.ref_policies.lock().unwrap().clone()
    }

    pub(crate) fn insert_fig(&self, name: String, fig: Fig) -> Option<Fig> {
        self.inner.figs.lock().unwrap().insert(name, fig)
    }

    pub(crate) fn fig(&self, name: &str) -> Option<Fig> {
        self.inner.figs.lock().unwrap().get(name).cloned()
    }

    pub(crate) fn declare_fold_fields(&self, site: &str, read: &[String]) {
        if let Ok(mut m) = self.inner.fold_fields.lock() {
            m.entry(site.to_string()).or_default().extend(read.iter().cloned());
        }
    }

    pub(crate) fn declared_fold_fields(&self, site: &str) -> Option<BTreeSet<String>> {
        self.inner
            .fold_fields
            .lock()
            .ok()
            .and_then(|m| m.get(site).cloned())
    }

    pub(crate) fn fold_sites(&self) -> Vec<(String, Vec<String>)> {
        self.inner
            .fold_fields
            .lock()
            .ok()
            .map(|m| {
                m.iter()
                    .map(|(s, f)| (s.clone(), f.iter().cloned().collect()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn declare_dependent(&self, s: &[Dependent]) {
        let mut v = self.inner.staged.lock().unwrap();
        for x in s {
            if !v.contains(x) {
                v.push(x.clone());
            }
        }
    }

    pub(crate) fn dependent(&self) -> Vec<Dependent> {
        self.inner.staged.lock().unwrap().clone()
    }

    pub(crate) fn declare_relays(&self, s: &[TokenRelay]) {
        let mut v = self.inner.relays.lock().unwrap();
        for x in s {
            if !v.contains(x) {
                v.push(x.clone());
            }
        }
    }

    pub(crate) fn relays(&self) -> Vec<TokenRelay> {
        self.inner.relays.lock().unwrap().clone()
    }

    pub(crate) fn declare_fence(&self, d: FenceDecl) {
        let mut v = self.inner.fences.lock().unwrap();
        if !v.contains(&d) {
            v.push(d);
        }
    }

    pub(crate) fn fences(&self) -> Vec<FenceDecl> {
        self.inner.fences.lock().unwrap().clone()
    }

    pub(crate) fn declare_marked(&self, kinds: &[&'static str]) {
        self.inner.marked.lock().unwrap().extend(kinds.iter().copied());
    }

    pub(crate) fn is_marked(&self, kind: &str) -> bool {
        self.inner.marked.lock().unwrap().contains(kind)
    }

    pub(crate) fn declare_machines(&self, ms: &[Machine]) {
        let mut v = self.inner.machines.lock().unwrap();
        for m in ms {
            if !v.iter().any(|x| x.name == m.name) {
                v.push(*m);
            }
        }
    }

    pub(crate) fn machines(&self) -> Vec<Machine> {
        self.inner.machines.lock().unwrap().clone()
    }

    pub(crate) fn declare_joints(&self, js: &[Joint]) {
        let mut v = self.inner.joints.lock().unwrap();
        for j in js {
            if !v.iter().any(|x| x.name == j.name) {
                v.push(*j);
            }
        }
    }

    pub(crate) fn joints(&self) -> Vec<Joint> {
        self.inner.joints.lock().unwrap().clone()
    }

    pub(crate) fn record_list_key(&self, list: &str, field: &str) {
        let mut m = self.inner.list_keys.lock().unwrap_or_else(|e| e.into_inner());
        let e = m.entry(list.to_string()).or_insert_with(|| Some(field.to_string()));
        if e.as_deref() != Some(field) {
            *e = None;
        }
    }

    pub(crate) fn list_key(&self, name: &str) -> Option<String> {
        self.inner
            .list_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
            .flatten()
    }
}

/// Runs `f` with `reg` installed as the active thread-local [`Registry`], restoring the previous
/// registry on return or unwind.
pub fn with_registry<R>(reg: &Registry, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<Registry>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            ACTIVE.with(|a| *a.borrow_mut() = prev);
        }
    }
    let prev = ACTIVE.with(|a| a.borrow_mut().replace(reg.clone()));
    let _guard = Guard(prev);
    f()
}

/// Returns the active thread-local [`Registry`], or a clone of [`Registry::global`] if none is
/// installed on the current thread.
pub(crate) fn active_registry() -> Registry {
    ACTIVE
        .with(|a| a.borrow().clone())
        .unwrap_or_else(|| Registry::global().clone())
}
