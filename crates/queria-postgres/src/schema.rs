use std::collections::HashMap;
use std::time::Duration;

use queria::migrate::{Applied, needed, sorted};
use queria::schema::{Column, Link, Schema, Table};
use queria::{
    Atomic, Cells, Error, Kind, Migration, Reader as _, Result, Statement, TableInfo, Task,
};

use crate::Db;
use crate::convert::error;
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

/// Keeps two programs from running migrations at the same time. Any number will do, if
/// nothing else uses it.
const LOCK: i64 = 0x7175_6572_6961;

impl Db {
    /// Applies the migrations this database doesn't have yet, and returns how many. Several
    /// programs may do this at once: one does the work while the others wait.
    ///
    /// Each file runs in a transaction, so one that fails leaves nothing behind. For a
    /// statement that can't run in one, such as `CREATE INDEX CONCURRENTLY`, give it a file
    /// of its own that starts with the line `-- no-transaction`.
    ///
    /// Changing a file that was applied is an error.
    pub async fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let migrations = sorted(migrations)?;
        let mut connection = queria::transaction::Pool::connection(self).await?;
        // Afterwards it is reset, which gives up the lock and undoes any `SET`.
        connection.altered();
        connection.migrate(&migrations).await
    }

    /// The tables and views this database has, except those of extensions.
    pub async fn schema(&self) -> Result<Schema> {
        self.run(ReadSchema::default()).await
    }

    /// Compares structs with the database and reports every difference at once. Meant for
    /// a test, and optionally for startup: `db.check_schema(schema::TABLES).await?`.
    pub async fn check_schema(&self, expected: &[&TableInfo]) -> Result<()> {
        self.schema().await?.check(expected)
    }
}

/// Whether a file asks not to run in a transaction.
fn alone(sql: &str) -> bool {
    sql.lines().next().is_some_and(|line| {
        line.trim().strip_prefix("--").is_some_and(|text| text.trim() == "no-transaction")
    })
}

impl Connection {
    async fn migrate(&mut self, migrations: &[(i64, &Migration<'_>)]) -> Result<usize> {
        // Asked again and again, because a statement that waits for the lock would be waited for
        // by `CREATE INDEX CONCURRENTLY`, and neither would end.
        let lock = format!("SELECT pg_try_advisory_lock({LOCK})");
        while !self.query(&lock).await?.remove(0).get::<_, bool>(0) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // With the schema, because a file may change the search path.
        let found = "SELECT quote_ident(current_schema()) || '.queria_migrations' AS name,
                            to_regclass(quote_ident(current_schema()) || '.queria_migrations')
                                IS NOT NULL AS found";
        let row = self.query(found).await?.remove(0);
        let (table, found): (Option<String>, bool) = (row.get(0), row.get(1));
        let table = table.ok_or_else(|| {
            Error::Migration("the schema that new tables would go to doesn't exist".to_owned())
        })?;
        let mut applied = Vec::new();
        if found {
            let sql =
                format!("SELECT version, name, checksum, finished FROM {table} ORDER BY version");
            applied.extend(self.query(&sql).await?.into_iter().map(|row| Applied {
                version: row.get(0),
                name: row.get(1),
                checksum: row.get(2),
                finished: row.get(3),
            }));
        }
        let mut missing = Vec::new();
        for (version, migration) in migrations {
            if needed(*version, migration, &applied)? {
                missing.push((*version, *migration));
            }
        }
        if !found && !missing.is_empty() {
            let create = format!(
                "CREATE TABLE {table} (
                    version bigint PRIMARY KEY,
                    name text NOT NULL,
                    checksum text NOT NULL,
                    finished boolean NOT NULL
                )"
            );
            self.command(&create).await.map_err(error)?;
        }
        for (version, migration) in &missing {
            let row = |finished: bool| {
                let name = migration.file().replace('\'', "''");
                let checksum = migration.checksum();
                format!(
                    "INSERT INTO {table} VALUES ({version}, '{name}', '{checksum}', {finished})"
                )
            };
            let failed = |e| Error::Migration(explain(migration, e));
            // Some editors start a file with this mark, which isn't SQL.
            let text = migration.sql.trim_start_matches('\u{feff}');
            if alone(text) {
                self.command(&row(false)).await.map_err(error)?;
                self.command(text).await.map_err(failed)?;
                self.reset_settings().await.map_err(error)?;
                let done = format!("UPDATE {table} SET finished = TRUE WHERE version = {version}");
                self.command(&done).await.map_err(error)?;
            } else {
                self.command("BEGIN").await.map_err(error)?;
                self.command(text).await.map_err(failed)?;
                // The file may have changed the role. Constraints that wait for the end are
                // checked here.
                let own = "SET SESSION AUTHORIZATION DEFAULT; RESET ROLE";
                let end = self.command(&format!("{own}; {}; COMMIT", row(true))).await;
                end.map_err(|e| {
                    Error::Migration(format!("`{}`, at its end: {}", migration.file(), error(e)))
                })?;
            }
            self.reset_settings().await.map_err(error)?;
        }
        Ok(missing.len())
    }
}

/// Where a migration went wrong. The server counts characters, and people count lines.
fn explain(migration: &Migration<'_>, e: tokio_postgres::Error) -> String {
    use tokio_postgres::error::ErrorPosition;

    let position = e.as_db_error().and_then(|e| e.position()).cloned();
    let line = match position {
        Some(ErrorPosition::Original(at)) => {
            let before = migration.sql.chars().take(at.saturating_sub(1) as usize);
            format!(", line {}", before.filter(|c| *c == '\n').count() + 1)
        }
        _ => String::new(),
    };
    format!("`{}`{line}: {}", migration.file(), error(e))
}

/// Reads a [`Schema`] from the system catalogs.
#[derive(Default)]
struct ReadSchema {
    step: usize,
    current: String,
    types: HashMap<i64, TypeRow>,
    schema: Schema,
}

struct TypeRow {
    /// With its schema in front, unless Postgres finds it without.
    name: String,
    /// What a domain is based on.
    base: i64,
    /// What an array holds.
    element: i64,
    values: Vec<String>,
}

/// Tables and views that people made: no system tables, parts of a partitioned table, or
/// tables that belong to an extension.
const OURS: &str = "n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
    AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition
    AND NOT EXISTS (
        SELECT FROM pg_depend d
        WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e'
    )";

impl ReadSchema {
    fn table(&self, cells: &mut Cells<'_>) -> Result<String> {
        let schema: String = cells.read("table_schema")?;
        let table: String = cells.read("table_name")?;
        Ok(self.name(&schema, table))
    }

