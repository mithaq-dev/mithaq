// An application runs only the deeds its `app!` lists (`PgApp::run` asks `D: DeedOf<S>`), whatever
// store a deed decides in.
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Shop;

#[store(keeper = postgres)]
pub struct Library;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct BookId(pub String);

#[kind(in = Library, stored_as = "books", ids = natural)]
pub struct Book {
    #[key]
    pub id: BookId,
    pub lent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoBook,
}

#[derive(Request)]
pub struct Lend {
    pub book: BookId,
}

#[deed]
pub fn lend(world: &World<Library>, req: Lend) -> Result<(), Refuse> {
    let b = world.require(Book::key(req.book), Refuse::NoBook)?;
    world.update(b, |b| b.lent.set(true));
    Ok(())
}

app! {
    pub Library {
        kinds: [Book],
        deeds: [lend],
    }
}

app! {
    pub Shop {
        kinds: [],
        deeds: [],
    }
}

/// Stands for `PgApp::<App>::run`'s bound.
fn run_in<App, D: mithaq::DeedOf<App>>(_deed: D) {}

fn main() {
    run_in::<Library, _>(lend);
    run_in::<Shop, _>(lend);
}
