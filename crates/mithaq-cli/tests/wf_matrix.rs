//! Pairwise lock interactions on one kind, each a small catalog of two or three deeds: a holder of
//! the kind (an exclusive group lock, a shared group lock, a lock by key), a writer of it (writes at
//! records a group lock found, a bulk update, an insert per item of a list, one insert), and a third
//! deed (a shared reader, an optimistic writer, a second bulk writer). Every catalog's single and
//! whole designs break none of the checker's structural lock rules (the planner's `wf_check`
//! mirror), and, where `mithaq-check` is built, no design or control of it is refused
//! `WellFormedness` (`M0100`). Verdicts of the other rules are not asserted here: a pair may be
//! refused for a race it really has.

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

#[store(keeper = postgres)]
pub struct Shop;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct PieceId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct OwnerId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct TallyId(pub String);

#[kind(in = Shop, stored_as = "pieces", ids = fresh)]
pub struct Piece {
    #[key]
    pub id: PieceId,
    #[group]
    pub owner: OwnerId,
    pub pos: i64,
    pub price: i64,
}

#[kind(in = Shop, stored_as = "tallies", ids = fresh)]
pub struct Tally {
    #[key]
    pub id: TallyId,
    pub value: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Gone,
}

#[derive(Request)]
pub struct OfOwner {
    pub owner: OwnerId,
    pub tally: TallyId,
}

#[derive(Request)]
pub struct OfPiece {
    pub piece: PieceId,
    pub tally: TallyId,
}

#[derive(Request)]
pub struct Bound {
    pub min: i64,
}

#[derive(Request)]
pub struct Bump {
    pub owner: OwnerId,
}

#[derive(Item)]
pub struct NewPiece {
    pub piece: PieceId,
    pub pos: i64,
}

#[derive(Request)]
pub struct AddPieces {
    pub owner: OwnerId,
    pub pieces: Vec<NewPiece>,
}

#[derive(Request)]
pub struct AddPiece {
    pub piece: PieceId,
    pub owner: OwnerId,
    pub pos: i64,
}

#[derive(Request)]
pub struct SetPrice {
    pub piece: PieceId,
    pub price: i64,
}

/// Holder: an owner's pieces, counted under the owner's exclusive group lock.
#[deed]
pub fn hold_group(world: &World<Shop>, req: OfOwner) -> Result<(), Refuse> {
    let own = world.lock(Piece::group(req.owner));
    world.insert(Tally::new().id(req.tally).value(own.len()));
    Ok(())
}

/// Holder, and the shared reader: an owner's pieces, counted under a shared group lock.
#[deed]
pub fn hold_group_shared(world: &World<Shop>, req: OfOwner) -> Result<(), Refuse> {
    let own = world.lock_shared(Piece::group(req.owner));
    world.insert(Tally::new().id(req.tally).value(own.len()));
    Ok(())
}

/// Holder: one piece's price, under its lock by key.
#[deed]
pub fn hold_key(world: &World<Shop>, req: OfPiece) -> Result<(), Refuse> {
    let p = world.lock(Piece::key(req.piece)).ok_or(Refuse::Gone)?;
    world.insert(Tally::new().id(req.tally).value(p.price));
    Ok(())
}

/// Writer: the first and the last piece of an owner by position, written where the group lock
/// found them (each a carried key).
#[deed]
pub fn bump_ends(world: &World<Shop>, req: Bump) -> Result<(), Refuse> {
    let own = world.lock(Piece::group(req.owner));
    let low = own.all().first_by(Piece::pos).ok_or(Refuse::Gone)?;
    let high = own.all().last_by(Piece::pos).ok_or(Refuse::Gone)?;
    world.update(low, |p| p.price += 1);
    world.update(high, |p| p.price += 1);
    Ok(())
}

/// Writer: a bulk update over every owner's pieces.
#[deed]
pub fn raise_floor(world: &World<Shop>, req: Bound) -> Result<(), Refuse> {
    world.update(Piece::filter(|p| p.price < req.min), |p| p.price.set(req.min));
    Ok(())
}

/// The second bulk writer: a bulk update of another field.
#[deed]
pub fn shift_down(world: &World<Shop>, req: Bound) -> Result<(), Refuse> {
    world.update(Piece::filter(|p| p.pos > req.min), |p| p.pos -= 1);
    Ok(())
}

/// Writer: one insert per item of a list.
#[deed]
pub fn add_pieces(world: &World<Shop>, req: AddPieces) -> Result<(), Refuse> {
    world.insert_each(req.pieces, |n| Piece::new().id(n.piece).owner(req.owner).pos(n.pos).price(0));
    Ok(())
}

/// Writer: one insert.
#[deed]
pub fn add_piece(world: &World<Shop>, req: AddPiece) -> Result<(), Refuse> {
    world.insert(Piece::new().id(req.piece).owner(req.owner).pos(req.pos).price(0));
    Ok(())
}

