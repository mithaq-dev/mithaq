//! Two outside stores as in-memory fakes that fail on purpose, by seed: test adapters
//! ([`Fake`], an [`OutsideStore`]) for a store the application declares.
//!
//! - `Gateway` (a payment gateway): charges keyed by an idempotency key (our payment id).
//! - `ObjectStore` (an object store): files written once. It can delay a delete (the file is
//!   still served meanwhile), fail it, or lose the response of a delete that succeeded.
//!
//! ```ignore
//! #[store(keeper = gateway, once_per_key, readable)] pub struct Payments;
//! let gateway = Fake::<Payments, _>::new(Gateway::new(seed, GatewayFaults::default()));
//! ```

use crate::{rec, Memory};
use mithaq::inspect::Value;
use std::collections::BTreeMap;

/// A small seeded generator (xorshift64*).
#[derive(Clone)]
pub struct Rng(pub u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn chance(&mut self, p: f64) -> bool {
        ((self.next() >> 11) as f64 / ((1u64 << 53) as f64)) < p
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

pub const MIN: i64 = 60_000_000;

/// The gateway's failure modes.
#[derive(Clone, Debug)]
pub struct GatewayFaults {
    pub lose_response: f64,
    pub dup_callback: f64,
    pub late_callback: f64,
    pub pending: f64,
    pub decline: f64,
    pub lose_refund_response: f64,
}

impl Default for GatewayFaults {
    fn default() -> Self {
        GatewayFaults { lose_response: 0.15, dup_callback: 0.2, late_callback: 0.15, pending: 0.15, decline: 0.1, lose_refund_response: 0.2 }
    }
}

#[derive(Clone, Debug)]
pub struct ChargeState {
    pub amount: i64,
    pub status: &'static str,
    pub ripe_at: Option<i64>,
    pub refunds_applied: u32,
    pub early: bool,
}

#[derive(Clone, Debug)]
pub struct Callback {
    pub payment: String,
    pub word: &'static str,
    pub amount: i64,
}

#[derive(Default, Debug, Clone)]
pub struct GatewayCounts {
    pub charges: u32,
    pub lost_responses: u32,
    pub dup_callbacks: u32,
    pub late_callbacks: u32,
    pub early_callbacks: u32,
    pub pendings: u32,
    pub declines: u32,
    pub refunds: u32,
    pub refund_repeats: u32,
    pub refused_unpaid: u32,
    pub lost_refund_responses: u32,
    pub callbacks_sent: u32,
    /// charges refused because their request's deadline had come (`PastDeadline`)
    pub past_deadline: u32,
    /// cancels that stood (`cancel_wins`)
    pub cancels: u32,
    /// charges refused because a cancel by their key came first (`Cancelled`)
    pub refused_cancelled: u32,
}

/// (store conformance) Cloned to restore a test world's provider as it stood.
#[derive(Clone)]
pub struct Gateway {
    pub rng: Rng,
    pub faults: GatewayFaults,
    pub charges: BTreeMap<String, ChargeState>,
    pub queue: Vec<(i64, Callback)>,
    pub n: GatewayCounts,
    /// A slow gateway, where `Some(t)`: a charge request is received and its answer lost, and the
    /// gateway tries to commit it `t` µs later, refusing it then if its deadline came.
    pub hold_us: Option<i64>,
    /// The requests received and not yet committed: payment, amount, when the gateway commits
    /// it, and the request's deadline.
    pub held: Vec<(String, i64, i64, Option<i64>)>,
    /// The keys a cancel stands on: a charge with one is never made (`cancel_wins`).
    pub cancelled: std::collections::BTreeSet<String>,
}

impl Gateway {
    pub fn new(seed: u64, faults: GatewayFaults) -> Gateway {
        Gateway { rng: Rng::new(seed ^ 0x6a7e), faults, charges: BTreeMap::new(), queue: vec![], n: GatewayCounts::default(), hold_us: None, held: vec![], cancelled: Default::default() }
    }

    /// A charge request under `deadline`: no first commit from that instant on (`PastDeadline`); a
    /// charge made before answers its status. Held (`hold_us`) where the gateway is slow.
    pub fn charge(&mut self, payment: &str, amount: i64, now: i64, deadline: Option<i64>) -> Result<&'static str, &'static str> {
        self.ripen(now);
        if !self.charges.contains_key(payment) {
            if self.cancelled.contains(payment) {
                self.n.refused_cancelled += 1;
                return Err("Cancelled");
            }
            if deadline.is_some_and(|d| now >= d) {
                self.n.past_deadline += 1;
                return Err("PastDeadline");
            }
            if let Some(t) = self.hold_us {
                if !self.held.iter().any(|h| h.0 == payment) {
                    self.held.push((payment.into(), amount, now + t, deadline));
                }
                self.n.lost_responses += 1;
                return Err("lost");
            }
        }
        self.pay(payment, amount, now, false)
    }

    fn send(&mut self, now: i64, payment: &str, word: &'static str, amount: i64, early: bool) {
        let cb = Callback { payment: payment.into(), word, amount };
        let late = self.rng.chance(self.faults.late_callback);
        if early {
            self.n.early_callbacks += 1;
            self.queue.push((now, cb.clone()));
        }
        if late {
            self.n.late_callbacks += 1;
        }
        let due = if late { now + 90 * MIN } else { now };
        self.queue.push((due, cb.clone()));
        if self.rng.chance(self.faults.dup_callback) {
            self.n.dup_callbacks += 1;
            self.queue.push((due + MIN, cb));
        }
    }

    /// The client pays (a charge under the payment id). `early`: before our record landed.
    pub fn pay(&mut self, payment: &str, amount: i64, now: i64, early: bool) -> Result<&'static str, &'static str> {
        self.ripen(now);
        if let Some(c) = self.charges.get(payment) {
            return Ok(c.status);
        }
        self.n.charges += 1;
        let status = if self.rng.chance(self.faults.decline) {
            self.n.declines += 1;
            "failed"
        } else if self.rng.chance(self.faults.pending) {
            self.n.pendings += 1;
            "pending"
        } else {
            "paid"
        };
        let ripe_at = (status == "pending").then(|| now + (5 + self.rng.below(15) as i64) * MIN);
        self.charges.insert(payment.into(), ChargeState { amount, status, ripe_at, refunds_applied: 0, early });
        if status != "pending" {
            self.send(now, payment, status, amount, early);
        }
        if self.rng.chance(self.faults.lose_response) {
            self.n.lost_responses += 1;
            return Err("lost");
        }
        Ok(status)
    }

    /// Held requests whose time came are committed, or refused where their deadline came first;
    /// pending charges whose time came are paid (and their callbacks sent).
    pub fn ripen(&mut self, now: i64) {
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held).into_iter().partition(|h| h.2 <= now);
        self.held = rest;
        for (payment, amount, at, deadline) in due {
            if deadline.is_some_and(|d| at >= d) {
                self.n.past_deadline += 1;
            } else if self.cancelled.contains(&payment) {
                self.n.refused_cancelled += 1;
            } else if !self.charges.contains_key(&payment) {
                let _ = self.pay(&payment, amount, at, false);
            }
        }
        let ripe: Vec<String> = self.charges.iter().filter(|(_, c)| c.status == "pending" && c.ripe_at.is_some_and(|t| t <= now)).map(|(k, _)| k.clone()).collect();
        for k in ripe {
            let c = self.charges.get_mut(&k).unwrap();
            c.status = "paid";
            let amount = c.amount;
            self.send(now, &k, "paid", amount, false);
        }
    }

    /// A cancel by the key (`cancel_wins`): it stands where no charge is made yet, and refuses
    /// every later charge with the key, a held one included; `Err` where the charge came first.
    pub fn cancel(&mut self, payment: &str, now: i64) -> Result<(), &'static str> {
        self.ripen(now);
        if self.charges.contains_key(payment) {
            return Err("AlreadyMade");
        }
        if self.cancelled.insert(payment.into()) {
            self.n.cancels += 1;
        }
        Ok(())
    }

    pub fn due(&mut self, now: i64) -> Vec<Callback> {
        self.ripen(now);
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queue).into_iter().partition(|(t, _)| *t <= now);
        self.queue = rest;
        self.n.callbacks_sent += due.len() as u32;
        due.into_iter().map(|(_, c)| c).collect()
    }

    pub fn idle(&self) -> bool {
        self.queue.is_empty() && self.held.is_empty() && !self.charges.values().any(|c| c.status == "pending")
    }

    /// Refund a charge, once per key; a charge not paid is refused.
    pub fn refund(&mut self, payment: &str, now: i64) -> Result<(), &'static str> {
        self.ripen(now);
        let lose = self.rng.chance(self.faults.lose_refund_response);
        let Some(c) = self.charges.get_mut(payment) else {
            self.n.refused_unpaid += 1;
            return Err("no such charge");
        };
        match c.status {
            "refunded" => {
                self.n.refund_repeats += 1;
                Ok(())
            }
            "paid" => {
                c.status = "refunded";
                c.refunds_applied += 1;
                self.n.refunds += 1;
                if lose {
                    self.n.lost_refund_responses += 1;
                    Err("lost")
                } else {
                    Ok(())
                }
            }
            _ => {
                self.n.refused_unpaid += 1;
                Err("not paid")
            }
        }
    }

    /// The charges, as records of the kind `Charge`.
    pub fn records(&mut self, now: i64) -> Memory {
        self.ripen(now);
        let mut m = Memory::default();
        for (k, c) in &self.charges {
            m.put("Charge", rec(&[("payment", Value::Text(k.clone())), ("amount", Value::Int(c.amount)), ("status", Value::Text(c.status.into()))]));
        }
        m.recs.entry("Charge".into()).or_default();
        m
    }
}

