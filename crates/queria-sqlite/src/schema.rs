use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use queria::blocking::{Begin, Connection as _, Pool as _};
use queria::migrate::{Applied, needed, sorted};
use queria::schema::{Column, Link, Schema, Table};
use queria::{Error, Kind, Migration, Result, TableInfo};
use rusqlite::{Connection, OpenFlags, params};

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
    /// Applies the migrations this database doesn't have yet, and returns how many. Several
    /// programs may do this at once: one does the work while the others wait.
    ///
    /// Each file runs in a transaction, so one that fails leaves nothing behind. Foreign keys
    /// are checked at its end, so it can replace a table that others refer to. For a
    /// statement that can't run in a transaction, such as `VACUUM`, give it a file of its own
    /// that starts with the line `-- no-transaction`.
    ///
    /// Changing a file that was applied is an error.
    pub fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let migrations = sorted(migrations)?;
        self.with_connection(|connection| {
            let checked: bool =
                connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
            // This does nothing inside a transaction.
            connection.execute_batch("PRAGMA foreign_keys = OFF")?;
            let result = migrate(connection, &migrations, checked);
            if !connection.is_autocommit() {
                connection.execute_batch("ROLLBACK")?;
            }
            connection.pragma_update(None, "foreign_keys", checked)?;
            Ok(result)
        })?
    }

    /// The tables and views this database has.
    pub fn schema(&self) -> Result<Schema> {
        let mut connection = self.connection(Begin::Read)?;
        connection.begin(Begin::Read)?;
        read(connection.inner()).map_err(error)
    }

    /// Compares structs with the database and reports every difference at once. Meant for
    /// a test, and optionally for startup: `db.check_schema(schema::TABLES)?`.
    pub fn check_schema(&self, expected: &[&TableInfo]) -> Result<()> {
        self.schema()?.check(expected)
    }
}

fn migrate(
    connection: &Connection,
    migrations: &[(i64, &Migration<'_>)],
    check_keys: bool,
) -> Result<usize> {
    let mut count = 0;
    for (version, migration) in migrations {
        // Now it is this program's turn, and what the others did can be seen.
        connection.execute_batch("BEGIN IMMEDIATE").map_err(error)?;
        let applied = applied(connection).map_err(error)?;
        if !needed(*version, migration, &applied)? {
            connection.execute_batch("COMMIT").map_err(error)?;
            continue;
        }
        let create = "CREATE TABLE IF NOT EXISTS queria_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            checksum TEXT NOT NULL,
            finished BOOLEAN NOT NULL
        )";
        connection.execute_batch(create).map_err(error)?;
        let file = migration.file();
        // Some editors start a file with this mark, which isn't SQL.
        let text = migration.sql.trim_start_matches('\u{feff}');
        let alone = text.lines().next().is_some_and(|line| {
            line.trim().strip_prefix("--").is_some_and(|text| text.trim() == "no-transaction")
        });
        let started = "INSERT INTO queria_migrations VALUES (?, ?, ?, ?)";
        let row = params![version, file, migration.checksum(), !alone];
        connection.execute(started, row).map_err(error)?;
        if alone {
            connection.execute_batch("COMMIT").map_err(error)?;
        }
        connection.execute_batch(text).map_err(|e| Error::Migration(explain(file, text, e)))?;
        if check_keys {
            check_foreign_keys(connection, file)?;
        }
        if alone {
            let done = "UPDATE queria_migrations SET finished = TRUE WHERE version = ?";
            connection.execute(done, [version]).map_err(error)?;
        } else {
            connection
                .execute_batch("COMMIT")
                .map_err(|e| Error::Migration(format!("`{file}`, at its end: {}", error(e))))?;
        }
        count += 1;
    }
    Ok(count)
}

fn applied(connection: &Connection) -> rusqlite::Result<Vec<Applied>> {
    let exists = "SELECT COUNT(*) > 0 FROM sqlite_schema WHERE name = 'queria_migrations'";
    if !connection.query_row(exists, [], |row| row.get(0))? {
        return Ok(Vec::new());
    }
    let sql = "SELECT version, name, checksum, finished FROM queria_migrations ORDER BY version";
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([], |row| {
        Ok(Applied {
            version: row.get(0)?,
            name: row.get(1)?,
            checksum: row.get(2)?,
            finished: row.get(3)?,
        })
    })?;
    rows.collect()
}

fn check_foreign_keys(connection: &Connection, file: &str) -> Result<()> {
    let mut statement = connection.prepare("PRAGMA foreign_key_check").map_err(error)?;
    let mut rows = statement.query([]).map_err(error)?;
    let Some(row) = rows.next().map_err(error)? else { return Ok(()) };
    let name = |i| row.get::<_, String>(i).map_err(error);
    Err(Error::Migration(format!(
        "`{file}` leaves a row in `{}` that refers to a missing row of `{}`",
        name(0)?,
        name(2)?
    )))
}

/// Where a migration went wrong, if SQLite says so.
fn explain(file: &str, text: &str, e: rusqlite::Error) -> String {
    let line = match &e {
        // It has what was left of the file.
        rusqlite::Error::SqlInputError { sql, offset, .. } if *offset >= 0 => {
            let at = text.len().saturating_sub(sql.len()) + *offset as usize;
            let before = text.as_bytes().iter().take(at).filter(|b| **b == b'\n').count();
            format!(", line {}", before + 1)
        }
        _ => String::new(),
    };
    format!("`{file}`{line}: {}", error(e))
}

/// The schema of a file, which isn't changed, nor made if it doesn't exist.
pub fn schema_of(path: &Path) -> Result<Schema> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY);
    connection.and_then(|connection| read(&connection)).map_err(error)
}

