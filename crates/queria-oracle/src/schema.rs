use std::collections::HashSet;

use queria::schema::{Column, Link, Schema, Table};
use queria::{Atomic, Cells, Kind, Reader as _, Result, Statement, TableInfo, Task};

use crate::Db;
use crate::dialect::{folded, unfolded};

impl Db {
    /// The tables and views this database has, except those of Oracle itself. Names in upper
    /// case are written in lower case here, as in structs.
    pub async fn schema(&self) -> Result<Schema> {
        self.run(ReadSchema::default()).await
    }

    /// Compares structs with the database and reports every difference at once. Meant for
    /// a test, and optionally for startup: `db.check_schema(schema::TABLES).await?`.
    pub async fn check_schema(&self, expected: &[&TableInfo]) -> Result<()> {
        let same = |a: &str, b: &str| {
            let mut parts = a.split('.').map(folded);
            let same = b.split('.').map(folded).all(|b| parts.next() == Some(b));
            same && parts.next().is_none()
        };
        self.schema().await?.check_names(expected, same)
    }
}

/// Reads a [`Schema`] from the data dictionary.
#[derive(Default)]
struct ReadSchema {
    step: usize,
    current: String,
    schema: Schema,
    /// Columns that are a `NUMBER` without digits, by their table.
    plain: HashSet<(String, String)>,
    keys: Vec<ForeignKey>,
}

/// One on one column.
struct ForeignKey {
    table: String,
    constraint: String,
    column: String,
    other: String,
    to: String,
}

/// Users that people made, and the current one.
const OURS: &str = "(owner = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')
    OR owner IN (SELECT username FROM all_users WHERE oracle_maintained = 'N'))";

impl ReadSchema {
    fn table(&self, cells: &mut Cells<'_>) -> Result<String> {
        let owner: String = cells.read("owner")?;
        let table: String = cells.read("table_name")?;
        Ok(self.name(&owner, &table))
    }

    fn name(&self, owner: &str, table: &str) -> String {
        if owner == self.current {
            unfolded(table)
        } else {
            format!("{}.{}", unfolded(owner), unfolded(table))
        }
    }
}

impl Task for ReadSchema {
    type Output = Schema;

    /// Right after a table changed, no kind of transaction can read all of these views.
    fn atomic(&self) -> Atomic {
        Atomic::No
    }

