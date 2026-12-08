//! A `String` field over a column a text does not assign to (`date`, `jsonb`, ..): `Store::connect`
//! reads every declared table's column types from `pg_catalog` (`pg_attribute` + `pg_type`) and
//! casts each text-modelled field's values to its column's type, so an insert, an update, an
//! upsert (`ON CONFLICT DO UPDATE`) and a predicate on those columns all land — with no `42804`
//! and with `mithaq_pg::sql::CAST_COLUMNS` never set by the caller.
//!
//! The live half is skipped with a note where `initdb` is not on `PATH`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mithaq::prelude::*;
use mithaq_pg::pg::Pg;
use mithaq_pg::{Pool, PostgresStore};

mod diary {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Diary;

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct EventId(pub String);

    #[kind(in = Diary, stored_as = "events", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Event {
        #[key]
        pub id: EventId,
        pub label: String,
        pub on_date: String,
        pub expires_on: Option<String>,
        pub meta: Option<String>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        Missing,
        Early,
    }

    #[derive(Request)]
    pub struct Book {
        pub id: EventId,
        pub label: String,
        pub on_date: String,
        pub expires_on: Option<String>,
        pub meta: Option<String>,
    }

    #[deed]
    pub fn book(world: &World<Diary>, req: Book) -> Result<(), Refuse> {
        world.insert(Event::new().id(req.id).label(req.label).on_date(req.on_date).expires_on(req.expires_on).meta(req.meta));
        Ok(())
    }

    #[derive(Request)]
    pub struct Move {
        pub id: EventId,
        pub label: String,
        pub on_date: String,
        pub expires_on: Option<String>,
        pub meta: Option<String>,
    }

    /// Every field but the key: `INSERT .. ON CONFLICT (id) DO UPDATE SET ..`.
    #[deed]
    pub fn move_event(world: &World<Diary>, req: Move) -> Result<(), Refuse> {
        world.put(Event::new().id(req.id).label(req.label).on_date(req.on_date).expires_on(req.expires_on).meta(req.meta));
        Ok(())
    }

    #[derive(Request)]
    pub struct Extend {
        pub id: EventId,
        pub expires_on: String,
    }

    /// `UPDATE events SET expires_on = '..'::text::date`.
    #[deed]
    pub fn extend(world: &World<Diary>, req: Extend) -> Result<(), Refuse> {
        let e = world.require(Event::key(req.id), Refuse::Missing)?;
        world.update(e, |e| e.expires_on.set(req.expires_on));
        Ok(())
    }

    #[derive(Request)]
    pub struct DropExpiry {
        pub id: EventId,
    }

    /// `UPDATE events SET expires_on = NULL::text::date`.
    #[deed]
    pub fn drop_expiry(world: &World<Diary>, req: DropExpiry) -> Result<(), Refuse> {
        let e = world.require(Event::key(req.id), Refuse::Missing)?;
        world.update(e, |e| e.expires_on.set(None));
        Ok(())
    }

    #[derive(Request)]
    pub struct Check {
        pub id: EventId,
        pub on_date: String,
        pub other: String,
        pub meta: String,
    }

    /// The record as read (its date as its text) and a selection over the date and the jsonb.
    #[deed]
    pub fn check(world: &World<Diary>, req: Check) -> Result<(), Refuse> {
        let e = world.require(Event::key(req.id), Refuse::Missing)?;
        world.ensure(e.on_date == req.on_date, Refuse::Early)?;
        let hits = world.get(Event::filter(|x| x.on_date != req.other && x.meta == Some(req.meta.clone())));
        world.ensure(!hits.is_empty(), Refuse::Missing)?;
        Ok(())
    }

    app! {
        pub Diary {
            kinds: [Event],
            deeds: [book, move_event, extend, drop_expiry, check],
        }
    }

    pub const SCHEMA: &str = "
CREATE TABLE events (
  id uuid PRIMARY KEY,
  label text NOT NULL,
  on_date date NOT NULL,
  expires_on date,
  meta jsonb
);";
}

fn eid(n: u32) -> diary::EventId {
    diary::EventId(format!("00000000-0000-0000-0000-00000000{n:04}"))
}

/// `p` relative to the current directory (`Pg::start` resolves it back).
fn relative(p: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let mut up = PathBuf::new();
    for a in cwd.ancestors() {
        if let Ok(rest) = p.strip_prefix(a) {
            return up.join(rest);
        }
        up.push("..");
    }
    p.to_path_buf()
}

