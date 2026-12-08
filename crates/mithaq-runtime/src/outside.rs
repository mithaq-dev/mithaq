//! Outside stores: the adapters of the stores an effect writes to (a payment gateway, an object
//! store), registered by the arena their store declares.
//!
//! The store is declared in the deed crate, with what it promises:
//!
//! ```ignore
//! #[store(keeper = gateway, once_per_key, readable)]
//! pub struct Payments;
//! ```
//!
//! An adapter implements [`OutsideStore`] for it (`type Arena = Payments`) and is given to the
//! application at startup (`Shop::connect(pool).with(gateway).await?`). The application refuses to
//! start when a kind's arena has no adapter, or when an adapter's [`OutsideStore::offer`] lacks a
//! property its store's declaration promises ([`Outsides::check`]).
//!
//! # Reads
//!
//! A deed's read of one record by its key (`world.require(File::key(k), ..)`) asks the adapter
//! for that record alone ([`OutsideStore::read`]): one request to the store, such as an object
//! store's `HEAD`. A selection (`world.query(..)`) still asks for the whole listing
//! ([`OutsideStore::records`]) and filters it here: its cost grows with everything the store holds,
//! so a deed over a large store reads by key. `read` defaults to a search of `records`, so an
//! adapter that only lists keeps working.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use mithaq::inspect::{KindInfo, Value};
use mithaq::Arena;
use mithaq_planner::Offer;

use crate::Memory;

/// One write an outside store makes under its key. It may be asked again with the same key after
/// silence.
///
/// `deadline`: the instant (the runtime's clock, µs) at and after which the store must not make
/// the write for the first time. The relay names it for an effect planned `give_up_after(d)`: the
/// row's `opened_at + d`; every other landing names none. A store offering `honours_deadline`
/// refuses a first commit from that instant (`Rejected("PastDeadline: ..")`), and still answers
/// `Landed` to a resend of a write it made before.
#[derive(Clone, Debug, PartialEq)]
pub enum Landing {
    /// Insert the record `values` of `kind`, keyed by `key`.
    Insert { kind: String, key: Vec<(String, Value)>, values: Vec<(String, Value)>, deadline: Option<i64> },
    /// Delete the record of `kind` at `key`.
    Delete { kind: String, key: Vec<(String, Value)>, deadline: Option<i64> },
    /// Replace the record of `kind` at `key` with `values`. With a `version`, only while the
    /// stored record is at that version (the version the deed read); else whatever is there.
    Replace { kind: String, key: Vec<(String, Value)>, values: Vec<(String, Value)>, version: Option<String>, deadline: Option<i64> },
    /// Cancel the step of `kind` at `key`, for an effect planned `cancel_first()`: sent after the
    /// step's silence, and again after the cancel's own. A store offering `cancel_wins` answers
    /// `Landed` where the cancel stands (the step is not made, and a later create with this key is
    /// refused), again to a repeated cancel; `Rejected` only where the step was made first.
    Cancel { kind: String, key: Vec<(String, Value)> },
}

impl Landing {
    /// The value of `field` (an insert's field, or a key field).
    pub fn get(&self, field: &str) -> Option<&Value> {
        let (key, values) = match self {
            Landing::Insert { key, values, .. } | Landing::Replace { key, values, .. } => (key, &values[..]),
            Landing::Delete { key, .. } | Landing::Cancel { key, .. } => (key, &[][..]),
        };
        values.iter().chain(key).find(|(f, _)| f == field).map(|(_, v)| v)
    }

    /// The instant from which the store must not make this write for the first time, if any.
    pub fn deadline(&self) -> Option<i64> {
        match self {
            Landing::Insert { deadline, .. } | Landing::Delete { deadline, .. } | Landing::Replace { deadline, .. } => *deadline,
            Landing::Cancel { .. } => None,
        }
    }

    /// The key as one text (its first field): what an outside store keys by.
    pub fn key_text(&self) -> Option<String> {
        let (Landing::Insert { key, .. } | Landing::Delete { key, .. } | Landing::Replace { key, .. } | Landing::Cancel { key, .. }) = self;
        match key.first().map(|(_, v)| v) {
            Some(Value::Text(t)) => Some(t.clone()),
            Some(Value::Int(n)) => Some(n.to_string()),
            _ => None,
        }
    }
}

