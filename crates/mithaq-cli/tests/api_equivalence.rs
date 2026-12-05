//! Two spellings of one thing get one verdict: each pair below is the same deed written two ways
//! (or the same shape over two keys), exported in its own catalog beside the same other deeds, and
//! judged by `mithaq-check`. The answers must agree deed by deed and control by control, with no
//! `WellFormedness` refusal (`M0100`) and no lock left out of the IR but for a documented reason.
//!
//! The pairs:
//! 1. `world.delete(sel)` and `sel.for_each(|r| world.delete(r))`, on a group the deed locks,
//!    inside a branch.
//! 2. `world.insert_each(sel, ..)` and `sel.for_each(|r| world.insert(..))`: a child per record.
//! 3. `world.lock(K::group(v))` then an insert alone, and the same with a read of the group.
//! 4. `world.require(K::key(..))` per item of a request list, by a single-field key and by a
//!    composite key: the record compared with the item, and a field of it copied into a write.
//! 5. `world.snapshot(K::filter(..))` used in a decision, as a written `.len()`, and as `.any(..)`
//!    per item of a request list, in a catalog that writes the kind and in one that does not.
//! 6. Pairs 1 and 2 beside a holder of the whole kind (`world.lock(K::all())`).
//!
//! A pair that cannot agree yet is named `KNOWN LIMIT` at its test, with what differs asserted as
//! it is today: the test fails when the limit is lifted, and is then tightened. One is known: the
//! loop of deletes (pair 1); the checker refuses the second spelling, so it is no unsound pass.
//!
//! Needs `mithaq-check`; skipped, with a line saying so, where it is not built.

use std::collections::BTreeMap;

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Depot;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct EntryId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BinId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct TallyId(pub String);
#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct RunId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Empty,
    Full,
    Missing,
}

/// An entry of a bin: the bin is its group.
#[kind(in = Depot, stored_as = "entries", ids = natural)]
pub struct Entry {
    #[key]
    pub id: EntryId,
    #[group]
    pub bin: BinId,
    pub size: i64,
}

#[kind(in = Depot, stored_as = "tallies", ids = natural)]
pub struct Tally {
    #[key]
    pub id: TallyId,
    pub value: i64,
}

/// A copy of an entry made for a run: the run is its group.
#[kind(in = Depot, stored_as = "run_entries", ids = natural)]
pub struct RunEntry {
    #[key]
    pub id: EntryId,
    #[group]
    pub run: RunId,
    pub size: i64,
}

#[derive(Request)]
pub struct CountBin {
    pub bin: BinId,
    pub tally: TallyId,
}

/// A holder of a bin's group: its entries counted.
#[deed]
pub fn count_bin(world: &World<Depot>, req: CountBin) -> Result<(), Refuse> {
    let g = world.lock(Entry::group(req.bin));
    world.insert(Tally::new().id(req.tally).value(g.len()));
    Ok(())
}

#[derive(Request)]
pub struct ClearBin {
    pub bin: BinId,
    pub hard: bool,
}

/// Pair 1: a bin's entries deleted under the bin's lock, inside a branch.
mod delete_group {
    use super::*;

    pub mod bulk {
        use super::*;
        #[deed]
        pub fn clear_bin(world: &World<Depot>, req: ClearBin) -> Result<(), Refuse> {
            let g = world.lock(Entry::group(req.bin));
            if req.hard {
                world.delete(g.all());
            }
            Ok(())
        }
    }

    pub mod looped {
        use super::*;
        #[deed]
        pub fn clear_bin(world: &World<Depot>, req: ClearBin) -> Result<(), Refuse> {
            let g = world.lock(Entry::group(req.bin));
            if req.hard {
                g.all().for_each(|e| world.delete(e));
            }
            Ok(())
        }
    }
}

#[derive(Request)]
pub struct CopyBin {
    pub bin: BinId,
    pub run: RunId,
}

#[derive(Request)]
pub struct CountRun {
    pub run: RunId,
    pub tally: TallyId,
}

