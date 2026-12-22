//! Reading a schema from the database, and comparing structs with it.

use std::collections::{BTreeMap, BTreeSet};

use queria::{Cells, Error, Kind, Result, Statement, TableInfo, Task};

/// The tables and views of a database.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    /// By lower-case name. Outside the current schema the name is `schema.table`.
    pub tables: BTreeMap<String, Table>,
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub name: String,
    pub view: bool,
    pub comment: String,
    pub columns: Vec<Column>,
    /// The columns of the primary key.
    pub key: Vec<String>,
    /// Foreign keys on one column.
    pub links: Vec<Link>,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    /// Such as `varchar`.
    pub data_type: String,
    /// Such as `varchar(32)`.
    pub column_type: String,
    pub nullable: bool,
    pub default: bool,
    pub generated: bool,
    pub comment: String,
}

#[derive(Clone, Debug)]
pub struct Link {
    pub column: String,
    pub table: String,
    pub to: String,
}

/// Reads a [`Schema`].
#[derive(Default)]
pub struct ReadSchema {
    step: usize,
    current: String,
    schema: Schema,
    keys: Vec<KeyRow>,
}

struct KeyRow {
    table: String,
    constraint: String,
    column: String,
    position: i64,
    to: Option<(String, String)>,
}

const SYSTEM: &str = "('information_schema', 'mysql', 'performance_schema', 'sys')";

impl ReadSchema {
    pub fn new() -> Self {
        Self::default()
    }

    fn name(&self, schema: &str, table: &str) -> String {
        if schema.eq_ignore_ascii_case(&self.current) {
            table.to_owned()
        } else {
            format!("{schema}.{table}")
        }
    }
}

impl Task for ReadSchema {
    type Output = Schema;

    fn atomic(&self) -> bool {
        true
    }

    fn next(&mut self) -> Result<Option<Statement>> {
        self.step += 1;
        let sql = match self.step {
            1 => "SELECT DATABASE()".to_owned(),
            2 => format!(
                "SELECT table_schema, table_name, table_type, table_comment
                 FROM information_schema.tables WHERE table_schema NOT IN {SYSTEM}"
            ),
            3 => format!(
                "SELECT table_schema, table_name, column_name, data_type, column_type,
                        is_nullable, column_default, extra, column_comment
                 FROM information_schema.columns WHERE table_schema NOT IN {SYSTEM}
                 ORDER BY table_schema, table_name, ordinal_position"
            ),
            4 => format!(
                "SELECT table_schema, table_name, constraint_name, column_name,
                        ordinal_position, referenced_table_schema, referenced_table_name,
                        referenced_column_name
                 FROM information_schema.key_column_usage WHERE table_schema NOT IN {SYSTEM}
                 ORDER BY table_schema, table_name, constraint_name, ordinal_position"
            ),
            _ => return Ok(None),
        };
        Ok(Some(Statement::new(sql, Vec::new())))
    }

    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        if self.step == 1 {
            let current: Option<String> = cells.read("database")?;
            // What TrixDB calls the schema a session starts in.
            self.current = current.unwrap_or_else(|| "default".to_owned());
            return Ok(true);
        }
        let schema: String = cells.read("table_schema")?;
        let table: String = cells.read("table_name")?;
        let name = self.name(&schema, &table);
        match self.step {
            2 => {
                let kind: String = cells.read("table_type")?;
                let comment: Option<String> = cells.read("table_comment")?;
                let view = kind.contains("VIEW");
                // MySQL writes `VIEW` as the comment of a view.
                let comment = if view { String::new() } else { comment.unwrap_or_default() };
                let key = name.to_lowercase();
                let table = Table { name, view, comment, ..Table::default() };
                self.schema.tables.insert(key, table);
            }
            3 => {
                let column: String = cells.read("column_name")?;
                let data_type: String = cells.read("data_type")?;
                let column_type: String = cells.read("column_type")?;
                let nullable: String = cells.read("is_nullable")?;
                let default: Option<String> = cells.read("column_default")?;
                let extra: String = cells.read("extra")?;
                let extra = extra.to_lowercase();
                let comment: Option<String> = cells.read("column_comment")?;
                if let Some(table) = self.schema.tables.get_mut(&name.to_lowercase()) {
                    table.columns.push(Column {
                        name: column,
                        data_type: data_type.to_lowercase(),
                        column_type,
                        nullable: nullable == "YES",
                        default: default.is_some() || extra.contains("default_generated"),
                        generated: ["auto_increment", "stored generated", "virtual generated"]
                            .iter()
                            .any(|text| extra.contains(text)),
                        comment: comment.unwrap_or_default(),
                    });
                }
            }
            _ => {
                let constraint = cells.read("constraint_name")?;
                let column = cells.read("column_name")?;
                let position = cells.read("ordinal_position")?;
                let to_schema: Option<String> = cells.read("referenced_table_schema")?;
                let to_table: Option<String> = cells.read("referenced_table_name")?;
                let to_column: Option<String> = cells.read("referenced_column_name")?;
                let to = match (to_schema, to_table, to_column) {
                    (Some(schema), Some(table), Some(column)) => {
                        Some((self.name(&schema, &table), column))
                    }
                    _ => None,
                };
                self.keys.push(KeyRow { table: name, constraint, column, position, to });
            }
        }
        Ok(true)
    }

    fn finish(mut self) -> Result<Schema> {
        let composite: BTreeSet<(String, String)> = self
            .keys
            .iter()
            .filter(|k| k.position > 1)
            .map(|k| (k.table.clone(), k.constraint.clone()))
            .collect();
        for key in self.keys {
            let Some(table) = self.schema.tables.get_mut(&key.table.to_lowercase()) else {
                continue;
            };
            if key.constraint == "PRIMARY" {
                table.key.push(key.column);
            } else if let Some((to_table, to)) = key.to {
                if !composite.contains(&(key.table, key.constraint)) {
                    table.links.push(Link { column: key.column, table: to_table, to });
                }
            }
        }
        Ok(self.schema)
    }
}

