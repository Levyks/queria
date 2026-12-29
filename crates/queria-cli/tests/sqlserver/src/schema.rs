// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_sqlserver::prelude::*;

#[table("active_meters")]
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveMeter {
    pub id: String,
    pub kwh: Option<rust_decimal::Decimal>,
    pub changes: Option<i64>,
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
    pub state: crate::State,
    pub body: Option<Vec<u8>>,
    pub hours: f64,
    #[generated]
    pub days: f64,
    #[generated]
    pub version: Vec<u8>,
}

#[table("lab.changes")]
#[derive(Clone, Debug, PartialEq)]
pub struct LabChange {
    #[key]
    #[default]
    pub id: uuid::Uuid,
    pub day: Option<jiff::civil::Date>,
    pub clock: Option<jiff::civil::Time>,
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

/// Where meters are.
#[table("meter_boxes")]
#[derive(Clone, Debug, PartialEq)]
pub struct MeterBox {
    #[key]
    #[generated]
    pub id: i64,
    /// The number on the plate.
    pub asset_no: String,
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
    pub price: Option<rust_decimal::Decimal>,
    #[default]
    pub active: bool,
    pub seen: Option<jiff::Timestamp>,
    pub local: Option<jiff::civil::DateTime>,
    #[default]
    pub settings: Json<crate::Settings>,
    pub extra: Option<serde_json::Value>,
    // `location` is left out: the type geography can't be read.
}

#[table("prices")]
#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    #[key]
    pub code: String,
    pub amount: rust_decimal::Decimal,
    #[generated]
    pub valid_from: jiff::civil::DateTime,
    #[generated]
    pub valid_to: jiff::civil::DateTime,
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_sqlserver::TableInfo] = &[
    ActiveMeter::TABLE,
    Change::TABLE,
    LabChange::TABLE,
    MeterTag::TABLE,
    MeterBox::TABLE,
    Meter::TABLE,
    Price::TABLE,
];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_sqlserver::Migration<'static>] =
    queria_sqlserver::migrations!["../migrations/V1__first.sql", "../migrations/V2__changes.sql",];
