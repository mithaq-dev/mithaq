//! Deeds that hold what they read and write through a lock, each checked by `mithaq-check` in
//! `whole.miq`: a copy of a group no deed writes (`start_run`), a payment settled
//! once per event (`settle_payment`), and the items of a section moved and deleted under the
//! section's group lock (`move_item`, `delete_item`); and a selection nested too deep in selection
//! closures, refused at export with `M0009` instead of tracing without end.
//!
//! Needs `mithaq-check`; skipped, with a line saying so, where it is not built.

use std::path::{Path, PathBuf};
use std::process::Command;

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

/// A run copies the items of a template no deed writes.
mod runs {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct TemplateId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct Id(pub String);

    #[kind(in = Records, stored_as = "template_items", ids = fresh)]
    pub struct TemplateItem {
        #[key]
        pub id: Id,
        #[group]
        pub template_id: TemplateId,
        pub pos: i64,
        pub item_id: i64,
    }

    #[kind(in = Records, stored_as = "runs", ids = natural)]
    pub struct Run {
        #[key]
        pub id: Id,
        pub template_id: TemplateId,
        pub total: i64,
    }

    #[kind(in = Records, stored_as = "run_items", ids = fresh)]
    pub struct RunItem {
        #[key]
        pub id: Id,
        pub run_id: Id,
        pub pos: i64,
        pub item_id: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Empty,
    }

    #[derive(Request)]
    pub struct StartRun {
        pub template: TemplateId,
        pub run: Id,
    }

    #[deed]
    pub fn start_run(world: &World<Records>, req: StartRun) -> Result<(), Refuse> {
        let items = world.lock_shared(TemplateItem::group(req.template));
        world.ensure(!items.is_empty(), Refuse::Empty)?;
        world.insert(Run::new().id(req.run).template_id(req.template).total(items.len()));
        world.insert_each(items.all(), |it| RunItem::new().id(it.id).run_id(req.run).pos(it.pos).item_id(it.item_id));
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<TemplateItem>()
            .kind::<Run>()
            .kind::<RunItem>()
            .deed::<start_run>()
            .build()
    }
}

/// A payment settled once per event.
mod payments {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct PaymentId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct EventId(pub String);

    #[kind(in = Records, stored_as = "payments")]
    pub struct Payment {
        #[key]
        pub id: PaymentId,
        pub settled: i64,
    }

    #[kind(in = Records, stored_as = "payment_events", ids = natural)]
    pub struct PaymentEvent {
        #[key]
        pub id: EventId,
        #[group]
        pub payment: PaymentId,
        pub amount: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoPayment,
        Seen,
    }

    #[derive(Request)]
    pub struct SettlePayment {
        pub payment: PaymentId,
        pub event_id: EventId,
        pub amount: i64,
    }

    #[deed]
    pub fn settle_payment(world: &World<Records>, req: SettlePayment) -> Result<(), Refuse> {
        let payment = world.lock(Payment::key(req.payment)).ok_or(Refuse::NoPayment)?;
        world.ensure(world.get(PaymentEvent::key(req.event_id)).is_none(), Refuse::Seen)?;
        world.insert(PaymentEvent::new().id(req.event_id).payment(req.payment).amount(req.amount));
        world.update(payment, |p| p.settled += req.amount);
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<Payment>()
            .kind::<PaymentEvent>()
            .deed::<settle_payment>()
            .build()
    }
}

/// The items of a section, kept in order by `pos`.
mod sections {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SectionId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ItemId(pub String);

    #[kind(in = Records, stored_as = "section_items", ids = fresh)]
    pub struct SectionItem {
        #[key]
        pub id: ItemId,
        #[group]
        pub section: SectionId,
        pub pos: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
        AtTop,
    }

    #[derive(Request)]
    pub struct CreateItem {
        pub section: SectionId,
        pub item: ItemId,
    }

