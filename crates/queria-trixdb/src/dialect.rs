use queria::{Backend, Dialect, Result};

/// TrixDB with its MySQL dialect.
#[derive(Debug)]
pub struct TrixDb;

impl Backend for TrixDb {
    type Output<'a, T: Send + 'a> = Result<T>;
    const DIALECT: &'static dyn Dialect = &queria_mysql_dialect::MySql;
}
