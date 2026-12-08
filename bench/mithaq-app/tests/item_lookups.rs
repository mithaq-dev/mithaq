//! A record looked up per item of a request list (B3) and a group's records joined to another kind
//! at an insert per record (B2), each beside the deeds that write what it reads: exported, checked
//! in `whole.miq`, and run in memory.

use mithaq::prelude::*;
use mithaq_pg::prelude::*;

fn export(what: &str, cat: &mithaq::inspect::Catalog, dep: &mithaq_planner::Deployment) -> mithaq_cli::Exported {
    let ex = cat.with_registry(|| mithaq_cli::export(cat, dep)).unwrap_or_else(|e| panic!("{what}: export: {e:#?}"));
    assert!(ex.left_out.is_empty(), "{what}: nothing left out: {:?}", ex.left_out);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(what);
    let _ = std::fs::create_dir_all(&dir);
    for (f, t) in [("whole.miq", &ex.whole), ("names.txt", &ex.names), ("spans.json", &ex.spans), ("controls.miq", &ex.controls)] {
        std::fs::write(dir.join(f), t).unwrap();
    }
    ex
}

/// Each design's id and the lacks of its refusals (none: it passes).
fn verdicts(batch: &str) -> Vec<(String, Vec<String>)> {
    let checker = mithaq_cli::checker_path().expect("mithaq-check (lean/.lake/build/bin)");
    let answers = mithaq_cli::check_batch(&checker, batch).expect("mithaq-check runs");
    answers
        .iter()
        .map(|a| {
            let lacks = a["refusals"].as_array().into_iter().flatten().map(|r| format!("{}/{}", r["rule"].as_str().unwrap_or("?"), r["lack"]["name"].as_str().unwrap_or("?"))).collect();
            (a["id"].as_str().unwrap_or("?").to_string(), lacks)
        })
        .collect()
}

/// `batch` with no validation left: every deed's `readSetValidation` and every arena's `required`
/// and `runs` strategies out, so only locks can keep a read (the controls).
fn locks_only(batch: &str) -> String {
    let mut out = Vec::new();
    let mut lines = batch.lines();
    while let Some(l) = lines.next() {
        let t = l.trim_start();
        if t.starts_with("required: ") || t.starts_with("runs: ") {
            if t.ends_with('[') {
                for m in lines.by_ref() {
                    if m.trim() == "]" {
                        break;
                    }
                }
            }
            continue;
        }
        if t == "], optimistic=[" {
            out.push(l.replacen("], optimistic=[", "])", 1));
            let close = format!("{}])", " ".repeat(l.len() - t.len() - 1));
            for m in lines.by_ref() {
                if m == close {
                    break;
                }
            }
            continue;
        }
        out.push(l.to_string());
    }
    out.join("\n") + "\n"
}

/// The lacks of the one design of `batch`: every refusal's, or with `deed` those placed at it.
fn lacks(batch: &str, ex: &mithaq_cli::Exported, deed: Option<&str>) -> Vec<String> {
    let checker = mithaq_cli::checker_path().expect("mithaq-check (lean/.lake/build/bin)");
    let a = mithaq_cli::check_batch(&checker, batch).expect("mithaq-check runs").remove(0);
    let (by_deed, rest) = mithaq_cli::refusals_by_deed(&a, ex.deeds.len());
    let rs: Vec<_> = match deed {
        Some(d) => by_deed[ex.deeds.iter().position(|x| x == d).unwrap_or_else(|| panic!("no deed {d}"))].clone(),
        None => by_deed.into_iter().flatten().chain(rest).collect(),
    };
    rs.iter().map(|r| format!("{}/{}", r["rule"].as_str().unwrap_or("?"), r["lack"]["name"].as_str().unwrap_or("?"))).collect()
}

/// Every deed passes in the whole design: (deeds, designs).
fn all_pass(what: &str, ex: &mithaq_cli::Exported) -> (usize, usize) {
    let whole = verdicts(&ex.whole);
    let bad: Vec<_> = whole.iter().filter(|(_, l)| !l.is_empty()).collect();
    assert!(bad.is_empty(), "{what}: refused {bad:?}\n--- whole ---\n{}", ex.whole);
    (ex.deeds.len(), whole.len())
}

/// B3, pattern 1: every listed upload is looked up by the item's key and must be ready; one entry
/// inserted per item. `update_upload` changes an upload's readiness.
pub mod entries {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct UploadId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct EntryId(pub String);

