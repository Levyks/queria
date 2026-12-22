//! LINQ-style typed queries for Rust.
//!
//! This crate holds everything that does not depend on one database: columns,
//! expressions, queries, writes and the SQL writer. Applications use it through an
//! adapter such as `queria-trixdb`, whose prelude re-exports what is needed.
//!
//! A query lambda receives a *stand-in* for a table. Its fields are [`Col`]s, which
//! hold column names instead of data, so `m.phases.eq(3)` returns a description of a
//! comparison. Descriptions are kept as a tree and written as SQL when the query runs.

pub mod error;
mod expr;
pub mod function;
mod group;
mod link;
mod node;
mod query;
mod raw;
mod render;
mod select;
mod table;
mod task;
mod value;
mod write;

#[doc(hidden)]
pub mod private;

pub use error::{Constraint, DatabaseError, Error, ErrorKind, Result};
pub use expr::{
    Assign, Case, Col, Comparable, Cond, Expr, InList, IntoCond, IntoExpr, Literal, Operand, Order,
    OrderBy, case, value,
};
pub use group::{Group, GroupKey, SumOf, Totals};
pub use link::{Children, Many, ManySelected, WithMany};
pub use query::{JoinWith, Locked, Query, Selected};
pub use raw::{Bind, FromRow, RawRow, Sql, sql};
pub use render::{Backend, Conflict, Dialect, NullOrder, quote};
pub use select::{Cells, Decode, Select};
pub use table::{Cols, ColumnInfo, Row, Table, TableInfo};
pub use task::{Done, Reader, Statement, Task, Writer};
pub use value::{Kind, Mismatch, Number, SqlType, Temporal, Value};
pub use write::{Insert, Upsert};

pub use queria_macros::{
    FromRow, SqlEnum, SqlType, insert, queries, row, sql_fn, table, test, upsert,
};