/// The object store's failure modes (probabilities per delete).
#[derive(Clone, Debug)]
pub struct MediaFaults {
    pub delay: f64,
    pub fail: f64,
    pub lose: f64,
}

impl Default for MediaFaults {
    fn default() -> Self {
        MediaFaults { delay: 0.25, fail: 0.2, lose: 0.15 }
    }
}

#[derive(Clone, Debug)]
pub struct Object {
    pub size: i64,
    pub head: String,
    pub written_at: i64,
    /// Raised by each write of the object: what a replace naming a version compares.
    pub version: u64,
}

#[derive(Default, Debug, Clone)]
pub struct MediaCounts {
    pub puts: u32,
    pub overwrites_refused: u32,
    pub overwritten: u32,
    /// replaces refused: the object was not at the version named
    pub version_mismatches: u32,
    pub deletes: u32,
    pub delayed: u32,
    pub failed: u32,
    pub lost: u32,
    pub reads_while_deleting: u32,
    /// reads served (a listing or a file by key, one per request round)
    pub reads: u32,
}

/// (store conformance) Cloned to restore a test world's files as they stood.
#[derive(Clone)]
pub struct ObjectStore {
    pub rng: Rng,
    pub faults: MediaFaults,
    pub files: BTreeMap<String, Object>,
    pub deleting: BTreeMap<String, i64>,
    pub n: MediaCounts,
}

