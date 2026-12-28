//! LINQ-style typed queries on [SQLite](rusqlite), a database inside your process.
//!
//! ```
//! use queria_sqlite::prelude::*;
//!
//! #[table("meters")]
//! struct Meter {
//!     #[key]
//!     id: String,
//!     phases: i64,
//! }
//!
//! #[queries]
//! fn three_phase(db: &Db) -> Result<Vec<Meter>> {
//!     meters().filter(|m| m.phases == 3).order_by(|m| m.id).to_vec(db)
//! }
//!
//! # fn main() -> Result<()> {
//! let db = Db::in_memory()?;
//! sql("CREATE TABLE meters (id TEXT PRIMARY KEY, phases INTEGER NOT NULL)").execute(&db)?;
//! insert!(Meter { id: "m1", phases: 3 }).run(&db)?;
//! assert_eq!(three_phase(&db)?.len(), 1);
//! # Ok(())
//! # }
//! ```

extern crate self as queria_sqlite;

mod connect;
mod convert;
mod db;
mod dialect;
pub mod function;
mod schema;

pub use db::{Db, ReadTx, WriteTx};
pub use dialect::Sqlite;
#[cfg(feature = "json")]
pub use queria::Json;
pub use queria::{
    Assign, Case, Constraint, DatabaseError, Error, ErrorKind, FromRow, Insert, Kind, Migration,
    Mismatch, Order, RawRow, Result, SqlEnum, SqlType, Statement, TableInfo, Upsert, Value, insert,
    queries, row, set, sql_fn, table, test, upsert, value,
};
pub use rusqlite;

/// A condition on rows, such as `c.attempts >= 3`.
pub type Cond = queria::Cond<Sqlite>;
/// A value the database computes.
pub type Expr<T> = queria::Expr<T, Sqlite>;
/// A column in a query.
pub type Col<T> = queria::Col<T, Sqlite>;
/// A query that hasn't run, on the tables in `C`.
pub type Query<C> = queria::Query<C>;
/// A query with chosen columns.
pub type Selected<T> = queria::Selected<T, Sqlite>;
/// The rows of another table that refer to one row.
pub type Many<T> = queria::Many<T>;

/// A database or transaction that can read: `&Db`, `&ReadTx` or `&WriteTx`.
pub trait Reader: queria::Reader<Sqlite> {}
impl<R: queria::Reader<Sqlite>> Reader for R {}

/// A database or transaction that can write: `&Db` or `&WriteTx`.
pub trait Writer: queria::Writer<Sqlite> {}
impl<W: queria::Writer<Sqlite>> Writer for W {}

/// Runs handwritten SQL, with `?` for each value. Nothing about it is checked before it
/// runs.
pub fn sql(text: impl Into<String>) -> queria::Sql<Sqlite> {
    queria::sql(text)
}

/// Chooses a value by the first condition that is true:
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`.
pub fn case<C, V>(condition: C, value: V) -> queria::Case<V::Type, Sqlite>
where
    C: queria::IntoCond<Sqlite>,
    V: queria::Literal<Sqlite>,
{
    queria::case(condition, value)
}

/// Everything a module with queries needs: `use queria_sqlite::prelude::*;`
pub mod prelude {
    pub use crate::function::{DateFunctions, NumberFunctions, SqliteText, TextFunctions};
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
    pub use crate::Sqlite as Backend;
    pub use crate::schema::{schema_of, test_database};
    pub use queria::private::*;
}
