//! What the adapters for MySQL and for TrixDB's MySQL dialect share: how SQL is written,
//! migrations, and reading a schema. Nothing here sends a statement. Operations are
//! [`queria::Task`]s, so that a blocking and an asynchronous adapter can both run them.

mod dialect;
mod migrate;
mod schema;

pub use dialect::MySql;
pub use migrate::{Migrate, Migration, split_statements};
pub use schema::{Column, Link, ReadSchema, Schema, Table};
