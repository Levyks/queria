//! Turns a tree into SQL text and parameters.

use std::fmt::Write as _;

use crate::error::{Error, Result};
use crate::function::Function;
use crate::node::{Body, Link, Node, Path, Sort, Source, Subquery, Tree};
use crate::table::TableInfo;
use crate::task::Statement;
use crate::value::{Kind, Value};

/// A database: what running a query returns, and how SQL is written for it.
pub trait Backend: Sized + Send + Sync + 'static {
    /// What a running method returns: a `Result` for a blocking database, a future for
    /// an asynchronous one.
    type Output<'a, T: Send + 'a>;

    const DIALECT: &'static dyn Dialect;
}

/// The differences between databases when writing SQL.
pub trait Dialect: Sync {
    /// The character around identifiers.
    fn quote(&self) -> char;

    /// Writes a parameter. `index` starts at 1. `typed` is false where the database can
    /// tell the type from the other side of a comparison.
    fn placeholder(&self, sql: &mut String, index: usize, kind: Kind, typed: bool);

    /// Whether one numbered parameter can be written in several places.
    fn numbered(&self) -> bool {
        false
    }

    /// The SQL of a common function, with `{0}`, `{1}`, ... for the arguments.
    fn function(&self, function: Function) -> &'static str;

    fn null_order(&self) -> NullOrder;

    /// What to write for `skip` without `take`.
    fn unlimited(&self) -> &'static str {
        ""
    }

    /// Whether `UPDATE` and `DELETE` accept `ORDER BY` and `LIMIT`.
    fn limited_writes(&self) -> bool {
        false
    }

    /// The largest number of rows written in one `INSERT`. With 1, the statement is
    /// prepared once and run for each row.
    fn rows_per_insert(&self) -> usize {
        1
    }

    /// Whether `INSERT ... RETURNING` gives the generated key.
    fn returning(&self) -> bool {
        false
    }

    /// Writes what happens when an inserted row already exists.
    fn conflict(&self, sql: &mut String, conflict: &Conflict<'_>);
}

/// How to choose where NULLs are sorted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullOrder {
    /// `NULLS FIRST` and `NULLS LAST` exist.
    Native,
    /// Sort by `IS NULL` first.
    Emulated,
}

/// What to do about rows that already exist.
#[derive(Debug)]
pub struct Conflict<'a> {
    pub key: &'a [&'static str],
    /// Columns to overwrite. Empty means keep the existing row.
    pub update: &'a [&'static str],
}

struct Placed {
    source: Source,
    alias: u32,
    /// The table and its links are already written, so links can be used as joins.
    ready: bool,
}

#[derive(Default)]
struct Scope {
    tables: Vec<Placed>,
    links: Vec<(u64, &'static Path, u32)>,
}

pub struct Renderer {
    dialect: &'static dyn Dialect,
    sql: String,
    params: Vec<Value>,
    scopes: Vec<Scope>,
    aliases: u32,
    /// Parameters already written, for databases that can repeat a number.
    seen: Vec<(*const Node, usize)>,
    problem: Option<&'static str>,
}

impl Renderer {
    pub fn new(dialect: &'static dyn Dialect) -> Self {
        Renderer {
            dialect,
            sql: String::with_capacity(256),
            params: Vec::new(),
            scopes: Vec::new(),
            aliases: 0,
            seen: Vec::new(),
            problem: None,
        }
    }

    fn finish(self) -> Result<Statement> {
        match self.problem {
            Some(problem) => Err(Error::Unsupported(problem.to_owned())),
            None => Ok(Statement::new(self.sql, self.params)),
        }
    }

    fn alias(&mut self) -> u32 {
        self.aliases += 1;
        self.aliases
    }

    fn name(&mut self, name: &str) {
        quote(&mut self.sql, self.dialect.quote(), name);
    }

