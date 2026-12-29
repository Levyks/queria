use std::fmt::Display;
use std::time::Duration;

use queria::migrate::{Applied, Runner, apply, sorted};
use queria::schema::{Column, Link, Schema, Table};
use queria::{Cells, Error, Kind, Migration, Reader as _, Result, Statement, TableInfo, Task};
use tiberius::Row;
use tiberius::error::Error as DriverError;

use crate::Db;
use crate::connect::SETUP;
use crate::convert::{breaks, error};
use crate::db::Connection;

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
    /// A line with `GO` ends a batch, as in Microsoft's tools. Commands such as `CREATE VIEW`
    /// must be alone in one.
    ///
    /// Each file runs in a transaction, so one that fails leaves nothing behind. For a
    /// statement that can't run in one, such as `ALTER DATABASE`, give it a file of its own
    /// that starts with the line `-- no-transaction`.
    ///
    /// Changing a file that was applied is an error.
    pub async fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let migrations = sorted(migrations)?;
        let mut connection = self.lock().await?;
        apply(&mut Migrating::new(&mut connection).await?, &migrations).await
    }

    /// A connection that has the lock for migrations.
    async fn lock(&self) -> Result<Connection> {
        /// How often in a row a connection may fail that only waits. While a migration changes a
        /// setting of the whole database, the server ends all others and lets nobody in.
        const FAILED: u32 = 50;
        // Asked again and again, because `ALTER DATABASE` waits for everyone who is waiting here.
        let lock = "DECLARE @got INT; EXEC @got = sp_getapplock 'queria_migrations', 'Exclusive', \
                    'Session', 0; SELECT @got";
        let mut failed = 0;
        loop {
            let mut connection = match queria::transaction::Pool::connection(self).await {
                Ok(connection) => connection,
                // The first time, something else is wrong, such as the password.
                Err(Error::Database(_)) if (1..FAILED).contains(&failed) => {
                    failed += 1;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Afterwards it is reset, which gives up the lock and undoes any `SET`.
            connection.altered();
            loop {
                match connection.batch(lock).await {
                    Ok(rows) => {
                        failed = 0;
                        let got: Option<i32> = first(&rows)?;
                        if got.is_some_and(|got| got >= 0) {
                            return Ok(connection);
                        }
                    }
                    Err(e) if breaks(&e) && failed < FAILED => {
                        failed += 1;
                        break;
                    }
                    Err(e) => return Err(error(e)),
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The tables and views this database has.
    pub async fn schema(&self) -> Result<Schema> {
        self.run(|_| ReadSchema::default()).await
    }

    /// Compares structs with the database and reports every difference at once. Meant for
    /// a test, and optionally for startup: `db.check_schema(schema::TABLES).await?`.
    pub async fn check_schema(&self, expected: &[&TableInfo]) -> Result<()> {
        self.schema().await?.check(expected)
    }
}

/// A connection that has the lock.
struct Migrating<'c> {
    connection: &'c mut Connection,
    /// Goes back to where a file may have left.
    home: String,
    /// The name of the history, wherever a file may have gone.
    table: String,
    found: bool,
}

impl<'c> Migrating<'c> {
    async fn new(connection: &'c mut Connection) -> Result<Self> {
        let place = "SELECT QUOTENAME(DB_NAME()), QUOTENAME(SCHEMA_NAME()), \
                     OBJECT_ID(QUOTENAME(SCHEMA_NAME()) + '.queria_migrations')";
        let rows = connection.batch(place).await.map_err(error)?;
        let row = rows.first().ok_or(Error::NoRows)?;
        let (Some(database), Some(schema)) = (text(row, 0)?, text(row, 1)?) else {
            let message = "the user has no schema that new tables would go to";
            return Err(Error::Migration(message.to_owned()));
        };
        Ok(Migrating {
            home: format!("USE {database}; {SETUP}"),
            table: format!("{database}.{schema}.queria_migrations"),
            found: row.try_get::<i32, _>(2).map_err(error)?.is_some(),
            connection,
        })
    }

    async fn command(&mut self, sql: &str) -> Result<()> {
        self.connection.batch(sql).await.map(drop).map_err(error)
    }

    async fn run(&mut self, file: &Migration<'_>, sql: &str) -> Result<()> {
        for batch in batches(sql) {
            for _ in 0..batch.times {
                let result = self.connection.batch(batch.sql).await;
                result.map_err(|e| explain(file, batch.line, e))?;
            }
        }
        Ok(())
    }

    fn row(&self, version: i64, file: &Migration<'_>, finished: bool) -> String {
        let (name, checksum) = (file.file().replace('\'', "''"), file.checksum());
        let (table, finished) = (&self.table, i32::from(finished));
        format!("INSERT INTO {table} VALUES ({version}, N'{name}', '{checksum}', {finished})")
    }
}

/// The number that a query found.
fn first(rows: &[Row]) -> Result<Option<i32>> {
    rows.first().ok_or(Error::NoRows)?.try_get(0).map_err(error)
}

fn text(row: &Row, column: usize) -> Result<Option<String>> {
    Ok(row.try_get::<&str, _>(column).map_err(error)?.map(str::to_owned))
}

impl Runner for Migrating<'_> {
    async fn history(&mut self) -> Result<Option<Vec<Applied>>> {
        if !self.found {
            return Ok(None);
        }
        let sql = format!(
            "SELECT version, name, checksum, finished FROM {} ORDER BY version",
            self.table
        );
        let mut applied = Vec::new();
        for row in self.connection.batch(&sql).await.map_err(error)? {
            applied.push(Applied {
                version: row.try_get(0).map_err(error)?.unwrap_or_default(),
                name: text(&row, 1)?.unwrap_or_default(),
                checksum: text(&row, 2)?.unwrap_or_default(),
                finished: row.try_get(3).map_err(error)?.unwrap_or_default(),
            });
        }
        Ok(Some(applied))
    }

    async fn create_history(&mut self) -> Result<()> {
        let create = format!(
            "CREATE TABLE {} (
                version BIGINT PRIMARY KEY,
                name NVARCHAR(255) NOT NULL,
                checksum CHAR(16) NOT NULL,
                finished BIT NOT NULL
            )",
            self.table
        );
        self.command(&create).await
    }

    async fn together(&mut self, version: i64, file: &Migration<'_>, sql: &str) -> Result<()> {
        self.command("BEGIN TRANSACTION").await?;
        self.run(file, sql).await?;
        let at_end = |problem: &dyn Display| {
            Error::Migration(format!("`{}`, at its end: {problem}", file.file()))
        };
        let open = self.connection.batch("SELECT @@TRANCOUNT").await.map_err(error)?;
        if first(&open)? != Some(1) {
            return Err(at_end(
                &"it begins or ends a transaction itself, but it already runs in one; to do that, \
                  start the file with the line `-- no-transaction`",
            ));
        }
        self.command(&self.home.clone()).await?;
        let end = format!("{}; COMMIT", self.row(version, file, true));
        self.command(&end).await.map_err(|e| at_end(&e))
    }

    async fn alone(&mut self, version: i64, file: &Migration<'_>, sql: &str) -> Result<()> {
        self.command(&self.row(version, file, false)).await?;
        self.run(file, sql).await?;
        self.command(&self.home.clone()).await?;
        let table = &self.table;
        let done = format!("UPDATE {table} SET finished = 1 WHERE version = {version}");
        self.command(&done).await
    }
}

/// Where a migration went wrong. The server counts the lines of a batch, and people those of
/// the file. In a procedure or a trigger, it counts the lines of that.
fn explain(file: &Migration<'_>, first: usize, e: DriverError) -> Error {
    let line = match &e {
        DriverError::Server(e) if e.procedure().is_empty() => {
            format!(", line {}", first + (e.line().max(1) as usize) - 1)
        }
        DriverError::Server(e) => format!(", line {} of {}", e.line(), e.procedure()),
        _ => String::new(),
    };
    let message = match &e {
        DriverError::Server(e) => e.message().to_owned(),
        _ => error(e).to_string(),
    };
    Error::Migration(format!("`{}`{line}: {message}", file.file()))
}

#[derive(Debug, PartialEq)]
struct Batch<'s> {
    sql: &'s str,
    /// The line of the file it begins with.
    line: usize,
    /// From `GO 5`.
    times: usize,
}

/// Separates a script at the lines with `GO`, leaving alone the ones in text, names and
/// comments.
fn batches<'s>(script: &'s str) -> Vec<Batch<'s>> {
    let mut found = Vec::new();
    // What ends the text, name or comment that a line begins in, and how deep comments are.
    let (mut inside, mut depth) = (None, 0_u32);
    let (mut start, mut first, mut at) = (0, 1, 0);
    let mut add = |sql: &'s str, line, times| {
        if !sql.trim().is_empty() {
            found.push(Batch { sql, line, times });
        }
    };
    for (i, line) in script.split_inclusive('\n').enumerate() {
        if inside.is_none()
            && depth == 0
            && let Some(times) = go(line)
        {
            add(&script[start..at], first, times);
            (start, first) = (at + line.len(), i + 2);
        } else {
            let mut rest = line;
            while let Some(c) = rest.chars().next() {
                let mut length = c.len_utf8();
                match inside {
                    Some(']') if rest.starts_with("]]") => length = 2,
                    // A doubled quote ends one text and starts another.
                    Some(end) if c == end => inside = None,
                    Some(_) => {}
                    None if rest.starts_with("/*") => (depth, length) = (depth + 1, 2),
                    None if depth > 0 && rest.starts_with("*/") => (depth, length) = (depth - 1, 2),
                    None if depth > 0 => {}
                    None if rest.starts_with("--") => break,
                    None if matches!(c, '\'' | '"') => inside = Some(c),
                    None if c == '[' => inside = Some(']'),
                    None => {}
                }
                rest = &rest[length..];
            }
        }
        at += line.len();
    }
    add(&script[start..], first, 1);
    found
}