/// A holder of a run's group: its entries counted.
#[deed]
pub fn count_run(world: &World<Depot>, req: CountRun) -> Result<(), Refuse> {
    let g = world.lock(RunEntry::group(req.run));
    world.insert(Tally::new().id(req.tally).value(g.len()));
    Ok(())
}

/// A holder of every run entry: all of them counted under the whole kind's lock.
#[deed]
pub fn count_runs(world: &World<Depot>, req: CountRun) -> Result<(), Refuse> {
    let all = world.lock(RunEntry::all());
    world.insert(Tally::new().id(req.tally).value(all.len()));
    Ok(())
}

/// A holder of every entry: all of them counted under the whole kind's lock.
#[deed]
pub fn count_entries(world: &World<Depot>, req: CountBin) -> Result<(), Refuse> {
    let all = world.lock(Entry::all());
    world.insert(Tally::new().id(req.tally).value(all.len()));
    Ok(())
}

/// Pair 2: one run entry inserted per entry of a bin.
mod insert_children {
    use super::*;

    pub mod bulk {
        use super::*;
        #[deed]
        pub fn copy_bin(world: &World<Depot>, req: CopyBin) -> Result<(), Refuse> {
            let rows = world.lock_shared(Entry::group(req.bin));
            world.ensure(!rows.is_empty(), Refuse::Empty)?;
            world.insert_each(rows.all(), |e| RunEntry::new().id(e.id).run(req.run).size(e.size));
            Ok(())
        }
    }

    pub mod looped {
        use super::*;
        #[deed]
        pub fn copy_bin(world: &World<Depot>, req: CopyBin) -> Result<(), Refuse> {
            let rows = world.lock_shared(Entry::group(req.bin));
            world.ensure(!rows.is_empty(), Refuse::Empty)?;
            rows.for_each(|e| world.insert(RunEntry::new().id(e.id).run(req.run).size(e.size)));
            Ok(())
        }
    }
}

#[derive(Request)]
pub struct AddEntry {
    pub id: EntryId,
    pub bin: BinId,
    pub limit: i64,
}

/// Pair 3: an entry inserted under its bin's lock, with no read of the bin and with one.
mod group_lock {
    use super::*;

    pub mod write_only {
        use super::*;
        #[deed]
        pub fn add_entry(world: &World<Depot>, req: AddEntry) -> Result<(), Refuse> {
            let g = world.lock(Entry::group(req.bin));
            g.insert(Entry::new().id(req.id).bin(req.bin).size(req.limit));
            Ok(())
        }
    }

    pub mod with_read {
        use super::*;
        #[deed]
        pub fn add_entry(world: &World<Depot>, req: AddEntry) -> Result<(), Refuse> {
            let g = world.lock(Entry::group(req.bin));
            world.ensure(g.len() < req.limit, Refuse::Full)?;
            g.insert(Entry::new().id(req.id).bin(req.bin).size(req.limit));
            Ok(())
        }
    }
}

/// Pair 4: a record required per item of a request list, by one key field and by two.
mod item_lookup {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct PartId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct OrderId(pub String);

    #[kind(in = Depot, stored_as = "parts", ids = natural)]
    pub struct Part {
        #[key]
        pub part: PartId,
        pub cents: i64,
    }

    #[kind(in = Depot, stored_as = "part_versions", ids = natural)]
    pub struct PartVersion {
        #[key]
        pub part: PartId,
        #[key]
        pub ver: i64,
        pub cents: i64,
    }

    #[kind(in = Depot, stored_as = "lines", ids = natural)]
    pub struct Line {
        #[key]
        pub order: OrderId,
        #[key]
        pub part: PartId,
        pub ok: bool,
        pub cents: i64,
    }

    #[derive(Item)]
    pub struct Wanted {
        pub part: PartId,
        pub ver: i64,
    }

    #[derive(Request)]
    pub struct PriceOrder {
        pub order: OrderId,
        pub items: Vec<Wanted>,
    }

    #[derive(Request)]
    pub struct Reprice {
        pub part: PartId,
        pub ver: i64,
        pub cents: i64,
    }

