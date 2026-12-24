// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_postgres::prelude::*;

#[table("active_meters")]
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveMeter {
    pub id: String,
    pub kwh: Option<rust_decimal::Decimal>,
}

#[table("changes")]
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    #[key]
    #[generated]
    pub seq: i64,
    #[belongs_to(Meter)]
    pub meter_id: crate::MeterId,
    #[default]
    pub state: ChangeState,
    #[default]
    pub before: Vec<ChangeState>,
    pub kind: Option<LabMeter>,
    pub mood: Option<crate::Mood>,
    pub body: Option<Vec<u8>>,
}

/// The values of the type `change_state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SqlEnum)]
#[sql(type = "change_state")]
pub enum ChangeState {
    Pending,
    #[sql("gave up")]
    GaveUp,
}

/// The values of the type `lab.meter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SqlEnum)]
#[sql(type = "lab.meter")]
pub enum LabMeter {
    #[sql("a")]
    A,
}

#[table("lab.changes")]
#[derive(Clone, Debug, PartialEq)]
pub struct LabChange {
    #[key]
    #[default]
    pub id: uuid::Uuid,
    pub state: Option<ChangeState>,
    pub contact: Option<String>,
    #[generated]
    pub hours: Option<rust_decimal::Decimal>,
}

/// Where meters are.
#[table("meter_boxes")]
#[derive(Clone, Debug, PartialEq)]
pub struct MeterBox {
    #[key]
    #[generated]
    pub id: i64,
    /// The number on the plate.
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
    pub kwh: Option<rust_decimal::Decimal>,
    #[default]
    pub active: bool,
    pub seen: Option<jiff::Timestamp>,
    pub local: Option<jiff::civil::DateTime>,
    #[default]
    pub settings: Json<crate::Settings>,
    pub extra: Option<serde_json::Value>,
    #[default]
    pub tags: Vec<String>,
    // `location` is left out: the type point can't be read.
}

#[table("readings")]
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub at: jiff::civil::Date,
    pub value: f64,
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_postgres::TableInfo] = &[
    ActiveMeter::TABLE,
    Change::TABLE,
    LabChange::TABLE,
    MeterBox::TABLE,
    Meter::TABLE,
    Reading::TABLE,
];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_postgres::Migration<'static>] =
    queria_postgres::migrations!["../migrations/V1__first.sql", "../migrations/V2__changes.sql",];
