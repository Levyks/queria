// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_sqlite::prelude::*;

#[table("active_meters")]
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveMeter {
    pub id: Option<String>,
    pub kwh: Option<f64>,
    pub changes: i64,
    // `one` is left out: SQLite doesn't say its type, so give it one under [types].
}

#[table("changes")]
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    #[key]
    #[default]
    pub seq: i64,
    #[belongs_to(Meter)]
    pub meter_id: crate::MeterId,
    pub hours: f64,
    #[generated]
    pub days: Option<f64>,
}

#[table("Meter tags")]
#[derive(Clone, Debug, PartialEq)]
pub struct MeterTag {
    #[key]
    #[belongs_to(Meter)]
    pub meter_id: crate::MeterId,
    #[key]
    pub tag: String,
}

#[table("meter_boxes")]
#[derive(Clone, Debug, PartialEq)]
pub struct MeterBox {
    #[key]
    #[default]
    pub id: i64,
    pub asset_no: Option<String>,
    pub r#type: String,
}

#[table("meters")]
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    #[key]
    pub id: crate::MeterId,
    #[belongs_to(MeterBox, key = asset_no, one = r#box)]
    pub box_no: Option<String>,
    #[belongs_to(MeterBox, many = meters_by_old_box)]
    pub old_box: Option<i64>,
    pub kwh: Option<f64>,
    #[default]
    pub active: bool,
    #[default]
    pub seen: jiff::civil::DateTime,
    pub day: Option<jiff::civil::Date>,
    #[default]
    pub settings: Json<crate::Settings>,
    pub body: Option<Vec<u8>>,
    // `anything` is left out: SQLite doesn't say its type, so give it one under [types].
}

#[table("notes")]
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub title: Option<String>,
    pub body: Option<String>,
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_sqlite::TableInfo] = &[
    ActiveMeter::TABLE,
    Change::TABLE,
    MeterTag::TABLE,
    MeterBox::TABLE,
    Meter::TABLE,
    Note::TABLE,
];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_sqlite::Migration<'static>] =
    queria_sqlite::migrations!["../migrations/V1__first.sql", "../migrations/V2__changes.sql",];
