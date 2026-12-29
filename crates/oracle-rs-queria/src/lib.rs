//! A driver for Oracle databases, without any of Oracle's own libraries.
//!
//! It is made from [`oracle-rs`](https://github.com/stiang/oracle-rs) by Stian Grytøyr for
//! `queria-oracle`, with the part that speaks to the server written anew. The names of what is
//! public stayed where they could. What Queria has no use for was left out, such as scrollable
//! cursors, objects and vectors.
//!
//! It is tested with Oracle 21 and 23. The protocol it speaks exists since 12.1.

mod buffer;
mod capabilities;
mod config;
mod connection;
mod crypto;
mod date;
mod error;
mod handshake;
mod lob;
mod number;
mod oson;
#[cfg(test)]
mod recorded;
mod reply;
mod request;
mod statement;
#[cfg(feature = "tls")]
mod tls;
mod types;
mod value;
mod wire;

pub use config::{Config, ServiceMethod};
pub use connection::{Connection, QueryResult};
pub use date::{DateTime, Interval, Zone};
pub use error::{Error, OracleError, Result};
pub use lob::Lob;
pub use number::Number;
pub use statement::StatementKind;
#[cfg(feature = "tls")]
pub use tls::TlsConfig;
pub use value::{ColumnInfo, OracleType, Row, Value};
