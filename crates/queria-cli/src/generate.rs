//! Writing structs for a schema as Rust code.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use queria::schema::{Column, Schema, Table};
use queria::{Error, Kind, Result};

/// What the generated code should look like.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The crate of the adapter, such as `queria_trixdb`.
    pub adapter: String,
    /// Only these tables. Empty means all of them.
    pub tables: Vec<String>,
    /// Rust types for columns, such as `changes.state` to `crate::State`, or for every
    /// column of an enum of the database.
    pub types: BTreeMap<String, String>,
    /// Columns that are never NULL, though the database doesn't say so.
    pub not_null: Vec<String>,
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
        if schema.table(wanted).is_none() {
            problems.push(format!("table `{wanted}` doesn't exist"));
        }
    }
    if !options.tables.is_empty() {
        let wanted = options.tables.iter().filter_map(|t| schema.table(t));
        let wanted: BTreeSet<_> = wanted.map(|t| &t.name).collect();
        tables.retain(|_, table| wanted.contains(&table.name));
    }
    // The path of a column, as `path_of` writes it.
    let find = |path: &str| {
        let (table, column) = path.rsplit_once('.')?;
        let table = schema.table(table)?;
        let found = table.columns.iter().any(|c| c.name.eq_ignore_ascii_case(column));
        found.then(|| path_of(table, column))
    };
    let columns = || schema.tables.values().flat_map(|t| &t.columns);
    let is_enum = |name: &str| columns().any(|c| enum_name(c) == Some(name));
    let mut types = BTreeMap::new();
    for (name, ty) in &options.types {
        let path = find(name);
        if path.is_none() && !is_enum(name) {
            problems.push(format!("column `{name}`, which has a type, doesn't exist"));
        }
        types.insert(path.unwrap_or_else(|| name.to_lowercase()), ty.as_str());
    }
    let mut not_null = BTreeSet::new();
    for column in &options.not_null {
        match find(column) {
            Some(path) => drop(not_null.insert(path)),
            None => problems.push(format!("column `{column}` in `not-null` doesn't exist")),
        }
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
        let first = chosen.clone();
        let mut number = 1;
        while used.contains(&chosen.row) || used.contains(&chosen.cols) {
            // One that differs in case alone.
            number += 1;
            chosen = Names {
                row: format!("{}{number}", first.row),
                cols: format!("{}{number}", first.cols),
                function: format!("{}_{number}", first.function),
            };
        }
        used.extend([chosen.row.clone(), chosen.cols.clone()]);
        names.insert(key.as_str(), chosen);
    }

    // An enum of the database is one type, however many columns have it.
    let mut enums = BTreeMap::new();
    for column in tables.values().flat_map(|t| &t.columns) {
        let Some(name) = enum_name(column) else { continue };
        if types.contains_key(&name.to_lowercase()) || enums.contains_key(name) {
            continue;
        }
        let mut chosen = pascal(name.rsplit('.').next().unwrap_or(name));
        if used.contains(&chosen) {
            chosen = pascal(name);
        }
        while !used.insert(chosen.clone()) {
            chosen.push_str("Enum");
        }
        enums.insert(name, chosen);
    }

    let adapter = &options.adapter;
    let mut out = format!(
        "// Written by `queria generate` from the database's schema. Changes here are lost.\n\n\
         use {adapter}::prelude::*;\n"
    );
    let writer = Writer {
        tables: &tables,
        names: &names,
        types: &types,
        not_null: &not_null,
        enums: &enums,
        options,
    };
    let mut written = BTreeSet::new();
    for (key, table) in &tables {
        writer.table(&mut out, table, &names[key.as_str()], &mut written);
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
    not_null: &'a BTreeSet<String>,
    /// The Rust names of the database's enums.
    enums: &'a BTreeMap<&'a str, String>,
    options: &'a Options,
}

/// What the links of one table use already.
#[derive(Default)]
struct Linked {
    tables: BTreeSet<String>,
    names: BTreeSet<String>,
}

/// The name of a column's type, if it is an enum that has one.
fn enum_name(column: &Column) -> Option<&str> {
    column.type_name.as_deref().filter(|_| column.values.is_some())
}