impl ObjectStore {
    pub fn new(seed: u64, faults: MediaFaults) -> ObjectStore {
        ObjectStore { rng: Rng::new(seed ^ 0x3ed1a), faults, files: BTreeMap::new(), deleting: BTreeMap::new(), n: MediaCounts::default() }
    }

    pub fn tick(&mut self, now: i64) {
        let due: Vec<String> = self.deleting.iter().filter(|(_, t)| **t <= now).map(|(k, _)| k.clone()).collect();
        for k in due {
            self.deleting.remove(&k);
            self.files.remove(&k);
        }
    }

    /// Written once: a put over an existing key is refused.
    pub fn put(&mut self, key: &str, size: i64, head: &str, now: i64) -> Result<(), &'static str> {
        self.tick(now);
        if self.files.contains_key(key) {
            self.n.overwrites_refused += 1;
            return Err("exists");
        }
        self.n.puts += 1;
        self.files.insert(key.into(), Object { size, head: head.into(), written_at: now, version: 1 });
        Ok(())
    }

    /// Replaces the object at `key`, or writes it where none is. With a `version`, only while the
    /// object is at that version (`If-Match`): refused `VersionMismatch` otherwise, an absent
    /// object included.
    pub fn replace(&mut self, key: &str, version: Option<&str>, size: i64, head: &str, now: i64) -> Result<(), &'static str> {
        self.tick(now);
        let held = self.files.get(key).map(|o| o.version);
        if let Some(v) = version {
            if held.map(|h| h.to_string()).as_deref() != Some(v) {
                self.n.version_mismatches += 1;
                return Err("VersionMismatch");
            }
        }
        self.n.overwritten += u32::from(held.is_some());
        self.n.puts += u32::from(held.is_none());
        self.files.insert(key.into(), Object { size, head: head.into(), written_at: now, version: held.unwrap_or(0) + 1 });
        Ok(())
    }

    pub fn delete(&mut self, key: &str, now: i64) -> Result<(), &'static str> {
        self.tick(now);
        if self.rng.chance(self.faults.fail) {
            self.n.failed += 1;
            return Err("delete failed");
        }
        self.n.deletes += 1;
        if self.rng.chance(self.faults.delay) && self.files.contains_key(key) {
            self.n.delayed += 1;
            self.deleting.entry(key.into()).or_insert(now + 3 * MIN);
            return Ok(());
        }
        self.files.remove(key);
        self.deleting.remove(key);
        if self.rng.chance(self.faults.lose) {
            self.n.lost += 1;
            return Err("response lost");
        }
        Ok(())
    }

    /// The files, as records of the kind `File`; a file being deleted is still served (each one
    /// counted in `reads_while_deleting`).
    pub fn records(&mut self, now: i64) -> Memory {
        self.tick(now);
        self.n.reads += 1;
        self.n.reads_while_deleting += self.deleting.keys().filter(|k| self.files.contains_key(*k)).count() as u32;
        let mut m = Memory::default();
        for (k, o) in &self.files {
            m.put("File", rec(&[("key", Value::Text(k.clone())), ("size", Value::Int(o.size)), ("head", Value::Text(o.head.clone())), ("written_at", Value::Int(o.written_at)), ("version", Value::Text(o.version.to_string()))]));
        }
        m.recs.entry("File".into()).or_default();
        m
    }
}