/// Whether a line is `GO`, and how many times it says.
fn go(line: &str) -> Option<usize> {
    let line = line.split("--").next().unwrap_or_default();
    let mut words = line.split_whitespace();
    if !words.next()?.trim_end_matches(';').eq_ignore_ascii_case("GO") {
        return None;
    }
    let times = words.next().map_or(Some(1), |times| times.parse().ok())?;
    words.next().is_none().then_some(times)
}

/// Reads a [`Schema`] from the system catalogs.
#[derive(Default)]
struct ReadSchema {
    step: usize,
    current: String,
    schema: Schema,
}

/// Tables and views that people made: none that Microsoft's tools or the server keep for
/// themselves, such as the past of a temporal table.
const OURS: &str = "o.type IN ('U', 'V') AND o.is_ms_shipped = 0
    AND NOT EXISTS (SELECT 1 FROM sys.tables h
                    WHERE h.object_id = o.object_id AND h.temporal_type = 1)
    AND NOT EXISTS (SELECT 1 FROM sys.extended_properties p
                    WHERE p.class = 1 AND p.major_id = o.object_id
                      AND p.name = 'microsoft_database_tools_support')";

/// A comment, as Microsoft's tools keep them.
fn comment(column: &str) -> String {
    format!(
        "(SELECT TOP (1) CAST(p.value AS NVARCHAR(MAX)) FROM sys.extended_properties p
          WHERE p.class = 1 AND p.major_id = o.object_id AND p.minor_id = {column}
            AND p.name = 'MS_Description')"
    )
}