impl Schema {
    /// Compares structs with this schema and reports every difference at once.
    pub fn check(&self, expected: &[&TableInfo]) -> Result<()> {
        let mut problems = Vec::new();
        for table in expected {
            match self.tables.get(&table.name.to_lowercase()) {
                Some(found) => found.check(table, &mut problems),
                None => problems.push(format!("table `{}` doesn't exist", table.name)),
            }
        }
        if problems.is_empty() { Ok(()) } else { Err(Error::Schema(problems)) }
    }
}

impl Table {
    fn check(&self, table: &TableInfo, problems: &mut Vec<String>) {
        let mut problem = |column: &str, text: &str| {
            problems.push(format!("`{}.{column}` {text}", table.name));
        };
        for column in table.columns {
            let real = self.columns.iter().find(|c| c.name.eq_ignore_ascii_case(column.name));
            let Some(real) = real else {
                problem(column.name, "doesn't exist");
                continue;
            };
            if !real.kinds().contains(&column.kind) {
                let text = format!("is {}, which isn't {:?}", real.column_type, column.kind);
                problem(column.name, &text);
            }
            match (real.nullable, column.nullable) {
                (true, false) => problem(column.name, "can be NULL, so it must be an `Option`"),
                (false, true) => problem(column.name, "can't be NULL, so it isn't an `Option`"),
                _ => {}
            }
            // The rest is about writing.
            if self.view {
                continue;
            }
            match (real.generated, column.generated) {
                (true, false) => problem(column.name, "is generated, so it needs `#[generated]`"),
                (false, true) => problem(column.name, "isn't generated by the database"),
                _ => {}
            }
            if column.default && !real.default {
                problem(column.name, "has no default in the database");
            }
            let key = self.key.iter().any(|k| k.eq_ignore_ascii_case(column.name));
            match (key, column.key) {
                (true, false) => {
                    problem(column.name, "is in the primary key, so it needs `#[key]`");
                }
                (false, true) => problem(column.name, "isn't in the primary key"),
                _ => {}
            }
        }
        // Reading works without these, but no insert would.
        for real in &self.columns {
            let known = table.columns.iter().any(|c| c.name.eq_ignore_ascii_case(&real.name));
            if !(known || real.nullable || real.default || real.generated || self.view) {
                problem(&real.name, "is required and missing from the struct");
            }
        }
    }
}

impl Column {
    /// The kinds of Rust type that can hold this column. The first is the usual one.
    pub fn kinds(&self) -> &'static [Kind] {
        match self.data_type.as_str() {
            "tinyint" if self.column_type.to_lowercase().starts_with("tinyint(1)") => {
                &[Kind::Bool, Kind::Int]
            }
            "bool" | "boolean" => &[Kind::Bool, Kind::Int],
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "year" => {
                &[Kind::Int]
            }
            "decimal" | "numeric" => &[Kind::Decimal, Kind::Float],
            "float" | "double" | "real" => &[Kind::Float],
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit" => {
                &[Kind::Bytes]
            }
            "uuid" => &[Kind::Uuid],
            "date" => &[Kind::Date, Kind::DateTime],
            "datetime" | "timestamp" => &[Kind::DateTime, Kind::Timestamp],
            "time" => &[Kind::Time],
            _ => &[Kind::Text, Kind::Uuid],
        }
    }
}