    #[deed]
    pub fn create_item(world: &World<Records>, req: CreateItem) -> Result<(), Refuse> {
        let items = world.lock(SectionItem::group(req.section));
        let n = items.len();
        items.insert(SectionItem::new().id(req.item).section(req.section).pos(n));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteItem {
        pub section: SectionId,
        pub item: ItemId,
    }

    #[deed]
    pub fn delete_item(world: &World<Records>, req: DeleteItem) -> Result<(), Refuse> {
        let items = world.lock(SectionItem::group(req.section));
        let target = items.get(req.item).ok_or(Refuse::NotFound)?;
        world.delete(target);
        world.update(items.filter(|i| i.pos > target.pos), |i| i.pos -= 1);
        Ok(())
    }

    #[derive(Request)]
    pub struct MoveItem {
        pub section: SectionId,
        pub item: ItemId,
    }

    #[deed]
    pub fn move_item(world: &World<Records>, req: MoveItem) -> Result<(), Refuse> {
        let items = world.lock(SectionItem::group(req.section));
        let target = items.get(req.item).ok_or(Refuse::NotFound)?;
        let above = items.filter(|i| i.pos == target.pos - 1).one().ok_or(Refuse::AtTop)?;
        world.update(target, |i| i.pos -= 1);
        world.update(above, |i| i.pos += 1);
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder()
            .kind::<SectionItem>()
            .deed::<create_item>()
            .deed::<delete_item>()
            .deed::<move_item>()
            .build()
    }
}

/// Shelves and their books: a query inside a selection's closure.
mod shelves {
    use super::*;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct ShelfId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct BookId(pub String);

    #[kind(in = Records, stored_as = "shelves", ids = natural)]
    pub struct Shelf {
        #[key]
        pub id: ShelfId,
        pub open: bool,
    }

    #[kind(in = Records, stored_as = "books")]
    pub struct Book {
        #[key]
        pub id: BookId,
        pub shelf: ShelfId,
        pub pages: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoneFound,
    }

    #[derive(Request)]
    pub struct FindShelf {
        pub pages: i64,
    }

    /// One query inside another's closure: traced, and exported.
    #[deed]
    pub fn find_shelf(world: &World<Records>, req: FindShelf) -> Result<(), Refuse> {
        let shelves = world.get(Shelf::filter(|s| s.open == true));
        let any = shelves.any(|s| !world.get(Book::filter(|b| b.shelf == s.id && b.pages > req.pages)).is_empty());
        world.ensure(any, Refuse::NoneFound)?;
        Ok(())
    }

    /// A selection inside `n` selection closures.
    fn nest(books: &Sel<Book>, n: u32) -> bool {
        n > 0 && books.any(|_| nest(books, n - 1))
    }

    /// Selections nested 200 deep: tracing them would not end.
    #[deed]
    pub fn nest_deep(world: &World<Records>, req: FindShelf) -> Result<(), Refuse> {
        let books = world.get(Book::filter(|b| b.pages > req.pages));
        world.ensure(nest(&books, 200), Refuse::NoneFound)?;
        Ok(())
    }

    #[derive(Request)]
    pub struct AddShelf {
        pub shelf: ShelfId,
    }

    /// An insert alone: no protection to take away, so no control.
    #[deed]
    pub fn add_shelf(world: &World<Records>, req: AddShelf) -> Result<(), Refuse> {
        world.insert(Shelf::new().id(req.shelf).open(true));
        Ok(())
    }

    pub fn catalog() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder().kind::<Shelf>().kind::<Book>().deed::<find_shelf>().deed::<nest_deep>().build()
    }

    pub fn plain() -> mithaq::inspect::Catalog {
        mithaq::inspect::Catalog::builder().kind::<Shelf>().deed::<add_shelf>().build()
    }
}

const TABLES: &[(&str, &str)] = &[
    ("TemplateItem", "template_items"),
    ("Run", "runs"),
    ("RunItem", "run_items"),
    ("Payment", "payments"),
    ("PaymentEvent", "payment_events"),
    ("SectionItem", "section_items"),
    ("Shelf", "shelves"),
    ("Book", "books"),
];

fn no_checker() -> bool {
    let missing = mithaq_cli::checker_path().is_none();
    if missing {
        eprintln!("skipped: mithaq-check is not built (see docs/CHECKER.md)");
    }
    missing
}

