//! LINQ-style typed queries on Oracle.
//!
//! ```no_run
//! use queria_oracle::prelude::*;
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
//! let db = Db::connect("oracle://user:password@localhost/FREEPDB1")?;
//! insert!(Meter { id: "m1", phases: 3 }).run(&db).await?;
//! for meter in three_phase(&db).await? {
//!     println!("{}", meter.id);
//! }
//! # Ok(())
//! # }
//! ```

extern crate self as queria_oracle;

mod connect;
mod convert;
mod db;
mod dialect;
pub mod function;
mod login;
mod migrate;
mod schema;
mod test;

pub use db::{Client, Db, ReadTx, WriteTx};
pub use dialect::Oracle;
pub use oracle_thin::{self, Config};
#[cfg(feature = "json")]
pub use queria::Json;
pub use queria::{
    Assign, Case, Constraint, DatabaseError, Error, ErrorKind, FromRow, Insert, Kind, Migration,
    Mismatch, Order, RawRow, Result, SqlEnum, SqlType, Statement, TableInfo, Upsert, Value, insert,
    queries, row, set, sql_fn, table, test, upsert, value,
};

/// A condition on rows, such as `c.attempts >= 3`.
pub type Cond = queria::Cond<Oracle>;
/// A value the database computes.
pub type Expr<T> = queria::Expr<T, Oracle>;
/// A column in a query.
pub type Col<T> = queria::Col<T, Oracle>;
/// A query that hasn't run, on the tables in `C`.
pub type Query<C> = queria::Query<C>;
/// A query with chosen columns.
pub type Selected<T> = queria::Selected<T, Oracle>;
/// The rows of another table that refer to one row.
pub type Many<T> = queria::Many<T>;

/// A database or transaction that can read: `&Db`, `&ReadTx` or `&WriteTx`.
pub trait Reader: queria::Reader<Oracle> {}
impl<R: queria::Reader<Oracle>> Reader for R {}

/// A database or transaction that can write: `&Db` or `&WriteTx`.
pub trait Writer: queria::Writer<Oracle> {}
impl<W: queria::Writer<Oracle>> Writer for W {}

/// Runs handwritten SQL, with `:1`, `:2` and so on for the values. Names work too, and count in
/// the order they first appear. Nothing about it is checked before it runs.
pub fn sql(text: impl Into<String>) -> queria::Sql<Oracle> {
    queria::sql(text)
}

/// Chooses a value by the first condition that is true:
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`.
pub fn case<C, V>(condition: C, value: V) -> queria::Case<V::Type, Oracle>
where
    C: queria::IntoCond<Oracle>,
    V: queria::Literal<Oracle>,
{
    queria::case(condition, value)
}

/// Everything a module with queries needs: `use queria_oracle::prelude::*;`
pub mod prelude {
    #[cfg(feature = "json")]
    pub use crate::Json;
    pub use crate::function::{DateFunctions, NumberFunctions, OracleText, TextFunctions};
    pub use crate::{
        Col, Cond, Db, Expr, FromRow, Many, Query, ReadTx, Reader, Result, Selected, SqlEnum,
        SqlType, WriteTx, Writer, case, insert, queries, row, set, sql, sql_fn, table, upsert,
        value,
    };
}

#[doc(hidden)]
pub mod __private {
    pub use crate::Oracle as Backend;
    pub use crate::test::{Own, async_test, create_user, drop_user};
    pub use queria::private::*;
}
