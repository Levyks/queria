// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_oracle::prelude::*;

#[table("changes")]
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    #[key]
    #[default]
    pub seq: i64,
    #[belongs_to(Rack)]
    pub rack_id: i64,
    pub code: String,
    pub settings: serde_json::Value,
}

#[table("racks")]
#[derive(Clone, Debug, PartialEq)]
pub struct Rack {
    #[key]
    #[default]
    pub id: i64,
    pub asset_no: Option<String>,
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_oracle::TableInfo] = &[Change::TABLE, Rack::TABLE];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_oracle::Migration<'static>] =
    queria_oracle::migrations!["../migrations/V1__first.sql",];