    #[kind(in = Desk, stored_as = "uploads", ids = natural)]
    pub struct Upload {
        #[key]
        pub id: UploadId,
        pub ready: bool,
    }

    #[kind(in = Desk, stored_as = "entries", ids = natural)]
    pub struct Entry {
        #[key]
        pub id: EntryId,
        #[reference(to = Upload)]
        pub upload: UploadId,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoUpload,
        NotReady,
    }

    #[derive(Item)]
    pub struct Line {
        pub entry: EntryId,
        pub upload: UploadId,
    }

    #[derive(Request)]
    pub struct CreateEntries {
        pub items: Vec<Line>,
    }

    #[deed]
    pub fn create_entries_with_uploads(world: &World<Desk>, req: CreateEntries) -> Result<(), Refuse> {
        for item in req.items {
            let u = world.require(Upload::key(item.upload), Refuse::NoUpload)?;
            world.ensure(u.ready, Refuse::NotReady)?;
            world.insert(Entry::new().id(item.entry).upload(item.upload));
        }
        Ok(())
    }

    #[derive(Request)]
    pub struct UpdateUpload {
        pub upload: UploadId,
        pub ready: bool,
    }

    #[deed]
    pub fn update_upload(world: &World<Desk>, req: UpdateUpload) -> Result<(), Refuse> {
        let u = world.require(Upload::key(req.upload), Refuse::NoUpload)?;
        world.update(u, |u| u.ready.set(req.ready));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Upload, Entry],
            deeds: [create_entries_with_uploads, update_upload],
        }
    }
}

const UPLOAD_PER_ITEM: &str = "     lock a0 k0 g0 perItem(listSpec(1, 10000, 100), [0]) shared\n";

/// The lookup is exported as `every(list, [], follow Upload[item.upload] ..)` under a shared
/// per-item lock of uploads; presence is written `all [?s0.key]`. Both designs pass; with every
/// validation out the lock alone keeps the lookups, and without it they are refused.
#[test]
fn a_per_item_lookup_beside_its_kinds_writer_passes() {
    let ex = export("entries", &entries::Desk::catalog(), &entries::Desk::deployment());
    assert_eq!(all_pass("entries", &ex), (2, 1));
    let whole = &ex.whole;
    assert!(whole.contains(UPLOAD_PER_ITEM), "{whole}");
    assert!(whole.contains("follow k0[s0.0] all [?s0.key]") && !whole.contains("follow k0[s0.0] all []"), "{whole}");
    let bare = locks_only(whole);
    assert_eq!(lacks(&bare, &ex, None), Vec::<String>::new());
    assert_eq!(lacks(&bare.replacen(UPLOAD_PER_ITEM, "", 1), &ex, Some("create_entries_with_uploads")), ["Isolation/readsFact"]);
    // `update_upload` takes the upload's key lock; without it, it is not excluded
    let writer = "     lock a0 k0 g0 [in0]\n";
    assert_eq!(bare.matches(writer).count(), 1, "{bare}");
    assert_eq!(lacks(&bare.replacen(writer, "", 1), &ex, None), ["LockingDiscipline/writerNotLocked"]);
}

#[tokio::test]
async fn a_per_item_lookup_runs() -> Result<(), Fault> {
    use entries::*;
    let app = Desk::in_memory().with(Seed::new().put(Upload { id: UploadId("u1".into()), ready: true }).put(Upload { id: UploadId("u2".into()), ready: false }));
    let line = |e: &str, u: &str| Line { entry: EntryId(e.into()), upload: UploadId(u.into()) };
    assert_eq!(app.run(create_entries_with_uploads, CreateEntries { items: vec![line("e1", "u1"), line("e2", "u2")] }).await?, Err(Refuse::NotReady));
    assert_eq!(app.run(create_entries_with_uploads, CreateEntries { items: vec![line("e1", "u1"), line("e3", "u9")] }).await?, Err(Refuse::NoUpload));
    assert_eq!(app.run(update_upload, UpdateUpload { upload: UploadId("u2".into()), ready: true }).await?, Ok(()));
    assert_eq!(app.run(create_entries_with_uploads, CreateEntries { items: vec![line("e1", "u1"), line("e2", "u2")] }).await?, Ok(()));
    Ok(())
}

