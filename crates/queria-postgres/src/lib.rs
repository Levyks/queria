//! LINQ-style typed queries on Postgres.
//!
//! ```no_run
//! use queria_postgres::prelude::*;
//!
//! #[table("meters")]
//! struct Meter {
//!     #[key]
//!     id: String,
//!     phases: i64,
//! }
//!
//! #[queries]
//! async fn three_phase(db: &Db) -> Result<Vec<Meter>> {
//!     meters().filter(|m| m.phases == 3).order_by(|m| m.id).to_vec(db).await
//! }
//!
//! # async fn run() -> Result<()> {
//! let db = Db::connect("postgres://user@localhost/meters")?;
//! insert!(Meter { id: "m1", phases: 3 }).run(&db).await?;
//! for meter in three_phase(&db).await? {
//!     println!("{}", meter.id);
//! }
//! # Ok(())
//! # }
//! ```

extern crate self as queria_postgres;

mod connect;
mod convert;
mod db;
mod dialect;
pub mod function;
mod schema;
mod test;

pub use db::{Client, Db, ReadTx, WriteTx};
pub use dialect::Postgres;
#[cfg(feature = "json")]
pub use queria::Json;
pub use queria::{
    Assign, Case, Constraint, DatabaseError, Element, Error, ErrorKind, FromRow, Insert, Kind,
    Migration, Mismatch, Order, RawRow, Result, SqlEnum, SqlType, Statement, TableInfo, Upsert,
    Value, insert, queries, row, set, sql_fn, table, test, upsert, value,
};
pub use tokio_postgres::{self, Config};

/// A condition on rows, such as `c.attempts >= 3`.
pub type Cond = queria::Cond<Postgres>;
/// A value the database computes.
pub type Expr<T> = queria::Expr<T, Postgres>;
/// A column in a query.
pub type Col<T> = queria::Col<T, Postgres>;
/// A query that hasn't run, on the tables in `C`.
pub type Query<C> = queria::Query<C>;
/// A query with chosen columns.
pub type Selected<T> = queria::Selected<T, Postgres>;
/// The rows of another table that refer to one row.
pub type Many<T> = queria::Many<T>;

/// A database or transaction that can read: `&Db`, `&ReadTx` or `&WriteTx`.
pub trait Reader: queria::Reader<Postgres> {}
impl<R: queria::Reader<Postgres>> Reader for R {}

/// A database or transaction that can write: `&Db` or `&WriteTx`.
pub trait Writer: queria::Writer<Postgres> {}
impl<W: queria::Writer<Postgres>> Writer for W {}

/// Runs handwritten SQL, with `$1`, `$2` and so on for the values. Nothing about it is checked before it
/// runs.
pub fn sql(text: impl Into<String>) -> queria::Sql<Postgres> {
    queria::sql(text)
}

/// Chooses a value by the first condition that is true:
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`.
pub fn case<C, V>(condition: C, value: V) -> queria::Case<V::Type, Postgres>
where
    C: queria::IntoCond<Postgres>,
    V: queria::Literal<Postgres>,
{
    queria::case(condition, value)
}

/// Everything a module with queries needs: `use queria_postgres::prelude::*;`
pub mod prelude {
    pub use crate::function::{
        ArrayFunctions, DateFunctions, NumberFunctions, PostgresText, TextFunctions,
    };
    pub use crate::{
        Col, Cond, Db, Expr, FromRow, Many, Query, ReadTx, Reader, Result, Selected, SqlEnum,
        SqlType, WriteTx, Writer, case, insert, queries, row, set, sql, sql_fn, table, upsert,
        value,
    };
    #[cfg(feature = "json")]
    pub use {crate::function::JsonFunctions, queria::Json};
}

#[doc(hidden)]
pub mod __private {
    pub use crate::Postgres as Backend;
    pub use crate::test::async_test;
    pub use queria::private::*;
}