impl<'a> Writer<'a> {
    /// `written` has the enums that are in the file already.
    fn table(
        &self,
        out: &mut String,
        table: &'a Table,
        names: &Names,
        written: &mut BTreeSet<&'a str>,
    ) {
        let Names { row, cols, .. } = names;
        let mut enums = String::new();
        out.push('\n');
        docs(out, "", &table.comment);
        if *cols == pascal(&table.name) {
            let _ = writeln!(out, "#[table({:?})]", table.name);
        } else {
            let _ = writeln!(out, "#[table({:?}, cols = {cols})]", table.name);
        }
        let derives = self.derives(&["Clone", "Debug", "PartialEq"]);
        let _ = writeln!(out, "#[derive({derives})]\npub struct {row} {{");
        let mut linked = Linked::default();
        for column in &table.columns {
            let field = field_name(&column.name);
            let chosen = self.chosen_type(table, column);
            let Some(ty) = chosen.or_else(|| self.usual_type(column, row)) else {
                let why = if column.untyped {
                    "SQLite doesn't say its type, so give it one under [types]".to_owned()
                } else {
                    format!("the type {} can't be read", column.column_type)
                };
                let _ = writeln!(out, "    // `{}` is left out: {why}.", column.name);
                continue;
            };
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
                let _ = writeln!(out, "    #[column({:?})]", column.name);
            }
            self.link(out, table, names, column, &field, &mut linked);
            self.values(&mut enums, table, column, row, written);
            let not_null = self.not_null.contains(&path_of(table, &column.name));
            let nullable = column.nullable != Some(false) && !not_null;
            let ty = if nullable { format!("Option<{ty}>") } else { ty };
            let _ = writeln!(out, "    pub {field}: {ty},");
        }
        out.push_str("}\n");
        out.push_str(&enums);
    }

    /// The type from the configuration.
    fn chosen_type(&self, table: &Table, column: &Column) -> Option<String> {
        if let Some(ty) = self.column_type(table, &column.name) {
            return Some(ty.to_owned());
        }
        let ty = self.types.get(&enum_name(column)?.to_lowercase())?;
        Some(if column.array { format!("Vec<{ty}>") } else { (*ty).to_owned() })
    }

    /// The type without a configuration, or `None` if nothing can hold the column.
    fn usual_type(&self, column: &Column, row: &str) -> Option<String> {
        if column.values.is_none() {
            return rust_type(column);
        }
        let name = self.enum_type(column, row);
        Some(if column.array { format!("Vec<{name}>") } else { name })
    }

    /// The Rust name for an enum. If it has none in the database, it belongs to its column.
    fn enum_type(&self, column: &Column, row: &str) -> String {
        let named = enum_name(column).and_then(|name| self.enums.get(name));
        named.cloned().unwrap_or_else(|| format!("{row}{}", pascal(&column.name)))
    }

    /// The type given to a column. One that refers to another has its type, unless it was
    /// given one too.
    fn column_type(&self, table: &Table, column: &str) -> Option<&str> {
        let (mut table, mut column) = (table, column);
        // Links can form a circle.
        for _ in 0..10 {
            if let Some(ty) = self.types.get(&path_of(table, column)) {
                return Some(ty);
            }
            let link = table.links.iter().find(|l| l.column == column)?;
            table = self.find(&link.table)?.1;
            column = &link.to;
        }
        None
    }

    /// A table by its name, and its key among the tables.
    fn find(&self, name: &str) -> Option<(&'a str, &'a Table)> {
        let exact = self.tables.iter().find(|(_, table)| table.name == name);
        let found = exact.or_else(|| self.tables.get_key_value(&name.to_lowercase()));
        found.map(|(key, table)| (key.as_str(), *table))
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
        let Some((key, target)) = self.find(&link.table) else {
            return;
        };
        let mut options = String::new();
        if target.key != [link.to.clone()] {
            let _ = write!(options, ", key = {}", field_name(&link.to));
        }
        let field = field.trim_start_matches("r#");
        // `data_id` that refers to a `data_id` says less about the link than the name of the
        // other table does.
        let target_name = snake(&self.names[key].row);
        let same = link.to != "id" && link.to.eq_ignore_ascii_case(&column.name);
        // Without `one`, a link is named like its column without `_id`.
        let short = ["_id", "_no", "_code", "_key"].iter().find_map(|s| field.strip_suffix(s));
        let short = if same { Some(target_name.as_str()) } else { short };
        let short = short.filter(|short| !linked.names.contains(*short)).unwrap_or(field);
        linked.names.insert(short.to_owned());
        if short != field.strip_suffix("_id").unwrap_or(field) {
            let _ = write!(options, ", one = {}", field_name(short));
        }
        if !linked.tables.insert(key.to_owned()) {
            // A second link to one table needs its own name there.
            let _ = write!(options, ", many = {}_by_{field}", names.function);
        }
        let _ = writeln!(out, "    #[belongs_to({}{options})]", self.names[key].row);
    }

    /// The Rust enum for a column, if it needs one that isn't there yet.
    fn values(
        &self,
        out: &mut String,
        table: &Table,
        column: &'a Column,
        row: &str,
        written: &mut BTreeSet<&'a str>,
    ) {
        let Some(values) = &column.values else { return };
        if self.chosen_type(table, column).is_some() {
            return;
        }
        let named = enum_name(column);
        if named.is_some_and(|name| !written.insert(name)) {
            return;
        }
        let name = self.enum_type(column, row);
        let _ = match named {
            Some(name) => writeln!(out, "\n/// The values of the type `{name}`."),
            None => writeln!(out, "\n/// The values of `{}.{}`.", table.name, column.name),
        };
        let own = ["Clone", "Copy", "Debug", "PartialEq", "Eq", "Hash", "SqlEnum"];
        let _ = writeln!(out, "#[derive({})]", self.derives(&own));
        if let Some(name) = named {
            let _ = writeln!(out, "#[sql(type = {name:?})]");
        }
        let _ = writeln!(out, "pub enum {name} {{");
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

/// Tells a column of any table. Tables can differ in case alone, and columns in the
/// configuration may be written in any.
fn path_of(table: &Table, column: &str) -> String {
    format!("{}.{}", table.name, column.to_lowercase())
}

fn docs(out: &mut String, indent: &str, comment: &str) {
    for line in comment.lines() {
        let _ = writeln!(out, "{indent}/// {line}");
    }
}

#[derive(Clone)]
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
    // The quotes say that a name is taken exactly.
    let mut name: String = column
        .trim_matches('"')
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

/// The usual type for a column, or `None` if none can hold it.
fn rust_type(column: &Column) -> Option<String> {
    let ty = match column.kinds.first()? {
        Kind::Int if column.unsigned => "u64",
        Kind::Array(of) => return Some(format!("Vec<{}>", rust_name(**of))),
        kind => rust_name(*kind),
    };
    Some(ty.to_owned())
}

fn rust_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Bool => "bool",
        Kind::Int => "i64",
        Kind::Float => "f64",
        Kind::Decimal => "rust_decimal::Decimal",
        Kind::Text | Kind::Named(_) | Kind::Array(_) => "String",
        Kind::Bytes => "Vec<u8>",
        Kind::Uuid => "uuid::Uuid",
        Kind::Date => "jiff::civil::Date",
        Kind::Time => "jiff::civil::Time",
        Kind::DateTime => "jiff::civil::DateTime",
        Kind::Timestamp => "jiff::Timestamp",
        Kind::Json => "serde_json::Value",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_differ_in_case() {
        let column = |name: &str| Column {
            name: name.to_owned(),
            kinds: vec![Kind::Int],
            nullable: Some(true),
            ..Column::default()
        };
        let table = |name: &str, link: Option<&str>| Table {
            name: name.to_owned(),
            columns: vec![column("id"), column("up_id")],
            key: vec!["id".to_owned()],
            links: Vec::from_iter(link.map(|table| queria::schema::Link {
                column: "up_id".to_owned(),
                table: table.to_owned(),
                to: "id".to_owned(),
            })),
            ..Table::default()
        };
        let tables = [table("users", None), table("Users", Some("users"))];
        let tables = tables.map(|table| (table.name.clone(), table)).into();
        let options = Options {
            adapter: "queria_oracle".to_owned(),
            types: [("Users.id".to_owned(), "crate::Id".to_owned())].into(),
            not_null: vec!["users.id".to_owned()],
            ..Options::default()
        };
        let code = generate(&Schema { tables }, &options).unwrap();
        let [_, first, second] = code.split("#[table(").collect::<Vec<_>>()[..] else {
            panic!("{code}");
        };
        assert!(first.contains("\"Users\"") && first.contains("pub struct User {"), "{first}");
        assert!(first.contains("pub id: Option<crate::Id>"), "{first}");
        assert!(first.contains("#[belongs_to(User2)]"), "{first}");
        assert!(second.contains("\"users\", cols = Users2") && second.contains("pub id: i64"));
    }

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
        assert_eq!(field_name("\"lower\""), "lower");
        assert_eq!(Names::new("meter_load").row, "MeterLoadRow");
    }
}