    fn next(&mut self) -> Result<Option<Statement>> {
        self.step += 1;
        let sql = match self.step {
            1 => "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual".to_owned(),
            // A materialized view is a table too.
            2 => format!(
                "SELECT o.owner, o.name, o.is_view, c.comments
                 FROM (
                     SELECT owner, table_name AS name,
                            CASE WHEN (owner, table_name) IN
                                (SELECT owner, mview_name FROM all_mviews) THEN 1 ELSE 0 END
                                AS is_view
                     FROM all_tables
                     WHERE nested = 'NO' AND secondary = 'N' AND dropped = 'NO'
                         AND iot_name IS NULL AND table_name NOT LIKE 'MLOG$\\_%' ESCAPE '\\'
                         AND {OURS}
                     UNION ALL
                     SELECT owner, view_name, 1 FROM all_views WHERE {OURS}
                 ) o
                 LEFT JOIN all_tab_comments c ON c.owner = o.owner AND c.table_name = o.name"
            ),
            // `default_length` instead of the default, which is a `LONG`.
            3 => format!(
                "SELECT c.owner, c.table_name, c.column_name, c.data_type, c.data_length,
                        c.char_length, c.data_precision, c.data_scale, c.nullable,
                        CASE WHEN c.default_length > 0 THEN 1 ELSE 0 END,
                        CASE WHEN c.virtual_column = 'YES' OR c.identity_column = 'YES'
                             THEN 1 ELSE 0 END,
                        c.identity_column, n.comments, j.format
                 FROM all_tab_cols c
                 LEFT JOIN all_col_comments n ON n.owner = c.owner
                     AND n.table_name = c.table_name AND n.column_name = c.column_name
                 LEFT JOIN all_json_columns j ON j.owner = c.owner
                     AND j.table_name = c.table_name AND j.column_name = c.column_name
                 WHERE c.hidden_column = 'NO' AND {}
                 ORDER BY c.owner, c.table_name, c.column_id",
                OURS.replace("owner ", "c.owner ")
            ),
            4 => format!(
                "SELECT k.owner, k.table_name, k.constraint_name, k.constraint_type,
                        c.column_name, c.position, r.owner, r.table_name, r.column_name
                 FROM all_constraints k
                 JOIN all_cons_columns c ON c.owner = k.owner
                     AND c.constraint_name = k.constraint_name
                 LEFT JOIN all_cons_columns r ON r.owner = k.r_owner
                     AND r.constraint_name = k.r_constraint_name AND r.position = c.position
                 WHERE k.constraint_type IN ('P', 'R') AND {}
                 ORDER BY k.owner, k.table_name, k.constraint_name, c.position",
                OURS.replace("owner ", "k.owner ")
            ),
            _ => return Ok(None),
        };
        Ok(Some(Statement::new(sql, Vec::new())))
    }

    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        match self.step {
            1 => self.current = cells.read("current_schema")?,
            2 => {
                let name = self.table(cells)?;
                let view = cells.read("is_view")?;
                let comment: Option<String> = cells.read("comments")?;
                let comment = comment.unwrap_or_default();
                let key = name.to_lowercase();
                let table = Table { name, view, comment, ..Table::default() };
                self.schema.tables.insert(key, table);
            }
            3 => {
                let table = self.table(cells)?;
                let name: String = cells.read("column_name")?;
                let ty = ColumnType {
                    // NULL for a type of somebody else that this user can't see.
                    name: cells.read::<Option<String>>("data_type")?.unwrap_or_default(),
                    bytes: cells.read("data_length")?,
                    length: cells.read::<Option<i64>>("char_length")?.unwrap_or_default(),
                    precision: cells.read("data_precision")?,
                    scale: cells.read("data_scale")?,
                };
                let nullable: String = cells.read("nullable")?;
                let default = cells.read("default_length")?;
                let generated = cells.read("generated")?;
                let identity: String = cells.read("identity_column")?;
                let comment: Option<String> = cells.read("comments")?;
                let json: Option<String> = cells.read("format")?;
                let mut kinds = ty.kinds();
                if json.is_some() && kinds.first() == Some(&Kind::Text) {
                    kinds.insert(0, Kind::Json);
                }
                if identity == "YES" {
                    whole_first(&mut kinds);
                } else if ty.is_plain_number() {
                    self.plain.insert((table.to_lowercase(), name.clone()));
                }
                let Some(table) = self.schema.tables.get_mut(&table.to_lowercase()) else {
                    return Ok(true);
                };
                table.columns.push(Column {
                    name: unfolded(&name),
                    column_type: ty.to_string(),
                    kinds,
                    // Oracle doesn't always know it of a view.
                    nullable: match (&*nullable, table.view) {
                        ("N", _) => Some(false),
                        (_, true) => None,
                        _ => Some(true),
                    },
                    default,
                    generated,
                    comment: comment.unwrap_or_default(),
                    ..Column::default()
                });
            }
            _ => {
                let name = self.table(cells)?;
                let constraint: String = cells.read("constraint_name")?;
                let primary = cells.read::<String>("constraint_type")? == "P";
                let column: String = cells.read("column_name")?;
                let position: i64 = cells.read("position")?;
                let owner: Option<String> = cells.read("owner")?;
                let other: Option<String> = cells.read("table_name")?;
                let to: Option<String> = cells.read("column_name")?;
                let other = owner.zip(other).map(|(owner, table)| self.name(&owner, &table));
                let Some(table) = self.schema.tables.get_mut(&name.to_lowercase()) else {
                    return Ok(true);
                };
                if primary {
                    table.key.push(unfolded(&column));
                } else if position > 1 {
                    // A key of several columns, whose first one came just before.
                    let table = name.to_lowercase();
                    self.keys.pop_if(|key| key.table == table && key.constraint == constraint);
                } else if let (Some(other), Some(to)) = (other, to) {
                    let table = name.to_lowercase();
                    self.keys.push(ForeignKey { table, constraint, column, other, to });
                }
            }
        }
        Ok(true)
    }

    fn finish(mut self) -> Result<Schema> {
        // A plain `NUMBER` that refers to a whole number is one too. The other side may do the
        // same, so this goes on as long as it finds something.
        loop {
            let is_whole = |table: &str, column: &str| {
                let table = self.schema.tables.get(&table.to_lowercase());
                let column = table.and_then(|t| t.columns.iter().find(|c| c.name == column));
                column.is_some_and(|c| c.kinds.first() == Some(&Kind::Int))
            };
            let found = self.keys.iter().position(|key| {
                self.plain.contains(&(key.table.clone(), key.column.clone()))
                    && is_whole(&key.other, &unfolded(&key.to))
            });
            let Some(ForeignKey { table, column, .. }) = found.map(|i| &self.keys[i]) else {
                break;
            };
            self.plain.remove(&(table.clone(), column.clone()));
            let columns = self.schema.tables.get_mut(table).map(|t| &mut t.columns);
            for real in columns.into_iter().flatten().filter(|c| c.name == unfolded(column)) {
                whole_first(&mut real.kinds);
            }
        }
        for ForeignKey { table, column, other, to, .. } in self.keys {
            if let Some(table) = self.schema.tables.get_mut(&table) {
                let (column, to) = (unfolded(&column), unfolded(&to));
                table.links.push(Link { column, table: other, to });
            }
        }
        Ok(self.schema)
    }
}

