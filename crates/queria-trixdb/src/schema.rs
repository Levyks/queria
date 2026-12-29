use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use queria::schema::Schema;
use queria::{Migration, Reader as _, Result, TableInfo};
use queria_mysql_dialect::{Migrate, ReadSchema};

use crate::Db;
use crate::convert::error;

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
    /// Applies the migrations this database doesn't have yet, and returns how many.
    ///
    /// Changing one that was applied is an error. So is one that failed halfway: a
    /// statement such as `CREATE TABLE` can't be undone, so a person must look.
    pub fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let task = Migrate::new(migrations, |sql| {
            trixdb_sql::dialect::mysql::script::split_statements(sql).map_err(error)
        })?;
        self.run(|_| task)
    }

    /// The tables and views this database has.
    pub fn schema(&self) -> Result<Schema> {
        self.run(|_| ReadSchema::new())
    }

    /// Compares structs with the database and reports every difference at once. Meant for
    /// a test, and optionally for startup: `db.check_schema(schema::TABLES)?`.
    pub fn check_schema(&self, expected: &[&TableInfo]) -> Result<()> {
        self.schema()?.check(expected)
    }
}

/// A database for one test. Migrations run once per list; each test gets a copy.
pub fn test_database(migrations: &'static [Migration<'static>]) -> Db {
    type Templates = HashMap<(usize, usize), trixdb::MemoryTemplate>;
    static TEMPLATES: OnceLock<Mutex<Templates>> = OnceLock::new();
    let prepare = || -> Result<Db> {
        if migrations.is_empty() {
            return Db::in_memory();
        }
        let mut templates =
            TEMPLATES.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
        // Part of a list can start where the whole one does.
        let key = (migrations.as_ptr() as usize, migrations.len());
        if let std::collections::hash_map::Entry::Vacant(e) = templates.entry(key) {
            let db = Db::in_memory()?;
            db.migrate(migrations)?;
            e.insert(db.database().memory_template().map_err(error)?);
        }
        templates[&key].fork().map(Db::new).map_err(error)
    };
    prepare().unwrap_or_else(|e| panic!("can't prepare the test database: {e}"))
}