/// B3, pattern 2: every answer's attempt item is looked up by `(attempt, position)`, a value of the
/// call and an item part; one answer inserted per item, and the attempt marked submitted.
/// `add_attempt_item` adds items to an attempt; `update_attempt` sets its status.
pub mod attempts {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AttemptId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct AnswerId(pub String);

    #[kind(in = Desk, stored_as = "attempts", ids = natural)]
    pub struct Attempt {
        #[key]
        pub id: AttemptId,
        pub status: i64,
    }

    #[kind(in = Desk, stored_as = "attempt_items", ids = natural)]
    pub struct AttemptItem {
        #[key]
        #[group]
        pub attempt: AttemptId,
        #[key]
        pub pos: i64,
        pub points: i64,
    }

    #[kind(in = Desk, stored_as = "attempt_answers", ids = natural)]
    pub struct AttemptAnswer {
        #[key]
        pub id: AnswerId,
        pub attempt: AttemptId,
        pub pos: i64,
        pub answer: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoAttempt,
        NoItem,
        Closed,
    }

    #[derive(Item)]
    pub struct Ans {
        pub id: AnswerId,
        pub pos: i64,
        pub answer: i64,
    }

    #[derive(Request)]
    pub struct SubmitAttempt {
        pub attempt: AttemptId,
        pub answers: Vec<Ans>,
    }

    #[deed]
    pub fn submit_attempt(world: &World<Desk>, req: SubmitAttempt) -> Result<(), Refuse> {
        let a = world.require(Attempt::key(req.attempt), Refuse::NoAttempt)?;
        world.ensure(a.status == 0, Refuse::Closed)?;
        let items = world.lock(AttemptItem::group(req.attempt));
        for ans in req.answers {
            world.ensure(items.any(|i| i.pos == ans.pos && i.points > 0), Refuse::NoItem)?;
            world.insert(AttemptAnswer::new().id(ans.id).attempt(req.attempt).pos(ans.pos).answer(ans.answer));
        }
        world.update(a, |a| a.status.set(1));
        Ok(())
    }

    #[derive(Request)]
    pub struct AddAttemptItem {
        pub attempt: AttemptId,
        pub pos: i64,
        pub points: i64,
    }

    #[deed]
    pub fn add_attempt_item(world: &World<Desk>, req: AddAttemptItem) -> Result<(), Refuse> {
        let a = world.require(Attempt::key(req.attempt), Refuse::NoAttempt)?;
        world.ensure(a.status == 0, Refuse::Closed)?;
        world.insert(AttemptItem::new().attempt(req.attempt).pos(req.pos).points(req.points));
        Ok(())
    }

    #[derive(Request)]
    pub struct UpdateAttempt {
        pub attempt: AttemptId,
        pub status: i64,
    }

    #[deed]
    pub fn update_attempt(world: &World<Desk>, req: UpdateAttempt) -> Result<(), Refuse> {
        let a = world.require(Attempt::key(req.attempt), Refuse::NoAttempt)?;
        world.update(a, |a| a.status.set(req.status));
        Ok(())
    }

    #[derive(Request)]
    pub struct SetPoints {
        pub attempt: AttemptId,
        pub pos: i64,
        pub points: i64,
    }

    #[deed]
    pub fn set_points(world: &World<Desk>, req: SetPoints) -> Result<(), Refuse> {
        let ai = world.require(AttemptItem::key(req.attempt, req.pos), Refuse::NoItem)?;
        world.update(ai, |i| i.points.set(req.points));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Attempt, AttemptItem, AttemptAnswer],
            deeds: [submit_attempt, add_attempt_item, update_attempt, set_points],
        }
    }
}

/// The lookup by `(attempt, position)` through the attempt's locked group is exported as
/// `every(list, [], found (scan AttemptItem where all [s0.attempt == in0, s0.pos == s1.pos, ..]))`
/// under the group's exclusive lock; the item's writers take the group as writers do (`shared
/// intent`: the insert by its value, the set by key by the group of the stored record). All pass;
/// with every validation out the group lock alone keeps the lookups, and without it they are
/// refused.
#[test]
fn a_composite_lookup_per_item_beside_its_kinds_writers_passes() {
    let ex = export("attempts", &attempts::Desk::catalog(), &attempts::Desk::deployment());
    assert_eq!(all_pass("attempts", &ex), (4, 1));
    let whole = &ex.whole;
    let group = "     lock a0 k1 g1 [in0]\n";
    assert!(whole.contains(group) && whole.contains("found (scan k1 where all [s0.0 == in0, s0.1 == s1.0, s0.2 > 0])"), "{whole}");
    assert!(whole.contains("lock a0 k1 g1 [in0] shared intent") && whole.contains("lock a0 k1 g1 groupOf(1, (in0 pair in1), 1) shared intent"), "{whole}");
    let bare = locks_only(whole);
    assert_eq!(lacks(&bare, &ex, None), Vec::<String>::new());
    assert_eq!(bare.matches(group).count(), 1, "{bare}");
    assert_eq!(lacks(&bare.replacen(group, "", 1), &ex, Some("submit_attempt")), ["Isolation/inlineKind"]);
}

