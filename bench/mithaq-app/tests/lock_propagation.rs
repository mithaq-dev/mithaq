//! Locks one deed takes reach every other writer of the same kind, in `whole.miq`:
//! a template read under a lock while other deeds edit it, accounts found by a unique handle while
//! other deeds write them, notices deleted under their group lock while other deeds add and update
//! them, and section items moved under their group lock beside a whole-kind reader and a by-key
//! writer.

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

fn checker_accepts(what: &str, batch: &str) -> usize {
    let checker = mithaq_cli::checker_path().expect("mithaq-check (lean/.lake/build/bin)");
    let verdicts = mithaq_cli::check_batch(&checker, batch).expect("mithaq-check runs");
    let bad: Vec<String> = verdicts
        .iter()
        .filter(|v| v.get("ok").and_then(|b| b.as_bool()) != Some(true))
        .map(|v| v.to_string())
        .collect();
    assert!(bad.is_empty(), "{what}: mithaq-check refused {} of {}:\n{}\n--- MIQ ---\n{batch}", bad.len(), verdicts.len(), bad.join("\n"));
    verdicts.len()
}

fn export_and_check(what: &str, cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> (usize, usize) {
    let ex = cat.with_registry(|| mithaq_cli::export(cat, dep)).unwrap_or_else(|e| panic!("{what}: export: {e:#?}"));
    assert!(ex.left_out.is_empty(), "{what}: nothing left out: {:?}", ex.left_out);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(what);
    let _ = std::fs::create_dir_all(&dir);
    for (f, t) in [("whole.miq", &ex.whole), ("names.txt", &ex.names), ("spans.json", &ex.spans), ("controls.miq", &ex.controls)] {
        std::fs::write(dir.join(f), t).unwrap();
    }
    // a passing whole design: every deed passes in it
    let whole = checker_accepts(&format!("{what} whole"), &ex.whole);
    (ex.deeds.len(), whole)
}

/// A run copies a template's items under a shared group lock and reads the template; three other
/// deeds create, edit and publish templates.
mod templates {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct TemplateId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct Id(pub String);

    #[kind(in = Desk, stored_as = "templates", ids = natural)]
    pub struct Template {
        #[key]
        pub id: TemplateId,
        pub title: String,
        pub published: bool,
    }

    #[kind(in = Desk, stored_as = "template_items", ids = fresh)]
    pub struct TemplateItem {
        #[key]
        pub id: Id,
        #[group]
        pub template_id: TemplateId,
        pub pos: i64,
    }

    #[kind(in = Desk, stored_as = "runs", ids = natural)]
    pub struct Run {
        #[key]
        pub id: Id,
        pub template_id: TemplateId,
        pub title: String,
        pub total: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Empty,
        NoTemplate,
        Taken,
    }

    #[derive(Request)]
    pub struct StartRun {
        pub template: TemplateId,
        pub run: Id,
    }

    #[deed]
    pub fn start_run(world: &World<Desk>, req: StartRun) -> Result<(), Refuse> {
        let items = world.lock_shared(TemplateItem::group(req.template));
        let t = world.require(Template::key(req.template), Refuse::NoTemplate)?;
        world.ensure(t.published, Refuse::NoTemplate)?;
        world.ensure(!items.is_empty(), Refuse::Empty)?;
        world.insert(Run::new().id(req.run).template_id(req.template).title(t.title).total(items.len()));
        Ok(())
    }

    #[derive(Request)]
    pub struct CreateTemplate {
        pub template: TemplateId,
        pub title: String,
    }

    #[deed]
    pub fn create_template(world: &World<Desk>, req: CreateTemplate) -> Result<(), Refuse> {
        world.ensure(world.get(Template::key(req.template)).is_none(), Refuse::Taken)?;
        world.insert(Template::new().id(req.template).title(req.title).published(false));
        Ok(())
    }

    #[derive(Request)]
    pub struct UpdateTemplate {
        pub template: TemplateId,
        pub title: String,
    }

    #[deed]
    pub fn update_template(world: &World<Desk>, req: UpdateTemplate) -> Result<(), Refuse> {
        let t = world.require(Template::key(req.template), Refuse::NoTemplate)?;
        world.update(t, |t| t.title.set(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct PublishTemplate {
        pub template: TemplateId,
    }

    #[deed]
    pub fn publish_template(world: &World<Desk>, req: PublishTemplate) -> Result<(), Refuse> {
        let t = world.require(Template::key(req.template), Refuse::NoTemplate)?;
        world.update(t, |t| t.published.set(true));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Template, TemplateItem, Run],
            deeds: [start_run, create_template, update_template, publish_template],
        }
    }
}

/// `start_run` holds `Template#row` shared (`world.require` under its group lock); every other
/// writer of `Template` takes it exclusively at its landing, `create_template`'s insert included
/// (`mithaq-pg/src/sql.rs` `row_held` arm), so `whole.miq` passes.
#[test]
fn a_locked_template_read_beside_template_writers_passes() {
    assert_eq!(export_and_check("templates", &templates::Desk::catalog(), &templates::Desk::deployment()), (4, 1));
}

/// An order checked out against an account found by its unique handle; four other deeds create,
/// edit and reset accounts, one of them holding the account's folders.
mod accounts {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct AccountId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct Handle(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct Id(pub String);

    #[kind(in = Desk, stored_as = "accounts", ids = fresh)]
    pub struct Account {
        #[key]
        pub id: AccountId,
        #[unique]
        pub handle: Option<Handle>,
        pub display_name: String,
        pub days: i64,
    }

    #[kind(in = Desk, stored_as = "folders", ids = fresh)]
    pub struct Folder {
        #[key]
        pub id: Id,
        #[owner]
        #[reference(to = Account, enforced)]
        pub account: AccountId,
        pub title: String,
    }

    #[kind(in = Desk, stored_as = "notices", ids = fresh)]
    pub struct Notice {
        #[key]
        pub id: Id,
        #[group]
        pub account: AccountId,
        pub acked: bool,
    }

    #[kind(in = Desk, stored_as = "orders", ids = fresh)]
    pub struct Order {
        #[key]
        pub id: Id,
        pub account: AccountId,
        pub amount: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAccount,
        Taken,
        Short,
    }

    #[derive(Request)]
    pub struct CheckoutOrder {
        pub handle: Handle,
        pub order: Id,
        pub amount: i64,
    }

    #[deed]
    pub fn checkout_order(world: &World<Desk>, req: CheckoutOrder) -> Result<(), Refuse> {
        let a = world.get(Account::by_handle(req.handle)).ok_or(Refuse::NoAccount)?;
        world.ensure(a.days >= req.amount, Refuse::Short)?;
        world.insert(Order::new().id(req.order).account(a.id).amount(req.amount));
        world.update(a, |a| a.days -= req.amount);
        Ok(())
    }

    #[derive(Request)]
    pub struct CreateAccount {
        pub account: AccountId,
        pub handle: Handle,
    }

    #[deed]
    pub fn create_account(world: &World<Desk>, req: CreateAccount) -> Result<(), Refuse> {
        world.insert(Account::new().id(req.account).handle(req.handle).display_name("").days(0));
        Ok(())
    }

    #[derive(Request)]
    pub struct UpdateProfile {
        pub account: AccountId,
        pub display_name: String,
    }

    #[deed]
    pub fn update_profile(world: &World<Desk>, req: UpdateProfile) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.display_name.set(req.display_name));
        Ok(())
    }

    #[derive(Request)]
    pub struct GrantDays {
        pub account: AccountId,
        pub days: i64,
    }

    #[deed]
    pub fn grant_days(world: &World<Desk>, req: GrantDays) -> Result<(), Refuse> {
        let a = world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.update(a, |a| a.days += req.days);
        Ok(())
    }

    #[derive(Request)]
    pub struct ResetAccount {
        pub account: AccountId,
    }

    #[deed]
    pub fn reset_account(world: &World<Desk>, req: ResetAccount) -> Result<(), Refuse> {
        let account = world.hold(Account::key(req.account));
        world.delete(account.owned::<Folder>().filter(|f| f.title != ""));
        let notices = world.lock(Notice::group(req.account));
        world.delete(notices.all());
        world.update(Account::key(req.account), |a| a.days.set(0));
        Ok(())
    }

    #[derive(Request)]
    pub struct SendNotice {
        pub account: AccountId,
        pub notice: Id,
    }

    #[deed]
    pub fn send_notice(world: &World<Desk>, req: SendNotice) -> Result<(), Refuse> {
        world.require(Account::key(req.account), Refuse::NoAccount)?;
        world.insert(Notice::new().id(req.notice).account(req.account).acked(false));
        Ok(())
    }

    #[derive(Request)]
    pub struct AckNotice {
        pub notice: Id,
    }

    #[deed]
    pub fn ack_notice(world: &World<Desk>, req: AckNotice) -> Result<(), Refuse> {
        let n = world.require(Notice::key(req.notice), Refuse::NoAccount)?;
        world.update(n, |n| n.acked.set(true));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Account, Folder, Notice, Order],
            deeds: [checkout_order, create_account, update_profile, grant_days, reset_account, send_notice, ack_notice],
        }
    }
}

