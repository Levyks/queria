//! Reading a schema from the database.

use std::collections::BTreeSet;

use queria::schema::{Column, Link, Schema, Table};
use queria::{Atomic, Cells, Kind, Result, Statement, Task};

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

    fn atomic(&self) -> Atomic {
        Atomic::Read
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
                    let data_type = data_type.to_lowercase();
                    let lower = column_type.to_lowercase();
                    table.columns.push(Column {
                        name: column,
                        kinds: kinds(&data_type, &lower),
                        values: enum_values(&data_type, &column_type),
                        unsigned: lower.contains("unsigned"),
                        column_type,
                        nullable: Some(nullable == "YES"),
                        default: default.is_some() || extra.contains("default_generated"),
                        generated: ["auto_increment", "stored generated", "virtual generated"]
                            .iter()
                            .any(|text| extra.contains(text)),
                        comment: comment.unwrap_or_default(),
                        ..Column::default()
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
            } else if let Some((to_table, to)) = key.to
                && !composite.contains(&(key.table, key.constraint))
            {
                table.links.push(Link { column: key.column, table: to_table, to });
            }
        }
        Ok(self.schema)
    }
}

/// The kinds of Rust type that can hold a column. The first is the usual one.
fn kinds(data_type: &str, column_type: &str) -> Vec<Kind> {
    let kinds: &[Kind] = match data_type {
        "tinyint" if column_type.starts_with("tinyint(1)") => &[Kind::Bool, Kind::Int],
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
        // MariaDB keeps JSON in LONGTEXT, so any text may be it.
        _ => &[Kind::Text, Kind::Uuid, Kind::Json],
    };
    kinds.to_vec()
}

/// The values in `enum('a','it''s')`.
fn enum_values(data_type: &str, column_type: &str) -> Option<Vec<String>> {
    if data_type != "enum" {
        return None;
    }
    let list = column_type.split_once('(')?.1.strip_suffix(')')?;
    let mut values = Vec::new();
    let mut chars = list.chars().peekable();
    while chars.next()? == '\'' {
        let mut value = String::new();
        loop {
            match chars.next()? {
                '\'' if chars.next_if_eq(&'\'').is_some() => value.push('\''),
                '\'' => break,
                c => value.push(c),
            }
        }
        values.push(value);
        if chars.next().is_none() {
            break;
        }
    }
    Some(values)
}

#[cfg(test)]
mod tests {
    use super::enum_values;

    #[test]
    fn enums() {
        let values = enum_values("enum", "enum('Pending','it''s, ok','')").unwrap();
        assert_eq!(values, ["Pending", "it's, ok", ""]);
    }
}
