//! LINQ-style typed queries on [TrixDB](trixdb), a database inside your process.
//!
//! ```
//! use queria_trixdb::prelude::*;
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
//! sql("CREATE TABLE meters (id VARCHAR(32) PRIMARY KEY, phases BIGINT NOT NULL)").execute(&db)?;
//! insert!(Meter { id: "m1", phases: 3 }).run(&db)?;
//! assert_eq!(three_phase(&db)?.len(), 1);
//! # Ok(())
//! # }
//! ```

extern crate self as queria_trixdb;

mod convert;
mod db;
mod dialect;
mod schema;

pub use db::{Db, ReadTx, WriteTx};
pub use dialect::TrixDb;
#[cfg(feature = "json")]
pub use queria::Json;
pub use queria::{
    Assign, Case, Constraint, DatabaseError, Error, ErrorKind, FromRow, Insert, Kind, Migration,
    Mismatch, Order, RawRow, Result, SqlEnum, SqlType, Statement, TableInfo, Upsert, Value,
    function, insert, queries, row, set, sql_fn, table, test, upsert, value,
};
pub use trixdb;

/// A condition on rows, such as `c.attempts >= 3`.
pub type Cond = queria::Cond<TrixDb>;
/// A value the database computes.
pub type Expr<T> = queria::Expr<T, TrixDb>;
/// A column in a query.
pub type Col<T> = queria::Col<T, TrixDb>;
/// A query that hasn't run, on the tables in `C`.
pub type Query<C> = queria::Query<C>;
/// A query with chosen columns.
pub type Selected<T> = queria::Selected<T, TrixDb>;
/// The rows of another table that refer to one row.
pub type Many<T> = queria::Many<T>;

/// A database or transaction that can read: `&Db`, `&ReadTx` or `&WriteTx`.
pub trait Reader: queria::Reader<TrixDb> {}
impl<R: queria::Reader<TrixDb>> Reader for R {}

/// A database or transaction that can write: `&Db` or `&WriteTx`.
pub trait Writer: queria::Writer<TrixDb> {}
impl<W: queria::Writer<TrixDb>> Writer for W {}

/// Runs handwritten SQL, with `?` for each value. Nothing about it is checked before it
/// runs.
pub fn sql(text: impl Into<String>) -> queria::Sql<TrixDb> {
    queria::sql(text)
}

/// Chooses a value by the first condition that is true:
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`.
pub fn case<C, V>(condition: C, value: V) -> queria::Case<V::Type, TrixDb>
where
    C: queria::IntoCond<TrixDb>,
    V: queria::Literal<TrixDb>,
{
    queria::case(condition, value)
}

/// Everything a module with queries needs: `use queria_trixdb::prelude::*;`
pub mod prelude {
    pub use crate::function::{DateFunctions, NumberFunctions, TextFunctions};
    pub use crate::{
        Col, Cond, Db, Expr, FromRow, Many, Query, ReadTx, Reader, Result, Selected, SqlEnum,
        SqlType, WriteTx, Writer, case, insert, queries, row, set, sql, sql_fn, table, upsert,
        value,
    };
    #[cfg(feature = "json")]
    pub use queria::Json;
}

#[doc(hidden)]
pub mod __private {
    pub use crate::TrixDb as Backend;
    pub use crate::schema::test_database;
    pub use queria::private::*;
}