#[test]
fn an_account_found_by_handle_beside_account_writers_passes() {
    assert_eq!(export_and_check("accounts", &accounts::Desk::catalog(), &accounts::Desk::deployment()), (7, 1));
}

/// Notices deleted under their account's group lock; two other deeds add and acknowledge them.
mod notices {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AccountId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoticeId(pub String);

    #[kind(in = Desk, stored_as = "notices", ids = fresh)]
    pub struct Notice {
        #[key]
        pub id: NoticeId,
        #[group]
        pub account: AccountId,
        pub acked: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoNotice,
    }

    #[derive(Request)]
    pub struct ResetAccount {
        pub account: AccountId,
    }

    #[deed]
    pub fn reset_account(world: &World<Desk>, req: ResetAccount) -> Result<i64, Refuse> {
        let notices = world.lock(Notice::group(req.account));
        let n = notices.len();
        world.delete(notices.all());
        Ok(n)
    }

    #[derive(Request)]
    pub struct SendNotice {
        pub account: AccountId,
        pub notice: NoticeId,
    }

    #[deed]
    pub fn send_notice(world: &World<Desk>, req: SendNotice) -> Result<(), Refuse> {
        world.insert(Notice::new().id(req.notice).account(req.account).acked(false));
        Ok(())
    }