#[tokio::test]
async fn a_composite_lookup_per_item_runs() -> Result<(), Fault> {
    use attempts::*;
    let a = || AttemptId("a1".into());
    let app = Desk::in_memory().with(Seed::new().put(Attempt { id: a(), status: 0 }));
    let ans = |id: &str, pos, answer| Ans { id: AnswerId(id.into()), pos, answer };
    assert_eq!(app.run(add_attempt_item, AddAttemptItem { attempt: a(), pos: 1, points: 2 }).await?, Ok(()));
    assert_eq!(app.run(add_attempt_item, AddAttemptItem { attempt: a(), pos: 2, points: 0 }).await?, Ok(()));
    // position 2 is worth nothing yet, position 3 is absent
    assert_eq!(app.run(submit_attempt, SubmitAttempt { attempt: a(), answers: vec![ans("x1", 1, 7), ans("x2", 2, 8)] }).await?, Err(Refuse::NoItem));
    assert_eq!(app.run(submit_attempt, SubmitAttempt { attempt: a(), answers: vec![ans("x1", 1, 7), ans("x3", 3, 8)] }).await?, Err(Refuse::NoItem));
    assert_eq!(app.run(set_points, SetPoints { attempt: a(), pos: 2, points: 5 }).await?, Ok(()));
    assert_eq!(app.run(submit_attempt, SubmitAttempt { attempt: a(), answers: vec![ans("x1", 1, 7), ans("x2", 2, 8)] }).await?, Ok(()));
    assert_eq!(app.run(submit_attempt, SubmitAttempt { attempt: a(), answers: vec![] }).await?, Err(Refuse::Closed));
    assert_eq!(app.run(update_attempt, UpdateAttempt { attempt: a(), status: 0 }).await?, Ok(()));
    Ok(())
}

/// B2: a run copies every item of its template, each with the answer version of the question the
/// item names (a join by key per row of the template's locked items). `update_question` changes a
/// question's answer version; `add_template_item` adds an item to a template.
pub mod runs {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Desk;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct TemplateId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct QuestionId(pub String);
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct Id(pub String);

    #[kind(in = Desk, stored_as = "questions", ids = natural)]
    pub struct Question {
        #[key]
        pub id: QuestionId,
        pub answer_ver: i64,
    }

    #[kind(in = Desk, stored_as = "template_items", ids = natural)]
    pub struct TemplateItem {
        #[key]
        pub id: Id,
        #[group]
        pub template_id: TemplateId,
        #[reference(to = Question)]
        pub question_id: QuestionId,
    }

    #[kind(in = Desk, stored_as = "runs", ids = natural)]
    pub struct Run {
        #[key]
        pub id: Id,
        pub template_id: TemplateId,
    }

    #[kind(in = Desk, stored_as = "run_items", ids = natural)]
    pub struct RunItem {
        #[key]
        pub id: Id,
        pub run: Id,
        pub question_id: QuestionId,
        pub answer_ver: i64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NoQuestion,
    }

    #[derive(Request)]
    pub struct StartRun {
        pub run: Id,
        pub template: TemplateId,
    }

    #[deed]
    pub fn start_run(world: &World<Desk>, req: StartRun) -> Result<(), Refuse> {
        let items = world.lock_shared(TemplateItem::group(req.template));
        world.insert(Run::new().id(req.run).template_id(req.template));
        world.insert_each_joined(items.all(), |it| Question::key(it.question_id), |it, q| {
            RunItem::new().id(it.id).run(req.run).question_id(it.question_id).answer_ver(q.answer_ver)
        });
        Ok(())
    }

    #[derive(Request)]
    pub struct UpdateQuestion {
        pub question: QuestionId,
        pub answer_ver: i64,
    }