/// What an outside store answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The write is made (or was made before, under the same key).
    Landed,
    /// The store definitely refused it, and why.
    Rejected(String),
    /// No answer: a timeout or a lost response. The write may or may not be made.
    Silence,
}

/// The adapter of an outside store.
pub trait OutsideStore: Send + Sync + 'static {
    /// The store it keeps, as declared with `#[store]`.
    type Arena: Arena;
    /// What it really does. It must give every property its store's declaration promises.
    fn offer(&self) -> Offer;
    /// Make one write under its key; called again with the same key after silence. `now` is the
    /// runtime's clock, in microseconds. A [`Landing::Cancel`] comes only to a store offering
    /// `cancel_wins`.
    fn land(&self, write: Landing, now: i64) -> impl Future<Output = Answer> + Send;
    /// Every record it holds now, for a deed's reads of its arena. None where it is not readable.
    /// `Err`: no answer (the request fails, and may be run again).
    fn records(&self, _now: i64) -> impl Future<Output = Result<Memory, String>> + Send {
        async { Ok(Memory::default()) }
    }
    /// The record of `kind` at `key`, as its fields, or `None` where the store holds none: a deed's
    /// read by key. `Err`: no answer (the request fails, and may be run again). The default
    /// searches [`OutsideStore::records`]; an adapter whose store reads one record cheaply
    /// overrides it.
    fn read(&self, kind: &str, key: &[(String, Value)], now: i64) -> impl Future<Output = Result<Option<Fields>, String>> + Send {
        async move { Ok(self.records(now).await?.find(kind, key).map(|r| r.iter().map(|(f, v)| (f.clone(), v.clone())).collect())) }
    }
    /// The longest [`OutsideStore::land`] takes before it answers (silence included), where the
    /// adapter bounds it itself (`mithaq-objects`: `answering_within`). The relay refuses to start
    /// where this is not shorter than its send timeout ([`Outsides::check_send_timeout`]), and
    /// never starts a send it could not wait this long for. `None` (the default): no bound of its
    /// own; the relay's send timeout cuts it.
    fn answers_within(&self) -> Option<Duration> {
        None
    }
}

/// One record's fields, as an adapter reads it.
pub type Fields = Vec<(String, Value)>;

/// A record read by an adapter, as the runtime holds it.
pub fn as_rec(fields: Fields) -> mithaq::inspect::RecVals {
    std::rc::Rc::new(fields.into_iter().collect())
}

/// The future of [`Adapter::read`].
pub type Read<'a> = Pin<Box<dyn Future<Output = Result<Option<Fields>, String>> + Send + 'a>>;

/// An [`OutsideStore`] as the runtime holds it, whatever its arena.
pub trait Adapter: Send + Sync {
    /// [`OutsideStore::offer`].
    fn offer(&self) -> Offer;
    /// [`OutsideStore::land`].
    fn land(&self, write: Landing, now: i64) -> Pin<Box<dyn Future<Output = Answer> + Send + '_>>;
    /// [`OutsideStore::records`].
    fn records(&self, now: i64) -> Pin<Box<dyn Future<Output = Result<Memory, String>> + Send + '_>>;
    /// [`OutsideStore::read`].
    fn read<'a>(&'a self, kind: &'a str, key: &'a [(String, Value)], now: i64) -> Read<'a>;
    /// [`OutsideStore::answers_within`].
    fn answers_within(&self) -> Option<Duration>;
}

impl<S: OutsideStore> Adapter for S {
    fn offer(&self) -> Offer {
        OutsideStore::offer(self)
    }
    fn land(&self, write: Landing, now: i64) -> Pin<Box<dyn Future<Output = Answer> + Send + '_>> {
        Box::pin(OutsideStore::land(self, write, now))
    }
    fn records(&self, now: i64) -> Pin<Box<dyn Future<Output = Result<Memory, String>> + Send + '_>> {
        Box::pin(OutsideStore::records(self, now))
    }
    fn read<'a>(&'a self, kind: &'a str, key: &'a [(String, Value)], now: i64) -> Read<'a> {
        Box::pin(OutsideStore::read(self, kind, key, now))
    }
    fn answers_within(&self) -> Option<Duration> {
        OutsideStore::answers_within(self)
    }
}

