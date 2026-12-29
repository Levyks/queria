use queria::schema::Schema;
use queria::{Migration, Reader as _, Result, TableInfo};
use queria_mysql_dialect::{Migrate, ReadSchema, split_statements};

use crate::Db;

/// Puts SQL files into the program. Paths are relative to the file this is in.
///
/// `queria generate` writes this list, so a new file can't be forgotten.
#[macro_export]
macro_rules! migrations {
    ($($path:literal),* $(,)?) => {
        &[$($crate::Migration { name: $path, sql: include_str!($path) }),*]
    };
}

impl Db {
    /// Applies the migrations this database doesn't have yet, and returns how many. Run it
    /// from one program at a time.
    ///
    /// Changing one that was applied is an error. So is one that failed halfway: a
    /// statement such as `CREATE TABLE` can't be undone, so a person must look.
    pub async fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let task = Migrate::new(migrations, split_statements)?;
        self.run(|_| task).await
    }

    /// The tables and views this database has.
    pub async fn schema(&self) -> Result<Schema> {
        self.run(|_| ReadSchema::new()).await
    }

    /// Compares structs with the database and reports every difference at once. Meant for
    /// a test, and optionally for startup: `db.check_schema(schema::TABLES).await?`.
    pub async fn check_schema(&self, expected: &[&TableInfo]) -> Result<()> {
        self.schema().await?.check(expected)
    }
}