    #[deed]
    pub fn update_question(world: &World<Desk>, req: UpdateQuestion) -> Result<(), Refuse> {
        let q = world.require(Question::key(req.question), Refuse::NoQuestion)?;
        world.update(q, |q| q.answer_ver.set(req.answer_ver));
        Ok(())
    }

    #[derive(Request)]
    pub struct AddTemplateItem {
        pub item: Id,
        pub template: TemplateId,
        pub question: QuestionId,
    }

    #[deed]
    pub fn add_template_item(world: &World<Desk>, req: AddTemplateItem) -> Result<(), Refuse> {
        world.require(Question::key(req.question), Refuse::NoQuestion)?;
        world.insert(TemplateItem::new().id(req.item).template_id(req.template).question_id(req.question));
        Ok(())
    }

    app! {
        pub Desk {
            kinds: [Question, TemplateItem, Run, RunItem],
            deeds: [start_run, update_question, add_template_item],
        }
    }
}


/// The copy is exported as `each(source(r0), [join((scan Question), {.-1 = s0.question_id})], _,
/// [insert RunItem {.., .answer_ver = s0.answer_ver}])` under the template's group lock and, after
/// it, a shared per-row lock of questions on the rows' `question_id`. All pass; with every
/// validation out the per-row lock alone keeps the copied value, and without it the copy is
/// refused; `update_question` without its key lock is not excluded.
#[test]
fn a_joined_insert_beside_its_kinds_writers_passes() {
    let ex = export("runs", &runs::Desk::catalog(), &runs::Desk::deployment());
    assert_eq!(all_pass("runs", &ex), (3, 1));
    let whole = &ex.whole;
    let per_row = "     lock a0 k3 g0 perRow(0, [s0.2]) shared\n";
    assert!(whole.contains(&format!("     lock a0 k2 g1 [in1]\n{per_row}")), "the group lock, then the per-row lock:\n{whole}");
    assert!(whole.contains("each(source(r0), [join((scan k3), {.-1 = s0.2})], _, [\n      insert k1[s1.key] {.0 = s1.0, .1 = in0, .2 = s1.2, .3 = s0.1} abort"), "{whole}");
    let bare = locks_only(whole);
    assert_eq!(lacks(&bare, &ex, None), Vec::<String>::new());
    assert_eq!(lacks(&bare.replacen(per_row, "", 1), &ex, Some("start_run")), ["Isolation/inlineKind"]);
    // update_question's key lock
    let writer = "     lock a0 k3 g0 [in0]\n";
    assert_eq!(bare.matches(writer).count(), 1, "{bare}");
    assert_eq!(lacks(&bare.replacen(writer, "", 1), &ex, None), ["LockingDiscipline/writerNotLocked"]);
}

#[tokio::test]
async fn a_joined_insert_runs() -> Result<(), Fault> {
    use runs::*;
    let (t, q1, q2) = (|| TemplateId("t1".into()), || QuestionId("q1".into()), || QuestionId("q2".into()));
    let app = Desk::in_memory().with(Seed::new().put(Question { id: q1(), answer_ver: 3 }).put(Question { id: q2(), answer_ver: 5 }));
    let add = |i: &str, q: QuestionId| AddTemplateItem { item: Id(i.into()), template: t(), question: q };
    assert_eq!(app.run(add_template_item, add("i1", q1())).await?, Ok(()));
    assert_eq!(app.run(add_template_item, add("i2", q2())).await?, Ok(()));
    assert_eq!(app.run(add_template_item, add("i3", QuestionId("q9".into()))).await?, Err(Refuse::NoQuestion));
    assert_eq!(app.run(update_question, UpdateQuestion { question: q2(), answer_ver: 6 }).await?, Ok(()));
    assert_eq!(app.run(start_run, StartRun { run: Id("r1".into()), template: t() }).await?, Ok(()));
    Ok(())
}

// ---------------------------------------------------------------- Postgres

/// A cluster of its own for one Postgres test, or `None` (with a note) where `initdb` is missing.
fn cluster(name: &str, port: u16) -> Option<mithaq_pg::pg::Pg> {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return None;
    }
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../target/item-lookups-pg-{name}"));
    std::fs::create_dir_all(&root).unwrap();
    Some(mithaq_pg::pg::Pg::start(&root.canonicalize().unwrap(), port, false))
}

