//! Turns a tree into SQL text and parameters.

use std::fmt::Write as _;

use crate::error::{Error, Result};
use crate::function::Function;
use crate::node::{Body, Cell, Link, Node, Path, Sort, Source, Subquery, Tree};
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

/// A database whose `INSERT`, `UPDATE` and `DELETE` can return the rows they wrote.
#[diagnostic::on_unimplemented(message = "`{Self}` can't return the rows it writes")]
pub trait Returning: Backend {}

/// A database where an upsert chooses the unique columns that tell whether a row exists.
/// Others look at every unique key.
#[diagnostic::on_unimplemented(message = "`{Self}` always looks at every unique key")]
pub trait ConflictTarget: Backend {}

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

    /// The largest number of parameters in one statement.
    fn max_params(&self) -> usize {
        65_535
    }

    /// Whether `LIKE` has `\` for escaping and compares text as `=` does. Otherwise the
    /// functions for searching text are used, also when the text is known.
    fn searches_with_like(&self) -> bool {
        true
    }

    /// Whether a list of values can be sent as one array, for `= ANY(...)`. Then lists of
    /// every length share one statement.
    fn lists_are_arrays(&self) -> bool {
        false
    }

    /// The SQL of a common function, with `{0}`, `{1}`, ... for the arguments. `kind` is
    /// the type of the first. For a parameter, `{=1}` leaves its type to the database, which
    /// takes it from the other arguments.
    fn function(&self, function: Function, kind: Kind) -> &'static str;

    fn null_order(&self) -> NullOrder;

    /// What to write for `skip` without `take`.
    fn unlimited(&self) -> &'static str {
        ""
    }

    /// How `take` works in an `UPDATE` or `DELETE`.
    fn limited_writes(&self) -> LimitedWrites;

    /// Whether `FOR UPDATE` exists. A database where only one transaction writes at a time
    /// doesn't need it.
    fn locks_rows(&self) -> bool {
        true
    }

    /// Whether `FOR UPDATE` can lock a table on the right of a `LEFT JOIN`.
    fn locks_outer_joins(&self) -> bool {
        true
    }

    /// How many of the `left` rows the next `INSERT` writes. With 1, the statement is
    /// prepared once and run for each row. `overwrites` says that existing rows are
    /// overwritten.
    fn rows_per_insert(&self, left: usize, overwrites: bool) -> usize;

    /// What follows the table in an insert that sets no column. It makes one row.
    fn default_row(&self) -> &'static str {
        " DEFAULT VALUES"
    }

    /// Whether the number after `LIMIT` is sent apart from the SQL, or is written in it.
    fn limits_are_params(&self) -> bool {
        true
    }

    /// Whether `RETURNING` knows the alias of the table, or only its name.
    fn returning_knows_alias(&self) -> bool {
        true
    }

    /// Whether `INSERT ... RETURNING` gives the generated key.
    fn returning(&self) -> bool {
        false
    }

    /// Whether overwriting needs to know which unique columns to look at.
    fn needs_conflict_target(&self) -> bool {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitedWrites {
    /// With `ORDER BY` and `LIMIT` of its own.
    Native,
    /// A query finds and locks the rows first, and the statement changes the ones with
    /// those keys.
    ByKey,
    /// The statement changes the rows whose keys are in a subquery.
    BySubquery,
}

/// What to do about rows that already exist.
#[derive(Debug)]
pub struct Conflict<'a> {
    /// The columns that tell whether a row exists.
    pub key: &'a [&'static str],
    /// Columns to overwrite. Empty means keep the existing row.
    pub update: &'a [&'static str],
    /// Leave out rows that clash with any unique columns, not only with `key`.
    pub any: bool,
}

struct Placed {
    source: Source,
    alias: u32,
    /// Its columns are written with the table's name instead of the alias.
    by_name: bool,
    /// The table and its links are already written, so links can be used as joins.
    ready: bool,
}