    fn name(&self, schema: &str, table: String) -> String {
        if schema == self.current { table } else { format!("{schema}.{table}") }
    }

    /// Fills in what a type means for a column.
    fn describe(&self, column: &mut Column, oid: i64) {
        let mut found = self.types.get(&oid);
        let name = |ty: &TypeRow| Some(ty.name.clone());
        column.type_name = found.and_then(name);
        // A type can be a domain over an array of a domain, and so on.
        while let Some(ty) = found {
            let inner = if ty.element != 0 { ty.element } else { ty.base };
            if inner == 0 {
                break;
            }
            found = self.types.get(&inner);
            if ty.element != 0 {
                column.array = true;
                column.type_name = found.and_then(name);
            }
        }
        let Some(ty) = found else { return };
        if !ty.values.is_empty() {
            column.values = Some(ty.values.clone());
        }
        column.kinds = kinds(&ty.name).to_vec();
        if column.array {
            column.kinds = column.kinds.iter().copied().filter_map(array_of).collect();
        }
    }
}

/// The kinds of Rust type that can hold a type. The first is the usual one.
fn kinds(ty: &str) -> &'static [Kind] {
    match ty {
        "bool" => &[Kind::Bool],
        "int2" | "int4" | "int8" | "oid" => &[Kind::Int],
        "float4" | "float8" => &[Kind::Float],
        "numeric" => &[Kind::Decimal, Kind::Float],
        "text" | "varchar" | "bpchar" | "name" | "char" | "xml" => &[Kind::Text],
        // Extensions put them in some schema.
        _ if ty == "citext" || ty.ends_with(".citext") => &[Kind::Text],
        _ if ty == "ltree" || ty.ends_with(".ltree") => &[Kind::Text],
        // Rust has no type for these that everybody uses.
        "interval" | "inet" | "cidr" | "macaddr" | "macaddr8" => &[Kind::Text],
        "bytea" => &[Kind::Bytes],
        "uuid" => &[Kind::Uuid],
        "date" => &[Kind::Date],
        "time" => &[Kind::Time],
        "timestamp" => &[Kind::DateTime, Kind::Timestamp],
        "timestamptz" => &[Kind::Timestamp],
        "json" | "jsonb" => &[Kind::Json, Kind::Text],
        _ => &[],
    }
}

fn array_of(kind: Kind) -> Option<Kind> {
    Some(match kind {
        Kind::Bool => Kind::Array(&Kind::Bool),
        Kind::Int => Kind::Array(&Kind::Int),
        Kind::Float => Kind::Array(&Kind::Float),
        Kind::Decimal => Kind::Array(&Kind::Decimal),
        Kind::Text => Kind::Array(&Kind::Text),
        Kind::Bytes => Kind::Array(&Kind::Bytes),
        Kind::Uuid => Kind::Array(&Kind::Uuid),
        Kind::Date => Kind::Array(&Kind::Date),
        Kind::Time => Kind::Array(&Kind::Time),
        Kind::DateTime => Kind::Array(&Kind::DateTime),
        Kind::Timestamp => Kind::Array(&Kind::Timestamp),
        Kind::Json => Kind::Array(&Kind::Json),
        Kind::Array(_) | Kind::Named(_) => return None,
    })
}

impl Task for ReadSchema {
    type Output = Schema;

    fn atomic(&self) -> Atomic {
        Atomic::Read
    }

