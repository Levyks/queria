use queria_trixdb as adapter;
use queria_trixdb::prelude::*;

pub const MIGRATIONS: &[queria_trixdb::Migration] =
    queria_trixdb::migrations!["migrations/V1__schema.sql"];

#[path = "shared/fixtures.rs"]
mod fixtures;
use fixtures::*;
use queria_trixdb::{Error, Migration, test};

#[test(MIGRATIONS)]
fn structs_match(db: Db) {
    let tables = [Box_::TABLE, Meter::TABLE, Change::TABLE, Setting::TABLE];
    db.check_schema(&tables).unwrap();
}

#[table("meters", cols = Wrong)]
#[allow(dead_code)]
struct WrongRow {
    id: String,
    asset_no: String,
    phases: String,
    colour: String,
}
#[table("nothing")]
#[allow(dead_code)]
struct NothingRow {
    id: i64,
}

#[test(MIGRATIONS)]
fn differences_are_listed(db: Db) {
    let Err(Error::Schema(problems)) = db.check_schema(&[WrongRow::TABLE, NothingRow::TABLE])
    else {
        panic!("it found nothing")
    };
    let text = problems.join("\n");
    for part in [
        "`meters.id` is in the primary key",
        "`meters.asset_no` can be NULL",
        "`meters.phases` is bigint",
        "`meters.colour` doesn't exist",
        "`meters.model` is required and missing",
        "table `nothing` doesn't exist",
    ] {
        assert!(text.contains(part), "no {part:?} in:\n{text}");
    }
    assert_eq!(problems.len(), 6, "{text}");
}

#[test]
fn migrations(db: Db) {
    let one = Migration { name: "V1__a.sql", sql: "CREATE TABLE a (id INT PRIMARY KEY);\n" };
    let two =
        Migration { name: "V2__b.sql", sql: "INSERT INTO a VALUES (1); INSERT INTO a VALUES (2)" };
    assert_eq!(db.migrate(&[one]).unwrap(), 1);
    assert_eq!(db.migrate(&[two, one]).unwrap(), 1);
    assert_eq!(db.migrate(&[one, two]).unwrap(), 0);
    assert_eq!(sql("SELECT COUNT(*) FROM a").one::<i64>(&db).unwrap(), 2);

    let message = |list: &[Migration]| db.migrate(list).unwrap_err().to_string();
    let changed = Migration { sql: "SELECT 1", ..one };
    assert!(message(&[changed, two]).contains("was changed after it ran"));
    let windows = Migration { sql: "CREATE TABLE a (id INT PRIMARY KEY);\r\n", ..one };
    assert_eq!(db.migrate(&[windows, two]).unwrap(), 0);
    let late = Migration { name: "V0__late.sql", sql: "SELECT 1" };
    assert!(message(&[late, one, two]).contains("older than version 2"));
    let same = Migration { name: "V2__other.sql", sql: "" };
    assert!(message(&[two, same]).contains("same number"));
    let unnamed = Migration { name: "first.sql", sql: "" };
    assert!(message(&[unnamed]).contains("isn't named like"));

    let broken =
        Migration { name: "V3__c.sql", sql: "INSERT INTO a VALUES (3); INSERT INTO b VALUES (1)" };
    assert!(message(&[one, two, broken]).contains("`V3__c.sql`, statement 2"));
    assert!(message(&[one, two, broken]).contains("stopped halfway"));
}