impl ObjectStore {
    /// The object store's profile: its requests counted by kind, no plans.
    pub fn profile(&self) -> crate::store::Profiled {
        let n = &self.n;
        let requests = [("put", n.puts), ("put refused (exists)", n.overwrites_refused), ("replace", n.overwritten), ("replace refused (version)", n.version_mismatches), ("delete", n.deletes), ("delete failed", n.failed), ("read", n.reads)];
        crate::store::Profiled { store: "object store fake".into(), can: crate::store::Profiling::Counts, statements: vec![], requests: requests.iter().map(|(k, v)| (k.to_string(), *v as u64)).collect(), notes: vec![] }
    }
}

impl Gateway {
    /// The gateway fake reports nothing.
    pub fn profile(&self) -> crate::store::Profiled {
        crate::store::Profiled::none("gateway fake")
    }
}

// ---------------------------------------------------------------- the fakes' offers

use mithaq_planner::{Keeper, Offer};

/// An object store: one write per message; an object is written once (a put over an existing key
/// is refused) and a replace may name the version it read (`If-Match`); a listing is readable. Its
/// offer is a store declared `written_once, readable, version_match`.
pub fn objects() -> Keeper {
    let offer = mithaq_planner::promised(mithaq::Promises { written_once: true, readable: true, version_match: true, ..Default::default() });
    Keeper { name: "objects (in memory)", offer, tables: BTreeMap::new(), view: None }
}

/// The payment gateway: one write per message, made idempotent by its key; no locks; a charge's
/// status is readable; a request naming a deadline is not made for the first time from it on; a
/// cancel by the key refuses a later charge. Its offer is a store declared
/// `once_per_key, readable, honours_deadline, cancel_wins`.
pub fn gateway() -> Keeper {
    let offer: Offer = mithaq_planner::promised(mithaq::Promises { once_per_key: true, readable: true, honours_deadline: true, cancel_wins: true, ..Default::default() });
    Keeper { name: "gateway (in memory)", offer, tables: BTreeMap::new(), view: None }
}

// ---------------------------------------------------------------- the fakes as adapters

use crate::outside::{Answer, Landing, OutsideStore};
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

/// A fake (`Gateway`, `ObjectStore`) as the adapter of the store `A`. Clones share the fake: a
/// test keeps one to look at what the store holds and counted.
pub struct Fake<A, F> {
    /// The fake itself.
    pub store: Arc<Mutex<F>>,
    at: PhantomData<fn() -> A>,
}

impl<A, F> Fake<A, F> {
    /// `fake` as the adapter of `A`.
    pub fn new(fake: F) -> Self {
        Fake { store: Arc::new(Mutex::new(fake)), at: PhantomData }
    }
}