impl ReadSchema {
    fn table(&self, cells: &mut Cells<'_>) -> Result<String> {
        let schema: String = cells.read("schema")?;
        let table: String = cells.read("table")?;
        Ok(self.name(&schema, table))
    }

    fn name(&self, schema: &str, table: String) -> String {
        if schema == self.current { table } else { format!("{schema}.{table}") }
    }
}

/// The kinds of Rust type that can hold a type. The first is the usual one.
fn kinds(ty: &str) -> &'static [Kind] {
    match ty {
        "bit" => &[Kind::Bool],
        "tinyint" | "smallint" | "int" | "bigint" => &[Kind::Int],
        "real" | "float" => &[Kind::Float],
        "decimal" | "numeric" | "money" | "smallmoney" => &[Kind::Decimal, Kind::Float],
        // SQL Server keeps JSON as text.
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" => &[Kind::Text, Kind::Json],
        "xml" | "sysname" => &[Kind::Text],
        "binary" | "varbinary" | "image" | "timestamp" => &[Kind::Bytes],
        "uniqueidentifier" => &[Kind::Uuid],
        "date" => &[Kind::Date],
        "time" => &[Kind::Time],
        "datetime2" | "datetime" | "smalldatetime" => &[Kind::DateTime, Kind::Timestamp],
        "datetimeoffset" => &[Kind::Timestamp],
        _ => &[],
    }
}

