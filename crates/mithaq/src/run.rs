//! What a 0.2 `#[deed]` and `#[deed_fn]` run on: site-keyed decisions ([`ensure`], [`require`]),
//! selections by a condition ([`Filter`]), and the runner the attribute generates a deed's
//! `decide_req` from.

use std::panic::Location;

use crate::world::{Deed, Kind, Query, Site, World};

use crate::reply::{Answer, Out};
use crate::ops::DecideOp;
use crate::sym::{Req, Request, Sym};

/// The name a site-keyed decision is listed under: its file, line and column.
fn site_label(l: &Location) -> String {
    crate::trace::site_text(l)
}

/// `world.ensure(cond, rejection)?` in a `#[deed]` or `#[deed_fn]` (the attribute writes this
/// call, with `cond` as the closure): the condition is evaluated and asked at this line, and the
/// deed is refused with `rejection` where it does not hold. The decision is named by its place in
/// the source; every question the condition asks (its reads too) is the decision's. No
/// precondition enum.
#[track_caller]
pub fn ensure<D: Deed, C: DecideOp, E>(world: &World<D>, cond: impl FnOnce() -> C, rejection: E) -> Result<(), E> {
    let _ = world;
    let at = Location::caller();
    crate::trace::here(at);
    if crate::trace::precondition(&site_label(at), || {
        let c = cond();
        c.op_decide_at(at)
    }) {
        Ok(())
    } else {
        Err(rejection)
    }
}

/// `world.require(K::key(..), rejection)?` in a `#[deed]` or `#[deed_fn]` (the attribute
/// writes this call, with the query as the closure): the record, or the deed refused with
/// `rejection` where it is absent. The decision is named by its place in the source.
#[track_caller]
pub fn require<D: Deed, R, Q: Query<Out = Option<R>>, E>(world: &World<D>, q: impl FnOnce() -> Q, rejection: E) -> Result<R, E> {
    let at = Location::caller();
    crate::trace::here(at);
    crate::trace::precondition(&site_label(at), || {
        let query = q();
        world.read_at(query, at)
    })
    .ok_or(rejection)
}

/// A selection by a condition: `Booking::filter(|b| b.room_id == req.room && b.day == req.day)`.
/// The closure returns a [`Cond`](crate::Cond) (or a `bool`); it is asked once per record.
pub trait Filter: Kind {
    /// The records of this kind for which `pred` holds.
    #[track_caller]
    fn filter<C: DecideOp>(pred: impl Fn(&Self::Rec) -> C) -> crate::handles::Query<Self, crate::handles::Many> {
        let at = Location::caller();
        crate::handles::Query::many(crate::world::select_at::<Self>(at, move |r| pred(r).op_decide_at(at)))
    }
}

impl<K: Kind> Filter for K {}

/// Notes a `#[deed_fn]`'s write sites when it is entered while tracing (the attribute writes
/// this call): the deed that called it then lists them, with no list of its parts written anywhere.
pub fn enter_part<D>(world: &World<D>, part: &str, sites: &'static [Site]) {
    world.__enter(part);
    crate::trace::discover(sites);
}

/// The runner a `#[deed]` function's generated `decide_req` calls: the request's symbolic twin
/// built inside the run, the body run against the deed's world, the symbolic answer recorded.
pub fn decide<D, R, A>(
    req: &Req<R>,
    body: impl FnOnce(&World<D>, Sym<R>) -> Result<Sym<A>, D::Rejection>,
) -> Result<Out<A>, D::Rejection>
where
    D: Deed<Req = Req<R>, Answer = Out<A>>,
    R: Request + 'static,
    A: Answer,
{
    let world = World::<D>::new();
    let r = body(&world, req.sym()).map(|a| Out::of(&a));
    if let Ok(a) = &r {
        let f = D::FILE.rsplit_once("src/").map(|(_, r)| r).unwrap_or(D::FILE);
        let at = if D::LINE > 0 { format!("{f}:{}", D::LINE) } else { f.to_string() };
        crate::answer::note_answer(a, &at);
    }
    r
}
