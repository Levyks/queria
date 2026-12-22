//! Writing structs for a schema as Rust code.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use queria::{Error, Kind, Result};

use queria_mysql_dialect::{Column, Schema, Table};

/// What the generated code should look like.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The crate of the adapter: `queria_trixdb` or `queria_mysql`.
    pub adapter: String,
    /// Only these tables. Empty means all of them.
    pub tables: Vec<String>,
    /// Rust types for columns, such as `changes.state` to `crate::State`.
    pub types: BTreeMap<String, String>,
    /// Derives for every struct, besides `Clone`, `Debug` and `PartialEq`.
    pub derive: Vec<String>,
    /// Migration files to embed, by their path from the generated file.
    pub migrations: Vec<String>,
}

/// Writes a struct for each table.
pub fn generate(schema: &Schema, options: &Options) -> Result<String> {
    let mut tables: BTreeMap<_, _> = schema.tables.iter().collect();
    tables.remove(&"queria_migrations".to_owned());
    let mut problems = Vec::new();
    for wanted in &options.tables {
        if !tables.contains_key(&wanted.to_lowercase()) {
            problems.push(format!("table `{wanted}` doesn't exist"));
        }
    }
    if !options.tables.is_empty() {
        tables.retain(|name, _| options.tables.iter().any(|t| t.eq_ignore_ascii_case(name)));
    }
    let mut types = BTreeMap::new();
    for (column, ty) in &options.types {
        let exists = column.rsplit_once('.').is_some_and(|(table, column)| {
            let table = schema.tables.get(&table.to_lowercase());
            table.is_some_and(|t| t.columns.iter().any(|c| c.name.eq_ignore_ascii_case(column)))
        });
        if !exists {
            problems.push(format!("column `{column}`, which has a type, doesn't exist"));
        }
        types.insert(column.to_lowercase(), ty.as_str());
    }
    if !problems.is_empty() {
        return Err(Error::Schema(problems));
    }

    // Names first, as links refer to other tables.
    let mut names = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (key, table) in &tables {
        let mut chosen = Names::new(table.name.rsplit('.').next().unwrap_or(&table.name));
        if used.contains(&chosen.row) || used.contains(&chosen.cols) {
            // The same name in two schemas.
            chosen = Names::new(&table.name);
        }
        used.extend([chosen.row.clone(), chosen.cols.clone()]);
        names.insert(key.as_str(), chosen);
    }

    let adapter = &options.adapter;
    let mut out = format!(
        "// Written by `queria generate` from the database's schema. Changes here are lost.\n\n\
         use {adapter}::prelude::*;\n"
    );
    let writer = Writer { tables: &tables, names: &names, types: &types, options };
    for (key, table) in &tables {
        writer.table(&mut out, table, &names[key.as_str()]);
    }
    let _ = writeln!(out, "\n/// Every table above, for `check_schema`.");
    let _ = writeln!(out, "pub const TABLES: &[&{adapter}::TableInfo] = &[");
    for name in names.values() {
        let _ = writeln!(out, "    {}::TABLE,", name.row);
    }
    out.push_str("];\n");
    if !options.migrations.is_empty() {
        let _ = writeln!(out, "\n/// The files in the migrations folder, for `migrate`.");
        let _ = writeln!(
            out,
            "pub const MIGRATIONS: &[{adapter}::Migration<'static>] = {adapter}::migrations!["
        );
        for path in &options.migrations {
            let _ = writeln!(out, "    \"{path}\",");
        }
        out.push_str("];\n");
    }
    Ok(out)
}

struct Writer<'a> {
    tables: &'a BTreeMap<&'a String, &'a Table>,
    names: &'a BTreeMap<&'a str, Names>,
    types: &'a BTreeMap<String, &'a str>,
    options: &'a Options,
}

/// What the links of one table use already.
#[derive(Default)]
struct Linked {
    tables: BTreeSet<String>,
    names: BTreeSet<String>,
}

