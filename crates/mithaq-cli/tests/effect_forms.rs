//! The effect API's forms beyond `pay_for_booking`: an effect with no in-flight record
//! (`type Mark = NoMark`, sent with `NoMark`), a bound that is not whole seconds, and a bound not
//! longer than the lease of `keep_asking`, each refused while tracing.

use mithaq::hooks::{Effect, NoMark, Planned, Unplanned};
use mithaq::prelude::*;
use std::time::Duration;

#[store(keeper = postgres)]
pub struct Records;

/// An object store: a delete by key acts once.
#[store(keeper = objects, once_per_key)]
pub struct Media;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FileKey(pub String);

#[kind(in = Records, stored_as = "attachments", ids = natural)]
pub struct Attachment {
    #[key]
    pub key: FileKey,
}

#[kind(in = Media, ids = natural)]
pub struct File {
    #[key]
    pub key: FileKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoAttachment,
}

/// Removes a file once its record is gone: nothing marks it, a sweep ends it within an hour.
pub struct RemoveFile;
impl Effect for RemoveFile {
    type Step = File;
    type Mark = NoMark;
    fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
        e.nothing_to_undo().done_within(Duration::from_secs(3600), sweep_files)
    }
}

#[derive(Request)]
pub struct Detach {
    pub key: FileKey,
}

#[deed]
pub fn detach(world: &World<Records>, req: Detach) -> Result<(), Refuse> {
    let a = world.require(Attachment::key(req.key), Refuse::NoAttachment)?;
    world.delete(a);
    world.send(RemoveFile, File::delete_if_present(req.key), NoMark);
    Ok(())
}

#[derive(Request)]
pub struct Sweep {
    pub key: FileKey,
}

#[deed]
pub fn sweep_files(world: &World<Records>, req: Sweep) -> Result<(), Refuse> {
    world.require(Attachment::key(req.key), Refuse::NoAttachment)?;
    Ok(())
}

app! {
    pub Records {
        kinds: [Attachment, File],
        deeds: [detach, sweep_files],
    }
}

/// The same effect, bounded by 1.5 s: refused when the deed is traced.
mod sub_second {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Records;

    pub struct RemoveSoon;
    impl Effect for RemoveSoon {
        type Step = File;
        type Mark = NoMark;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.nothing_to_undo().done_within(Duration::from_millis(1500), super::sweep_files)
        }
    }

    #[deed]
    pub fn detach_soon(world: &World<super::Records>, req: Detach) -> Result<(), Refuse> {
        world.send(RemoveSoon, File::delete_if_present(req.key), NoMark);
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Attachment, File],
            deeds: [detach_soon],
        }
    }
}

/// Asked again every 30 s, and bounded by 20 s: no ask again fits before the bound.
mod bound_within_lease {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Records;

    pub struct RemoveAgain;
    impl Effect for RemoveAgain {
        type Step = File;
        type Mark = NoMark;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.keep_asking(Duration::from_secs(30)).done_within(Duration::from_secs(20), super::sweep_files)
        }
    }

    #[deed]
    pub fn detach_again(world: &World<super::Records>, req: Detach) -> Result<(), Refuse> {
        world.send(RemoveAgain, File::delete_if_present(req.key), NoMark);
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Attachment, File],
            deeds: [detach_again],
        }
    }
}

/// Given up after 60 s, undone at 30 s: the store may still make the step after the undo.
mod undo_before_deadline {
    use super::*;

    #[store(keeper = postgres)]
    pub struct Records;

    /// A store that makes no first commit after a request's deadline.
    #[store(keeper = gateway, honours_deadline)]
    pub struct Holds;

    #[kind(in = Holds, ids = natural)]
    pub struct Hold {
        #[key]
        pub key: FileKey,
    }

    pub struct PlaceHold;
    impl Effect for PlaceHold {
        type Step = Hold;
        type Mark = NoMark;
        fn plan(e: Unplanned<Self>) -> impl Planned<Self> {
            e.give_up_after(Duration::from_secs(60)).done_within(Duration::from_secs(3600), super::sweep_files).undone_within(Duration::from_secs(30), super::sweep_files)
        }
    }

    #[deed]
    pub fn hold(world: &World<super::Records>, req: Detach) -> Result<(), Refuse> {
        world.send(PlaceHold, Hold::insert(Hold::new().key(req.key)), NoMark);
        Ok(())
    }

    app! {
        pub Records {
            kinds: [Attachment, File, Hold],
            deeds: [hold],
        }
    }
}

fn export(catalog: &mithaq::inspect::Catalog) -> mithaq_cli::Exported {
    mithaq_cli::export(catalog, &mithaq_pg::deployment(&[("Attachment", "attachments")], &[])).unwrap_or_else(|e| panic!("exports: {e:?}"))
}

#[test]
fn an_effect_with_no_mark_is_sent_and_ended_by_its_sweep() {
    let w = export(&Records::catalog()).whole;
    for line in ["delete k1[in0] if present", "mark: false", "lease: 0", "endsWhenStepLands: true", ", false, 3600000000)"] {
        assert!(w.contains(line), "{line} in: {w}");
    }
}

/// The deed is left out of the export (`M0008`), and its traced path breaks with the plan's
/// message (what `miq show detach_soon` prints).
#[test]
fn a_bound_below_a_second_is_refused() {
    let cat = sub_second::Records::catalog();
    let e = export(&cat);
    assert!(e.deeds.is_empty() && e.left_out.iter().any(|x| x.code == "M0008"), "{:?}", e.left_out);
    let t = (cat.deeds[0].trace_paths)(100);
    let broken: Vec<String> = t.paths.iter().filter_map(|p| match &p.outcome {
        mithaq::inspect::Outcome::Broken { message } => Some(message.clone()),
        _ => None,
    }).collect();
    assert!(broken.iter().any(|m| m.contains("`.done_within(..)` takes whole seconds (the design stores seconds), not 1.5s")), "{broken:?}");
}

/// A bound of 20 s after `keep_asking(30 s)`: left out (`M0008`), its path broken with the plan's
/// message naming both values.
#[test]
fn a_bound_within_the_lease_is_refused() {
    let cat = bound_within_lease::Records::catalog();
    let e = export(&cat);
    assert!(e.deeds.is_empty() && e.left_out.iter().any(|x| x.code == "M0008"), "{:?}", e.left_out);
    let t = (cat.deeds[0].trace_paths)(100);
    let broken: Vec<String> = t.paths.iter().filter_map(|p| match &p.outcome {
        mithaq::inspect::Outcome::Broken { message } => Some(message.clone()),
        _ => None,
    }).collect();
    assert!(broken.iter().any(|m| m.contains("`.done_within(20s)` is not longer than the lease of `.keep_asking(30s)`")), "{broken:?}");
}

/// An undo at 30 s after `give_up_after(60 s)`: left out (`M0008`), its path broken with the
/// plan's message naming both values.
#[test]
fn an_undo_before_the_deadline_is_refused() {
    let cat = undo_before_deadline::Records::catalog();
    let e = export(&cat);
    assert!(e.deeds.is_empty() && e.left_out.iter().any(|x| x.code == "M0008"), "{:?}", e.left_out);
    let t = (cat.deeds[0].trace_paths)(100);
    let broken: Vec<String> = t.paths.iter().filter_map(|p| match &p.outcome {
        mithaq::inspect::Outcome::Broken { message } => Some(message.clone()),
        _ => None,
    }).collect();
    assert!(broken.iter().any(|m| m.contains("`.undone_within(30s)` is shorter than `.give_up_after(60s)`")), "{broken:?}");
}
