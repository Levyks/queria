// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_oracle::prelude::*;

#[table("\"exact\"")]
#[derive(Clone, Debug, PartialEq)]
pub struct ExactRow {
    #[key]
    pub id: i64,
}

#[table("Readings")]
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    #[column("At")]
    pub at: jiff::civil::DateTime,
    #[column("\"lower\"")]
    pub lower: rust_decimal::Decimal,
    #[generated]
    pub doubled: Option<rust_decimal::Decimal>,
}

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
    pub state: crate::ChangeState,
    pub body: Option<Vec<u8>>,
    #[default]
    pub token: uuid::Uuid,
    pub lasted: Option<jiff::civil::Time>,
    pub ratio: Option<f64>,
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
    // `location` is left out: the type XMLTYPE can't be read.
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_oracle::TableInfo] = &[
    ExactRow::TABLE,
    Reading::TABLE,
    ActiveMeter::TABLE,
    Change::TABLE,
    MeterBox::TABLE,
    Meter::TABLE,
];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_oracle::Migration<'static>] =
    queria_oracle::migrations!["../migrations/V1__first.sql", "../migrations/V2__changes.sql",];