/// What `connect` detected renders as a typed value and a typed parameter: the cast is on the
/// column's side of every literal (`'..'::text::date`, `$1::text::date`), so Postgres never sees a
/// bare `text` against a `date`/`jsonb` column (`42804`).
#[test]
fn a_detected_cast_states_the_columns_type() {
    use mithaq::inspect::{register, Atom, CmpOp, Expr, Src, Value};
    use mithaq_pg::sql::{self, Ctx, Pg};

    for k in diary::Diary::catalog().kinds {
        register(&k);
    }
    sql::record_casts(vec![
        ("Event".into(), "on_date".into(), "date".into()),
        ("Event".into(), "expires_on".into(), "date".into()),
        ("Event".into(), "meta".into(), "jsonb".into()),
    ]);

    // a value written, a value that is nothing, and a value read back
    assert_eq!(sql::col_lit("Event", "on_date", &Value::Text("2026-01-01".into())), "'2026-01-01'::text::date");
    assert_eq!(sql::col_lit("Event", "expires_on", &Value::Null), "NULL::text::date");
    assert_eq!(sql::col_lit("Event", "meta", &Value::Text("{\"v\": 1}".into())), "'{\"v\": 1}'::text::jsonb");
    assert_eq!(sql::read_col("Event", "on_date", "e.\"on_date\""), "(e.\"on_date\")::text");
    // a field over a column a text assigns to is left as it is
    assert_eq!(sql::col_lit("Event", "label", &Value::Text("open".into())), "'open'::text");
    assert_eq!(sql::read_col("Event", "label", "e.\"label\""), "e.\"label\"");

    // a comparison's value side takes the column's type: `=`, `!=`, and an ordering
    let dep = mithaq_pg::deployment(&[("Event", "events")], &[]);
    let pg = Pg::new(dep.keeper("Records").expect("Records"));
    let ctx = Ctx { elems: vec![(0, "e".into())], current: true };
    let at = |field: &str, op: CmpOp, v: &str| {
        let l = Expr::Field { src: Src::Elem { kind: "Event".into(), depth: 0 }, field: field.into(), val: None };
        Atom::Cmp { l, op, r: Expr::Lit(Value::Text(v.into())) }
    };
    assert_eq!(pg.atom(&at("on_date", CmpOp::Eq, "2026-01-01"), 0, &ctx).unwrap(), "e.\"on_date\" = ('2026-01-01')::date");
    assert_eq!(pg.atom(&at("on_date", CmpOp::Lt, "2026-01-01"), 0, &ctx).unwrap(), "e.\"on_date\" < ('2026-01-01')::date");
    assert_eq!(pg.atom(&at("on_date", CmpOp::Ge, "2026-01-01"), 1, &ctx).unwrap(), "(e.\"on_date\" >= ('2026-01-01')::date) IS NOT TRUE");
    assert_eq!(pg.atom(&at("meta", CmpOp::Ne, "{\"v\": 1}"), 0, &ctx).unwrap(), "e.\"meta\" IS DISTINCT FROM ('{\"v\": 1}')::jsonb");

    // the runtime's parameter: its type is `text`, and the statement casts it to the column's
    let s = mithaq_pg::conn::shape(&format!("UPDATE events SET on_date = {} WHERE id = '00000000-0000-0000-0000-000000000001'::uuid", sql::col_lit("Event", "on_date", &Value::Text("2026-01-01".into())))).unwrap();
    assert_eq!(s.text(), "UPDATE events SET on_date = $1::text::date WHERE id = $2::uuid");
    assert_eq!(s.types()[0], tokio_postgres::types::Type::TEXT);
}

#[test]
fn a_text_field_over_date_and_jsonb_lands_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = relative(&Path::new(env!("CARGO_TARGET_TMPDIR")).join("pg-casts"));
    let pg = Pg::start(&root, 55498, false);
    let result = std::panic::catch_unwind(|| {
        pg.fresh_db("pg_casts", diary::SCHEMA);
        // a column every insert must give that `Event` does not declare: `connect` refuses it, not
        // the first insert (23502)
        pg.fresh_db("pg_required", &format!("{}\nALTER TABLE events ADD COLUMN owner_id bigint NOT NULL;", diary::SCHEMA));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let err = diary::Diary::connect(Pool::new(&pg.url("pg_required"), Duration::ZERO)).await.err().expect("a required column no field declares is refused");
            let err = format!("{err:?}");
            assert!(err.contains("NOT NULL `owner_id`") && err.contains("23502"), "{err}");
        });
        rt.block_on(scenario(&pg.url("pg_casts")))
    });
    pg.stop();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