fn read(connection: &Connection) -> rusqlite::Result<Schema> {
    let mut schema = Schema::default();
    // What belongs to SQLite, or to a virtual table, isn't for apps.
    let ours = "m.schema = 'main' AND m.type IN ('table', 'view', 'virtual')
                AND substr(m.name, 1, 7) <> 'sqlite_'";
    let sql = format!(
        "SELECT m.name, m.type = 'view', c.name, c.type, c.\"notnull\", c.dflt_value IS NOT NULL,
                c.pk, c.hidden, m.wr, m.type = 'virtual'
         FROM pragma_table_list m JOIN pragma_table_xinfo(m.name) c
         WHERE {ours} ORDER BY m.name, c.cid"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query([])?;
    let mut keys: HashMap<String, Vec<(i64, String)>> = HashMap::new();
    let mut without_rowid = Vec::new();
    while let Some(row) = rows.next()? {
        let (name, view): (String, bool) = (row.get(0)?, row.get(1)?);
        let (column, declared): (String, String) = (row.get(2)?, row.get(3)?);
        let (key, hidden): (i64, i64) = (row.get(6)?, row.get(7)?);
        let lower = name.to_lowercase();
        let table = schema.tables.entry(lower.clone()).or_insert_with(|| Table {
            name: name.clone(),
            view,
            ..Table::default()
        });
        if row.get(8)? && !without_rowid.contains(&lower) {
            without_rowid.push(lower.clone());
        }
        // The columns that a virtual table has for commands.
        if hidden == 1 {
            continue;
        }
        if key > 0 {
            keys.entry(lower).or_default().push((key, column.clone()));
        }
        // Searching in text is what most virtual tables are for, and they declare no types.
        let kinds =
            if declared.is_empty() && row.get(9)? { &[Kind::Text] } else { kinds(&declared) };
        table.columns.push(Column {
            name: column,
            untyped: declared.is_empty() || kinds.is_empty(),
            kinds: kinds.to_vec(),
            column_type: if declared.is_empty() { "untyped".to_owned() } else { declared },
            // SQLite allows NULL in most primary keys, which nobody wants.
            nullable: (!view).then_some(!row.get::<_, bool>(4)? && key == 0),
            default: row.get(5)?,
            // `GENERATED ALWAYS AS`.
            generated: matches!(hidden, 2 | 3),
            ..Column::default()
        });
    }
    for (name, mut key) in keys {
        let Some(table) = schema.tables.get_mut(&name) else { continue };
        key.sort_unstable();
        table.key = key.into_iter().map(|(_, column)| column).collect();
        // SQLite makes the value of such a key when none is given.
        if let [only] = &table.key[..]
            && !without_rowid.contains(&name)
            && let Some(column) = table.columns.iter_mut().find(|c| c.name == *only)
            && column.column_type.eq_ignore_ascii_case("INTEGER")
        {
            column.default = true;
        }
    }

    let sql = format!(
        "SELECT m.name, f.\"from\", f.\"table\", f.\"to\"
         FROM pragma_table_list m JOIN pragma_foreign_key_list(m.name) f
         WHERE {ours}
         GROUP BY m.name, f.id HAVING COUNT(*) = 1 ORDER BY m.name, f.id DESC"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (name, column): (String, String) = (row.get(0)?, row.get(1)?);
        let (table, to): (String, Option<String>) = (row.get(2)?, row.get(3)?);
        // Without a column, it refers to the primary key.
        let key = || schema.tables.get(&table.to_lowercase())?.key.first().cloned();
        let Some(to) = to.or_else(key) else { continue };
        if let Some(from) = schema.tables.get_mut(&name.to_lowercase()) {
            from.links.push(Link { column, table, to });
        }
    }
    Ok(schema)
}

/// The kinds of Rust type that can hold a column, by the type it was declared with, which
/// SQLite accepts whatever it is. The first is the usual one. Empty when it says nothing.
fn kinds(declared: &str) -> &'static [Kind] {
    let declared = declared.to_uppercase();
    let has = |words: &[&str]| words.iter().any(|word| declared.contains(word));
    match () {
        _ if has(&["BOOL", "TINYINT(1)"]) => &[Kind::Bool, Kind::Int],
        _ if has(&["DATETIME", "TIMESTAMP"]) => &[Kind::DateTime, Kind::Timestamp],
        _ if declared.starts_with("DATE") => &[Kind::Date],
        _ if declared.starts_with("TIME") => &[Kind::Time],
        _ if has(&["JSON"]) => &[Kind::Json, Kind::Text],
        _ if has(&["UUID", "GUID"]) => &[Kind::Uuid, Kind::Text],
        _ if has(&["INT"]) => &[Kind::Int, Kind::Bool],
        // A strict table has no other type for these.
        _ if has(&["CHAR", "CLOB", "TEXT"]) => &[
            Kind::Text,
            Kind::DateTime,
            Kind::Timestamp,
            Kind::Date,
            Kind::Time,
            Kind::Uuid,
            Kind::Json,
        ],
        _ if has(&["BLOB", "BINARY"]) => &[Kind::Bytes],
        // SQLite keeps decimal numbers as floating point ones too.
        _ if has(&["REAL", "FLOA", "DOUB", "DEC", "NUM"]) => &[Kind::Float, Kind::Decimal],
        _ => &[],
    }
}

/// A database in memory for one test. Migrations run once per list; each test gets a copy.
pub fn test_database(migrations: &'static [Migration<'static>]) -> Db {
    static TEMPLATES: OnceLock<Mutex<HashMap<usize, Vec<u8>>>> = OnceLock::new();
    let prepare = || -> Result<Db> {
        let db = Db::in_memory()?;
        if migrations.is_empty() {
            return Ok(db);
        }
        let mut templates =
            TEMPLATES.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
        let mut connection = db.connection(Begin::Write)?;
        match templates.get(&(migrations.as_ptr() as usize)) {
            Some(template) => {
                let inner = connection.inner_mut();
                inner
                    .deserialize_read_exact("main", &template[..], template.len(), false)
                    .map_err(error)?;
            }
            None => {
                drop(connection);
                db.migrate(migrations)?;
                connection = db.connection(Begin::Write)?;
                let template = connection.inner_mut().serialize("main").map_err(error)?.to_vec();
                templates.insert(migrations.as_ptr() as usize, template);
            }
        }
        drop(connection);
        Ok(db)
    };
    prepare().unwrap_or_else(|e| panic!("can't prepare the test database: {e}"))
}