/// The optimistic writer: a piece's price set by key, no lock asked.
#[deed]
pub fn set_price(world: &World<Shop>, req: SetPrice) -> Result<(), Refuse> {
    let p = world.require(Piece::key(req.piece), Refuse::Gone)?;
    world.update(p, |x| x.price.set(req.price));
    Ok(())
}

app! {
    pub Shop {
        kinds: [Piece, Tally],
        deeds: [hold_group, hold_group_shared, hold_key, bump_ends, raise_floor, shift_down, add_pieces, add_piece, set_price],
    }
}

type Add = fn(mithaq::inspect::CatalogBuilder) -> mithaq::inspect::CatalogBuilder;

macro_rules! deeds {
    ($($d:ident),*) => { &[$((|b| b.deed::<$d>()) as Add),*] };
}

/// `(name, deeds)`: every holder beside every writer once, the third deed in turn.
const CASES: &[(&str, &[Add])] = &[
    ("group x carried + reader", deeds!(hold_group, bump_ends, hold_group_shared)),
    ("group x bulk + optimistic", deeds!(hold_group, raise_floor, set_price)),
    ("group x each-insert + bulk", deeds!(hold_group, add_pieces, shift_down)),
    ("group x insert + reader", deeds!(hold_group, add_piece, hold_group_shared)),
    ("shared x carried + optimistic", deeds!(hold_group_shared, bump_ends, set_price)),
    ("shared x bulk + bulk", deeds!(hold_group_shared, raise_floor, shift_down)),
    ("shared x each-insert + optimistic", deeds!(hold_group_shared, add_pieces, set_price)),
    ("shared x insert + bulk", deeds!(hold_group_shared, add_piece, shift_down)),
    ("key x carried + bulk", deeds!(hold_key, bump_ends, shift_down)),
    ("key x bulk + reader", deeds!(hold_key, raise_floor, hold_group_shared)),
    ("key x each-insert + reader", deeds!(hold_key, add_pieces, hold_group_shared)),
    ("key x insert + optimistic", deeds!(hold_key, add_piece, set_price)),
    ("carried x bulk", deeds!(bump_ends, raise_floor)),
    ("carried x bulk + bulk", deeds!(bump_ends, raise_floor, shift_down)),
    ("carried x each-insert + optimistic", deeds!(bump_ends, add_pieces, set_price)),
    ("group x key x bulk", deeds!(hold_group, hold_key, raise_floor)),
    ("group x carried x insert", deeds!(hold_group, bump_ends, add_piece)),
    ("every deed", deeds!(hold_group, hold_group_shared, hold_key, bump_ends, raise_floor, shift_down, add_pieces, add_piece, set_price)),
];

fn catalog(adds: &[Add]) -> mithaq::inspect::Catalog {
    let mut b = mithaq::inspect::Catalog::builder().kind::<Piece>().kind::<Tally>();
    for add in adds {
        b = add(b);
    }
    b.build()
}

/// The planner's mirror of the structural rules finds nothing in any whole design.
#[test]
fn every_pair_exports_well_formed_designs() {
    let dep = Shop::deployment();
    let mut bad = Vec::new();
    for (name, adds) in CASES {
        let cat = catalog(adds);
        cat.with_registry(|| {
            let (traces, ix) = mithaq_planner::export::trace_and_index(&cat, &dep);
            let mut designs = Vec::new();
            match mithaq_planner::export::export_whole(&ix, &dep, &traces) {
                Ok((d, _)) => designs.push(("whole".to_string(), d)),
                Err(e) => bad.push(format!("{name}: whole does not export: {e:?}")),
            }
            for (id, d) in designs {
                let v = mithaq_planner::export::wf_check::violations(&d);
                if !v.is_empty() {
                    bad.push(format!("{name}: {id}: {v:?}"));
                }
            }
        });
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// `mithaq-check` refuses no design or control of any pair `WellFormedness`.
#[test]
fn the_checker_finds_every_pair_well_formed() {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return;
    };
    let dep = Shop::deployment();
    let mut bad = Vec::new();
    for (name, adds) in CASES {
        let cat = catalog(adds);
        let x = cat.with_registry(|| mithaq_cli::export(&cat, &dep)).unwrap_or_else(|e| panic!("{name}: export: {e:?}"));
        for (part, text) in [("whole", &x.whole), ("controls", &x.controls)] {
            for a in mithaq_cli::check_batch(&checker, text).expect("mithaq-check runs") {
                for r in a["refusals"].as_array().into_iter().flatten().filter(|r| r["rule"] == "WellFormedness") {
                    bad.push(format!("{name}: {part} {}: {}", a["id"], r["lack"]));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}
