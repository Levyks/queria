use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use queria::blocking::{Begin, Connection as _, Pool as _};
use queria::migrate::{Applied, needed, sorted};
use queria::schema::{Column, Link, Schema, Table};
use queria::{Error, Kind, Migration, Result, TableInfo};
use rusqlite::{Connection, OpenFlags, params};

use crate::Db;
use crate::convert::{error, is_busy};
use crate::db::run_script;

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
    /// programs may do this at once: one does the work while the others wait, however long it
    /// takes.
    ///
    /// Each file runs in a transaction, so one that fails leaves nothing behind. Foreign keys
    /// are checked at its end, so it can replace a table that others refer to. For a
    /// statement that can't run in a transaction, such as `VACUUM`, give it a file of its own
    /// that starts with the line `-- no-transaction`.
    ///
    /// Changing a file that was applied is an error.
    pub fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let migrations = sorted(migrations)?;
        let mut connection = self.connection(Begin::Write)?;
        let history = applied(connection.inner()).map_err(error)?;
        if up_to_date(&migrations, &history)? {
            // The usual case, in which nobody has to be waited for.
            return Ok(0);
        }
        // This changes settings, and so may the files.
        connection.altered = true;
        let connection = connection.inner();
        let checked: bool =
            connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).map_err(error)?;
        // This does nothing inside a transaction.
        connection.execute_batch("PRAGMA foreign_keys = OFF").map_err(error)?;
        // Other programs look at the history while a file runs that has no transaction.
        connection.busy_timeout(Duration::from_secs(60)).map_err(error)?;
        let result = migrate(connection, &migrations, &history, checked);
        if !connection.is_autocommit() {
            connection.execute_batch("ROLLBACK").map_err(error)?;
        }
        // A database in memory goes on with this connection.
        connection.pragma_update(None, "foreign_keys", checked).map_err(error)?;
        result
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

const CREATE: &str = "CREATE TABLE IF NOT EXISTS queria_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    checksum TEXT NOT NULL,
    finished BOOLEAN NOT NULL
)";

