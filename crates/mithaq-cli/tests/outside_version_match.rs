//! An outside store's `version_match` buys no protection in the design. No runtime path re-checks
//! a version on an outside store at a deed's commit, so a design crediting it (the arena `runs`
//! and offers `readValidation`) would pass on a check nothing performs.
//!
//! The same design is exported with its object store declared with and without `version_match`:
//! the two exports are the same text. Its deeds read the object store three ways: a plain read
//! decided on here (`confirm`), a read that decides a step sent to the object store (`trim`), and
//! a deed that decides in the object store itself (`shrink`). The checker refuses all three either
//! way (`readElsewhere`; for `shrink`, no lock and no read-set validation offered).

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

            /// A deed that decides in the object store itself.
            #[deed]
            pub fn shrink(world: &World<Media>, req: Key) -> Result<(), Refuse> {
                let f = world.require(File::key(req.key), Refuse::NotUploaded)?;
                world.ensure(f.size > 100, Refuse::Big)?;
                world.delete(f);
                Ok(())
            }

            app! {
                pub Records {
                    kinds: [Attachment, File],
                    deeds: [confirm, trim, shrink],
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
fn version_match_buys_no_protection() {
    let (with, without) = (whole(&with_match::Records::catalog()), whole(&without_match::Records::catalog()));
    // before the fix: the object store's arena `runs: [optimistic(readValidation(1))]` and its
    // offer lists `optimistic: ["readValidation", "preconditionValidation"]`
    assert!(with.contains("name: \"Media (objects)\"\n  pessimistic: []\n  optimistic: []"), "{with}");
    assert_eq!(with, without);
}

/// The checker's refusals of each deed, by rule and lack (where `mithaq-check` is built).
#[test]
fn the_checker_refuses_each_read_of_the_object_store() {
    let Some(checker) = mithaq_cli::checker_path() else {
        eprintln!("skipped: mithaq-check is not built");
        return;
    };
    let x = mithaq_cli::export(&with_match::Records::catalog(), &mithaq_pg::deployment(&[("Attachment", "attachments")], &[])).unwrap();
    let answer = mithaq_cli::check_batch(&checker, &x.whole).expect("mithaq-check answers").remove(0);
    let (by_deed, _) = mithaq_cli::refusals_by_deed(&answer, x.deeds.len());
    let lacks: Vec<Vec<String>> = by_deed.iter().map(|rs| rs.iter().map(|r| format!("{}: {}", r["lack"]["name"].as_str().unwrap(), r["lack"]["detail"].as_str().unwrap())).collect()).collect();
    assert_eq!(x.deeds, ["confirm", "trim", "shrink"]);
    assert!(lacks[0].iter().all(|l| l == "readElsewhere: read 0") && !lacks[0].is_empty(), "{lacks:?}");
    assert!(lacks[1].contains(&"readElsewhere: read 0".to_string()), "{lacks:?}");
    assert_eq!(lacks[2], ["notOffered: arena 1: key", "notOffered: arena 1: readSetValidation"]);
}