fn whole_first(kinds: &mut Vec<Kind>) {
    kinds.retain(|kind| *kind != Kind::Int);
    kinds.insert(0, Kind::Int);
}

/// A type as the data dictionary has it.
struct ColumnType {
    name: String,
    bytes: i64,
    /// In characters.
    length: i64,
    precision: Option<i64>,
    scale: Option<i64>,
}

impl ColumnType {
    fn is_plain_number(&self) -> bool {
        self.name == "NUMBER" && self.precision.is_none() && self.scale.is_none()
    }

    /// The kinds of Rust type that can hold it. The first is the usual one.
    fn kinds(&self) -> Vec<Kind> {
        /// The digits that always fit in an `i64`.
        const WHOLE: i64 = 18;
        let kinds: &[Kind] = match &*self.name {
            "NUMBER" => match (self.precision, self.scale) {
                // What people use for true and false.
                (Some(1), Some(0)) => &[Kind::Bool, Kind::Int, Kind::Decimal, Kind::Float],
                (Some(..=WHOLE), Some(0)) => &[Kind::Int, Kind::Decimal, Kind::Float],
                // `INTEGER`, which has 38 digits in truth.
                (None, Some(0)) => &[Kind::Int, Kind::Decimal, Kind::Float],
                (_, Some(1..)) => &[Kind::Decimal, Kind::Float],
                _ => &[Kind::Decimal, Kind::Int, Kind::Float],
            },
            "FLOAT" => &[Kind::Float, Kind::Decimal],
            "BINARY_DOUBLE" | "BINARY_FLOAT" => &[Kind::Float],
            "VARCHAR2" | "NVARCHAR2" | "CHAR" | "NCHAR" | "CLOB" | "NCLOB" | "LONG" | "ROWID"
            | "UROWID" => &[Kind::Text],
            "RAW" if self.bytes == 16 => &[Kind::Uuid, Kind::Bytes],
            "RAW" | "LONG RAW" | "BLOB" => &[Kind::Bytes],
            // It has a time in Oracle, which a `Date` would lose.
            "DATE" => &[Kind::DateTime, Kind::Date, Kind::Timestamp],
            "JSON" => &[Kind::Json, Kind::Text],
            "BOOLEAN" => &[Kind::Bool],
            name if name.starts_with("TIMESTAMP") => {
                if name.ends_with("TIME ZONE") {
                    &[Kind::Timestamp]
                } else {
                    &[Kind::DateTime, Kind::Timestamp]
                }
            }
            name if name.starts_with("INTERVAL DAY") => &[Kind::Time, Kind::Text],
            name if name.starts_with("INTERVAL YEAR") => &[Kind::Text],
            _ => &[],
        };
        kinds.to_vec()
    }
}

/// As in `CREATE TABLE`.
impl std::fmt::Display for ColumnType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = &self.name;
        match (&**name, self.precision, self.scale) {
            ("NUMBER", Some(precision), Some(0)) => write!(f, "{name}({precision})"),
            ("NUMBER", Some(precision), Some(scale)) => write!(f, "{name}({precision}, {scale})"),
            ("NUMBER", None, Some(0)) => f.write_str("INTEGER"),
            ("VARCHAR2" | "NVARCHAR2" | "CHAR" | "NCHAR", ..) => {
                write!(f, "{name}({})", self.length)
            }
            ("RAW", ..) => write!(f, "{name}({})", self.bytes),
            _ => f.write_str(name),
        }
    }
}