    pub mod single {
        use super::*;
        #[deed]
        pub fn price_order(world: &World<Depot>, req: PriceOrder) -> Result<(), Refuse> {
            for item in req.items {
                let p = world.require(Part::key(item.part), Refuse::Missing)?;
                world.put(Line::new().order(req.order).part(item.part).ok(true).cents(p.cents));
            }
            Ok(())
        }

        /// The record compared with the item, nothing of it copied.
        #[deed]
        pub fn check_order(world: &World<Depot>, req: PriceOrder) -> Result<(), Refuse> {
            for item in req.items {
                let p = world.require(Part::key(item.part), Refuse::Missing)?;
                world.put(Line::new().order(req.order).part(item.part).ok(item.ver == p.cents).cents(0));
            }
            Ok(())
        }

        #[deed]
        pub fn reprice(world: &World<Depot>, req: Reprice) -> Result<(), Refuse> {
            let p = world.require(Part::key(req.part), Refuse::Missing)?;
            world.update(p, |p| p.cents.set(req.cents));
            Ok(())
        }
    }

    pub mod composite {
        use super::*;
        #[deed]
        pub fn price_order(world: &World<Depot>, req: PriceOrder) -> Result<(), Refuse> {
            for item in req.items {
                let p = world.require(PartVersion::key(item.part, item.ver), Refuse::Missing)?;
                world.put(Line::new().order(req.order).part(item.part).ok(true).cents(p.cents));
            }
            Ok(())
        }

        /// The record compared with the item, nothing of it copied.
        #[deed]
        pub fn check_order(world: &World<Depot>, req: PriceOrder) -> Result<(), Refuse> {
            for item in req.items {
                let p = world.require(PartVersion::key(item.part, item.ver), Refuse::Missing)?;
                world.put(Line::new().order(req.order).part(item.part).ok(item.ver == p.cents).cents(0));
            }
            Ok(())
        }

        #[deed]
        pub fn reprice(world: &World<Depot>, req: Reprice) -> Result<(), Refuse> {
            let p = world.require(PartVersion::key(req.part, req.ver), Refuse::Missing)?;
            world.update(p, |p| p.cents.set(req.cents));
            Ok(())
        }
    }
}

/// Pair 5: a bin's entries read stale (`world.snapshot`) and used three ways.
mod stale_read {
    use super::*;

    #[derive(Item)]
    pub struct Probe {
        pub size: i64,
    }

    #[derive(Request)]
    pub struct Survey {
        pub bin: BinId,
        pub tally: TallyId,
        pub limit: i64,
        pub probes: Vec<Probe>,
    }

    pub mod decided {
        use super::*;
        #[deed]
        pub fn survey(world: &World<Depot>, req: Survey) -> Result<(), Refuse> {
            let tally = world.require(Tally::key(req.tally), Refuse::Missing)?;
            let n = world.snapshot(Entry::filter(|e| e.bin == req.bin), "a survey may trail a new entry").len();
            world.ensure(n < req.limit, Refuse::Full)?;
            world.update(tally, |t| t.value.set(0));
            Ok(())
        }
    }

    pub mod written {
        use super::*;
        #[deed]
        pub fn survey(world: &World<Depot>, req: Survey) -> Result<(), Refuse> {
            let tally = world.require(Tally::key(req.tally), Refuse::Missing)?;
            let n = world.snapshot(Entry::filter(|e| e.bin == req.bin), "a survey may trail a new entry").len();
            world.update(tally, |t| t.value.set(n));
            Ok(())
        }
    }

    pub mod per_item {
        use super::*;
        #[deed]
        pub fn survey(world: &World<Depot>, req: Survey) -> Result<(), Refuse> {
            let tally = world.require(Tally::key(req.tally), Refuse::Missing)?;
            let entries = world.snapshot(Entry::filter(|e| e.bin == req.bin), "a survey may trail a new entry");
            for p in req.probes {
                world.ensure(entries.any(|e| e.size == p.size), Refuse::Missing)?;
            }
            world.update(tally, |t| t.value.set(0));
            Ok(())
        }
    }
}

/// Pair 7: a record required per item from a kind other deeds only insert (never update a read
/// field, never delete), by one key field and by two: no lock on it is needed.
mod insert_only {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SpecId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SheetId(pub String);

