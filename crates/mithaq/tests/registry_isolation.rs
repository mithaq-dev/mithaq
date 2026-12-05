//! Verifies that two independent `Catalog`s in the same process (and across concurrent threads)
//! can define kinds with the same name (`"User"`) and different fields without colliding.

use mithaq::inspect::{kind_info, Catalog};
use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct UserId(pub String);

mod app_a {
    use super::*;

    #[kind(in = Records, ids = fresh)]
    pub struct User {
        #[key]
        pub id: UserId,
        pub email: String,
    }
}

mod app_b {
    use super::*;

    #[kind(in = Records, ids = fresh)]
    pub struct User {
        #[key]
        pub id: UserId,
        pub score: i64,
    }
}

#[test]
fn registry_isolation() {
    let cat_a = Catalog::builder().kind::<app_a::User>().build();
    let cat_b = Catalog::builder().kind::<app_b::User>().build();

    let check_a = |cat: &Catalog| {
        let info = cat
            .with_registry(|| kind_info("User"))
            .expect("app_a User registered");
        let fields: Vec<&str> = info.fields.iter().map(|(f, _)| *f).collect();
        assert!(fields.contains(&"email"), "expected email in {fields:?}");
        assert!(!fields.contains(&"score"), "unexpected score in {fields:?}");
    };

    let check_b = |cat: &Catalog| {
        let info = cat
            .with_registry(|| kind_info("User"))
            .expect("app_b User registered");
        let fields: Vec<&str> = info.fields.iter().map(|(f, _)| *f).collect();
        assert!(fields.contains(&"score"), "expected score in {fields:?}");
        assert!(!fields.contains(&"email"), "unexpected email in {fields:?}");
    };

    // Interleaved on the same thread (including nested scoping).
    check_a(&cat_a);
    check_b(&cat_b);
    cat_a.with_registry(|| {
        check_a(&cat_a);
        check_b(&cat_b);
        check_a(&cat_a);
    });
    assert!(
        kind_info("User").is_none(),
        "global registry must remain untouched"
    );

    // Concurrent across two threads simultaneously.
    std::thread::scope(|s| {
        let a = s.spawn(|| {
            for _ in 0..200 {
                check_a(&cat_a);
            }
        });
        let b = s.spawn(|| {
            for _ in 0..200 {
                check_b(&cat_b);
            }
        });
        a.join().unwrap();
        b.join().unwrap();
    });
}
