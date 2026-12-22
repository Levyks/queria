#![allow(dead_code)]

use jiff::civil::{DateTime, date};
use queria_trixdb::prelude::*;
use queria_trixdb::{Migration, Statement};

pub const MIGRATIONS: &[Migration] =
    queria_trixdb::migrations!["../migrations/V1__schema.sql"];

#[table("boxes")]
#[derive(Clone, Debug, PartialEq)]
pub struct Box_ {
    #[key]
    pub id: String,
    pub street: String,
}

#[table("meters")]
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    #[key]
    pub id: String,
    pub asset_no: Option<String>,
    pub model: String,
    #[belongs_to(Box_)]
    pub box_id: Option<String>,
    #[default]
    pub phases: i64,
    #[default]
    pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(rename_all = "snake_case")]
pub enum State {
    Pending,
    Sent,
    Failed,
    #[sql("gave-up")]
    GaveUp,
}

#[table("changes")]
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    #[key]
    #[generated]
    pub seq: i64,
    #[belongs_to(Meter)]
    pub meter_id: String,
    pub state: State,
    #[default]
    pub attempts: i64,
    pub delivery: Option<String>,
    #[default]
    #[column("is_async")]
    pub r#async: bool,
    pub at: DateTime,
}

#[table("settings")]
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    #[key]
    pub name: String,
    pub body: String,
    pub created: i64,
    pub updated: i64,
}

pub fn day(day: i8) -> DateTime {
    date(2026, 3, day).at(10, 30, 15, 0)
}

/// m1: box b1, 3 phases, changes 1 (failed, 3 attempts) and 4 (sent).
/// m2: box b2, 3 phases, changes 2 (failed, 0) and 3 (pending, 1).
/// m3: no box, 1 phase, no changes, no asset number.
pub fn fill(db: &Db) -> Result<()> {
    boxes().insert(
        db,
        &[
            Box_ { id: "b1".into(), street: "Oak".into() },
            Box_ { id: "b2".into(), street: "Elm".into() },
        ],
    )?;
    let meter = |id: &str, asset: Option<&str>, model: &str, in_box: Option<&str>, phases| Meter {
        id: id.into(),
        asset_no: asset.map(Into::into),
        model: model.into(),
        box_id: in_box.map(Into::into),
        phases,
        active: id != "m3",
    };
    meters().insert(
        db,
        &[
            meter("m1", Some("A1"), "X", Some("b1"), 3),
            meter("m2", Some("A2"), "X", Some("b2"), 3),
            meter("m3", None, "Y", None, 1),
        ],
    )?;
    let list = [
        ("m1", State::Failed, 3, 1),
        ("m2", State::Failed, 0, 2),
        ("m2", State::Pending, 1, 3),
        ("m1", State::Sent, 0, 4),
    ];
    let inserted = insert!(Change { meter_id: x.0, state: x.1, attempts: x.2, at: day(x.3) }
        for x in list)
    .run(db)?;
    assert_eq!(inserted, 4);
    Ok(())
}

pub fn text(statement: Result<Statement>) -> String {
    statement.unwrap().sql
}