/// Exports `catalog` into a fresh directory of the test's own.
fn export(name: &str, catalog: &mithaq::inspect::Catalog) -> (mithaq_cli::Exported, PathBuf) {
    let x = mithaq_cli::export(catalog, &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{name} exports: {e:?}"));
    assert!(x.left_out.is_empty(), "{name}: nothing is left out: {:?}", x.left_out.iter().map(|e| &e.code).collect::<Vec<_>>());
    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [("whole.miq", &x.whole), ("controls.miq", &x.controls), ("names.txt", &x.names), ("spans.json", &x.spans)] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    (x, dir)
}

/// Runs `miq` with `args`: exit code and output.
fn miq(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_miq")).args(args).output().expect("miq runs");
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// Exports `catalog` and runs `miq check` on it.
fn check(name: &str, catalog: &mithaq::inspect::Catalog) -> (i32, String) {
    let (_, dir) = export(name, catalog);
    miq(&["check", dir.to_str().unwrap()])
}

fn passes(name: &str, catalog: &mithaq::inspect::Catalog, deeds: &[&str]) {
    if no_checker() {
        return;
    }
    let (code, out) = check(name, catalog);
    for d in deeds.iter().chain(&["whole"]) {
        assert!(out.contains(&format!("ok       {d}\n")), "{d} passes:\n{out}");
    }
    assert_eq!(code, 0, "{out}");
}

/// A shared lock on a group no deed writes stays: `items.len()` and `insert_each` read it.
#[test]
fn a_lock_on_a_kind_no_deed_writes_is_kept() {
    passes("start-run", &runs::catalog(), &["start_run"]);
}

/// A payment settled once per event passes in the whole application.
#[test]
fn settle_payment_passes_whole() {
    passes("settle-payment", &payments::catalog(), &["settle_payment"]);
}

/// Writes through a group lock are covered by that lock, against the deed itself too.
#[test]
fn writes_under_a_group_lock_pass() {
    passes("section-items", &sections::catalog(), &["create_item", "delete_item", "move_item"]);
}

/// A selection nested too deep in selection closures is left out with `M0009` at its line, and the
/// rest of the catalog is exported.
#[test]
fn a_selection_nested_too_deep_is_an_export_error() {
    let x = mithaq_cli::export(&shelves::catalog(), &mithaq_pg::deployment(TABLES, &[])).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(x.deeds, ["find_shelf"]);
    let [e] = &x.left_out[..] else { panic!("one deed left out: {:?}", x.left_out) };
    assert_eq!((e.code.as_str(), e.deed.as_str()), ("M0009", "nest_deep"));
    assert!(e.message.contains("nests a query inside a selection's closure 8 deep"), "{e:?}");
    assert!(e.label.contains("not supported this deep") && e.label.contains("read each selection once, before the closure"), "{e:?}");
    let span = e.span.as_ref().expect("the nested selection's place");
    assert_eq!(span.file, "crates/mithaq-cli/tests/round4.rs");
    assert!(span.text.contains("books.any(|_| nest(books, n - 1))"), "{span:?}");
}

/// `--controls` on a catalog with no protection to take away: 0 controls, and the check passes.
#[test]
fn no_controls_is_zero_controls() {
    if no_checker() {
        return;
    }
    let (x, dir) = export("no-controls", &shelves::plain());
    assert!(!x.controls.lines().any(|l| l.starts_with("item ")), "no control:\n{}", x.controls);
    let (code, out) = miq(&["check", dir.to_str().unwrap(), "--controls"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.ends_with("deeds: 1 ok, 0 refused\ncontrols: 0 broken variants refused, 0 ok\n"), "{out}");
}

/// A reader that closes the pipe first (`miq check DIR | head`): `miq` stops quietly, no panic.
#[test]
fn a_closed_pipe_stops_miq_quietly() {
    if no_checker() {
        return;
    }
    let (_, dir) = export("closed-pipe", &shelves::plain());
    let mut child = Command::new(env!("CARGO_BIN_EXE_miq")).args(["check", dir.to_str().unwrap()]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(141), "{err}");
    assert!(!err.contains("panicked"), "{err}");
}
