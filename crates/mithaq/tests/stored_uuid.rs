//! Regression tests for `#[derive(Stored)]` on `String` newtypes (`Ty::Text` default vs
//! `#[stored(key)]` / `#[stored(uuid)]` / `#[stored(fresh)]`) and optional `uuid::Uuid: Stored`.

use mithaq::inspect::Ty;
use mithaq::prelude::*;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
pub struct FolderName(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(key)]
pub struct ExplicitKey(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(uuid)]
pub struct ExplicitUuid(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct FreshKey(pub String);

#[test]
fn string_newtype_defaults_to_text_unless_marked_key_uuid_or_fresh() {
    assert_eq!(<FolderName as Stored>::TY, Ty::Text);
    assert_eq!(<ExplicitKey as Stored>::TY, Ty::Key);
    assert_eq!(<ExplicitUuid as Stored>::TY, Ty::Key);
    assert_eq!(<FreshKey as Stored>::TY, Ty::Key);

    let name = FolderName("Not a UUID — Study Notes".into());
    assert_eq!(FolderName::from_value(&name.to_value()), Some(name));
}

#[cfg(feature = "uuid")]
mod uuid_tests {
    use super::*;

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    pub struct UserId(pub uuid::Uuid);

    #[derive(Stored, Clone, Copy, Debug, PartialEq, Eq)]
    #[stored(fresh)]
    pub struct FreshOrderId(pub uuid::Uuid);

    #[test]
    fn uuid_and_uuid_newtype_implement_stored_key() {
        assert_eq!(<uuid::Uuid as Stored>::TY, Ty::Key);
        assert_eq!(<UserId as Stored>::TY, Ty::Key);
        assert_eq!(<FreshOrderId as Stored>::TY, Ty::Key);

        let raw = uuid::Uuid::parse_str("12345678-1234-4234-8234-1234567890ab").unwrap();
        assert_eq!(uuid::Uuid::from_value(&raw.to_value()), Some(raw));
        assert_eq!(
            uuid::Uuid::from_value(&mithaq::Value::Text("not-a-uuid".into())),
            None
        );

        let uid = UserId(raw);
        assert_eq!(UserId::from_value(&uid.to_value()), Some(uid));

        let fid = FreshOrderId(raw);
        fn assert_fresh<T: FreshId>(_: T) {}
        assert_fresh(fid);

        mithaq::with_run(|| {
            let v: Val<uuid::Uuid> = mithaq::lit(raw);
            assert_eq!(<uuid::Uuid as Answer>::decode(&<uuid::Uuid as Answer>::tree(&v)), Some(raw));
            let uv: Val<UserId> = mithaq::lit(uid);
            assert_eq!(<UserId as Answer>::decode(&<UserId as Answer>::tree(&uv)), Some(uid));
        });
    }
}