/// What goes in front of a column.
enum Qualifier {
    Alias(u32),
    Name(&'static str),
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
    seen: Vec<(*const Node, bool, usize)>,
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

    fn separated<I: IntoIterator>(
        &mut self,
        separator: &str,
        list: I,
        mut each: impl FnMut(&mut Self, I::Item),
    ) {
        for (i, item) in list.into_iter().enumerate() {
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

    pub fn update(
        mut self,
        body: &Body,
        set: &[(&'static str, Tree)],
        returning: &[Tree],
    ) -> Result<Statement> {
        let picked = self.pick(body);
        self.sql.push_str("UPDATE ");
        self.write_target(body)?;
        self.sql.push_str(" SET ");
        self.separated(", ", set, |r, (column, value)| {
            r.name(column);
            r.sql.push_str(" = ");
            r.node(value, false);
        });
        if picked {
            self.sql.push_str(" FROM picked");
        }
        self.write_tail(body, picked);
        self.returning(returning);
        self.finish()
    }

    pub fn delete(mut self, body: &Body, returning: &[Tree]) -> Result<Statement> {
        let picked = self.pick(body);
        self.sql.push_str("DELETE FROM ");
        self.write_target(body)?;
        if picked {
            self.sql.push_str(" USING picked");
        }
        self.write_tail(body, picked);
        self.returning(returning);
        self.finish()
    }

    /// With `take`, and where that isn't possible in the statement itself, writes the query
    /// that finds the rows.
    fn pick(&mut self, body: &Body) -> bool {
        if !body.sliced() || self.dialect.limited_writes() != LimitedWrites::ByKey {
            return false;
        }
        let keys = self.keys(body);
        // Locked, so that nobody changes them in between.
        let body = Body { locked: true, ..body.clone() };
        self.sql.push_str("WITH picked AS MATERIALIZED (");
        self.query(&body, &keys, true);
        self.sql.push_str(") ");
        true
    }

    /// The primary key, for finding the rows of a limited write.
    fn keys(&mut self, body: &Body) -> Vec<Tree> {
        let key = |name| Tree::new(Node::Column(body.from, name));
        let keys: Vec<_> = body.from.table.key().map(key).collect();
        if keys.is_empty() {
            self.problem = Some("`take` in an update or delete needs a table with a `#[key]`");
        }
        keys
    }

    fn write_target(&mut self, body: &Body) -> Result<()> {
        if body.filters.is_empty() && body.limit.is_none() && !body.everything {
            return Err(Error::Unfiltered);
        }
        self.problem = self.problem.or(body.problem);
        if !body.joins.is_empty() || !body.group.is_empty() || body.distinct {
            self.problem = Some("only a query on one table can update or delete");
        }
        if body.offset > 0 && self.dialect.limited_writes() == LimitedWrites::Native {
            self.problem = Some("this database can't update or delete with `skip`");
        }
        let alias = self.alias();
        self.table_name(body.from.table);
        // Some databases insist on `AS` here.
        let _ = write!(self.sql, " AS t{alias}");
        // Never ready: these statements have no joins, so links become subqueries.
        let placed = Placed { source: body.from, alias, by_name: false, ready: false };
        self.scopes.push(Scope { tables: vec![placed], links: Vec::new() });
        Ok(())
    }

    fn write_tail(&mut self, body: &Body, picked: bool) {
        if picked {
            self.sql.push_str(" WHERE ");
            for (i, key) in body.from.table.key().enumerate() {
                self.sql.push_str(if i > 0 { " AND " } else { "" });
                self.column(body.from, key);
                let _ = write!(self.sql, " = picked.c{i}");
            }
            return;
        }
        if body.sliced() && self.dialect.limited_writes() == LimitedWrites::BySubquery {
            self.sql.push_str(" WHERE (");
            let keys = self.keys(body);
            self.separated(", ", &keys, |r, key| r.node(key, true));
            self.sql.push_str(") IN (");
            // Its tables get aliases of their own, so the scope outside isn't in the way.
            let outer = std::mem::take(&mut self.scopes);
            self.query(body, &keys, false);
            self.scopes = outer;
            self.sql.push(')');
            return;
        }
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
        rows: impl IntoIterator<Item = Vec<Cell>>,
        conflict: Option<&Conflict<'_>>,
        returning: Option<(Source, &[Tree])>,
    ) -> Result<Statement> {
        self.sql.push_str("INSERT INTO ");
        self.table_name(table);
        if returning.is_some() {
            let alias = self.alias();
            let _ = write!(self.sql, " AS t{alias}");
        }
        if columns.is_empty() {
            // One row, which has nothing to write.
            rows.into_iter().for_each(drop);
            self.sql.push_str(self.dialect.default_row());
        } else {
            self.sql.push_str(" (");
            self.separated(", ", columns, |r, c| r.name(c));
            self.sql.push_str(") VALUES ");
            self.separated(", ", rows, |r, row| {
                r.sql.push('(');
                r.separated(", ", row, |r, cell| match cell {
                    // Each is written once, so there is no need to remember it.
                    Cell::Value(value, kind) => r.param(value, kind, false),
                    Cell::Computed(tree) => r.node(&tree, false),
                });
                r.sql.push(')');
            });
        }
        if let Some(conflict) = conflict {
            self.sql.push(' ');
            self.dialect.conflict(&mut self.sql, conflict);
        }
        if let Some((source, columns)) = returning {
            let placed = Placed { source, alias: 1, by_name: false, ready: false };
            self.scopes.push(Scope { tables: vec![placed], links: Vec::new() });
            self.returning(columns);
        }
        self.finish()
    }

    fn returning(&mut self, columns: &[Tree]) {
        if !columns.is_empty() {
            if !self.dialect.returning_knows_alias() {
                self.scope().tables.iter_mut().for_each(|t| t.by_name = true);
            }
            self.sql.push_str(" RETURNING ");
            self.separated(", ", columns, |r, column| r.node(column, true));
        }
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
            scope.tables.push(Placed { source, alias: self.alias(), by_name: false, ready: false });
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
        if body.locked && self.dialect.locks_rows() {
            self.sql.push_str(" FOR UPDATE");
            let links = !self.scope().links.is_empty();
            let outer = links || body.joins.iter().any(|j| j.left);
            if outer && !self.dialect.locks_outer_joins() {
                self.sql.push_str(" OF ");
                let inner = body.joins.iter().map(|j| !j.left);
                let inner: Vec<_> = std::iter::once(true).chain(inner).collect();
                let tables = self.scope().tables.iter().zip(inner);
                let locked: Vec<_> = tables.filter(|(_, l)| *l).map(|(t, _)| t.alias).collect();
                self.separated(", ", &locked, |r, alias| {
                    let _ = write!(r.sql, "t{alias}");
                });
            }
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
            self.all(list);
        }
    }

    /// Several conditions that must all be true.
    fn all(&mut self, list: &[Tree]) {
        self.separated(" AND ", list, |r, n| match &**n {
            // Handwritten SQL may have an `OR` in it too.
            Node::Any(_) | Node::Template(..) => r.atom(n, true),
            _ => r.node(n, true),
        });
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
        let largest = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        match body.limit {
            Some(limit) => {
                self.sql.push_str(" LIMIT ");
                if self.dialect.limits_are_params() {
                    self.param(Value::Int(largest(limit)), Kind::Int, false);
                } else {
                    let _ = write!(self.sql, "{}", largest(limit));
                }
            }
            None if body.offset > 0 => self.sql.push_str(self.dialect.unlimited()),
            None => {}
        }
        if body.offset > 0 {
            self.sql.push_str(" OFFSET ");
            self.param(Value::Int(largest(body.offset)), Kind::Int, false);
        }
    }

    // Expressions

    fn param(&mut self, value: Value, kind: Kind, typed: bool) {
        self.params.push(value);
        self.dialect.placeholder(&mut self.sql, self.params.len(), kind, typed);
    }

    /// Writes the parameter that belongs to a node, by its first number if it was written
    /// before. Databases compare expressions by their text, for example in `SELECT` and
    /// `GROUP BY`, so the same one must look the same. A number whose type was left open
    /// isn't repeated where the type is written, as one number can't have two types.
    fn shared(&mut self, tree: &Tree, kind: Kind, typed: bool, value: impl FnOnce() -> Value) {
        if !self.dialect.numbered() {
            return self.param(value(), kind, typed);
        }
        let this = std::sync::Arc::as_ptr(tree);
        let earlier = self.seen.iter().find(|(node, t, _)| *node == this && *t == typed);
        if let Some(&(_, _, index)) = earlier {
            self.dialect.placeholder(&mut self.sql, index, kind, typed);
            return;
        }
        self.param(value(), kind, typed);
        self.seen.push((this, typed, self.params.len()));
    }

    fn column(&mut self, source: Source, name: &str) {
        let found = self.scopes.iter().rev().find_map(|scope| {
            let table = scope.tables.iter().find(|t| t.source.id == source.id)?;
            Some(match source.path {
                None if table.by_name => Some(Qualifier::Name(table.source.table.name)),
                None => Some(Qualifier::Alias(table.alias)),
                Some(path) if table.ready => scope
                    .links
                    .iter()
                    .find(|(id, p, _)| *id == source.id && std::ptr::eq(*p, path))
                    .map(|l| Qualifier::Alias(l.2)),
                Some(_) => None,
            })
        });
        match (found, source.path) {
            (Some(Some(qualifier)), _) => {
                match qualifier {
                    Qualifier::Alias(alias) => {
                        let _ = write!(self.sql, "t{alias}");
                    }
                    // Without the schema in front.
                    Qualifier::Name(table) => {
                        self.name(table.rsplit('.').next().unwrap_or(table));
                    }
                }
                self.sql.push('.');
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
            Node::Function(f, kind, _) => is_call(self.dialect.function(*f, *kind)),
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
            Node::Param(value, kind) => self.shared(tree, *kind, typed, || value.clone()),
            Node::Bool(value) => self.sql.push_str(if *value { "TRUE" } else { "FALSE" }),
            Node::Compare(operator, a, b) | Node::Math(operator, a, b) => {
                self.sides(a, operator, b)
            }
            Node::All(list) => self.all(list),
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
                if self.dialect.lists_are_arrays()
                    && let Some(kind) = array_of(list)
                {
                    // Only another parameter leaves the type of the list open.
                    self.atom(a, matches!(**a, Node::Param(..)));
                    self.sql.push_str(" = ANY(");
                    self.shared(tree, kind, false, || {
                        Value::Array(list.iter().filter_map(param_value).cloned().collect())
                    });
                    self.sql.push(')');
                    return;
                }
                self.atom(a, false);
                self.sql.push_str(" IN (");
                self.separated(", ", list, |r, n| r.node(n, false));
                // Lists are padded to a power of two, so that lists of many lengths
                // share few statements and the database can reuse their plans. Long ones
                // aren't, as they could then have more values than the database takes.
                let padded = list.len().next_power_of_two();
                if let Some(last) = list.last()
                    && padded <= self.dialect.max_params() / 4
                {
                    for _ in list.len()..padded {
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
            Node::Function(function, kind, args) => {
                self.template(self.dialect.function(*function, *kind), args);
            }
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
                let open = tail[1..end].strip_prefix('=');
                let index: usize = open.unwrap_or(&tail[1..end]).parse().ok()?;
                Some((end, args.get(index)?, open.is_none()))
            });
            match argument {
                Some((end, tree, typed)) => {
                    self.atom(tree, typed);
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

fn param_value(tree: &Tree) -> Option<&Value> {
    match &**tree {
        Node::Param(value, _) => Some(value),
        _ => None,
    }
}

/// The kind of the values in a list that can be sent as an array. Arrays of arrays would
/// become one array with more dimensions.
fn array_of(list: &[Tree]) -> Option<Kind> {
    let simple =
        |tree: &Tree| matches!(**tree, Node::Param(_, kind) if !matches!(kind, Kind::Array(_)));
    match &**list.first()? {
        Node::Param(_, kind) if list.iter().all(simple) => Some(*kind),
        _ => None,
    }
}

fn add_links(links: &mut Vec<(u64, &'static Path, u32)>, id: u64, path: Option<&'static Path>) {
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
    let Some(open) = text.find('(') else {
        return false;
    };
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