async fn scenario(url: &str) {
    use diary::*;
    let (db, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    // no `CAST_COLUMNS` set: `connect` reads the columns' types itself
    let app = Diary::connect(Pool::new(url, Duration::ZERO)).await.expect("the schema matches");

    // 1. insert: a required date, an absent date, absent jsonb, and a plain text
    assert_eq!(app.run(book, Book { id: eid(1), label: "open".into(), on_date: "2026-01-01".into(), expires_on: Some("2026-02-01".into()), meta: Some("{\"v\": 1}".into()) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(book, Book { id: eid(2), label: "shut".into(), on_date: "2026-03-01".into(), expires_on: None, meta: None }).await.unwrap(), Ok(()));
    assert_eq!(
        rows(&db).await,
        vec![
            ("00000000-0000-0000-0000-000000000001".into(), "open".into(), "2026-01-01".into(), Some("2026-02-01".into()), Some("{\"v\": 1}".into())),
            ("00000000-0000-0000-0000-000000000002".into(), "shut".into(), "2026-03-01".into(), None, None),
        ],
        "the dates and the jsonb round-trip as their texts"
    );
    let tys = db.query_one("SELECT pg_typeof(on_date)::text, pg_typeof(expires_on)::text, pg_typeof(meta)::text FROM events LIMIT 1", &[]).await.unwrap();
    assert_eq!((tys.get::<_, String>(0), tys.get::<_, String>(1), tys.get::<_, String>(2)), ("date".into(), "date".into(), "jsonb".into()), "the columns are the types the model holds as text");

    // 2. upsert: a record that is there (an update) and one that is not (an insert)
    assert_eq!(app.run(move_event, Move { id: eid(2), label: "moved".into(), on_date: "2026-03-02".into(), expires_on: Some("2026-04-01".into()), meta: Some("{\"v\": 2}".into()) }).await.unwrap(), Ok(()));
    assert_eq!(app.run(move_event, Move { id: eid(3), label: "new".into(), on_date: "2026-05-01".into(), expires_on: None, meta: Some("{\"v\": 3}".into()) }).await.unwrap(), Ok(()));
    assert_eq!(rows(&db).await[1], ("00000000-0000-0000-0000-000000000002".into(), "moved".into(), "2026-03-02".into(), Some("2026-04-01".into()), Some("{\"v\": 2}".into())), "the upsert updated the date and the jsonb");
    assert_eq!(rows(&db).await.len(), 3, "the upsert inserted where the record was absent");

    // 3. update: a date set, and a date cleared to NULL
    assert_eq!(app.run(extend, Extend { id: eid(1), expires_on: "2026-02-02".into() }).await.unwrap(), Ok(()));
    assert_eq!(app.run(drop_expiry, DropExpiry { id: eid(3) }).await.unwrap(), Ok(()));

    // 4. a read by key (the date comes back as its text) and a selection over the date and the jsonb
    assert_eq!(app.run(check, Check { id: eid(1), on_date: "2026-01-01".into(), other: "1999-01-01".into(), meta: "{\"v\": 1}".into() }).await.unwrap(), Ok(()));
    assert_eq!(app.run(check, Check { id: eid(1), on_date: "2026-01-02".into(), other: "1999-01-01".into(), meta: "{\"v\": 1}".into() }).await.unwrap(), Err(Refuse::Early), "the record read holds the date's text");
    assert_eq!(app.run(check, Check { id: eid(1), on_date: "2026-01-01".into(), other: "1999-01-01".into(), meta: "{\"v\": 9}".into() }).await.unwrap(), Err(Refuse::Missing), "a selection over a jsonb value that no record holds");

    assert_eq!(
        rows(&db).await,
        vec![
            ("00000000-0000-0000-0000-000000000001".into(), "open".into(), "2026-01-01".into(), Some("2026-02-02".into()), Some("{\"v\": 1}".into())),
            ("00000000-0000-0000-0000-000000000002".into(), "moved".into(), "2026-03-02".into(), Some("2026-04-01".into()), Some("{\"v\": 2}".into())),
            ("00000000-0000-0000-0000-000000000003".into(), "new".into(), "2026-05-01".into(), None, Some("{\"v\": 3}".into())),
        ],
        "every date and jsonb round-trips as its text"
    );
}

/// The records' columns as text, ordered: `(id, label, on_date, expires_on, meta)`.
async fn rows(db: &tokio_postgres::Client) -> Vec<(String, String, String, Option<String>, Option<String>)> {
    db.query("SELECT id::text, label, on_date::text, expires_on::text, meta::text FROM events ORDER BY id", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect()
}

// ------------------------------------------------------------------ Ty::Enum + String text newtype + uuid::Uuid

mod mood_board {
    use super::*;

    #[store(keeper = postgres)]
    pub struct MoodBoard;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct NoteId(pub uuid::Uuid);

    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    #[stored(key)]
    pub struct ExtKey(pub String);

    /// Plain `String` newtype without `#[stored(key)]` — defaults to `Ty::Text`, NOT `::uuid`.
    #[derive(Stored, Clone, Debug, PartialEq, Eq)]
    pub struct FolderName(pub String);

    #[derive(Finite, Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Mood {
        Calm,
        Busy,
    }

    #[kind(in = MoodBoard, stored_as = "mood_notes", ids = fresh)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct MoodNote {
        #[key]
        pub id: NoteId,
        pub owner_id: uuid::Uuid,
        pub ext_key: ExtKey,
        pub folder_name: FolderName,
        pub mood: Mood,
        pub prev_mood: Option<Mood>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
    pub enum Refuse {
        NotFound,
        WrongMood,
    }

    #[derive(Request)]
    pub struct CreateNote {
        pub id: NoteId,
        pub owner_id: uuid::Uuid,
        pub ext_key: ExtKey,
        pub folder_name: FolderName,
        pub mood: Mood,
    }

    #[deed]
    pub fn create_note(world: &World<MoodBoard>, req: CreateNote) -> Result<(), Refuse> {
        world.insert(
            MoodNote::new()
                .id(req.id)
                .owner_id(req.owner_id)
                .ext_key(req.ext_key)
                .folder_name(req.folder_name)
                .mood(req.mood),
        );
        Ok(())
    }

    #[derive(Request)]
    pub struct SetMood {
        pub id: NoteId,
        pub mood: Mood,
    }

    #[deed]
    pub fn set_mood(world: &World<MoodBoard>, req: SetMood) -> Result<(), Refuse> {
        let note = world.require(MoodNote::key(req.id), Refuse::NotFound)?;
        let prev = note.mood;
        world.update(note, |n| {
            n.prev_mood.set(Some(prev));
            n.mood.set(req.mood);
        });
        Ok(())
    }

    #[derive(Request)]
    pub struct CheckMood {
        pub id: NoteId,
        pub expected_mood: Mood,
        pub expected_folder: FolderName,
    }

    #[derive(Answer, Debug, PartialEq, Eq)]
    pub struct NoteSummary {
        pub owner_id: uuid::Uuid,
        pub folder_name: FolderName,
        pub mood: Mood,
    }

    #[deed]
    pub fn check_mood(world: &World<MoodBoard>, req: CheckMood) -> Result<NoteSummary, Refuse> {
        let note = world.require(MoodNote::key(req.id), Refuse::NotFound)?;
        world.ensure(note.mood == req.expected_mood, Refuse::WrongMood)?;
        let hits = world.get(MoodNote::filter(|n| {
            n.mood == req.expected_mood && n.folder_name == req.expected_folder
        }));
        world.ensure(!hits.is_empty(), Refuse::NotFound)?;
        Ok(rec!(NoteSummary {
            owner_id: note.owner_id,
            folder_name: note.folder_name,
            mood: note.mood,
        }))
    }

    app! {
        pub MoodBoard {
            kinds: [MoodNote],
            deeds: [create_note, set_mood, check_mood],
        }
    }

    pub const SCHEMA: &str = "
CREATE TYPE mood AS ENUM ('calm', 'busy');
CREATE TABLE mood_notes (
  id uuid PRIMARY KEY,
  owner_id uuid NOT NULL,
  ext_key uuid NOT NULL,
  folder_name text NOT NULL,
  mood mood NOT NULL,
  prev_mood mood
);";
}

#[test]
fn finite_enum_custom_pg_enum_and_text_uuid_newtypes_on_postgres() {
    if std::process::Command::new("initdb").arg("--version").output().is_err() {
        eprintln!("skipped: initdb is not on PATH");
        return;
    }
    let root = relative(&Path::new(env!("CARGO_TARGET_TMPDIR")).join("pg-casts-enum-uuid"));
    let _ = std::fs::remove_dir_all(&root);
    let pg = Pg::start(&root, mithaq_pg::pg_process::free_port(), false);
    let result = std::panic::catch_unwind(|| {
        pg.fresh_db("enum_uuid", mood_board::SCHEMA);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(enum_uuid_scenario(&pg.url("enum_uuid")));
    });
    pg.stop();
    let _ = std::fs::remove_dir_all(&root);
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

async fn enum_uuid_scenario(url: &str) {
    use mood_board::*;

    let (db, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);

    // 1. Standard `connect()` with zero manual `CAST_COLUMNS`: auto-detects `::mood` cast.
    let admin_pool = Pool::new(url, Duration::ZERO);
    let app = MoodBoard::connect(admin_pool.clone())
        .await
        .expect("connect MoodBoard");

    let n1 = NoteId(uuid::Uuid::parse_str("10000000-0000-4000-8000-000000000001").unwrap());
    let owner = uuid::Uuid::parse_str("20000000-0000-4000-8000-000000000001").unwrap();
    let ext = ExtKey("30000000-0000-4000-8000-000000000001".into());
    let folder = FolderName("Biology & Chemistry #1 (not a UUID)".into());

    assert_eq!(
        app.run(
            create_note,
            CreateNote {
                id: n1,
                owner_id: owner,
                ext_key: ext.clone(),
                folder_name: folder.clone(),
                mood: Mood::Calm,
            },
        )
        .await
        .expect("insert enum + text newtype + uuid"),
        Ok(())
    );
    assert_eq!(
        app.run(set_mood, SetMood { id: n1, mood: Mood::Busy })
            .await
            .expect("update enum"),
        Ok(())
    );
    let summary = app
        .run(
            check_mood,
            CheckMood {
                id: n1,
                expected_mood: Mood::Busy,
                expected_folder: folder.clone(),
            },
        )
        .await
        .expect("read + filter enum")
        .expect("matched note");
    assert_eq!(
        summary,
        NoteSummary {
            owner_id: owner,
            folder_name: folder.clone(),
            mood: Mood::Busy,
        }
    );

    // 2. Online `emit_sql_for_pool` + `Connect::no_ddl()` under a least-privilege role.
    let ddl = MoodBoard::emit_sql_for_pool(&admin_pool)
        .await
        .expect("emit_sql_for_pool");
    db.batch_execute(&ddl).await.expect("apply emitted DDL");
    db.batch_execute(
        "REVOKE CREATE ON SCHEMA public FROM PUBLIC;\
         CREATE ROLE mood_app_user LOGIN PASSWORD 'pw';\
         GRANT USAGE ON SCHEMA public TO mood_app_user;\
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO mood_app_user;\
         GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO mood_app_user;",
    )
    .await
    .expect("create restricted role");

    let low_url = url.replace("user=mithaq", "user=mood_app_user password=pw");
    assert!(low_url.contains("user=mood_app_user"), "unexpected pg url: {url}");
    let (low_c, low_bg) = tokio_postgres::connect(&low_url, tokio_postgres::NoTls).await.expect("low connect");
    tokio::spawn(low_bg);
    let low_user: String = low_c.query_one("SELECT current_user::text", &[]).await.unwrap().get(0);
    assert_eq!(low_user, "mood_app_user");
    let low_app = MoodBoard::connect(Pool::connect(&low_url).expect("low pool"))
        .no_ddl()
        .await
        .expect("connect MoodBoard with no_ddl under restricted role");

    let n2 = NoteId(uuid::Uuid::parse_str("10000000-0000-4000-8000-000000000002").unwrap());
    let folder2 = FolderName("Physics — Mechanics".into());
    assert_eq!(
        low_app
            .run(
                create_note,
                CreateNote {
                    id: n2,
                    owner_id: owner,
                    ext_key: ext,
                    folder_name: folder2.clone(),
                    mood: Mood::Calm,
                },
            )
            .await
            .expect("no_ddl insert enum"),
        Ok(())
    );
    assert_eq!(
        low_app
            .run(set_mood, SetMood { id: n2, mood: Mood::Busy })
            .await
            .expect("no_ddl update enum"),
        Ok(())
    );
    let s2 = low_app
        .run(
            check_mood,
            CheckMood {
                id: n2,
                expected_mood: Mood::Busy,
                expected_folder: folder2.clone(),
            },
        )
        .await
        .expect("no_ddl check enum")
        .expect("matched note 2");
    assert_eq!(s2.mood, Mood::Busy);
    assert_eq!(s2.folder_name, folder2);
}