    #[derive(Request)]
    pub struct AckNotice {
        pub notice: NoticeId,
    }

    #[deed]
    pub fn ack_notice(world: &World<Desk>, req: AckNotice) -> Result<(), Refuse> {
        let n = world.require(Notice::key(req.notice), Refuse::NoNotice)?;
        world.update(n, |n| n.acked.set(true));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Notice],
            deeds: [reset_account, send_notice, ack_notice],
        }
    }
}

#[test]
fn notices_deleted_under_a_group_lock_beside_notice_writers_pass() {
    assert_eq!(export_and_check("notices", &notices::Desk::catalog(), &notices::Desk::deployment()), (3, 1));
}

/// Section items created, moved and deleted under their section's group lock, beside a deed that
/// lists every item and one that renames an item by key.
mod sections {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct SectionId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct ItemId(pub String);

    #[kind(in = Desk, stored_as = "section_items", ids = fresh)]
    pub struct SectionItem {
        #[key]
        pub id: ItemId,
        #[group]
        pub section: SectionId,
        pub pos: i64,
        pub title: String,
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
    pub fn create_item(world: &World<Desk>, req: CreateItem) -> Result<(), Refuse> {
        let items = world.lock(SectionItem::group(req.section));
        let n = items.len();
        items.insert(SectionItem::new().id(req.item).section(req.section).pos(n).title(""));
        Ok(())
    }