    #[kind(in = Depot, stored_as = "specs", ids = natural)]
    pub struct Spec {
        #[key]
        pub spec_id: SpecId,
        pub target: i64,
    }

    #[kind(in = Depot, stored_as = "spec_versions", ids = natural)]
    pub struct SpecVersion {
        #[key]
        pub spec_id: SpecId,
        #[key]
        pub version: i64,
        pub target: i64,
    }

    #[kind(in = Depot, stored_as = "answers", ids = natural)]
    pub struct Answer {
        #[key]
        pub sheet: SheetId,
        #[key]
        pub spec: SpecId,
        pub target: i64,
    }

    #[kind(in = Depot, stored_as = "sheets", ids = natural)]
    pub struct Sheet {
        #[key]
        pub sheet: SheetId,
        pub total: i64,
    }

    #[derive(Item)]
    pub struct Choice {
        pub spec: SpecId,
        pub ver: i64,
        pub choice: i64,
    }

    #[derive(Request)]
    pub struct Grade {
        pub sheet: SheetId,
        pub items: Vec<Choice>,
    }

    #[derive(Request)]
    pub struct AddVersion {
        pub spec: SpecId,
        pub ver: i64,
        pub target: i64,
    }

    pub mod single {
        use super::*;
        #[deed]
        pub fn grade(world: &World<Depot>, req: Grade) -> Result<(), Refuse> {
            let mut acc: Val<i64> = lit(0);
            for item in req.items {
                let sv = world.require(Spec::key(item.spec), Refuse::Missing)?;
                acc += sv.target;
                world.insert(Answer::new().sheet(req.sheet).spec(item.spec).target(sv.target));
            }
            world.insert(Sheet::new().sheet(req.sheet).total(acc));
            Ok(())
        }

        #[deed]
        pub fn add_version(world: &World<Depot>, req: AddVersion) -> Result<(), Refuse> {
            world.insert(Spec::new().spec_id(req.spec).target(req.target));
            Ok(())
        }

        #[deed]
        pub fn retarget(world: &World<Depot>, req: AddVersion) -> Result<(), Refuse> {
            let sv = world.require(Spec::key(req.spec), Refuse::Missing)?;
            world.update(sv, |s| s.target.set(req.target));
            Ok(())
        }

        #[deed]
        pub fn drop_version(world: &World<Depot>, req: AddVersion) -> Result<(), Refuse> {
            let sv = world.require(Spec::key(req.spec), Refuse::Missing)?;
            world.delete(sv);
            Ok(())
        }
    }

    pub mod composite {
        use super::*;
        #[deed]
        pub fn grade(world: &World<Depot>, req: Grade) -> Result<(), Refuse> {
            let mut acc: Val<i64> = lit(0);
            for item in req.items {
                let sv = world.require(SpecVersion::key(item.spec, item.ver), Refuse::Missing)?;
                acc += sv.target;
                world.insert(Answer::new().sheet(req.sheet).spec(item.spec).target(sv.target));
            }
            world.insert(Sheet::new().sheet(req.sheet).total(acc));
            Ok(())
        }

        #[deed]
        pub fn add_version(world: &World<Depot>, req: AddVersion) -> Result<(), Refuse> {
            world.insert(SpecVersion::new().spec_id(req.spec).version(req.ver).target(req.target));
            Ok(())
        }

        #[deed]
        pub fn retarget(world: &World<Depot>, req: AddVersion) -> Result<(), Refuse> {
            let sv = world.require(SpecVersion::key(req.spec, req.ver), Refuse::Missing)?;
            world.update(sv, |s| s.target.set(req.target));
            Ok(())
        }

        #[deed]
        pub fn drop_version(world: &World<Depot>, req: AddVersion) -> Result<(), Refuse> {
            let sv = world.require(SpecVersion::key(req.spec, req.ver), Refuse::Missing)?;
            world.delete(sv);
            Ok(())
        }
    }
}

/// Pair 8: one deed locks a run's group exclusive and deletes another run's records (writer intent
/// on that run's group), beside a holder of the group.
mod two_groups {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ItemId(pub String);