impl Writer<'_> {
    fn table(&self, out: &mut String, table: &Table, names: &Names) {
        let Names { row, cols, .. } = names;
        let mut enums = String::new();
        out.push('\n');
        docs(out, "", &table.comment);
        if *cols == pascal(&table.name) {
            let _ = writeln!(out, "#[table(\"{}\")]", table.name);
        } else {
            let _ = writeln!(out, "#[table(\"{}\", cols = {cols})]", table.name);
        }
        let derives = self.derives(&["Clone", "Debug", "PartialEq"]);
        let _ = writeln!(out, "#[derive({derives})]\npub struct {row} {{");
        let mut linked = Linked::default();
        for column in &table.columns {
            let field = field_name(&column.name);
            docs(out, "    ", &column.comment);
            if table.key.contains(&column.name) {
                out.push_str("    #[key]\n");
            }
            if column.generated {
                out.push_str("    #[generated]\n");
            } else if column.default {
                out.push_str("    #[default]\n");
            }
            if field.trim_start_matches("r#") != column.name {
                let _ = writeln!(out, "    #[column(\"{}\")]", column.name);
            }
            self.link(out, table, names, column, &field, &mut linked);
            let ty = match (self.chosen_type(table, &column.name), enum_values(column)) {
                (Some(ty), _) => ty.to_owned(),
                (None, Some(values)) => {
                    let name = format!("{row}{}", pascal(&column.name));
                    self.values(&mut enums, &name, table, column, &values);
                    name
                }
                (None, None) => rust_type(column).to_owned(),
            };
            let ty = if column.nullable { format!("Option<{ty}>") } else { ty };
            let _ = writeln!(out, "    pub {field}: {ty},");
        }
        out.push_str("}\n");
        out.push_str(&enums);
    }

    /// The type from the configuration. A column that refers to another has its type, unless
    /// it was given one too.
    fn chosen_type(&self, table: &Table, column: &str) -> Option<&str> {
        let (mut table, mut column) = (table, column);
        // Links can form a circle.
        for _ in 0..10 {
            let path = format!("{}.{column}", table.name).to_lowercase();
            if let Some(ty) = self.types.get(&path) {
                return Some(ty);
            }
            let link = table.links.iter().find(|l| l.column == column)?;
            table = self.tables.get(&link.table.to_lowercase())?;
            column = &link.to;
        }
        None
    }

    fn derives(&self, own: &[&str]) -> String {
        let mut derives = own.to_vec();
        for derive in &self.options.derive {
            if !derives.contains(&derive.as_str()) {
                derives.push(derive);
            }
        }
        derives.join(", ")
    }

    fn link(
        &self,
        out: &mut String,
        table: &Table,
        names: &Names,
        column: &Column,
        field: &str,
        linked: &mut Linked,
    ) {
        let Some(link) = table.links.iter().find(|l| l.column == column.name) else {
            return;
        };
        // It may not be among the wanted tables.
        let key = link.table.to_lowercase();
        let Some(target) = self.tables.get(&key) else {
            return;
        };
        let mut options = String::new();
        if target.key != [link.to.clone()] {
            let _ = write!(options, ", key = {}", field_name(&link.to));
        }
        let field = field.trim_start_matches("r#");
        // `data_id` that refers to a `data_id` says less about the link than the name of the
        // other table does.
        let target_name = snake(&self.names[key.as_str()].row);
        let same = link.to != "id" && link.to.eq_ignore_ascii_case(&column.name);
        // Without `one`, a link is named like its column without `_id`.
        let short = ["_id", "_no", "_code", "_key"].iter().find_map(|s| field.strip_suffix(s));
        let short = if same { Some(target_name.as_str()) } else { short };
        let short = short.filter(|short| !linked.names.contains(*short)).unwrap_or(field);
        linked.names.insert(short.to_owned());
        if short != field.strip_suffix("_id").unwrap_or(field) {
            let _ = write!(options, ", one = {}", field_name(short));
        }
        if !linked.tables.insert(key.clone()) {
            // A second link to one table needs its own name there.
            let _ = write!(options, ", many = {}_by_{field}", names.function);
        }
        let _ = writeln!(out, "    #[belongs_to({}{options})]", self.names[key.as_str()].row);
    }

    /// The Rust enum for an `ENUM` column.
    fn values(
        &self,
        out: &mut String,
        name: &str,
        table: &Table,
        column: &Column,
        values: &[String],
    ) {
        let _ = writeln!(out, "\n/// The values of `{}.{}`.", table.name, column.name);
        let own = ["Clone", "Copy", "Debug", "PartialEq", "Eq", "Hash", "SqlEnum"];
        let _ = writeln!(out, "#[derive({})]\npub enum {name} {{", self.derives(&own));
        let mut used = BTreeSet::new();
        for value in values {
            let mut variant = pascal(value);
            if variant.is_empty() {
                variant.push_str("Empty");
            }
            while !used.insert(variant.clone()) {
                variant.push('_');
            }
            if variant != *value {
                let _ = writeln!(out, "    #[sql({value:?})]");
            }
            let _ = writeln!(out, "    {variant},");
        }
        out.push_str("}\n");
    }
}