fn migrate(
    connection: &Connection,
    migrations: &[(i64, &Migration<'_>)],
    history: &[Applied],
    check_keys: bool,
) -> Result<usize> {
    begin(connection)?;
    connection.execute_batch(CREATE).map_err(error)?;
    connection.execute_batch("COMMIT").map_err(error)?;
    let mut count = 0;
    for (version, migration) in migrations {
        let file = migration.file();
        // Some editors start a file with this mark, which isn't SQL.
        let text = migration.sql.trim_start_matches('\u{feff}');
        let alone = text.lines().next().is_some_and(|line| {
            line.trim().strip_prefix("--").is_some_and(|text| text.trim() == "no-transaction")
        });
        let had = history.iter().any(|a| a.version == *version && a.finished);
        let running = match alone && !had {
            true => Running::start(connection, *version)?,
            false => None,
        };
        if !start(connection, *version, migration, running.is_some())? {
            continue;
        }
        if alone {
            connection.execute_batch("COMMIT").map_err(error)?;
        }
        run_script(connection, text).map_err(|e| Error::Migration(explain(file, text, e)))?;
        match (alone, connection.is_autocommit()) {
            (true, false) => {
                let message = "leaves a transaction open, which was undone";
                return Err(Error::Migration(format!("`{file}` {message}")));
            }
            // It has a `COMMIT` of its own.
            (false, true) => begin(connection)?,
            _ => {}
        }
        if check_keys {
            check_foreign_keys(connection, file)?;
        }
        let done = "UPDATE queria_migrations SET finished = TRUE WHERE version = ?";
        if connection.execute(done, [version]).map_err(error)? == 0 {
            let message = "has a `ROLLBACK`, which undid the transaction it runs in";
            return Err(Error::Migration(format!("`{file}` {message}")));
        }
        if !alone {
            connection
                .execute_batch("COMMIT")
                .map_err(|e| Error::Migration(format!("`{file}`, at its end: {}", error(e))))?;
        }
        count += 1;
    }
    Ok(count)
}

/// Whether every migration was applied. An error if one can't be any more.
fn up_to_date(migrations: &[(i64, &Migration<'_>)], history: &[Applied]) -> Result<bool> {
    if history.iter().any(|a| !a.finished) {
        // Another program may be at it.
        return Ok(false);
    }
    let mut all = true;
    for (version, migration) in migrations {
        all &= !needed(*version, migration, history)?;
    }
    Ok(all)
}

/// Begins a transaction once no other program is writing.
fn begin(connection: &Connection) -> Result<()> {
    loop {
        match connection.execute_batch("BEGIN IMMEDIATE") {
            // It waited for as long as the settings say already. A migration can take longer.
            Err(e) if is_busy(&e) => std::thread::sleep(Duration::from_millis(5)),
            result => return result.map_err(error),
        }
    }
}

/// If the file has to run, leaves a transaction open in which it is noted as unfinished.
/// `alone` says that this program holds the lock for files without a transaction.
fn start(
    connection: &Connection,
    version: i64,
    migration: &Migration<'_>,
    alone: bool,
) -> Result<bool> {
    let mut waited = alone.then_some(version);
    let applied = loop {
        begin(connection)?;
        let applied = applied(connection).map_err(error)?;
        // Another program may be at a file without a transaction.
        match applied.iter().find(|a| !a.finished).map(|a| a.version) {
            Some(unfinished) if waited != Some(unfinished) => {
                connection.execute_batch("ROLLBACK").map_err(error)?;
                Running::wait(connection, unfinished)?;
                waited = Some(unfinished);
            }
            _ => break applied,
        }
    };
    if !needed(version, migration, &applied)? {
        connection.execute_batch("COMMIT").map_err(error)?;
        return Ok(false);
    }
    let started = "INSERT INTO queria_migrations VALUES (?, ?, ?, FALSE)";
    let row = params![version, migration.file(), migration.checksum()];
    connection.execute(started, row).map_err(error)?;
    Ok(true)
}

/// Tells other programs that a file without a transaction is running, by a lock on a file next
/// to the database. The system takes the lock away if this program dies, so the others can tell
/// one that is still running from one that stopped halfway.
struct Running {
    path: PathBuf,
    _lock: File,
}

impl Running {
    /// `None` for a database in memory.
    fn path(connection: &Connection, version: i64) -> Option<PathBuf> {
        let database = connection.path().filter(|path| !path.is_empty())?;
        Some(PathBuf::from(format!("{database}-migration-{version}")))
    }

    fn start(connection: &Connection, version: i64) -> Result<Option<Self>> {
        let Some(path) = Self::path(connection, version) else { return Ok(None) };
        let lock = File::create(&path).and_then(|file| file.lock().map(|()| file));
        let lock = lock.map_err(|e| Self::failed(&path, &e))?;
        Ok(Some(Running { path, _lock: lock }))
    }

    /// Returns when no program runs this version any more.
    fn wait(connection: &Connection, version: i64) -> Result<()> {
        let Some(path) = Self::path(connection, version) else { return Ok(()) };
        match File::open(&path).and_then(|file| file.lock()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Self::failed(&path, &e)),
            _ => Ok(()),
        }
    }

    fn failed(path: &Path, e: &std::io::Error) -> Error {
        Error::Migration(format!("can't lock {}: {e}", path.display()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Whoever waits for it has it open, and looks at the history next.
        let _ = std::fs::remove_file(&self.path);
    }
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
        "after `{file}`, `{}` has a row that refers to a missing row of `{}`",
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
    let mut tables = connection.prepare(
        "SELECT name, type FROM pragma_table_list
         WHERE schema = 'main' AND type IN ('table', 'view', 'virtual')
             AND substr(name, 1, 7) <> 'sqlite_'",
    )?;
    let tables = tables.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    for table in tables.collect::<rusqlite::Result<Vec<(String, String)>>>()? {
        let (name, kind) = table;
        let view = kind == "view";
        let columns = match columns(connection, &name, &kind) {
            Ok(columns) => columns,
            // It uses a table that was dropped, so nobody can read it.
            Err(_) if view => continue,
            Err(e) => return Err(e),
        };
        let mut table = Table { name: name.clone(), view, ..Table::default() };
        let mut key = Vec::new();
        for (column, place) in columns {
            if place > 0 {
                key.push((place, column.name.clone()));
            }
            table.columns.push(column);
        }
        key.sort_unstable();
        table.key = key.into_iter().map(|(_, column)| column).collect();
        schema.tables.insert(name.to_lowercase(), table);
    }

    let mut links = connection.prepare(
        "SELECT m.name, f.\"from\", f.\"table\", f.\"to\"
         FROM pragma_table_list m JOIN pragma_foreign_key_list(m.name, 'main') f
         WHERE m.schema = 'main' AND m.type = 'table'
         GROUP BY m.name, f.id HAVING COUNT(*) = 1 ORDER BY m.name, f.id DESC",
    )?;
    let mut rows = links.query([])?;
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

/// The columns of a table, each with its place in the primary key, or 0.
fn columns(
    connection: &Connection,
    table: &str,
    table_kind: &str,
) -> rusqlite::Result<Vec<(Column, i64)>> {
    // SQLite makes the value of a key that is the number of the row. Any other key has an index.
    let indexed = "SELECT COUNT(*) > 0 FROM pragma_index_list(?, 'main') WHERE origin = 'pk'";
    let indexed: bool = connection.prepare_cached(indexed)?.query_row([table], |row| row.get(0))?;
    // The hidden ones that are left out are the ones a virtual table has for commands.
    let mut statement = connection.prepare_cached(
        "SELECT name, type, \"notnull\", dflt_value IS NOT NULL, pk, hidden
         FROM pragma_table_xinfo(?, 'main') WHERE hidden <> 1 ORDER BY cid",
    )?;
    let columns = statement.query_map([table], |row| {
        let (declared, key): (String, i64) = (row.get(1)?, row.get(4)?);
        // Searching in text is what most virtual tables are for, and they declare no types.
        let kinds = if declared.is_empty() && table_kind == "virtual" {
            &[Kind::Text]
        } else {
            kinds(&declared)
        };
        let counted = key > 0 && !indexed;
        let column = Column {
            name: row.get(0)?,
            untyped: declared.is_empty() || kinds.is_empty(),
            kinds: kinds.to_vec(),
            // SQLite allows NULL in most primary keys, which nobody wants.
            nullable: (table_kind != "view").then_some(!row.get::<_, bool>(2)? && key == 0),
            default: counted || row.get(3)?,
            // `GENERATED ALWAYS AS`.
            generated: matches!(row.get(5)?, 2 | 3),
            column_type: if declared.is_empty() { "untyped".to_owned() } else { declared },
            ..Column::default()
        };
        Ok((column, key))
    })?;
    columns.collect()
}

/// The kinds of Rust type that can hold a column, by the type it was declared with, which
/// SQLite accepts whatever it is. The first is the usual one. Empty when it says nothing.
fn kinds(declared: &str) -> &'static [Kind] {
    let declared = declared.to_uppercase();
    let has = |words: &[&str]| words.iter().any(|word| declared.contains(word));
    match () {
        _ if has(&["BOOL", "TINYINT(1)"]) => &[Kind::Bool, Kind::Int],
        _ if has(&["TIMESTAMPTZ", "WITH TIME ZONE"]) => &[Kind::Timestamp, Kind::DateTime],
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
    type Templates = HashMap<(usize, usize), Vec<u8>>;
    static TEMPLATES: OnceLock<Mutex<Templates>> = OnceLock::new();
    // Part of a list can start where the whole one does.
    let key = (migrations.as_ptr() as usize, migrations.len());
    let prepare = || -> Result<Db> {
        let db = Db::in_memory()?;
        if migrations.is_empty() {
            return Ok(db);
        }
        let mut templates =
            TEMPLATES.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
        let mut connection = db.connection(Begin::Write)?;
        match templates.get(&key) {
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
                templates.insert(key, template);
            }
        }
        drop(connection);
        Ok(db)
    };
    prepare().unwrap_or_else(|e| panic!("can't prepare the test database: {e}"))
}