    fn separated<T>(&mut self, separator: &str, list: &[T], mut each: impl FnMut(&mut Self, &T)) {
        for (i, item) in list.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(separator);
            }
            each(self, item);
        }
    }

    // Statements

    pub fn select(mut self, body: &Body, columns: &[Tree]) -> Result<Statement> {
        self.query(body, columns, false);
        self.finish()
    }

    pub fn count(mut self, body: &Body, columns: &[Tree]) -> Result<Statement> {
        let mut body = body.clone();
        if !body.sliced() {
            body.order.clear();
        }
        if body.sliced() || body.distinct || body.total || !body.group.is_empty() {
            self.sql.push_str("SELECT COUNT(*) FROM (");
            self.query(&body, columns, true);
            self.sql.push_str(") counted");
        } else {
            self.query(&body, &[Tree::new(Node::CountRows)], false);
        }
        self.finish()
    }

    pub fn exists(mut self, body: &Body) -> Result<Statement> {
        self.sql.push_str("SELECT EXISTS (");
        self.query(body, &[], false);
        self.sql.push(')');
        self.finish()
    }

    pub fn update(mut self, body: &Body, set: &[(&'static str, Tree)]) -> Result<Statement> {
        self.sql.push_str("UPDATE ");
        self.write_target(body)?;
        self.sql.push_str(" SET ");
        self.separated(", ", set, |r, (column, value)| {
            r.name(column);
            r.sql.push_str(" = ");
            r.node(value, false);
        });
        self.write_tail(body);
        self.finish()
    }

    pub fn delete(mut self, body: &Body) -> Result<Statement> {
        self.sql.push_str("DELETE FROM ");
        self.write_target(body)?;
        self.write_tail(body);
        self.finish()
    }

    fn write_target(&mut self, body: &Body) -> Result<()> {
        if body.filters.is_empty() && body.limit.is_none() && !body.everything {
            return Err(Error::Unfiltered);
        }
        self.problem = body.problem;
        if !body.joins.is_empty() || !body.group.is_empty() || body.distinct {
            self.problem = Some("only a query on one table can update or delete");
        }
        if body.offset > 0 || (body.limit.is_some() && !self.dialect.limited_writes()) {
            self.problem = Some("this database can't update or delete with `take` or `skip`");
        }
        let alias = self.alias();
        self.table(body.from.table, alias);
        // Never ready: these statements have no joins, so links become subqueries.
        let placed = Placed { source: body.from, alias, ready: false };
        self.scopes.push(Scope { tables: vec![placed], links: Vec::new() });
        Ok(())
    }

    fn write_tail(&mut self, body: &Body) {
        self.conditions(" WHERE ", &body.filters);
        if body.limit.is_some() {
            self.order(&body.order);
            self.slice(body);
        }
    }

    pub fn insert(
        mut self,
        table: &'static TableInfo,
        columns: &[&'static str],
        rows: &[Vec<Tree>],
        conflict: Option<&Conflict<'_>>,
        returning: Option<&'static str>,
    ) -> Result<Statement> {
        self.sql.push_str("INSERT INTO ");
        self.table_name(table);
        self.sql.push_str(" (");
        self.separated(", ", columns, |r, c| r.name(c));
        self.sql.push_str(") VALUES ");
        self.separated(", ", rows, |r, row| {
            r.sql.push('(');
            r.separated(", ", row, |r, value| r.node(value, false));
            r.sql.push(')');
        });
        if let Some(conflict) = conflict {
            self.sql.push(' ');
            self.dialect.conflict(&mut self.sql, conflict);
        }
        if let Some(column) = returning {
            self.sql.push_str(" RETURNING ");
            self.name(column);
        }
        self.finish()
    }

    // Queries

    /// A table's name, which may have a schema in front: `MDC.A_METER`.
    fn table_name(&mut self, table: &TableInfo) {
        for (i, part) in table.name.split('.').enumerate() {
            if i > 0 {
                self.sql.push('.');
            }
            self.name(part);
        }
    }

    fn table(&mut self, table: &TableInfo, alias: u32) {
        self.table_name(table);
        let _ = write!(self.sql, " t{alias}");
    }

    /// Without `columns` this writes `SELECT 1`. `named` gives each column a distinct
    /// name, which a query in `FROM` needs.
    fn query(&mut self, body: &Body, columns: &[Tree], named: bool) {
        self.problem = self.problem.or(body.problem);
        let mut scope = Scope::default();
        for source in body.sources() {
            if self.scopes.iter().any(|s| s.tables.iter().any(|t| t.source.id == source.id)) {
                self.problem = Some("a query contains a clone of itself; build the inner one anew");
            }
            scope.tables.push(Placed { source, alias: self.alias(), ready: false });
        }
        // Links are written as joins in FROM, so they must be known before it.
        let mut note = |source: Source| {
            if scope.tables.iter().any(|t| t.source.id == source.id) {
                add_links(&mut scope.links, source.id, source.path);
            }
        };
        columns.iter().for_each(|c| c.each_source(&mut note));
        body.each_source(&mut note);
        for link in &mut scope.links {
            self.aliases += 1;
            link.2 = self.aliases;
        }
        // The select list and everything after FROM can use every link.
        scope.tables.iter_mut().for_each(|t| t.ready = true);
        self.scopes.push(scope);

        self.sql.push_str(if body.distinct { "SELECT DISTINCT " } else { "SELECT " });
        if columns.is_empty() {
            self.sql.push('1');
        }
        for (i, column) in columns.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(", ");
            }
            self.node(column, true);
            if named {
                let _ = write!(self.sql, " AS c{i}");
            }
        }

        self.scope().tables.iter_mut().for_each(|t| t.ready = false);
        self.sql.push_str(" FROM ");
        self.place(0);
        for (i, join) in body.joins.iter().enumerate() {
            self.sql.push_str(if join.left { " LEFT JOIN " } else { " JOIN " });
            let alias = self.scope().tables[i + 1].alias;
            self.table(join.source.table, alias);
            self.sql.push_str(" ON ");
            self.node(&join.on, true);
            self.links(i + 1);
        }

        self.conditions(" WHERE ", &body.filters);
        if !body.group.is_empty() {
            self.sql.push_str(" GROUP BY ");
            self.separated(", ", &body.group, |r, key| r.node(key, true));
        }
        self.conditions(" HAVING ", &body.having);
        self.order(&body.order);
        self.slice(body);
        if body.locked {
            self.sql.push_str(" FOR UPDATE");
        }
        self.scopes.pop();
    }

    fn scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("a query is being written")
    }

    fn place(&mut self, index: usize) {
        let Placed { source, alias, .. } = self.scope().tables[index];
        self.table(source.table, alias);
        self.links(index);
    }

    /// Writes the links of one table as joins. They are outer joins, so following a link
    /// never removes a row.
    fn links(&mut self, index: usize) {
        self.scope().tables[index].ready = true;
        let source = self.scope().tables[index].source;
        let mut i = 0;
        while let Some(&(id, path, alias)) = self.scope().links.get(i) {
            i += 1;
            if id != source.id {
                continue;
            }
            self.sql.push_str(" LEFT JOIN ");
            self.table(path.link.table, alias);
            let _ = write!(self.sql, " ON t{alias}.");
            self.name(path.link.to);
            self.sql.push_str(" = ");
            self.column(source.before(path), path.link.from);
        }
    }

    fn conditions(&mut self, keyword: &str, list: &[Tree]) {
        if list.is_empty() {
            return;
        }
        self.sql.push_str(keyword);
        if let [only] = list {
            self.node(only, true);
        } else {
            self.separated(" AND ", list, |r, c| match &**c {
                Node::Any(_) => r.atom(c, true),
                _ => r.node(c, true),
            });
        }
    }

    fn order(&mut self, order: &[Sort]) {
        if order.is_empty() {
            return;
        }
        self.sql.push_str(" ORDER BY ");
        self.separated(", ", order, |r, sort| {
            let native = r.dialect.null_order() == NullOrder::Native;
            if let (Some(first), false) = (sort.nulls_first, native) {
                r.atom(&sort.by, true);
                r.sql.push_str(if first { " IS NOT NULL, " } else { " IS NULL, " });
            }
            r.node(&sort.by, true);
            if sort.descending {
                r.sql.push_str(" DESC");
            }
            if let (Some(first), true) = (sort.nulls_first, native) {
                r.sql.push_str(if first { " NULLS FIRST" } else { " NULLS LAST" });
            }
        });
    }

    fn slice(&mut self, body: &Body) {
        let number = |n: u64| Value::Int(i64::try_from(n).unwrap_or(i64::MAX));
        match body.limit {
            Some(limit) => {
                self.sql.push_str(" LIMIT ");
                // Not a parameter: a database can plan better for a limit it knows, and
                // programs use few different ones.
                let _ = write!(self.sql, "{}", limit.min(i64::MAX as u64));
            }
            None if body.offset > 0 => self.sql.push_str(self.dialect.unlimited()),
            None => {}
        }
        if body.offset > 0 {
            self.sql.push_str(" OFFSET ");
            self.param(number(body.offset), Kind::Int, false);
        }
    }

    // Expressions

    fn param(&mut self, value: Value, kind: Kind, typed: bool) {
        self.params.push(value);
        self.dialect.placeholder(&mut self.sql, self.params.len(), kind, typed);
    }

    fn column(&mut self, source: Source, name: &str) {
        let found = self.scopes.iter().rev().find_map(|scope| {
            let table = scope.tables.iter().find(|t| t.source.id == source.id)?;
            Some(match source.path {
                None => Some(table.alias),
                Some(path) if table.ready => scope
                    .links
                    .iter()
                    .find(|(id, p, _)| *id == source.id && std::ptr::eq(*p, path))
                    .map(|l| l.2),
                Some(_) => None,
            })
        });
        match (found, source.path) {
            (Some(Some(alias)), _) => {
                let _ = write!(self.sql, "t{alias}.");
                self.name(name);
            }
            // No join to use here: look the value up on its own.
            (Some(None), Some(path)) => {
                let Link { table, from, to } = path.link;
                let alias = self.alias();
                let _ = write!(self.sql, "(SELECT t{alias}.");
                self.name(name);
                self.sql.push_str(" FROM ");
                self.table(table, alias);
                let _ = write!(self.sql, " WHERE t{alias}.");
                self.name(to);
                self.sql.push_str(" = ");
                self.column(source.before(path), from);
                self.sql.push(')');
            }
            _ => {
                self.problem = Some("a query uses a column of a table that isn't part of it");
            }
        }
    }

    /// Writes an expression as an operand, in parentheses if it needs them.
    fn atom(&mut self, tree: &Tree, typed: bool) {
        let whole = match &**tree {
            Node::Column(..)
            | Node::Param(..)
            | Node::Bool(_)
            | Node::Exists(_)
            | Node::Scalar(_)
            | Node::Case(..)
            | Node::CountRows => true,
            Node::Function(f, _) => is_call(self.dialect.function(*f)),
            Node::Template(text, _) => is_call(text),
            _ => false,
        };
        if whole {
            self.node(tree, typed);
        } else {
            self.sql.push('(');
            self.node(tree, typed);
            self.sql.push(')');
        }
    }

    /// Two sides where one tells the database the type of the other.
    fn sides(&mut self, a: &Tree, operator: &str, b: &Tree) {
        let both = matches!((&**a, &**b), (Node::Param(..), Node::Param(..)));
        self.atom(a, both);
        self.sql.push_str(operator);
        self.atom(b, both);
    }

    fn node(&mut self, tree: &Tree, typed: bool) {
        match &**tree {
            Node::Column(source, name) => self.column(*source, name),
            Node::Param(value, kind) => {
                let this = std::sync::Arc::as_ptr(tree);
                let earlier = self.seen.iter().find(|(node, _)| *node == this).map(|s| s.1);
                if let (Some(index), true) = (earlier, self.dialect.numbered()) {
                    self.dialect.placeholder(&mut self.sql, index, *kind, typed);
                    return;
                }
                self.param(value.clone(), *kind, typed);
                if self.dialect.numbered() {
                    self.seen.push((this, self.params.len()));
                }
            }
            Node::Bool(value) => self.sql.push_str(if *value { "TRUE" } else { "FALSE" }),
            Node::Compare(operator, a, b) | Node::Math(operator, a, b) => {
                self.sides(a, operator, b)
            }
            Node::Like(a, b) => self.sides(a, " LIKE ", b),
            Node::All(list) => self.separated(" AND ", list, |r, n| match &**n {
                Node::Any(_) => r.atom(n, true),
                _ => r.node(n, true),
            }),
            Node::Any(list) => self.separated(" OR ", list, |r, n| r.node(n, true)),
            Node::Not(a) => {
                self.sql.push_str("NOT ");
                self.atom(a, true);
            }
            Node::IsNull(a) => {
                self.atom(a, true);
                self.sql.push_str(" IS NULL");
            }
            Node::IsNotNull(a) => {
                self.atom(a, true);
                self.sql.push_str(" IS NOT NULL");
            }
            Node::InList(a, list) => {
                self.atom(a, false);
                self.sql.push_str(" IN (");
                self.separated(", ", list, |r, n| r.node(n, false));
                // Lists are padded to a power of two, so that lists of many lengths
                // share few statements and the database can reuse their plans.
                if let Some(last) = list.last() {
                    for _ in list.len()..list.len().next_power_of_two() {
                        self.sql.push_str(", ");
                        self.node(last, false);
                    }
                }
                self.sql.push(')');
            }
            Node::InQuery(a, query) => {
                self.atom(a, false);
                self.sql.push_str(" IN ");
                self.nested(query);
            }
            Node::Exists(query) => {
                self.sql.push_str("EXISTS ");
                self.nested(query);
            }
            Node::Scalar(query) => self.nested(query),
            Node::Function(function, args) => self.template(self.dialect.function(*function), args),
            Node::Template(text, args) => self.template(text, args),
            Node::Case(branches, otherwise) => {
                self.sql.push_str("CASE");
                for (when, then) in branches {
                    self.sql.push_str(" WHEN ");
                    self.node(when, true);
                    self.sql.push_str(" THEN ");
                    self.node(then, true);
                }
                if let Some(otherwise) = otherwise {
                    self.sql.push_str(" ELSE ");
                    self.node(otherwise, true);
                }
                self.sql.push_str(" END");
            }
            Node::CountRows => self.sql.push_str("COUNT(*)"),
        }
    }

    fn nested(&mut self, query: &Subquery) {
        self.sql.push('(');
        self.query(&query.body, &query.columns, false);
        self.sql.push(')');
    }

    fn template(&mut self, text: &'static str, args: &[Tree]) {
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let (before, tail) = rest.split_at(start);
            self.sql.push_str(before);
            let argument = tail.find('}').and_then(|end| {
                let index: usize = tail[1..end].parse().ok()?;
                Some((end, args.get(index)?))
            });
            match argument {
                Some((end, tree)) => {
                    self.atom(tree, true);
                    rest = &tail[end + 1..];
                }
                None => {
                    self.sql.push('{');
                    rest = &tail[1..];
                }
            }
        }
        self.sql.push_str(rest);
    }
}