/// A type as it is written in `CREATE TABLE`.
fn type_text(name: &str, length: i64, precision: i64, scale: i64) -> String {
    match name {
        "char" | "varchar" | "binary" | "varbinary" | "nchar" | "nvarchar" => match length {
            -1 => format!("{name}(max)"),
            // The server counts bytes.
            bytes if name.starts_with('n') => format!("{name}({})", bytes / 2),
            bytes => format!("{name}({bytes})"),
        },
        "decimal" | "numeric" => format!("{name}({precision}, {scale})"),
        "datetime2" | "datetimeoffset" | "time" => format!("{name}({scale})"),
        "timestamp" => "rowversion".to_owned(),
        _ => name.to_owned(),
    }
}

impl Task for ReadSchema {
    type Output = Schema;

    fn next(&mut self) -> Result<Option<Statement>> {
        self.step += 1;
        let sql = match self.step {
            1 => "SELECT SCHEMA_NAME()".to_owned(),
            2 => format!(
                "SELECT s.name, o.name, CASE o.type WHEN 'V' THEN 1 ELSE 0 END, {}
                 FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
                 WHERE {OURS}",
                comment("0")
            ),
            3 => format!(
                "SELECT s.name, o.name, c.name,
                        CASE WHEN t.is_user_defined = 1 AND t.is_assembly_type = 0
                             THEN TYPE_NAME(c.system_type_id) ELSE t.name END,
                        c.max_length, c.precision, c.scale, c.is_nullable,
                        CASE WHEN o.type = 'U' AND c.default_object_id <> 0 THEN 1 ELSE 0 END,
                        CASE WHEN o.type = 'U' AND (c.is_identity = 1 OR c.is_computed = 1
                                                    OR c.generated_always_type <> 0
                                                    OR TYPE_NAME(c.system_type_id) = 'timestamp')
                             THEN 1 ELSE 0 END,
                        CASE WHEN EXISTS (
                            SELECT 1 FROM sys.check_constraints k
                            WHERE k.parent_object_id = o.object_id AND k.is_disabled = 0
                              AND CHARINDEX(LOWER('isjson(' + QUOTENAME(c.name)),
                                            LOWER(k.definition)) > 0
                        ) THEN 1 ELSE 0 END, {}
                 FROM sys.columns c
                 JOIN sys.objects o ON o.object_id = c.object_id
                 JOIN sys.schemas s ON s.schema_id = o.schema_id
                 JOIN sys.types t ON t.user_type_id = c.user_type_id
                 WHERE {OURS}
                 ORDER BY o.object_id, c.column_id",
                comment("c.column_id")
            ),
            4 => format!(
                "SELECT s.name, o.name, c.name, NULL, NULL, NULL, k.name, i.key_ordinal
                 FROM sys.key_constraints k
                 JOIN sys.objects o ON o.object_id = k.parent_object_id
                 JOIN sys.schemas s ON s.schema_id = o.schema_id
                 JOIN sys.index_columns i
                   ON i.object_id = o.object_id AND i.index_id = k.unique_index_id
                 JOIN sys.columns c ON c.object_id = o.object_id AND c.column_id = i.column_id
                 WHERE k.type = 'PK' AND i.key_ordinal > 0 AND {OURS}
                 UNION ALL
                 SELECT s.name, o.name, MIN(c.name), MIN(rs.name), MIN(r.name), MIN(rc.name),
                        f.name, 0
                 FROM sys.foreign_keys f
                 JOIN sys.objects o ON o.object_id = f.parent_object_id
                 JOIN sys.schemas s ON s.schema_id = o.schema_id
                 JOIN sys.foreign_key_columns i ON i.constraint_object_id = f.object_id
                 JOIN sys.columns c
                   ON c.object_id = i.parent_object_id AND c.column_id = i.parent_column_id
                 JOIN sys.objects r ON r.object_id = f.referenced_object_id
                 JOIN sys.schemas rs ON rs.schema_id = r.schema_id
                 JOIN sys.columns rc
                   ON rc.object_id = r.object_id AND rc.column_id = i.referenced_column_id
                 WHERE {OURS}
                 GROUP BY f.object_id, s.name, o.name, f.name
                 HAVING COUNT(*) = 1
                 ORDER BY 7, 8"
            ),
            _ => return Ok(None),
        };
        Ok(Some(Statement::new(sql, Vec::new())))
    }

    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        match self.step {
            1 => self.current = cells.read("schema")?,
            2 => {
                let name = self.table(cells)?;
                let view = cells.read("type")?;
                let comment: Option<String> = cells.read("comment")?;
                let comment = comment.unwrap_or_default();
                let key = name.to_lowercase();
                let table = Table { name, view, comment, ..Table::default() };
                self.schema.tables.insert(key, table);
            }
            3 => {
                let table = self.table(cells)?;
                let name = cells.read("name")?;
                let ty: String = cells.read("type")?;
                let (length, precision, scale) =
                    (cells.read("max_length")?, cells.read("precision")?, cells.read("scale")?);
                let mut column = Column {
                    name,
                    column_type: type_text(&ty, length, precision, scale),
                    kinds: kinds(&ty).to_vec(),
                    nullable: Some(cells.read("is_nullable")?),
                    default: cells.read("default")?,
                    generated: cells.read("generated")?,
                    ..Column::default()
                };
                if cells.read("json")? {
                    column.kinds.reverse();
                }
                let comment: Option<String> = cells.read("comment")?;
                column.comment = comment.unwrap_or_default();
                if let Some(table) = self.schema.tables.get_mut(&table.to_lowercase()) {
                    table.columns.push(column);
                }
            }
            _ => {
                let table = self.table(cells)?;
                let column = cells.read("column")?;
                let schema: Option<String> = cells.read("other schema")?;
                let other: Option<String> = cells.read("other table")?;
                let to: Option<String> = cells.read("other column")?;
                let other = schema.zip(other).map(|(schema, name)| self.name(&schema, name));
                let Some(table) = self.schema.tables.get_mut(&table.to_lowercase()) else {
                    return Ok(true);
                };
                match other.zip(to) {
                    None => table.key.push(column),
                    Some((other, to)) => table.links.push(Link { column, table: other, to }),
                }
            }
        }
        Ok(true)
    }

    fn finish(self) -> Result<Schema> {
        Ok(self.schema)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_lines() {
        let split = |script| {
            let found = batches(script).into_iter();
            found.map(|b| (b.sql.trim(), b.line, b.times)).collect::<Vec<_>>()
        };
        assert_eq!(split("a\nb"), [("a\nb", 1, 1)]);
        assert_eq!(split("a\r\nGO\r\n\r\nb\ngo 3 -- x\nGo;"), [("a", 1, 1), ("b", 3, 3)]);
        assert_eq!(split("GO\n\nGO\nx"), [("x", 4, 1)]);
        let text = "a '\nGO\n' [\nGO\n] /* ' /* \nGO\n*/\nGO\n*/ -- '\nGO\nb";
        assert_eq!(split(text).len(), 2);
        assert_eq!(split(text)[1], ("b", 11, 1));
        assert_eq!(split("a [x]]'y] b\nGO\nc]").len(), 2);
        assert_eq!(split("a [x]]\nGO\n] b").len(), 1);
        assert_eq!(split("SELECT 1 AS\nGOOD\nGO x"), [("SELECT 1 AS\nGOOD\nGO x", 1, 1)]);
    }
}
