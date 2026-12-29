//! LINQ-style typed queries on SQL Server.
//!
//! ```no_run
//! use queria_sqlserver::prelude::*;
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
//! let db = Db::connect("sqlserver://user:password@localhost/meters")?;
//! insert!(Meter { id: "m1", phases: 3 }).run(&db).await?;
//! for meter in three_phase(&db).await? {
//!     println!("{}", meter.id);
//! }
//! # Ok(())
//! # }
//! ```

extern crate self as queria_sqlserver;

mod call;
mod connect;
mod convert;
mod db;
mod dialect;
pub mod function;
mod schema;
mod socket;
mod test;

pub use db::{Client, Db, ReadTx, WriteTx};
pub use dialect::SqlServer;
#[cfg(feature = "json")]
pub use queria::Json;
pub use queria::{
    Assign, Case, Constraint, DatabaseError, Error, ErrorKind, FromRow, Insert, Kind, Migration,
    Mismatch, Order, RawRow, Result, SqlEnum, SqlType, Statement, TableInfo, Upsert, Value, insert,
    queries, row, set, sql_fn, table, test, upsert, value,
};
pub use socket::Socket;
pub use tiberius::{self, Config};

/// A condition on rows, such as `c.attempts >= 3`.
pub type Cond = queria::Cond<SqlServer>;
/// A value the database computes.
pub type Expr<T> = queria::Expr<T, SqlServer>;
/// A column in a query.
pub type Col<T> = queria::Col<T, SqlServer>;
/// A query that hasn't run, on the tables in `C`.
pub type Query<C> = queria::Query<C>;
/// A query with chosen columns.
pub type Selected<T> = queria::Selected<T, SqlServer>;
/// The rows of another table that refer to one row.
pub type Many<T> = queria::Many<T>;

/// A database or transaction that can read: `&Db`, `&ReadTx` or `&WriteTx`.
pub trait Reader: queria::Reader<SqlServer> {}
impl<R: queria::Reader<SqlServer>> Reader for R {}

/// A database or transaction that can write: `&Db` or `&WriteTx`.
pub trait Writer: queria::Writer<SqlServer> {}
impl<W: queria::Writer<SqlServer>> Writer for W {}

/// Runs handwritten SQL, with `@P1`, `@P2` and so on for the values. Nothing about it is
/// checked before it runs.
pub fn sql(text: impl Into<String>) -> queria::Sql<SqlServer> {
    queria::sql(text)
}

/// Chooses a value by the first condition that is true:
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`.
pub fn case<C, V>(condition: C, value: V) -> queria::Case<V::Type, SqlServer>
where
    C: queria::IntoCond<SqlServer>,
    V: queria::Literal<SqlServer>,
{
    queria::case(condition, value)
}

/// Everything a module with queries needs: `use queria_sqlserver::prelude::*;`
pub mod prelude {
    pub use crate::function::{DateFunctions, NumberFunctions, SqlServerText, TextFunctions};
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
    pub use crate::SqlServer as Backend;
    pub use crate::test::{async_test, create_database, drop_database};
    pub use queria::private::*;
}