impl<A, F> Clone for Fake<A, F> {
    fn clone(&self) -> Self {
        Fake { store: self.store.clone(), at: PhantomData }
    }
}

/// A fake's `Err` word as an answer: a lost response is silence, anything else a refusal.
fn answer(r: Result<(), &'static str>) -> Answer {
    match r {
        Ok(()) => Answer::Landed,
        Err("lost" | "response lost") => Answer::Silence,
        Err(e) => Answer::Rejected(e.into()),
    }
}

/// A refusal of a first commit at `now`, from the deadline on.
fn past(deadline: Option<i64>, now: i64) -> Answer {
    Answer::Rejected(format!("PastDeadline: the request's deadline {} µs came by {now} µs", deadline.unwrap_or(now)))
}

/// The gateway: an insert is a charge under the key (its `amount`), a delete its refund, a cancel
/// a cancel by the key. A landing's deadline is honoured: no first charge or refund from it on
/// (`PastDeadline`); a cancel that stood refuses a later charge (`Cancelled`).
impl<A: mithaq::Arena> OutsideStore for Fake<A, Gateway> {
    type Arena = A;
    fn offer(&self) -> Offer {
        gateway().offer
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        let Some(key) = write.key_text() else { return Answer::Rejected("a write with no key".into()) };
        let mut g = self.store.lock().unwrap();
        match &write {
            Landing::Insert { .. } => {
                let amount = match write.get("amount") {
                    Some(Value::Int(n)) => *n,
                    _ => 0,
                };
                match g.charge(&key, amount, now, write.deadline()) {
                    Ok("failed") => Answer::Rejected("declined".into()),
                    Ok(_) => Answer::Landed,
                    Err("PastDeadline") => past(write.deadline(), now),
                    Err("Cancelled") => Answer::Rejected("Cancelled: a cancel by the key came first".into()),
                    Err(e) => answer(Err(e)),
                }
            }
            Landing::Delete { deadline: Some(d), .. } if now >= *d && g.charges.get(&key).is_none_or(|c| c.status != "refunded") => {
                g.n.past_deadline += 1;
                past(Some(*d), now)
            }
            Landing::Delete { .. } => answer(g.refund(&key, now)),
            Landing::Replace { .. } => Answer::Rejected("a charge is not replaced".into()),
            Landing::Cancel { .. } => match g.cancel(&key, now) {
                Ok(()) => Answer::Landed,
                Err(e) => Answer::Rejected(e.into()),
            },
        }
    }
    async fn records(&self, now: i64) -> Result<Memory, String> {
        Ok(self.store.lock().unwrap().records(now))
    }
}

/// The object store: an insert is a put under the key (its `size` and `head`), a replace an
/// overwrite (only at the version it names, where it names one), a delete a delete.
impl<A: mithaq::Arena> OutsideStore for Fake<A, ObjectStore> {
    type Arena = A;
    fn offer(&self) -> Offer {
        objects().offer
    }
    async fn land(&self, write: Landing, now: i64) -> Answer {
        let Some(key) = write.key_text() else { return Answer::Rejected("a write with no key".into()) };
        let mut o = self.store.lock().unwrap();
        match &write {
            Landing::Insert { .. } => {
                let size = match write.get("size") {
                    Some(Value::Int(n)) => *n,
                    _ => 0,
                };
                let head = match write.get("head") {
                    Some(Value::Text(t)) => t.clone(),
                    _ => String::new(),
                };
                answer(o.put(&key, size, &head, now))
            }
            Landing::Replace { version, .. } => {
                let size = match write.get("size") {
                    Some(Value::Int(n)) => *n,
                    _ => 0,
                };
                let head = match write.get("head") {
                    Some(Value::Text(t)) => t.clone(),
                    _ => String::new(),
                };
                answer(o.replace(&key, version.as_deref(), size, &head, now))
            }
            Landing::Delete { .. } => answer(o.delete(&key, now)),
            // never sent: an object store offers no `cancel_wins`; silence is never an answer
            Landing::Cancel { .. } => Answer::Silence,
        }
    }
    async fn records(&self, now: i64) -> Result<Memory, String> {
        Ok(self.store.lock().unwrap().records(now))
    }
}