    #[kind(in = Depot, stored_as = "run_items", ids = natural)]
    pub struct RunItem {
        #[key]
        pub id: ItemId,
        #[group]
        pub run_id: RunId,
        pub size: i64,
    }

    #[derive(Request)]
    pub struct Rerun {
        pub id: ItemId,
        pub new_run: RunId,
        pub prev_run: RunId,
        pub clear: bool,
    }

    #[derive(Request)]
    pub struct CountItems {
        pub run: RunId,
        pub tally: TallyId,
    }

    /// The holder: a run's items counted under the run's group lock.
    #[deed]
    pub fn count_items(world: &World<Depot>, req: CountItems) -> Result<(), Refuse> {
        let g = world.lock(RunItem::group(req.run));
        world.insert(Tally::new().id(req.tally).value(g.len()));
        Ok(())
    }

    #[deed]
    pub fn rerun(world: &World<Depot>, req: Rerun) -> Result<(), Refuse> {
        let g = world.lock(RunItem::group(req.new_run));
        if req.clear {
            world.delete(RunItem::filter(|r| r.run_id == req.prev_run));
        }
        g.insert(RunItem::new().id(req.id).run_id(req.new_run).size(1));
        Ok(())
    }
}

const TABLES: &[(&str, &str)] = &[("Entry", "entries"), ("Tally", "tallies"), ("RunEntry", "run_entries"), ("Part", "parts"), ("PartVersion", "part_versions"), ("Line", "lines"), ("Spec", "specs"), ("SpecVersion", "spec_versions"), ("Answer", "answers"), ("Sheet", "sheets"), ("RunItem", "run_items")];

/// Why the IR may leave a planned lock out (`lock_grid.rs` keeps the same list).
const ALLOWED_UNNAMED: &[&str] = &["a writer's lock no holder claims"];

/// What `mithaq-check` says of one spelling.
#[derive(Debug, PartialEq, Eq)]
struct Verdict {
    /// Each deed's refusals as `rule / lack`, sorted: none where it passes.
    deeds: BTreeMap<String, Vec<String>>,
    /// Each control's verdict: does the design pass with that protection taken away?
    controls: BTreeMap<String, bool>,
    /// The tolerances the deeds declare (`world.snapshot`): the deed, and the kinds read stale.
    anomalies: Vec<(String, Vec<String>)>,
}

/// Exports `cat` and has it checked. Whatever the spelling: no `WellFormedness` refusal in the
/// design or in a control, no deed left out, no lock left out of the IR but for a documented
/// reason. `None` where `mithaq-check` is not built.
fn verdict(name: &str, cat: &mithaq::inspect::Catalog) -> Option<Verdict> {
    let x = mithaq_cli::export(cat, &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out);
    // the export, kept for `miq check $CARGO_TARGET_TMPDIR/api-equivalence-<name>` after a failure
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("api-equivalence-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let map = mithaq_planner::spans::SourceMap::from_json(&x.spans).expect("spans.json");
    let odd: Vec<String> = map.designs.values().flatten().flat_map(|d| d.unnamed_locks.iter().filter(|u| !ALLOWED_UNNAMED.contains(&u.why.as_str())).map(move |u| format!("{} {} {}: {}", d.name, u.kind, u.what, u.why))).collect();
    assert!(odd.is_empty(), "{name}: locks left out of the IR for no documented reason: {odd:#?}");
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
        return None;
    };
    let pair = |r: &serde_json::Value| format!("{} / {}", r["rule"].as_str().unwrap_or("?"), r["lack"]["name"].as_str().or(r["lack"]["tag"].as_str()).unwrap_or("?"));
    let well_formed = |id: &str, a: &serde_json::Value| assert!(a["refusals"].as_array().into_iter().flatten().all(|r| r["rule"] != "WellFormedness"), "{name}: `{id}` is not well formed (M0100): {a}");
    let whole = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check runs");
    assert_eq!(whole.len(), 1, "{name}: one whole design");
    well_formed("whole", &whole[0]);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&whole[0], x.deeds.len());
    assert!(rest.is_empty(), "{name}: every refusal is some deed's: {rest:?}");
    let deeds = x.deeds.iter().cloned().zip(by_deed).map(|(d, rs)| {
        let mut pairs: Vec<String> = rs.iter().map(pair).collect();
        pairs.sort();
        pairs.dedup();
        (d, pairs)
    });
    let mut controls = BTreeMap::new();
    for a in mithaq_cli::check_batch(&checker, &x.controls).expect("mithaq-check runs") {
        let id = a["id"].as_str().unwrap_or("?").to_string();
        well_formed(&id, &a);
        controls.insert(id, a["ok"] == true);
    }
    let anomalies = map.anomalies.iter().map(|a| (a.deed.clone(), a.kinds.clone())).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    Some(Verdict { deeds: deeds.collect(), controls, anomalies })
}

