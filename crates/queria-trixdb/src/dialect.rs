use queria::{Backend, Dialect, Result};

/// TrixDB with its MySQL dialect.
#[derive(Debug)]
pub struct TrixDb;

impl Backend for TrixDb {
    type Output<'a, T: Send + 'a> = Result<T>;
    // One prepared insert run for each row beats longer ones inside one process.
    const DIALECT: &'static dyn Dialect = &queria_mysql_dialect::MySql { rows_per_insert: 1 };
}
