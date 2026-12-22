// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_mysql::prelude::*;

#[table("active_meters")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveMeter {
    pub id: String,
    pub kwh: Option<rust_decimal::Decimal>,
}

#[table("changes")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    #[key]
    #[generated]
    pub seq: i64,
    #[belongs_to(Meter)]
    pub meter_id: crate::MeterId,
    #[default]
    pub state: ChangeState,
    pub body: Option<Vec<u8>>,
}

/// The values of `changes.state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SqlEnum)]
pub enum ChangeState {
    Pending,
    #[sql("gave up")]
    GaveUp,
}

/// Where meters are.
#[table("meter_boxes")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeterBox {
    #[key]
    #[generated]
    pub id: i64,
    /// The number on the plate.
    pub asset_no: Option<String>,
    pub r#type: String,
}

#[table("meters")]
#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub seen: Option<jiff::civil::DateTime>,
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_mysql::TableInfo] =
    &[ActiveMeter::TABLE, Change::TABLE, MeterBox::TABLE, Meter::TABLE];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_mysql::Migration<'static>] =
    queria_mysql::migrations!["../migrations/V1__first.sql", "../migrations/V2__changes.sql",];
