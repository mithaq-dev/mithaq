// Positive test: unified `#[store]`, `#[kind]` (plain struct, composite key, uniques,
// enforced references, `#[owner]`, `#[group]`, `#[index]`, `#[check]`, `K::new()`, `rec!`),
// and `app!`.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Desk;

#[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HolderId(pub i64);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct NoteId(pub String);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NegativeScore,
}

#[kind(in = Desk, stored_as = "holders")]
#[check(score >= 0, refuses = Refuse::NegativeScore)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    #[key]
    pub id: HolderId,
    #[unique]
    pub handle: String,
    pub score: i64,
}

#[kind(in = Desk, stored_as = "notes", ids = fresh)]
#[unique(holder, title)]
#[index(holder, title)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    #[key]
    pub id: NoteId,
    #[owner]
    #[group]
    #[reference(to = Holder, enforced)]
    pub holder: HolderId,
    pub title: String,
    pub body: Option<String>,
}

#[derive(Request)]
pub struct Ping {
    pub holder: HolderId,
}

#[deed]
pub fn ping(world: &mithaq::World<Desk>, req: Ping) -> Result<(), Refuse> {
    let _ = world.read(Holder::key(req.holder));
    let _ = world.read(Holder::by_handle("ada"));
    let _ = world.read(Note::by_holder_and_title(req.holder, "hello"));
    let _ = Note::new().id(NoteId("n3".into())).title("hello").body(None).build();
    Ok(())
}

app! {
    pub Desk {
        kinds: [Holder, Note],
        deeds: [ping],
    }
}

fn main() {
    // Plain Rust structs remain usable in fixtures and tests.
    let h = Holder {
        id: HolderId(1),
        handle: "ada".into(),
        score: 10,
    };
    assert_eq!(h.score, 10);

    mithaq::with_run(|| {
        // Optional `body` can be omitted, passed `Val::none()`, or passed bare `None` via `rec!`.
        let _ = Note::insert(Note::new().id(NoteId("n1".into())).title("hello"));
        let _ = Note::insert(Note::new().id(NoteId("n3".into())).title("hello").body(Val::none()));
        let _ = Note::insert(Note::new().id(NoteId("n4".into())).title("hello").body(Some("hi")));
        let title = "world";
        let _ = Note::insert(rec!(Note {
            id: NoteId("n2".into()),
            title,
            body: None,
        }));
    });

    let schema = Desk::schema();
    assert_eq!(schema.kinds.len(), 2);
    assert_eq!(schema.kinds[0].stored_as, "holders");
    assert_eq!(schema.kinds[1].owner_field, Some("holder"));
    let _ = Desk::catalog();
    assert!(Desk::validate_isolation().is_ok());
}