    #[derive(Request)]
    pub struct DeleteItem {
        pub section: SectionId,
        pub item: ItemId,
    }

    #[deed]
    pub fn delete_item(world: &World<Desk>, req: DeleteItem) -> Result<(), Refuse> {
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
    pub fn move_item(world: &World<Desk>, req: MoveItem) -> Result<(), Refuse> {
        let items = world.lock(SectionItem::group(req.section));
        let target = items.get(req.item).ok_or(Refuse::NotFound)?;
        let above = items.filter(|i| i.pos == target.pos - 1).one().ok_or(Refuse::AtTop)?;
        world.update(target, |i| i.pos -= 1);
        world.update(above, |i| i.pos += 1);
        Ok(())
    }

    #[derive(Request)]
    pub struct RenameItem {
        pub item: ItemId,
        pub title: String,
    }

    #[deed]
    pub fn rename_item(world: &World<Desk>, req: RenameItem) -> Result<(), Refuse> {
        let it = world.require(SectionItem::key(req.item), Refuse::NotFound)?;
        world.update(it, |i| i.title.set(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct PublishSection {
        pub title: String,
    }

    /// Decides on every untitled item of the kind, in any section, and titles them.
    #[deed]
    pub fn publish_section(world: &World<Desk>, req: PublishSection) -> Result<(), Refuse> {
        let drafts = world.get(SectionItem::filter(|i| i.title == ""));
        world.ensure(!drafts.is_empty(), Refuse::NotFound)?;
        world.update(drafts, |i| i.title.set(req.title));
        Ok(())
    }

    #[derive(Request)]
    pub struct ListItems {
        pub min: i64,
    }

    #[deed]
    pub fn list_items(world: &World<Desk>, req: ListItems) -> Result<i64, Refuse> {
        Ok(world.get(SectionItem::filter(|i| i.pos >= req.min)).len())
    }

    app! {
        pub Desk {
            kinds: [SectionItem],
            deeds: [create_item, delete_item, move_item, rename_item, publish_section, list_items],
        }
    }
}

#[test]
fn group_locked_moves_beside_a_whole_kind_reader_and_a_key_writer_pass() {
    assert_eq!(export_and_check("sections", &sections::Desk::catalog(), &sections::Desk::deployment()), (6, 1));
}

/// On Postgres: the `Template#row` lock `start_run` holds shared at its landing is the lock
/// `create_template`'s insert now waits for.
///
/// - T1: `start_run(T1)` reads and decides, and is held after its last statement (`Conn::pause`),
///   its locks taken: it holds `Template#row` of `T1` shared (seen in `pg_locks`).
/// - T2: the test holds `Template#row` of `T9` shared the same way, as a `start_run(T9)` would;
///   `create_template(T9)` decides (`T9` absent) and is seen waiting on that lock at its landing.
/// - T3: both are let go; every request commits.
///
/// (`create_template(T1)` itself cannot meet `start_run(T1)` at a landing: `start_run` needs `T1`
/// present, `create_template` needs it absent, so the second one is refused at its read.)
#[test]
fn an_insert_waits_for_the_template_row_lock_on_postgres() {
    use mithaq::{Out, Req};
    use mithaq_pg::pg::{execute, Conn, Pg, Strategy};
    use std::time::Duration;
    use templates::*;

    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    const SCHEMA: &str = "CREATE TABLE templates (id uuid PRIMARY KEY, title text NOT NULL, published boolean NOT NULL);
CREATE TABLE template_items (id uuid PRIMARY KEY, template_id uuid NOT NULL, pos bigint NOT NULL);
CREATE TABLE runs (id uuid PRIMARY KEY, template_id uuid NOT NULL, title text NOT NULL, total bigint NOT NULL);
INSERT INTO templates VALUES ('00000000-0000-0000-0000-000000000001', 'one', true);
INSERT INTO template_items VALUES ('00000000-0000-0000-0000-000000000101', '00000000-0000-0000-0000-000000000001', 0), ('00000000-0000-0000-0000-000000000102', '00000000-0000-0000-0000-000000000001', 1);";
    const KEY: i64 = 4_242_424_251;
    const T1: &str = "00000000-0000-0000-0000-000000000001";
    const T9: &str = "00000000-0000-0000-0000-000000000009";
    const R1: &str = "00000000-0000-0000-0000-000000000201";
    let row_lock = |t: &str| format!("hashtext(concat_ws('|', 'Template#row', ('{t}')::text))::int8");
    // a shared advisory lock on `key`, held (`granted`) or waited for
    let advisory = |key: &str, granted: bool| format!("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND mode = 'ShareLock' AND granted = {granted} AND ((classid::int8 << 32) | objid::int8) = {key}");
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/lock-propagation-pg");
    std::fs::create_dir_all(&root).unwrap();
    let pg = Pg::start(&root.canonicalize().unwrap(), 55451, false);
    pg.fresh_db("templates", SCHEMA);
    let url = pg.url("templates");
    let cx = std::sync::Arc::new(mithaq_pg::context(&Desk::catalog(), Desk::deployment()));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            let (test, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
            tokio::spawn(driver);
            let n = |sql: String| {
                let test = &test;
                async move { test.query_one(&sql, &[]).await.expect("pg_locks").get::<_, i64>(0) }
            };
            let until = |sql: String, what: &'static str| {
                let n = &n;
                async move { tokio::time::timeout(Duration::from_secs(10), async { while n(sql.clone()).await == 0 { tokio::time::sleep(Duration::from_millis(2)).await } }).await.expect(what) }
            };
            test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
            // T1: start_run(T1) held after its last statement, its locks taken
            let mut a = Conn::connect(&url, Duration::ZERO).await;
            a.pause = Some((usize::MAX, KEY));
            let c1 = cx.clone();
            let run = tokio::task::spawn_local(async move {
                let (stats, out): (_, Option<Result<Out<()>, Refuse>>) = execute::<start_run>(&c1, &mut a, &Req::new(StartRun { template: TemplateId(T1.into()), run: Id(R1.into()) }), Strategy::Planned).await;
                out.map(|r| r.map(|o| o.plain())).unwrap_or_else(|| panic!("start_run: a fault: {:?}", stats.fault))
            });
            until(advisory(&row_lock(T1), true), "start_run never held Template#row of T1 shared").await;
            // T2: the test holds Template#row of T9 shared; create_template(T9) waits for it
            test.execute(&format!("SELECT pg_advisory_lock_shared({})", row_lock(T9)), &[]).await.expect("the test holds T9");
            let mut b = Conn::connect(&url, Duration::ZERO).await;
            let c2 = cx.clone();
            let create = tokio::task::spawn_local(async move {
                let (stats, out): (_, Option<Result<Out<()>, Refuse>>) = execute::<create_template>(&c2, &mut b, &Req::new(CreateTemplate { template: TemplateId(T9.into()), title: "nine".into() }), Strategy::Planned).await;
                out.map(|r| r.map(|o| o.plain())).unwrap_or_else(|| panic!("create_template: a fault: {:?}", stats.fault))
            });
            let waits = format!("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND mode = 'ExclusiveLock' AND NOT granted AND ((classid::int8 << 32) | objid::int8) = {}", row_lock(T9));
            until(waits, "create_template never waited for Template#row of T9").await;
            assert!(!create.is_finished(), "create_template committed under a shared Template#row");
            // T3: everything let go
            test.execute(&format!("SELECT pg_advisory_unlock_shared({})", row_lock(T9)), &[]).await.expect("the test lets T9 go");
            test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
            assert_eq!(create.await.expect("create_template panicked"), Ok(()));
            assert_eq!(run.await.expect("start_run panicked"), Ok(()));
            assert_eq!(n(format!("SELECT count(*) FROM templates WHERE id = '{T9}'")).await, 1);
            assert_eq!(n(format!("SELECT total FROM runs WHERE id = '{R1}'")).await, 2);
        })
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
