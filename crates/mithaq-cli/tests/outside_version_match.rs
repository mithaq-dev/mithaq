//! What an outside store's `version_match` buys a design: exactly one shape. A deed deciding in
//! the object store itself that reads one record by key and replaces that record (`shrink`): the
//! runtime sends the version it read with the replace (`mithaq_runtime::cx::land_fake`), so the
//! replace lands only where the record stands as read, its read-set validation. Nothing wider.
//!
//! The same design is exported with its object store declared with and without `version_match`.
//! Its deeds read the object store four ways: a plain read decided on here (`confirm`), a read
//! that decides a step sent to the object store (`trim`), a deed deciding in the object store
//! that replaces what it read (`shrink`), and one that deletes what it read (`drop_big`: the store
//! has no conditional delete). With `version_match` the checker passes `shrink` alone; without it,
//! it refuses all four (`readElsewhere`; for the two deciding in the store, no lock and no
//! read-set validation offered).

use mithaq::hooks::{Effect, NoMark, Planned, Unplanned};
use mithaq::prelude::*;

macro_rules! design {
    ($m:ident, $($p:ident),*) => {
        pub mod $m {
            use super::*;

            #[store(keeper = postgres)]
            pub struct Records;

            #[store(keeper = objects, $($p),*)]
            pub struct Media;

            #[derive(Stored, Clone, Debug, PartialEq, Eq)]
            pub struct FileKey(pub String);

            #[kind(in = Records, stored_as = "attachments", ids = natural)]
            pub struct Attachment {
                #[key]
                pub key: FileKey,
                pub size: i64,
            }

            #[kind(in = Media, ids = natural)]
            pub struct File {
                #[key]
                pub key: FileKey,
                pub size: i64,
            }

            #[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
            pub enum Refuse {
                NotUploaded,
                Big,
            }

            pub struct RemoveFile;
            impl Effect for RemoveFile {
                type Step = File;
                type Mark = NoMark;
                fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
                    e.nothing_to_undo().done_within(std::time::Duration::from_secs(3600), confirm)
                }
            }

            #[derive(Request)]
            pub struct Key {
                pub key: FileKey,
            }

            /// A plain read of the object store, decided on here.
            #[deed]
            pub fn confirm(world: &World<Records>, req: Key) -> Result<(), Refuse> {
                let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
                world.insert(Attachment::new().key(f.key).size(f.size));
                Ok(())
            }

            /// A read of the object store that decides a step sent to that same store.
            #[deed]
            pub fn trim(world: &World<Records>, req: Key) -> Result<(), Refuse> {
                let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
                world.ensure(f.size > 100, Refuse::Big)?;
                world.send(RemoveFile, File::delete_if_present(req.key), NoMark);
                Ok(())
            }

            /// A deed that decides in the object store itself and replaces what it read.
            #[deed]
            pub fn shrink(world: &World<Media>, req: Key) -> Result<(), Refuse> {
                let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
                world.ensure(f.size > 100, Refuse::Big)?;
                world.update(f, |f| f.size.set(100));
                Ok(())
            }

            /// A deed that decides in the object store and deletes what it read.
            #[deed]
            pub fn drop_big(world: &World<Media>, req: Key) -> Result<(), Refuse> {
                let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
                world.ensure(f.size > 100, Refuse::Big)?;
                world.delete(f);
                Ok(())
            }

            app! {
                pub Records {
                    kinds: [Attachment, File],
                    deeds: [confirm, trim, shrink, drop_big],
                }
            }
        }
    };
}

design!(with_match, written_once, readable, version_match);
design!(without_match, written_once, readable);

/// The whole design's text, its refusal codes (`else c1000`) and the hashes naming shared values
/// (`%2fa429b12d`) blanked: the two designs' `Refuse` are two types, numbered by the process.
fn whole(cat: &mithaq::inspect::Catalog) -> String {
    let w = mithaq_cli::export(cat, &mithaq_pg::deployment(&[("Attachment", "attachments")], &[])).unwrap_or_else(|e| panic!("exports: {e:?}")).whole;
    let mut out = String::new();
    let mut chars = w.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '%' || out.ends_with("else c") {
            while chars.next_if(|c| c.is_ascii_alphanumeric()).is_some() {}
        }
    }
    out
}