/// The adapters an application started with, by the arena each keeps.
#[derive(Clone, Default)]
pub struct Outsides {
    by_arena: BTreeMap<&'static str, (&'static str, Arc<dyn Adapter>)>,
}

impl Outsides {
    /// Adds `store` as the adapter of its arena (replacing one given before).
    pub fn with<S: OutsideStore>(mut self, store: S) -> Self {
        self.by_arena.insert(<S::Arena as Arena>::NAME, (std::any::type_name::<S>(), Arc::new(store)));
        self
    }

    /// The adapter of `arena`.
    pub fn get(&self, arena: &str) -> Result<&dyn Adapter, String> {
        self.by_arena.get(arena).map(|(_, a)| &**a).ok_or_else(|| format!("no adapter keeps the arena `{arena}`"))
    }

    /// Refuses to start a relay whose send timeout is `send`, with a plain message, where an
    /// adapter declares it may answer only after it ([`OutsideStore::answers_within`] `>= send`):
    /// such an answer would come after the relay took the send as silence.
    pub fn check_send_timeout(&self, send: Duration) -> Result<(), String> {
        for (arena, (name, a)) in &self.by_arena {
            if let Some(b) = a.answers_within().filter(|b| *b >= send) {
                return Err(format!("the adapter `{name}` of `{arena}` may answer after {b:?}, which is not shorter than the relay's send timeout of {send:?}: declare a shorter bound in the adapter, or hold rows longer (`Relay::holding`)"));
            }
        }
        Ok(())
    }

    /// Refuses to start, with a plain message, where a kind of `kinds` is kept in an outside store
    /// with no adapter, or where an adapter's offer lacks a property its store promises.
    pub fn check(&self, kinds: &[&'static KindInfo]) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        for k in kinds {
            let Some(o) = k.outside else { continue };
            if !seen.insert(k.arena) {
                continue;
            }
            let Some((name, a)) = self.by_arena.get(k.arena) else {
                return Err(format!("the kind `{}` is kept in the outside store `{}`, and no adapter keeps it: start the application `.with(..)` an adapter whose `Arena` is `{}`", k.name, k.arena, k.arena));
            };
            let lacks = mithaq_planner::lacks(o.promises, &a.offer());
            if !lacks.is_empty() {
                return Err(format!(
                    "the adapter `{name}` keeps `{}`, which is declared `{}`, but its offer does not give `{}`",
                    k.arena,
                    o.promises.names().join(", "),
                    lacks.join(", ")
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[mithaq::store(keeper = gateway, once_per_key)]
    pub struct Slow;

    /// An adapter that declares the bound it answers within.
    struct Bounded(Duration);
    impl OutsideStore for Bounded {
        type Arena = Slow;
        fn offer(&self) -> Offer {
            mithaq_planner::promised(mithaq::Promises { once_per_key: true, ..Default::default() })
        }
        async fn land(&self, _write: Landing, _now: i64) -> Answer {
            Answer::Silence
        }
        fn answers_within(&self) -> Option<Duration> {
            Some(self.0)
        }
    }

    #[test]
    fn an_adapter_answering_no_sooner_than_the_send_timeout_is_refused() {
        let send = Duration::from_secs(25);
        assert_eq!(Outsides::default().with(Bounded(Duration::from_secs(10))).check_send_timeout(send), Ok(()));
        let e = Outsides::default().with(Bounded(send)).check_send_timeout(send).unwrap_err();
        assert!(e.contains("may answer after 25s, which is not shorter than the relay's send timeout of 25s"), "{e}");
        assert!(Outsides::default().with(Bounded(Duration::from_secs(40))).check_send_timeout(send).is_err());
    }
}
