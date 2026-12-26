//! What every blocking adapter must do. See `shared`.

use queria_trixdb as adapter;
use queria_trixdb::prelude::*;
use queria_trixdb::{Migration, test};
use shared::*;

pub const MIGRATIONS: &[Migration] = queria_trixdb::migrations!["migrations/V1__schema.sql"];

mod shared;

fn concurrent() -> Db {
    let db = Db::in_memory().unwrap();
    db.migrate(MIGRATIONS).unwrap();
    db
}

/// Two transactions at the same time, of which the second loses.
#[test(MIGRATIONS)]
#[queries]
fn conflicts(db: Db) {
    insert!(Setting { name: "a", body: "", created: 0, updated: 0 }).run(&db).unwrap();
    let strict = db.clone().serializable();
    let (one, two) = (strict.begin().unwrap(), strict.begin().unwrap());
    let change = |tx: &queria_trixdb::WriteTx<'_>| -> Result<()> {
        let seen = settings().filter(|s| s.name == "a").select(|s| s.updated).one(tx)?;
        settings().filter(|s| s.name == "a").update(tx, |s| [s.updated.set(seen + 1)])?;
        Ok(())
    };
    change(&one).unwrap();
    one.commit().unwrap();
    let late = change(&two).and_then(|()| two.commit());
    let updated = || settings().filter(|s| s.name == "a").select(|s| s.updated).one(&db).unwrap();
    // Either it saw the first change, or it is told about the conflict.
    match late {
        Ok(()) => assert_eq!(updated(), 2),
        Err(e) => {
            assert!(matches!(e.kind(), Some(queria_trixdb::ErrorKind::Conflict)), "{e:?}");
            assert_eq!(updated(), 1);
        }
    }
}