fn add_links(
    links: &mut Vec<(u64, &'static Path, u32)>,
    id: u64,
    path: Option<&'static Path>,
) {
    let Some(path) = path else { return };
    if links.iter().any(|(i, p, _)| *i == id && std::ptr::eq(*p, path)) {
        return;
    }
    add_links(links, id, path.parent);
    links.push((id, path, 0));
}

pub fn quote(sql: &mut String, mark: char, name: &str) {
    sql.push(mark);
    for c in name.chars() {
        if c == mark {
            sql.push(mark);
        }
        sql.push(c);
    }
    sql.push(mark);
}

/// Whether the text is one call such as `LOWER({0})`, which needs no parentheses.
fn is_call(text: &str) -> bool {
    let Some(open) = text.find('(') else { return false };
    if !text[..open].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return false;
    }
    let mut depth = 0;
    for (i, b) in text.bytes().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return i + 1 == text.len();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::is_call;

    #[test]
    fn calls() {
        assert!(is_call("LOWER({0})"));
        assert!(is_call("CAST(DATE({0}) AS DATETIME)"));
        assert!(!is_call("LOWER({0}) || LOWER({1})"));
        assert!(!is_call("{0} -> {1}"));
        assert!(!is_call("NOT ({0} <=> {1})"));
    }
}