    fn next(&mut self) -> Result<Option<Statement>> {
        self.step += 1;
        let sql = match self.step {
            1 => "SELECT COALESCE(current_schema(), '')".to_owned(),
            2 => "SELECT t.oid,
                         CASE WHEN pg_type_is_visible(t.oid) THEN t.typname::text
                              ELSE n.nspname || '.' || t.typname END,
                         t.typbasetype,
                         CASE WHEN t.typcategory = 'A' THEN t.typelem ELSE 0::oid END,
                         ARRAY(SELECT e.enumlabel::text FROM pg_enum e
                               WHERE e.enumtypid = t.oid ORDER BY e.enumsortorder)
                  FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace"
                .to_owned(),
            3 => format!(
                "SELECT n.nspname, c.relname, c.relkind IN ('v', 'm'),
                        obj_description(c.oid, 'pg_class')
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE {OURS}"
            ),
            4 => format!(
                "SELECT n.nspname, c.relname, a.attname,
                        format_type(a.atttypid, a.atttypmod), a.atttypid,
                        CASE WHEN c.relkind NOT IN ('v', 'm')
                             THEN NOT (a.attnotnull OR t.typnotnull) END,
                        a.atthasdef AND a.attgenerated = '',
                        a.attidentity <> '' OR a.attgenerated <> '' OR (a.atthasdef
                            AND pg_get_serial_sequence(c.oid::regclass::text, a.attname)
                                IS NOT NULL),
                        col_description(c.oid, a.attnum)
                 FROM pg_attribute a
                 JOIN pg_class c ON c.oid = a.attrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_type t ON t.oid = a.atttypid
                 WHERE a.attnum > 0 AND NOT a.attisdropped AND {OURS}
                 ORDER BY c.oid, a.attnum"
            ),
            5 => {
                let columns = |table: &str, numbers: &str| {
                    format!(
                        "ARRAY(SELECT a.attname::text
                               FROM unnest(k.{numbers}) WITH ORDINALITY u(number, position)
                               JOIN pg_attribute a
                                 ON a.attrelid = k.{table} AND a.attnum = u.number
                               ORDER BY u.position)"
                    )
                };
                format!(
                    "SELECT n.nspname, c.relname, {}, o.nspname, r.relname, {}
                     FROM pg_constraint k
                     JOIN pg_class c ON c.oid = k.conrelid
                     JOIN pg_namespace n ON n.oid = c.relnamespace
                     LEFT JOIN pg_class r ON r.oid = k.confrelid
                     LEFT JOIN pg_namespace o ON o.oid = r.relnamespace
                     WHERE k.contype IN ('p', 'f') AND {OURS}
                     ORDER BY k.conname, k.oid",
                    columns("conrelid", "conkey"),
                    columns("confrelid", "confkey"),
                )
            }
            _ => return Ok(None),
        };
        Ok(Some(Statement::new(sql, Vec::new())))
    }

    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        match self.step {
            1 => self.current = cells.read("current_schema")?,
            2 => {
                let oid = cells.read("oid")?;
                let ty = TypeRow {
                    name: cells.read("typname")?,
                    base: cells.read("typbasetype")?,
                    element: cells.read("typelem")?,
                    values: cells.read("enumlabel")?,
                };
                self.types.insert(oid, ty);
            }
            3 => {
                let name = self.table(cells)?;
                let view = cells.read("relkind")?;
                let comment: Option<String> = cells.read("description")?;
                let comment = comment.unwrap_or_default();
                let key = name.to_lowercase();
                let table = Table { name, view, comment, ..Table::default() };
                self.schema.tables.insert(key, table);
            }
            4 => {
                let table = self.table(cells)?;
                let mut column = Column {
                    name: cells.read("attname")?,
                    column_type: cells.read("format_type")?,
                    ..Column::default()
                };
                self.describe(&mut column, cells.read("atttypid")?);
                column.nullable = cells.read("attnotnull")?;
                column.default = cells.read("atthasdef")?;
                column.generated = cells.read("attidentity")?;
                let comment: Option<String> = cells.read("description")?;
                column.comment = comment.unwrap_or_default();
                if let Some(table) = self.schema.tables.get_mut(&table.to_lowercase()) {
                    table.columns.push(column);
                }
            }
            _ => {
                let table = self.table(cells)?;
                let mut columns: Vec<String> = cells.read("conkey")?;
                let schema: Option<String> = cells.read("nspname")?;
                let other: Option<String> = cells.read("relname")?;
                let mut to: Vec<String> = cells.read("confkey")?;
                let other = schema.zip(other).map(|(schema, name)| self.name(&schema, name));
                let Some(table) = self.schema.tables.get_mut(&table.to_lowercase()) else {
                    return Ok(true);
                };
                match other {
                    None => table.key = columns,
                    Some(other) if columns.len() == 1 && to.len() == 1 => {
                        let (column, to) = (columns.remove(0), to.remove(0));
                        table.links.push(Link { column, table: other, to });
                    }
                    Some(_) => {}
                }
            }
        }
        Ok(true)
    }

    fn finish(self) -> Result<Schema> {
        Ok(self.schema)
    }
}
