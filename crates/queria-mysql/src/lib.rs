//! LINQ-style typed queries on MySQL.
//!
//! ```no_run
//! use queria_mysql::prelude::*;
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
//! let db = Db::connect("mysql://user@localhost/meters")?;
//! insert!(Meter { id: "m1", phases: 3 }).run(&db).await?;
//! for meter in three_phase(&db).await? {
//!     println!("{}", meter.id);
//! }
//! # Ok(())
//! # }
//! ```

extern crate self as queria_mysql;

mod convert;
mod db;
mod schema;

pub use db::MySql;
pub use db::{Db, ReadTx, WriteTx};
pub use mysql_async;
#[cfg(feature = "json")]
pub use queria::Json;
pub use queria::{
    Assign, Case, Constraint, DatabaseError, Error, ErrorKind, FromRow, Insert, Kind, Migration,
    Mismatch, Order, RawRow, Result, SqlEnum, SqlType, Statement, TableInfo, Upsert, Value,
    function, insert, queries, row, set, sql_fn, table, upsert, value,
};

/// A condition on rows, such as `c.attempts >= 3`.
pub type Cond = queria::Cond<MySql>;
/// A value the database computes.
pub type Expr<T> = queria::Expr<T, MySql>;
/// A column in a query.
pub type Col<T> = queria::Col<T, MySql>;
/// A query that hasn't run, on the tables in `C`.
pub type Query<C> = queria::Query<C>;
/// A query with chosen columns.
pub type Selected<T> = queria::Selected<T, MySql>;
/// The rows of another table that refer to one row.
pub type Many<T> = queria::Many<T>;

/// A database or transaction that can read: `&Db`, `&ReadTx` or `&WriteTx`.
pub trait Reader: queria::Reader<MySql> {}
impl<R: queria::Reader<MySql>> Reader for R {}

/// A database or transaction that can write: `&Db` or `&WriteTx`.
pub trait Writer: queria::Writer<MySql> {}
impl<W: queria::Writer<MySql>> Writer for W {}

/// Runs handwritten SQL, with `?` for each value. Nothing about it is checked before it
/// runs.
pub fn sql(text: impl Into<String>) -> queria::Sql<MySql> {
    queria::sql(text)
}

/// Chooses a value by the first condition that is true:
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`.
pub fn case<C, V>(condition: C, value: V) -> queria::Case<V::Type, MySql>
where
    C: queria::IntoCond<MySql>,
    V: queria::Literal<MySql>,
{
    queria::case(condition, value)
}

/// Everything a module with queries needs: `use queria_mysql::prelude::*;`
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
    pub use crate::MySql as Backend;
    pub use queria::private::*;
}