fn catalog() -> mithaq::inspect::CatalogBuilder {
    mithaq::inspect::Catalog::builder().kind::<Entry>().kind::<Tally>().kind::<RunEntry>()
}

/// A deed that passes: no refusal.
const NONE: &[String] = &[];

/// Every deed of `v` passes.
fn all_pass(name: &str, v: &Verdict) {
    assert!(v.deeds.values().all(Vec::is_empty), "{name}: every deed passes: {:#?}", v.deeds);
}

#[test]
fn a_group_delete_and_a_loop_of_deletes() {
    let bulk = verdict("delete-bulk", &catalog().deed::<count_bin>().deed::<delete_group::bulk::clear_bin>().build());
    let looped = verdict("delete-looped", &catalog().deed::<count_bin>().deed::<delete_group::looped::clear_bin>().build());
    let (Some(bulk), Some(looped)) = (bulk, looped) else { return };
    all_pass("delete-bulk", &bulk);
    for v in [&bulk, &looped] {
        assert_eq!(v.controls.get("clear_bin: without its locks"), Some(&false), "the lock is needed: {:#?}", v.controls);
        assert_eq!(v.deeds["count_bin"], NONE, "the holder passes beside either spelling");
    }
    // KNOWN LIMIT: both spellings take the bin's lock by its value (`lock .. g1 [in0]`), and the
    // checker credits it for `where scan .. delete`, not for `each(source(r0), .., [delete ..])`:
    // the loop is refused `M0301`. When the checker credits it (or the loop is traced as the
    // delete of its selection), this becomes `assert_eq!(bulk.deeds, looped.deeds)`.
    assert_eq!(looped.deeds["clear_bin"], ["LockingDiscipline / writerNotLocked"], "{:#?}", looped.deeds);
}

#[test]
fn an_insert_each_and_a_loop_of_inserts() {
    let bulk = verdict("insert-bulk", &catalog().deed::<count_run>().deed::<insert_children::bulk::copy_bin>().build());
    let looped = verdict("insert-looped", &catalog().deed::<count_run>().deed::<insert_children::looped::copy_bin>().build());
    let (Some(bulk), Some(looped)) = (bulk, looped) else { return };
    all_pass("insert-bulk", &bulk);
    assert_eq!(bulk, looped);
    assert_eq!(bulk.controls.get("copy_bin: without its locks"), Some(&false), "the locks are needed: {:#?}", bulk.controls);
}

#[test]
fn a_group_lock_with_and_without_a_read() {
    let plain = verdict("group-write-only", &catalog().deed::<count_bin>().deed::<group_lock::write_only::add_entry>().build());
    let read = verdict("group-with-read", &catalog().deed::<count_bin>().deed::<group_lock::with_read::add_entry>().build());
    let (Some(plain), Some(read)) = (plain, read) else { return };
    all_pass("group-write-only", &plain);
    assert_eq!(plain.deeds, read.deeds);
    for v in [&plain, &read] {
        assert_eq!(v.controls.get("add_entry: without its locks"), Some(&false), "the lock is needed: {:#?}", v.controls);
    }
}