fn docs(out: &mut String, indent: &str, comment: &str) {
    for line in comment.lines() {
        let _ = writeln!(out, "{indent}/// {line}");
    }
}

/// The values in `enum('a','it''s')`.
fn enum_values(column: &Column) -> Option<Vec<String>> {
    if column.data_type != "enum" {
        return None;
    }
    let list = column.column_type.split_once('(')?.1.strip_suffix(')')?;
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

struct Names {
    row: String,
    cols: String,
    function: String,
}

impl Names {
    fn new(table: &str) -> Self {
        let cols = pascal(table);
        let mut row = pascal(&singular(&table.to_lowercase()));
        if row == cols {
            row.push_str("Row");
        }
        let function = snake(&cols);
        Names { row, cols, function }
    }
}

/// `devicesync_changes` to `DevicesyncChanges`, as `#[table]` does.
fn pascal(name: &str) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    let name: String = words
        .map(|word| {
            let mut chars = word.chars();
            let first = chars.next().into_iter().flat_map(char::to_uppercase);
            first.chain(chars.flat_map(char::to_lowercase)).collect::<String>()
        })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) { format!("N{name}") } else { name }
}

/// `MeterBoxes` to `meter_boxes`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.char_indices() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

fn singular(name: &str) -> String {
    if let Some(stem) = name.strip_suffix("ies") {
        return format!("{stem}y");
    }
    if ["sses", "xes", "ches", "shes", "zes"].iter().any(|ending| name.ends_with(ending)) {
        return name[..name.len() - 2].to_owned();
    }
    let singular = ["ss", "us", "is"].iter().any(|ending| name.ends_with(ending));
    match name.strip_suffix('s') {
        Some(stem) if !singular => stem.to_owned(),
        _ => name.to_owned(),
    }
}

fn field_name(column: &str) -> String {
    let mut name: String = column
        .chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert(0, '_');
    }
    const RESERVED: &[&str] = &[
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do",
        "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in",
        "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
        "return", "static", "struct", "trait", "true", "try", "type", "typeof", "unsafe",
        "unsized", "use", "virtual", "where", "while", "yield",
    ];
    if matches!(name.as_str(), "self" | "super" | "crate" | "_") {
        name.push('_');
    } else if RESERVED.contains(&name.as_str()) {
        name.insert_str(0, "r#");
    }
    name
}

fn rust_type(column: &Column) -> &'static str {
    let unsigned = column.column_type.to_lowercase().contains("unsigned");
    match column.kinds()[0] {
        Kind::Bool => "bool",
        Kind::Int if unsigned => "u64",
        Kind::Int => "i64",
        Kind::Float => "f64",
        Kind::Decimal => "rust_decimal::Decimal",
        Kind::Text => "String",
        Kind::Bytes => "Vec<u8>",
        Kind::Uuid => "uuid::Uuid",
        Kind::Date => "jiff::civil::Date",
        Kind::Time => "jiff::civil::Time",
        Kind::DateTime | Kind::Timestamp => "jiff::civil::DateTime",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(singular("meter_boxes"), "meter_box");
        assert_eq!(singular("entries"), "entry");
        assert_eq!(singular("status"), "status");
        assert_eq!(singular("addresses"), "address");
        assert_eq!(pascal("devicesync_changes"), "DevicesyncChanges");
        assert_eq!(field_name("TYPE"), "r#type");
        assert_eq!(field_name("self"), "self_");
        assert_eq!(field_name("2nd-name"), "_2nd_name");
        assert_eq!(Names::new("meter_load").row, "MeterLoadRow");
    }

    #[test]
    fn enums() {
        let column = Column {
            name: "state".into(),
            data_type: "enum".into(),
            column_type: "enum('Pending','it''s, ok','')".into(),
            nullable: false,
            default: false,
            generated: false,
            comment: String::new(),
        };
        assert_eq!(enum_values(&column).unwrap(), ["Pending", "it's, ok", ""]);
    }
}