#[test]
fn version_match_credits_the_replace_of_what_was_read_alone() {
    let (with, without) = (whole(&with_match::Records::catalog()), whole(&without_match::Records::catalog()));
    // without it, as before: the arena offers no validation, `shrink` and `drop_big` keep a lock
    assert!(without.contains("name: \"Media (objects)\"\n  pessimistic: []\n  optimistic: []"), "{without}");
    // with it: the arena runs and offers the read validation, and the version clause
    assert!(with.contains("name: \"Media (objects)\"\n  pessimistic: []\n  optimistic: [\"readValidation\", \"readSetValidation\", \"versionMatch\"]"), "{with}");
    // the deeds deciding in the store, as exported (the shared values named, not blanked)
    let raw = mithaq_cli::export(&with_match::Records::catalog(), &mithaq_pg::deployment(&[("Attachment", "attachments")], &[])).unwrap().whole;
    let validated = raw.split("\n").find(|l| l.ends_with(": DeedProtections = deedProtections(optimistic=[")).and_then(|l| l.split(':').next()).expect("the shared readSetValidation()");
    assert!(raw.contains(&format!("{validated}: DeedProtections = deedProtections(optimistic=[\n  readSetValidation()\n])")), "{raw}");
    let deeds: Vec<&str> = raw.split("\n  deed {").skip(1).collect();
    let shrink = deeds.iter().find(|d| d.contains("set k0[in0].1 = 100")).expect("shrink");
    let drop_big = deeds.iter().find(|d| d.contains("delete k0[in0]\n")).expect("drop_big");
    assert!(shrink.contains("locked: false") && shrink.contains(&format!("protections: {validated}\n")), "shrink: no lock, its read-set validation: {shrink}");
    assert!(drop_big.contains("locked: false") && drop_big.contains("protections: deedProtections()\n"), "drop_big: neither the lock the store never took nor a validation: {drop_big}");
}

/// The checker's refusals of each deed, by rule and lack (where `mithaq-check` is built).
fn lacks(cat: &mithaq::inspect::Catalog) -> Option<Vec<Vec<String>>> {
    let checker = mithaq_cli::checker_path()?;
    let x = mithaq_cli::export(cat, &mithaq_pg::deployment(&[("Attachment", "attachments")], &[])).unwrap();
    assert_eq!(x.deeds, ["confirm", "trim", "shrink", "drop_big"]);
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, _) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    Some(by_deed.iter().map(|rs| rs.iter().map(|r| format!("{}: {}", r["lack"]["name"].as_str().unwrap(), r["lack"]["detail"].as_str().unwrap())).collect()).collect())
}

#[test]
fn the_checker_passes_shrink_with_version_match_alone() {
    let (Some(with), Some(without)) = (lacks(&with_match::Records::catalog()), lacks(&without_match::Records::catalog())) else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    for l in [&with, &without] {
        assert!(l[0].iter().all(|l| l == "readElsewhere: read 0") && !l[0].is_empty(), "{l:?}");
        assert!(l[1].contains(&"readElsewhere: read 0".to_string()), "{l:?}");
    }
    assert_eq!(with[2], Vec::<String>::new(), "shrink passes with version_match: {with:?}");
    assert_eq!(without[2], ["notOffered: arena 1: key", "notOffered: arena 1: readSetValidation"]);
    // with version_match, drop_big holds neither the lock the store never took nor a validation
    assert_eq!(with[3], ["recordsLeave: read 0", "readsFact: read 0"], "drop_big is still refused");
    assert_eq!(without[3], ["notOffered: arena 1: key", "notOffered: arena 1: readSetValidation"]);
    println!("with version_match: {with:?}\nwithout: {without:?}");
}