#[test]
fn a_lookup_per_item_by_one_key_field_and_by_two() {
    use item_lookup::*;
    let kinds = || catalog().kind::<Part>().kind::<PartVersion>().kind::<Line>();
    // the record compared with the item: one verdict, deed by deed and control by control
    let single = verdict("lookup-single", &kinds().deed::<single::check_order>().deed::<single::reprice>().build());
    let composite = verdict("lookup-composite", &kinds().deed::<composite::check_order>().deed::<composite::reprice>().build());
    let (Some(single), Some(composite)) = (single, composite) else { return };
    all_pass("lookup-single", &single);
    assert_eq!(single, composite);
    // a field of the record copied into the write
    let single = verdict("lookup-copy-single", &kinds().deed::<single::price_order>().deed::<single::reprice>().build()).expect("checked above");
    let composite = verdict("lookup-copy-composite", &kinds().deed::<composite::price_order>().deed::<composite::reprice>().build()).expect("checked above");
    all_pass("lookup-copy-single", &single);
    // the copied field is `orderStatistic((scan K where ..), nth(0), field)` inside the write: the
    // scan pins the record's store key (`s0.key == s1.0`; by two fields `s0.key == (s1.0 pair
    // s1.1)`), so it is read as the item's record, under the per-item lock
    assert_eq!(single, composite);
    // the race is still seen: with the writer's lock taken away, the copy is refused
    assert_eq!(composite.controls.get("reprice: without its locks"), Some(&false), "the writer's lock is needed: {:#?}", composite.controls);
}

#[test]
fn a_stale_read_decided_on_written_and_asked_per_item() {
    use stale_read::*;
    // beside a writer of the kind read stale, and in a catalog no deed of which writes it (a
    // catalog half ported): the tolerance is declared either way
    for writer in [true, false] {
        let cat = || if writer { catalog().deed::<count_bin>().deed::<group_lock::with_read::add_entry>() } else { catalog().deed::<count_bin>() };
        let tag = if writer { "" } else { "-no-writer" };
        let decided = verdict(&format!("stale-decided{tag}"), &cat().deed::<decided::survey>().build());
        let written = verdict(&format!("stale-written{tag}"), &cat().deed::<written::survey>().build());
        let per_item = verdict(&format!("stale-per-item{tag}"), &cat().deed::<per_item::survey>().build());
        let (Some(decided), Some(written), Some(per_item)) = (decided, written, per_item) else { return };
        for (name, v) in [("stale-decided", &decided), ("stale-written", &written), ("stale-per-item", &per_item)] {
            all_pass(&format!("{name}{tag}"), v);
            // the stale read is declared, of the kind it reads
            assert_eq!(v.anomalies, [("survey".to_string(), vec!["Entry".to_string()])], "{name}{tag}");
            // and it takes no lock, so no control of the deed takes one away
            assert!(!v.controls.keys().any(|c| c.starts_with("survey: without its locks")), "{name}{tag}: {:#?}", v.controls);
        }
        assert_eq!(decided.deeds, written.deeds, "{tag}");
        assert_eq!(decided.deeds, per_item.deeds, "{tag}");
    }
}

/// Pairs 1 and 2 again beside a holder of the whole kind: the inserts agree; the loop of deletes
/// has pair 1's limit.
#[test]
fn the_same_writers_beside_a_whole_kind_holder() {
    let bulk = verdict("whole-kind-insert-bulk", &catalog().deed::<count_runs>().deed::<insert_children::bulk::copy_bin>().build());
    let looped = verdict("whole-kind-insert-looped", &catalog().deed::<count_runs>().deed::<insert_children::looped::copy_bin>().build());
    let (Some(bulk), Some(looped)) = (bulk, looped) else { return };
    all_pass("whole-kind-insert-bulk", &bulk);
    assert_eq!(bulk, looped);
    assert_eq!(bulk.controls.get("copy_bin: without its locks"), Some(&false), "the whole kind's writer lock is needed: {:#?}", bulk.controls);

    let bulk = verdict("whole-kind-delete-bulk", &catalog().deed::<count_entries>().deed::<delete_group::bulk::clear_bin>().build()).expect("checked above");
    let looped = verdict("whole-kind-delete-looped", &catalog().deed::<count_entries>().deed::<delete_group::looped::clear_bin>().build()).expect("checked above");
    all_pass("whole-kind-delete-bulk", &bulk);
    assert_eq!(looped.deeds["count_entries"], NONE);
    // KNOWN LIMIT (pair 1's): the loop of deletes is refused beside this holder too
    assert_eq!(looped.deeds["clear_bin"], ["LockingDiscipline / writerNotLocked"], "{:#?}", looped.deeds);
}