fn uuid(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

/// One request on Postgres under `Strategy::Planned`; a fault fails the test with its cause.
macro_rules! on_pg {
    ($deed:ty, $cx:expr, $conn:expr, $req:expr) => {{
        let (stats, out): (_, Option<Result<mithaq::Out<_>, _>>) = mithaq_pg::pg::execute::<$deed>(&$cx, &mut $conn, &mithaq::Req::new($req), mithaq_pg::pg::Strategy::Planned).await;
        out.map(|r| r.map(|o| o.plain())).unwrap_or_else(|| panic!("{}: a fault: {:?}", stringify!($deed), stats.fault))
    }};
}

/// The lookups per item on Postgres: `create_entries_with_uploads` held after its last statement
/// (`Conn::pause`) holds each listed upload's `Upload#row` shared, one lock per item; an
/// `update_upload` of one of them waits for it, and lands after.
#[test]
fn a_per_item_lookup_holds_each_items_record_on_postgres() {
    use entries::*;
    use mithaq_pg::pg::Conn;
    use std::time::Duration;
    let Some(pg) = cluster("entries", 55452) else { return };
    const KEY: i64 = 4_242_424_252;
    let (u1, u2, u3) = (uuid(1), uuid(2), uuid(3));
    pg.fresh_db(
        "entries",
        &format!(
            "CREATE TABLE uploads (id uuid PRIMARY KEY, ready boolean NOT NULL);
CREATE TABLE entries (id uuid PRIMARY KEY, upload uuid NOT NULL);
INSERT INTO uploads VALUES ('{u1}', true), ('{u2}', true), ('{u3}', true);"
        ),
    );
    let url = pg.url("entries");
    let cx = std::sync::Arc::new(mithaq_pg::context(&Desk::catalog(), Desk::deployment()));
    let row = |u: &str| format!("hashtext(concat_ws('|', 'Upload#row', ('{u}')::text))::int8");
    let held = |u: &str, mode: &str, granted: bool| format!("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND mode = '{mode}' AND granted = {granted} AND ((classid::int8 << 32) | objid::int8) = {}", row(u));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            let (test, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
            tokio::spawn(driver);
            let n = |sql: String| {
                let test = &test;
                async move { test.query_one(&sql, &[]).await.expect("query").get::<_, i64>(0) }
            };
            let until = |sql: String, what: &'static str| {
                let n = &n;
                async move { tokio::time::timeout(Duration::from_secs(10), async { while n(sql.clone()).await == 0 { tokio::time::sleep(Duration::from_millis(2)).await } }).await.expect(what) }
            };
            test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
            // T1: create_entries_with_uploads(u1, u2) held, its locks taken
            let mut a = Conn::connect(&url, Duration::ZERO).await;
            a.pause = Some((usize::MAX, KEY));
            let (c1, c2) = (cx.clone(), cx.clone());
            let lines = vec![Line { entry: EntryId(uuid(11)), upload: UploadId(u1.clone()) }, Line { entry: EntryId(uuid(12)), upload: UploadId(u2.clone()) }];
            let create = tokio::task::spawn_local(async move { on_pg!(create_entries_with_uploads, c1, a, CreateEntries { items: lines }) });
            until(held(&u1, "ShareLock", true), "the first item's upload was never held").await;
            assert_eq!(n(held(&u2, "ShareLock", true)).await, 1, "the second item's upload is held too");
            assert_eq!(n(held(&u3, "ShareLock", true)).await, 0, "an unlisted upload is not held");
            // T2: update_upload(u2) waits for the item's lock
            let mut b = Conn::connect(&url, Duration::ZERO).await;
            let u2b = u2.clone();
            let update = tokio::task::spawn_local(async move { on_pg!(update_upload, c2, b, UpdateUpload { upload: UploadId(u2b), ready: false }) });
            until(held(&u2, "ExclusiveLock", false), "update_upload never waited for the item's lock").await;
            assert!(!update.is_finished(), "update_upload landed under the item's lock");
            // T3: the first request commits, then the update lands
            test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
            assert_eq!(create.await.expect("create panicked"), Ok(()));
            assert_eq!(update.await.expect("update panicked"), Ok(()));
            assert_eq!(n("SELECT count(*) FROM entries".into()).await, 2);
            assert_eq!(n(format!("SELECT count(*) FROM uploads WHERE NOT ready AND id = '{u2}'")).await, 1);
        })
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// The joined insert on Postgres: `start_run` held after its last statement (`Conn::pause`) holds
/// each joined question's `Question#row` shared, one lock per item of the template; an
/// `update_question` of one of them waits for it, and lands after: the run copied the version the
/// question had when the run decided.
#[test]
fn a_joined_insert_holds_each_rows_record_on_postgres() {
    use mithaq_pg::pg::Conn;
    use runs::*;
    use std::time::Duration;
    let Some(pg) = cluster("runs", 55453) else { return };
    const KEY: i64 = 4_242_424_253;
    let (q1, q2, q3, t) = (uuid(1), uuid(2), uuid(3), uuid(21));
    pg.fresh_db(
        "runs",
        &format!(
            "CREATE TABLE questions (id uuid PRIMARY KEY, answer_ver bigint NOT NULL);
CREATE TABLE template_items (id uuid PRIMARY KEY, template_id uuid NOT NULL, question_id uuid NOT NULL);
CREATE TABLE runs (id uuid PRIMARY KEY, template_id uuid NOT NULL);
CREATE TABLE run_items (id uuid PRIMARY KEY, run uuid NOT NULL, question_id uuid NOT NULL, answer_ver bigint NOT NULL);
INSERT INTO questions VALUES ('{q1}', 3), ('{q2}', 5), ('{q3}', 7);
INSERT INTO template_items VALUES ('{i1}', '{t}', '{q1}'), ('{i2}', '{t}', '{q2}');",
            i1 = uuid(11),
            i2 = uuid(12)
        ),
    );
    let url = pg.url("runs");
    let cx = std::sync::Arc::new(mithaq_pg::context(&Desk::catalog(), Desk::deployment()));
    let row = |q: &str| format!("hashtext(concat_ws('|', 'Question#row', ('{q}')::text))::int8");
    let held = |q: &str, mode: &str, granted: bool| format!("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND mode = '{mode}' AND granted = {granted} AND ((classid::int8 << 32) | objid::int8) = {}", row(q));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::LocalSet::new().block_on(&rt, async {
            let (test, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.expect("connect");
            tokio::spawn(driver);
            let n = |sql: String| {
                let test = &test;
                async move { test.query_one(&sql, &[]).await.expect("query").get::<_, i64>(0) }
            };
            let until = |sql: String, what: &'static str| {
                let n = &n;
                async move { tokio::time::timeout(Duration::from_secs(10), async { while n(sql.clone()).await == 0 { tokio::time::sleep(Duration::from_millis(2)).await } }).await.expect(what) }
            };
            test.execute("SELECT pg_advisory_lock($1)", &[&KEY]).await.expect("the test holds the key");
            // T1: start_run held, its locks taken
            let mut a = Conn::connect(&url, Duration::ZERO).await;
            a.pause = Some((usize::MAX, KEY));
            let (c1, c2) = (cx.clone(), cx.clone());
            let (run_id, tt) = (uuid(31), t.clone());
            let start = tokio::task::spawn_local(async move { on_pg!(start_run, c1, a, StartRun { run: Id(run_id), template: TemplateId(tt) }) });
            until(held(&q1, "ShareLock", true), "the first row's question was never held").await;
            assert_eq!(n(held(&q2, "ShareLock", true)).await, 1, "the second row's question is held too");
            assert_eq!(n(held(&q3, "ShareLock", true)).await, 0, "a question no row names is not held");
            // T2: update_question(q2) waits for the row's lock
            let mut b = Conn::connect(&url, Duration::ZERO).await;
            let q2b = q2.clone();
            let update = tokio::task::spawn_local(async move { on_pg!(update_question, c2, b, UpdateQuestion { question: QuestionId(q2b), answer_ver: 9 }) });
            until(held(&q2, "ExclusiveLock", false), "update_question never waited for the row's lock").await;
            assert!(!update.is_finished(), "update_question landed under the row's lock");
            // T3: the run commits, then the update lands
            test.execute("SELECT pg_advisory_unlock($1)", &[&KEY]).await.expect("the test lets the key go");
            assert_eq!(start.await.expect("start panicked"), Ok(()));
            assert_eq!(update.await.expect("update panicked"), Ok(()));
            assert_eq!(n(format!("SELECT answer_ver FROM run_items WHERE question_id = '{q1}'")).await, 3);
            assert_eq!(n(format!("SELECT answer_ver FROM run_items WHERE question_id = '{q2}'")).await, 5);
            assert_eq!(n(format!("SELECT answer_ver FROM questions WHERE id = '{q2}'")).await, 9);
        })
    }));
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