/// The `lock` lines of an export kept by `verdict` (`api-equivalence-<name>/whole.miq`).
fn lock_lines(name: &str) -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("api-equivalence-{name}")).join("whole.miq");
    std::fs::read_to_string(path).expect("the export kept").lines().map(str::trim).filter(|l| l.starts_with("lock ")).map(String::from).collect()
}

/// Pair 7: an insert-only kind read per item, by one key field and by two, takes no lock on it;
/// a writer of the read field, or a deleter, makes the read need protection again.
#[test]
fn a_lookup_per_item_on_an_insert_only_kind() {
    use insert_only::*;
    let kinds = || catalog().kind::<Spec>().kind::<SpecVersion>().kind::<Answer>().kind::<Sheet>();
    let single = verdict("insert-only-single", &kinds().deed::<single::grade>().deed::<single::add_version>().build());
    let composite = verdict("insert-only-composite", &kinds().deed::<composite::grade>().deed::<composite::add_version>().build());
    let (Some(single), Some(composite)) = (single, composite) else { return };
    all_pass("insert-only-single", &single);
    all_pass("insert-only-composite", &composite);
    assert_eq!(single, composite);
    // no lock at all: the copy is kept by the record found staying at its key (Lean's found-lookup route)
    for name in ["insert-only-single", "insert-only-composite"] {
        assert_eq!(lock_lines(name), Vec::<String>::new(), "{name}: no lock");
    }
    // a writer of the field copied, or a deleter: the copy is protected again, held per item
    // (`perItem` shared lock) beside the commit-time re-test of grade's writes; either alone keeps it,
    // so its controls taking one away still pass. The lock-free route is not taken.
    for (tag, single, composite) in [
        ("retarget", kinds().deed::<single::grade>().deed::<single::add_version>().deed::<single::retarget>().build(), kinds().deed::<composite::grade>().deed::<composite::add_version>().deed::<composite::retarget>().build()),
        ("drop", kinds().deed::<single::grade>().deed::<single::add_version>().deed::<single::drop_version>().build(), kinds().deed::<composite::grade>().deed::<composite::add_version>().deed::<composite::drop_version>().build()),
    ] {
        let s = verdict(&format!("insert-only-{tag}-single"), &single).expect("checked above");
        let c = verdict(&format!("insert-only-{tag}-composite"), &composite).expect("checked above");
        all_pass(&format!("insert-only-{tag}-single"), &s);
        assert_eq!(s, c, "{tag}");
        assert!(lock_lines(&format!("insert-only-{tag}-composite")).iter().any(|l| l.contains("perItem(listSpec(2, 10000, 100), [0, 1]) shared")), "{tag}: held per item by both key parts");
        assert!(lock_lines(&format!("insert-only-{tag}-single")).iter().any(|l| l.contains("perItem(listSpec(2, 10000, 100), [0]) shared")), "{tag}: held per item");
    }
}

/// Pair 8: a group locked exclusive beside a delete of another group of the same grouping (intent
/// `.values` beside exclusive `.values`): both named, no whole-kind lock, no lock left unnamed.
#[test]
fn an_exclusive_group_beside_an_intent_group_of_one_grouping() {
    use two_groups::*;
    let Some(v) = verdict("two-groups", &catalog().kind::<RunItem>().deed::<count_items>().deed::<rerun>().build()) else { return };
    all_pass("two-groups", &v);
    let locks = lock_lines("two-groups");
    eprintln!("{locks:#?}");
    assert!(locks.iter().any(|l| l.contains("shared intent")), "the delete's intent lock is named: {locks:#?}");
    // no whole-kind lock (`lock .. g<n> []`)
    assert!(!locks.iter().any(|l| l.ends_with(" []") || l.contains(" [] ")), "no whole-kind lock: {locks:#?}");
    assert_eq!(v.controls.get("rerun: without its locks"), Some(&false), "rerun's locks are needed: {:#?}", v.controls);
}
