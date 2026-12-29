//! Turns a tree into SQL text and parameters.

use std::fmt::Write as _;

use crate::error::{Error, Result};
use crate::function::Function;
use crate::node::{Body, Cell, Link, Node, Path, Sort, Source, Subquery, Tree};
use crate::table::TableInfo;
use crate::task::{Output, Statement};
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

    /// Writes the name of a table or column.
    fn name(&self, sql: &mut String, name: &str) {
        quote(sql, self.quote(), name);
    }

    /// Whether a condition is a value like any other. Otherwise `WHERE` only takes conditions,
    /// a result or a column only takes values, and truth is kept as 1 and 0. In the text of a
    /// function, `{?0}` is an argument that has to be a condition.
    fn has_booleans(&self) -> bool {
        true
    }

    /// What follows a `SELECT` without a table.
    fn no_table(&self) -> &'static str {
        ""
    }

    /// How `take` and `skip` are written.
    fn slices(&self) -> Slices {
        Slices::Limit
    }

    /// Writes a parameter. `index` starts at 1. `typed` is false where the database can
    /// tell the type from the other side of a comparison.
    fn placeholder(&self, sql: &mut String, index: usize, kind: Kind, typed: bool);

    /// Whether one numbered parameter can be written in several places.
    fn numbered(&self) -> bool {
        false
    }

    /// Whether an empty text isn't the same as NULL. Otherwise it can't be stored or compared, as
    /// `Some("")` would come back as `None`, and `== ""` would find nothing.
    fn keeps_empty_text(&self) -> bool {
        true
    }

    /// The largest number of parameters in one statement.
    fn max_params(&self) -> usize {
        65_535
    }

    /// Whether `LIKE` has a way to escape and compares text as `=` does. Otherwise the
    /// functions for searching text are used, also when the text is known.
    fn searches_with_like(&self) -> bool {
        true
    }

    /// Whether `LIKE` minds spaces at the end of the text it looks at. Otherwise the function
    /// for the end of a text is used.
    fn like_minds_spaces(&self) -> bool {
        true
    }

    /// Writes a character of a text into a pattern for `LIKE`, where it means itself.
    fn escape_like(&self, pattern: &mut String, c: char) {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }

    /// What follows a pattern for `LIKE`, where `\` has to be chosen for escaping.
    fn like_escape(&self) -> &'static str {
        ""
    }

    /// The largest number of values in one `IN (...)`. Longer lists are written as several.
    fn max_list(&self) -> usize {
        usize::MAX
    }

    /// Whether a list of this many values is sent as one array. Then lists of every length
    /// share one statement.
    fn lists_are_arrays(&self, length: usize, kind: Kind) -> bool {
        let _ = (length, kind);
        false
    }

    /// Divides the values of such a list into arrays whose values fit one type together.
    fn split_array(&self, _kind: Kind, values: Vec<Value>) -> Vec<Vec<Value>> {
        vec![values]
    }

    /// Writes a condition for several arrays of one list together, with the number and the values of
    /// each, after the value to look for. Otherwise each gets a condition of its own.
    fn in_arrays(&self, sql: &mut String, kind: Kind, arrays: &[(usize, &[Value])]) -> bool {
        let _ = (sql, kind, arrays);
        false
    }

    /// Writes what follows a value to look for it in an array, the parameter at `index`.
    fn in_array(&self, sql: &mut String, index: usize, kind: Kind, _values: &[Value]) {
        sql.push_str(" = ANY(");
        self.placeholder(sql, index, kind, false);
        sql.push(')');
    }

    /// Whether the rows of an insert are sent as one array of arrays.
    fn rows_are_arrays(&self) -> bool {
        false
    }

    /// Writes the query that makes rows of such an array, the parameter at `index`. Each
    /// column has one of the `kinds`.
    fn array_rows(&self, sql: &mut String, index: usize, kinds: &[Kind]) {
        let _ = (sql, index, kinds);
    }

    /// Whether `VALUES` gives each column one type for all rows, which can have too few places
    /// for the decimal number of one.
    fn rows_share_types(&self) -> bool {
        false
    }

    /// Whether a key of `GROUP BY` can have a query in it.
    fn groups_queries(&self) -> bool {
        true
    }

    /// Whether an aggregate can.
    fn aggregates_queries(&self) -> bool {
        self.groups_queries()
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

    /// What stands between a table and its alias in an `UPDATE` or `DELETE`.
    fn write_alias(&self) -> &'static str {
        " AS "
    }

    /// Whether these are written `UPDATE t1 SET ... FROM table AS t1` and
    /// `DELETE t1 FROM table AS t1`.
    fn writes_from(&self) -> bool {
        false
    }

    /// Whether `FOR UPDATE` exists. A database where only one transaction writes at a time
    /// doesn't need it.
    fn locks_rows(&self) -> bool {
        true
    }

    /// What locks the rows of a table when it stands after its alias, for a database without
    /// `FOR UPDATE`.
    fn lock_hint(&self) -> Option<&'static str> {
        None
    }

    /// Whether `FOR UPDATE` works together with `take` and `skip`. Otherwise a subquery chooses the
    /// rows, by their keys.
    fn locks_slices(&self) -> bool {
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

    /// What follows the table in an insert that sets no column. It makes one row. `{0}` stands
    /// for the name of its first column.
    fn default_row(&self) -> &'static str {
        " DEFAULT VALUES"
    }

    /// Whether the number after `LIMIT` is sent apart from the SQL, or is written in it.
    fn limits_are_params(&self) -> bool {
        true
    }

    /// How a write says what it returns.
    fn returned(&self) -> Returned {
        Returned::Returning
    }

    /// Whether `RETURNING` knows the alias of the table, or only its name.
    fn returning_knows_alias(&self) -> bool {
        true
    }

    /// Whether `INSERT ... RETURNING` gives the generated key.
    fn returning(&self) -> bool {
        false
    }

    /// What stands between a table and its alias in an `INSERT` that returns something.
    fn insert_alias(&self) -> &'static str {
        " AS "
    }

    /// Whether overwriting needs to know which unique columns to look at.
    fn needs_conflict_target(&self) -> bool {
        false
    }

    /// What stands before and after an insert of one row that is left out if it exists, for a
    /// database that finds that out by the error.
    fn leaves_out(&self) -> Option<[&'static str; 2]> {
        None
    }

    /// Counts rows.
    fn count_rows(&self) -> &'static str {
        "COUNT(*)"
    }

    /// How rows that may exist are written, for a database that has `MERGE` for it.
    fn merge(&self) -> Option<Merge> {
        None
    }

    /// When a unique key has no room for another row with NULLs. A `MERGE` finds the row that is
    /// there then.
    fn nulls_clash(&self) -> NullsClash {
        NullsClash::Never
    }

    /// Writes what happens when an inserted row already exists. Not used with `merge`.
    fn conflict(&self, sql: &mut String, conflict: &Conflict<'_>) {
        let _ = (sql, conflict);
    }
}

impl dyn Dialect {
    /// Which columns of a key are NULL in a new row, where a `MERGE` has to be written for that.
    /// `None` if it doesn't, or if only the database will know.
    pub(crate) fn nulls_of_key(
        &self,
        key: &[&'static str],
        columns: &[&'static str],
        row: &[Cell],
    ) -> Option<Vec<bool>> {
        if self.merge().is_none() || self.nulls_clash() != NullsClash::BesideValues {
            return None;
        }
        let cell = |name: &&str| Some(&row[columns.iter().position(|c| c == name)?]);
        let is_null = |name| match cell(name)? {
            Cell::Value(value, _) => Some(matches!(value, Value::Null)),
            Cell::Computed(_) => None,
        };
        key.iter().map(is_null).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slices {
    /// `LIMIT 10 OFFSET 20`
    Limit,
    /// `OFFSET 20 ROWS FETCH NEXT 10 ROWS ONLY`. A database that `needs_order` only takes it
    /// after an `ORDER BY` and with both parts, and has `TOP (10)` for the first rows.
    Fetch { needs_order: bool },
    /// `WHERE ROWNUM <= 10`, for Oracle before 12.1. It numbers rows before they are sorted, so a
    /// sorted query stands in another one. That one can't use columns from further outside.
    Rownum,
}

/// How a write says what it returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returned {
    /// `RETURNING` at the end.
    Returning,
    /// `RETURNING id INTO :1` at the end. It fills parameters instead of making rows, and
    /// [`Statement::into`] has their types.
    Into,
    /// `OUTPUT INSERTED.id` before the rows or the condition. It can't have queries.
    Output,
}

/// The parts of a `MERGE` that databases write in their own way.
#[derive(Clone, Copy, Debug)]
pub struct Merge {
    /// After the table's name.
    pub hint: &'static str,
    pub end: &'static str,
}

/// Whether two rows with NULL in the same column of a unique key are too many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullsClash {
    Never,
    /// NULL is a value like others.
    Always,
    /// Only if another column of the key has a value, and it is the same in both.
    BesideValues,
}

/// The operator of [`Dialect::searches_with_like`].
pub(crate) const LIKE: &str = " LIKE ";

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
    /// The statement changes the rows of a query in its `FROM`. This needs `writes_from`.
    InQuery,
    /// The same, and it checks the filters again itself. Where the subquery sees an older moment
    /// than the change does, two transactions could find the same row otherwise.
    ByCheckedSubquery,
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
    called: Called,
    /// The table and its links are already written, so links can be used as joins.
    ready: bool,
}

/// What goes in front of a table's own columns.
#[derive(Clone, Copy)]
enum Called {
    Alias,
    /// The table's name.
    Name,
    /// `INSERTED` or `DELETED`.
    Word(&'static str),
}

enum Qualifier {
    Alias(u32),
    Name(&'static str),
    Word(&'static str),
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
    kinds: Vec<Kind>,
    output: Option<Output>,
    into: Vec<Kind>,
    scopes: Vec<Scope>,
    aliases: u32,
    /// Trees made while writing. They stay until the end, because `seen` knows a parameter by its
    /// address.
    made: Vec<Tree>,
    /// Parameters already written, for databases that can repeat a number.
    seen: Vec<(*const Node, bool, usize)>,
    /// The parameters that belong to a whole list, and whether they are arrays. One list can be
    /// written both ways.
    lists: Vec<(*const Node, bool, std::ops::Range<usize>)>,
    /// What the rows are grouped by, while writing what comes after that.
    grouped: Vec<*const Node>,
    /// Why there can't be a query where something is being written.
    no_query: Option<&'static str>,
    /// What follows each table of the query being written.
    hint: &'static str,
    /// The next query is about the value of its first row.
    first: bool,
    problem: Option<&'static str>,
}

impl Renderer {
    pub fn new(dialect: &'static dyn Dialect) -> Self {
        Renderer {
            dialect,
            sql: String::with_capacity(256),
            params: Vec::new(),
            kinds: Vec::new(),
            output: None,
            into: Vec::new(),
            scopes: Vec::new(),
            aliases: 0,
            made: Vec::new(),
            seen: Vec::new(),
            lists: Vec::new(),
            grouped: Vec::new(),
            no_query: None,
            hint: "",
            first: false,
            problem: None,
        }
    }

    fn finish(self) -> Result<Statement> {
        match self.problem {
            Some(problem) => Err(Error::Unsupported(problem.to_owned())),
            None => Ok(Statement {
                kinds: self.kinds,
                output: self.output,
                into: self.into,
                ..Statement::new(self.sql, self.params)
            }),
        }
    }

    fn alias(&mut self) -> u32 {
        self.aliases += 1;
        self.aliases
    }

    fn name(&mut self, name: &str) {
        self.dialect.name(&mut self.sql, name);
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
        if body.sliced() || body.distinct || body.total || !body.group.is_empty() {
            let count = self.dialect.count_rows();
            let _ = write!(self.sql, "SELECT {count} FROM (");
            self.unordered(body, columns, true);
            self.sql.push_str(") counted");
        } else {
            self.unordered(body, &[Tree::new(Node::CountRows)], false);
        }
        self.finish()
    }

    pub fn exists(mut self, body: &Body) -> Result<Statement> {
        let booleans = self.dialect.has_booleans();
        self.sql.push_str(if booleans { "SELECT EXISTS (" } else { "SELECT CASE WHEN EXISTS (" });
        self.unordered(body, &[], false);
        self.sql.push_str(if booleans { ")" } else { ") THEN 1 ELSE 0 END" });
        self.sql.push_str(self.dialect.no_table());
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
        let table = self.write_target(body, "")?;
        self.sql.push_str(" SET ");
        self.separated(", ", set, |r, (column, value)| {
            r.not_empty(value);
            r.name(column);
            r.sql.push_str(" = ");
            r.node(value, false);
        });
        self.output("INSERTED", returning);
        self.sql.push_str(&table);
        if picked {
            self.sql.push_str(" FROM picked");
        }
        self.write_tail(body, picked);
        self.returning(returning);
        self.finish()
    }

    pub fn delete(mut self, body: &Body, returning: &[Tree]) -> Result<Statement> {
        let picked = self.pick(body);
        self.sql.push_str("DELETE ");
        let table = self.write_target(body, "FROM ")?;
        self.output("DELETED", returning);
        self.sql.push_str(&table);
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

    /// Writes the condition that a row is among the ones a sliced query finds.
    fn chosen(&mut self, body: &Body) {
        self.sql.push('(');
        let keys = self.keys(body);
        self.separated(", ", &keys, |r, key| r.node(key, true));
        self.sql.push_str(") IN (");
        // Its tables get aliases of their own, so the scope outside isn't in the way.
        let outer = std::mem::take(&mut self.scopes);
        self.query(&Body { locked: false, ..body.clone() }, &keys, false);
        self.scopes = outer;
        self.sql.push(')');
    }

    /// The same after the filters, which are true for these rows anyway, unless somebody changed
    /// them since.
    fn checked(&mut self, body: &Body) {
        self.sql.push_str(" WHERE ");
        if !body.filters.is_empty() {
            self.all(&body.filters);
            self.sql.push_str(" AND ");
        }
        self.chosen(body);
    }

    /// The primary key, for finding the rows of a limited write.
    fn keys(&mut self, body: &Body) -> Vec<Tree> {
        let key = |name| Tree::new(Node::Column(body.from, name));
        let keys: Vec<_> = body.from.table.key().map(key).collect();
        if keys.is_empty() {
            self.problem = Some(
                "`take` in an update, a delete or with `for_update` needs a table with a `#[key]`",
            );
        }
        keys
    }

    /// Writes the table to change, with `before` in front. Returns what has to follow the
    /// changes.
    fn write_target(&mut self, body: &Body, before: &str) -> Result<String> {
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
        let start = self.sql.len();
        if body.sliced() && self.dialect.limited_writes() == LimitedWrites::InQuery {
            self.sql.push('(');
            self.rows_to_change(body);
            self.sql.push(')');
        } else {
            self.table_name(body.from.table);
        }
        // Some databases insist on `AS` here, and one refuses it.
        let _ = write!(self.sql, "{}t{alias}", self.dialect.write_alias());
        let table = self.sql.split_off(start);
        let later = if self.dialect.writes_from() {
            let _ = write!(self.sql, "t{alias}");
            format!(" FROM {table}")
        } else {
            self.sql.push_str(before);
            self.sql.push_str(&table);
            String::new()
        };
        // Never ready: these statements have no joins, so links become subqueries.
        let placed = Placed { source: body.from, alias, called: Called::Alias, ready: false };
        self.scopes.push(Scope { tables: vec![placed], links: Vec::new() });
        Ok(later)
    }

    /// The rows that a limited write changes. Links are subqueries here, because only the rows
    /// of a query on one table can be changed.
    fn rows_to_change(&mut self, body: &Body) {
        let alias = self.alias();
        let placed = Placed { source: body.from, alias, called: Called::Alias, ready: false };
        self.scopes.push(Scope { tables: vec![placed], links: Vec::new() });
        self.sql.push_str("SELECT ");
        self.top(body);
        let _ = write!(self.sql, "t{alias}.* FROM ");
        self.table(body.from.table, alias);
        self.conditions(" WHERE ", &body.filters);
        self.order(&body.order);
        self.slice(body);
        self.scopes.pop();
    }

    fn write_tail(&mut self, body: &Body, picked: bool) {
        if body.sliced() && self.dialect.limited_writes() == LimitedWrites::InQuery {
            return;
        }
        if picked {
            self.sql.push_str(" WHERE ");
            for (i, key) in body.from.table.key().enumerate() {
                self.sql.push_str(if i > 0 { " AND " } else { "" });
                self.column(body.from, key);
                let _ = write!(self.sql, " = picked.c{i}");
            }
            return;
        }
        match self.dialect.limited_writes() {
            LimitedWrites::BySubquery if body.sliced() => {
                self.sql.push_str(" WHERE ");
                return self.chosen(body);
            }
            LimitedWrites::ByCheckedSubquery if body.sliced() => return self.checked(body),
            _ => {}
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
        let around = self.dialect.leaves_out().filter(|_| conflict.is_some_and(|c| c.any));
        if let (Some(conflict), Some(merge), None) = (conflict, self.dialect.merge(), around) {
            let missing = conflict.key.iter().find(|key| !columns.contains(key));
            let missing = missing.and_then(|key| table.columns.iter().find(|c| c.name == *key));
            match missing {
                None if conflict.key.is_empty() => {}
                // Nobody has the key that the database will make, so the row can't exist yet.
                Some(key) if key.generated => {}
                Some(key) => {
                    let name = key.name;
                    let message = format!(
                        "`{name}` tells whether the row exists, so it has to be set here, also if \
                         the database has a default for it"
                    );
                    return Err(Error::Unsupported(message));
                }
                None => {
                    if returning.is_some() {
                        self.problem = Some("this database can't return rows from `or_ignore`");
                    }
                    return self.merge(table, columns, rows, conflict, merge);
                }
            }
        }
        let conflict = conflict.filter(|_| self.dialect.merge().is_none() && around.is_none());
        self.sql.push_str(around.map_or("", |[before, _]| before));
        self.sql.push_str("INSERT INTO ");
        self.table_name(table);
        if returning.is_some() {
            let alias = self.alias();
            if self.dialect.returned() != Returned::Output {
                let _ = write!(self.sql, "{}t{alias}", self.dialect.insert_alias());
            }
        }
        if !columns.is_empty() {
            self.sql.push_str(" (");
            self.separated(", ", columns, |r, c| r.name(c));
            self.sql.push(')');
        }
        if let Some((source, columns)) = returning {
            let placed = Placed { source, alias: 1, called: Called::Alias, ready: false };
            self.scopes.push(Scope { tables: vec![placed], links: Vec::new() });
            self.output("INSERTED", columns);
        }
        if columns.is_empty() {
            // One row, which has nothing to write.
            rows.into_iter().for_each(drop);
            match self.dialect.default_row().split_once("{0}") {
                Some((before, after)) => {
                    self.sql.push_str(before);
                    self.name(table.columns.first().map_or("", |c| c.name));
                    self.sql.push_str(after);
                }
                None => self.sql.push_str(self.dialect.default_row()),
            }
        } else {
            self.rows(rows.into_iter().collect());
        }
        if let Some(conflict) = conflict {
            self.sql.push(' ');
            self.dialect.conflict(&mut self.sql, conflict);
        }
        if let Some((_, columns)) = returning {
            self.returning(columns);
        }
        self.sql.push_str(around.map_or("", |[_, after]| after));
        self.finish()
    }

    fn rows(&mut self, rows: Vec<Vec<Cell>>) {
        if rows.len() > 1 && self.dialect.rows_are_arrays() && !any_computed(&rows) {
            let mut kinds = Vec::new();
            let rows = rows.into_iter().map(|row| {
                // They are the same in every row.
                kinds.clear();
                let values = row.into_iter().map(|cell| match cell {
                    Cell::Value(value, kind) => {
                        kinds.push(kind);
                        value
                    }
                    Cell::Computed(_) => unreachable!("it was checked above"),
                });
                Value::Array(values.collect())
            });
            let rows = Value::Array(rows.collect());
            self.params.push(rows);
            self.kinds.push(Kind::Json);
            self.sql.push(' ');
            self.dialect.array_rows(&mut self.sql, self.params.len(), &kinds);
            return;
        }
        let share = rows.len() > 1 && self.dialect.rows_share_types();
        self.sql.push_str(" VALUES ");
        self.separated(", ", rows, |r, row| {
            r.sql.push('(');
            r.separated(", ", row, |r, cell| match cell {
                // As text, it has as many places as it needs. The column reads it.
                Cell::Value(value, Kind::Decimal) if share => {
                    let value = match value {
                        Value::Decimal(text) => Value::Text(text),
                        other => other,
                    };
                    r.param(value, Kind::Text, false);
                }
                // Each is written once, so there is no need to remember it.
                Cell::Value(value, kind) => r.param(value, kind, false),
                Cell::Computed(tree) => {
                    r.not_empty(&tree);
                    r.node(&tree, false);
                }
            });
            r.sql.push(')');
        });
    }

    /// Inserts rows, or changes or keeps the ones that exist.
    fn merge(
        mut self,
        table: &'static TableInfo,
        columns: &[&'static str],
        rows: impl IntoIterator<Item = Vec<Cell>>,
        conflict: &Conflict<'_>,
        merge: Merge,
    ) -> Result<Statement> {
        let rows: Vec<_> = rows.into_iter().collect();
        let first = rows.first().filter(|_| rows.len() == 1);
        let nulls = first.and_then(|row| self.dialect.nulls_of_key(conflict.key, columns, row));
        self.sql.push_str("MERGE INTO ");
        self.table_name(table);
        self.sql.push_str(merge.hint);
        self.sql.push_str(" t1 USING (");
        self.separated(" UNION ALL ", rows, |r, row| {
            r.sql.push_str("SELECT ");
            r.separated(", ", row.into_iter().zip(columns), |r, (cell, column)| {
                match cell {
                    Cell::Value(value, kind) => r.param(value, kind, true),
                    Cell::Computed(tree) => {
                        r.not_empty(&tree);
                        r.node(&tree, true);
                    }
                }
                r.sql.push_str(" AS ");
                r.name(column);
            });
            r.sql.push_str(r.dialect.no_table());
        });
        self.sql.push_str(") n ON (");
        let new = |r: &mut Self, column: &&str| {
            r.sql.push_str("n.");
            r.name(column);
        };
        match nulls {
            // Exactly the kind of row that this one is, so that an index of the key can be used.
            Some(nulls) if nulls.iter().all(|null| *null) => self.sql.push_str("1 = 0"),
            Some(nulls) => {
                self.separated(" AND ", conflict.key.iter().zip(&nulls), |r, (column, null)| {
                    r.sql.push_str("t1.");
                    r.name(column);
                    r.sql.push_str(if *null { " IS NULL" } else { " = " });
                    if !null {
                        new(r, column);
                    }
                });
            }
            None => {
                let nullable = |name| table.columns.iter().any(|c| c.name == name && c.nullable);
                self.same_key(conflict.key, nullable);
            }
        }
        self.sql.push(')');
        if !conflict.update.is_empty() {
            self.sql.push_str(" WHEN MATCHED THEN UPDATE SET ");
            self.separated(", ", conflict.update, |r, column| {
                r.name(column);
                r.sql.push_str(" = ");
                new(r, column);
            });
        }
        self.sql.push_str(" WHEN NOT MATCHED THEN INSERT (");
        self.separated(", ", columns, |r, column| r.name(column));
        self.sql.push_str(") VALUES (");
        self.separated(", ", columns, new);
        self.sql.push(')');
        self.sql.push_str(merge.end);
        self.finish()
    }

    /// Writes the condition that an existing row, `t1`, has the key of the new one, `n`.
    fn same_key(&mut self, key: &[&'static str], nullable: impl Fn(&'static str) -> bool) {
        let new = |r: &mut Self, column: &str| {
            r.sql.push_str("n.");
            r.name(column);
        };
        let clash = match self.dialect.nulls_clash() {
            NullsClash::Never => false,
            NullsClash::Always => true,
            NullsClash::BesideValues => key.len() > 1,
        };
        self.separated(" AND ", key, |r, column| {
            let clash = clash && nullable(column);
            r.sql.push_str(if clash { "(t1." } else { "t1." });
            r.name(column);
            r.sql.push_str(" = ");
            new(r, column);
            if clash {
                r.sql.push_str(" OR t1.");
                r.name(column);
                r.sql.push_str(" IS NULL AND ");
                new(r, column);
                r.sql.push_str(" IS NULL)");
            }
        });
        let beside_values = self.dialect.nulls_clash() == NullsClash::BesideValues;
        if clash && beside_values && key.iter().copied().all(nullable) {
            self.sql.push_str(" AND (");
            self.separated(" OR ", key, |r, column| {
                new(r, column);
                r.sql.push_str(" IS NOT NULL");
            });
            self.sql.push(')');
        }
    }

    /// Writes what `INSERTED` or `DELETED` has of each row, where the database wants that
    /// instead of `RETURNING`.
    fn output(&mut self, rows: &'static str, columns: &[Tree]) {
        if columns.is_empty() || self.dialect.returned() != Returned::Output {
            return;
        }
        self.scope().tables[0].called = Called::Word(rows);
        self.sql.push_str(" OUTPUT ");
        self.no_query = Some(
            "here `returning` only has the columns of the row itself, and no links or queries",
        );
        self.separated(", ", columns, |r, column| r.node(column, true));
        self.no_query = None;
        self.scope().tables[0].called = Called::Alias;
        let kinds = columns.iter().map(|column| column.kind()).collect();
        let table = self.scope().tables[0].source.table.name;
        self.output = Some(Output { table, end: self.sql.len(), kinds });
    }

    fn returning(&mut self, columns: &[Tree]) {
        let returned = self.dialect.returned();
        if columns.is_empty() || returned == Returned::Output {
            return;
        }
        if !self.dialect.returning_knows_alias() {
            self.scope().tables.iter_mut().for_each(|t| t.called = Called::Name);
        }
        self.sql.push_str(" RETURNING ");
        self.separated(", ", columns, |r, column| r.node(column, true));
        if returned == Returned::Into {
            self.sql.push_str(" INTO ");
            self.separated(", ", columns, |r, column| {
                let Some(kind) = column.kind() else {
                    r.problem = Some(
                        "this database has to know the types of what is returned, and the one of \
                         an expression with SQL of its own isn't known; return columns instead",
                    );
                    return;
                };
                r.into.push(kind);
                let index = r.params.len() + r.into.len();
                r.dialect.placeholder(&mut r.sql, index, kind, false);
            });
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
        let _ = write!(self.sql, " t{alias}{}", self.hint);
    }

    /// Writes a query whose order says nothing, unless it decides which rows there are. Some
    /// databases refuse it then.
    fn unordered(&mut self, body: &Body, columns: &[Tree], named: bool) {
        if body.sliced() || body.order.is_empty() {
            return self.query(body, columns, named);
        }
        self.query(&Body { order: Vec::new(), ..body.clone() }, columns, named);
    }

    /// Without `columns` this writes `SELECT 1`. `named` gives each column a distinct
    /// name, which a query in `FROM` needs.
    fn query(&mut self, body: &Body, columns: &[Tree], named: bool) {
        self.problem = self.problem.or(body.problem);
        if body.sliced() && !body.locked && self.dialect.slices() == Slices::Rownum {
            return self.by_rownum(body, columns, named);
        }
        let first = std::mem::take(&mut self.first);
        let mut scope = Scope::default();
        for source in body.sources() {
            if self.scopes.iter().any(|s| s.tables.iter().any(|t| t.source.id == source.id)) {
                self.problem = Some("a query contains a clone of itself; build the inner one anew");
            }
            let alias = self.alias();
            scope.tables.push(Placed { source, alias, called: Called::Alias, ready: false });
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
        let plain = self.dialect.has_booleans() && self.dialect.groups_queries();
        let keys = body.group.iter().filter(|_| !plain).map(std::sync::Arc::as_ptr).collect();
        let outer = std::mem::replace(&mut self.grouped, keys);

        self.sql.push_str(if body.distinct { "SELECT DISTINCT " } else { "SELECT " });
        self.top(body);
        if columns.is_empty() {
            self.sql.push('1');
        }
        for (i, column) in columns.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(", ");
            }
            if first {
                // Of rows that are equally first, any will do.
                self.sql.push_str("MAX(");
                self.node(column, true);
                self.sql.push_str(") KEEP (DENSE_RANK FIRST");
                self.order(&body.order);
                self.sql.push(')');
            } else {
                self.node(column, true);
            }
            if named {
                let _ = write!(self.sql, " AS c{i}");
            }
        }
        if body.distinct {
            self.distinct_nulls(&body.order, named);
        }

        let grouped = std::mem::take(&mut self.grouped);
        self.scope().tables.iter_mut().for_each(|t| t.ready = false);
        self.sql.push_str(" FROM ");
        let hint = self.dialect.lock_hint().filter(|_| body.locked);
        self.hint = hint.unwrap_or_default();
        self.place(0);
        for (i, join) in body.joins.iter().enumerate() {
            self.sql.push_str(if join.left { " LEFT JOIN " } else { " JOIN " });
            let alias = self.scope().tables[i + 1].alias;
            self.table(join.source.table, alias);
            self.sql.push_str(" ON ");
            // The rows of a query in the condition aren't locked.
            self.hint = "";
            self.condition(&join.on);
            self.hint = hint.unwrap_or_default();
            self.links(i + 1);
        }
        self.hint = "";

        let locks = body.locked && self.dialect.locks_rows() && hint.is_none();
        let by_key = locks && body.sliced() && !self.dialect.locks_slices();
        if by_key {
            if !body.joins.is_empty() {
                self.problem = Some(
                    "this database can't lock the rows of a join together with `take`, `skip`, \
                     `first`, `one` or `optional`",
                );
            }
            self.checked(body);
        } else {
            self.conditions(" WHERE ", &body.filters);
        }
        if !body.group.is_empty() {
            self.sql.push_str(" GROUP BY ");
            self.separated(", ", &body.group, |r, key| r.group_key(key, true));
        }
        self.grouped = grouped;
        self.conditions(" HAVING ", &body.having);
        if !first {
            self.order(&body.order);
        }
        self.grouped = outer;
        if !by_key {
            self.slice(body);
        }
        if locks {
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

    /// Writes a query with `take` or `skip` for [`Slices::Rownum`].
    fn by_rownum(&mut self, body: &Body, columns: &[Tree], named: bool) {
        let whole = body.distinct || body.total || !body.group.is_empty();
        let mut all = Body { limit: None, offset: 0, ..body.clone() };
        let limit = body.limit.map(|limit| Value::Int(largest(limit.saturating_add(body.offset))));
        // Whether it doesn't matter which rows these are. Without columns, only whether there are any
        // is of interest.
        let any = body.order.is_empty() || columns.is_empty();
        if any && body.offset == 0 && limit_leaves_one(body) && (body.total || columns.is_empty()) {
            all.order.clear();
            return self.query(&all, columns, named);
        }
        if let (true, 0, false, Some(limit)) = (any, body.offset, whole, &limit) {
            all.order.clear();
            let limit = Tree::new(Node::Param(limit.clone(), Kind::Int));
            self.made.push(Tree::clone(&limit));
            all.filters.push(Tree::new(Node::Template("ROWNUM <= {0}", vec![limit], true)));
            return self.query(&all, columns, named);
        }
        if self.uses_outside(body, columns) {
            self.problem = Some(
                "before Oracle 12.1, a query that uses columns of the one around it can't have \
                 `skip`, or `take` together with `order_by`, `distinct` or `group_by`",
            );
        }
        self.sql.push_str("SELECT ");
        self.separated(", ", 0..columns.len(), |r, i| {
            let _ = write!(r.sql, "c{i}");
        });
        self.sql.push_str(if columns.is_empty() { "1 FROM (" } else { " FROM (" });
        if body.offset > 0 {
            self.sql.push_str("SELECT q.*, ROWNUM AS n FROM (");
        }
        self.query(&all, columns, true);
        self.sql.push(')');
        if body.offset > 0 {
            self.sql.push_str(" q");
        }
        if let Some(limit) = limit {
            self.sql.push_str(" WHERE ROWNUM <= ");
            self.param(limit, Kind::Int, false);
        }
        if body.offset > 0 {
            self.sql.push_str(") WHERE n > ");
            self.param(Value::Int(largest(body.offset)), Kind::Int, false);
        }
    }

    /// Whether a query inside another uses columns of that one.
    fn uses_outside(&self, body: &Body, columns: &[Tree]) -> bool {
        let mut uses = false;
        let mut look = |source: Source| {
            let mut tables = self.scopes.iter().flat_map(|scope| &scope.tables);
            uses |= tables.any(|table| table.source.id == source.id);
        };
        columns.iter().for_each(|column| column.each_source(&mut look));
        body.each_source(&mut look);
        uses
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
            self.condition(only);
        } else {
            self.all(list);
        }
    }

    /// Several conditions that must all be true.
    fn all(&mut self, list: &[Tree]) {
        self.separated(" AND ", list, |r, n| match &**n {
            // Handwritten SQL may have an `OR` in it too.
            Node::Any(_) | Node::Template(..) => r.condition_atom(n),
            _ => r.condition(n),
        });
    }

    fn order(&mut self, order: &[Sort]) {
        if order.is_empty() {
            return;
        }
        self.sql.push_str(" ORDER BY ");
        self.separated(", ", without_repeats(order), |r, sort| {
            let native = r.dialect.null_order() == NullOrder::Native;
            if let (Some(first), false) = (sort.nulls_first, native) {
                r.is_last(&sort.by, first);
                r.sql.push_str(", ");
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

    /// Writes whether something comes after the others because it is NULL, or because it isn't.
    fn is_last(&mut self, by: &Tree, nulls_first: bool) {
        let booleans = self.dialect.has_booleans();
        self.sql.push_str(if booleans { "" } else { "CASE WHEN " });
        self.atom(by, true);
        self.sql.push_str(if nulls_first { " IS NOT NULL" } else { " IS NULL" });
        self.sql.push_str(if booleans { "" } else { " THEN 1 ELSE 0 END" });
    }

    /// With `DISTINCT`, everything that sorts must be in the result. These follow from other
    /// columns, so they make no row different, and nobody reads them.
    fn distinct_nulls(&mut self, order: &[Sort], named: bool) {
        if self.dialect.null_order() == NullOrder::Native {
            return;
        }
        for (i, sort) in without_repeats(order).into_iter().enumerate() {
            if let Some(first) = sort.nulls_first {
                self.sql.push_str(", ");
                self.is_last(&sort.by, first);
                if named {
                    let _ = write!(self.sql, " AS n{i}");
                }
            }
        }
    }

    /// Whether a query has `TOP`. It can't skip rows, and `FETCH` can't take none of them.
    fn has_top(&self, body: &Body) -> bool {
        self.dialect.slices() == Slices::Fetch { needs_order: true }
            && (body.limit == Some(0) || body.limit.is_some() && body.offset == 0)
    }

    fn top(&mut self, body: &Body) {
        if let Some(limit) = body.limit.filter(|_| self.has_top(body)) {
            self.sql.push_str("TOP (");
            self.param(Value::Int(largest(limit)), Kind::Int, false);
            self.sql.push_str(") ");
        }
    }

    fn slice(&mut self, body: &Body) {
        if self.dialect.slices() == Slices::Rownum {
            // `by_rownum` has written it.
            return;
        }
        if let Slices::Fetch { needs_order } = self.dialect.slices() {
            if !body.sliced() || self.has_top(body) {
                return;
            }
            if needs_order && body.order.is_empty() {
                // What is sorted must be in the result when that has no row twice.
                let any = if body.distinct { "1" } else { "(SELECT NULL)" };
                let _ = write!(self.sql, " ORDER BY {any}");
            }
            if body.offset > 0 || needs_order {
                self.sql.push_str(" OFFSET ");
                self.param(Value::Int(largest(body.offset)), Kind::Int, false);
                self.sql.push_str(" ROWS");
            }
            if let Some(limit) = body.limit {
                self.sql.push_str(" FETCH NEXT ");
                self.param(Value::Int(largest(limit)), Kind::Int, false);
                self.sql.push_str(" ROWS ONLY");
            }
            return;
        }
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
        self.kinds.push(kind);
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
                None => Some(match table.called {
                    Called::Alias => Qualifier::Alias(table.alias),
                    Called::Name => Qualifier::Name(table.source.table.name),
                    Called::Word(word) => Qualifier::Word(word),
                }),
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
                    Qualifier::Word(word) => self.sql.push_str(word),
                }
                self.sql.push('.');
                self.name(name);
            }
            // No join to use here: look the value up on its own.
            (Some(None), Some(path)) => {
                self.problem = self.problem.or(self.no_query);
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

    /// Writes something that is true or false, where the database expects that.
    fn condition(&mut self, tree: &Tree) {
        match &**tree {
            _ if self.dialect.has_booleans() => self.write(tree, true),
            Node::Bool(value) => self.sql.push_str(if *value { "1 = 1" } else { "1 = 0" }),
            node if node.is_condition() && !self.is_grouped(tree) => self.write(tree, true),
            _ => {
                self.atom(tree, true);
                self.sql.push_str(" = 1");
            }
        }
    }

    /// The same as an operand.
    fn condition_atom(&mut self, tree: &Tree) {
        if self.dialect.has_booleans() {
            return self.atom(tree, true);
        }
        self.sql.push('(');
        self.condition(tree);
        self.sql.push(')');
    }

    fn is_grouped(&self, tree: &Tree) -> bool {
        self.grouped.contains(&std::sync::Arc::as_ptr(tree))
    }

    /// Writes what the rows are grouped by. The database only knows it again if it looks the
    /// same everywhere, so a condition is written as a value here and after `HAVING`.
    fn group_key(&mut self, tree: &Tree, typed: bool) {
        let grouped = std::mem::take(&mut self.grouped);
        self.perhaps_without_query(self.dialect.groups_queries(), |r| r.node(tree, typed));
        self.grouped = grouped;
    }

    /// Writes an aggregate or a key.
    fn perhaps_without_query(&mut self, has_queries: bool, write: impl FnOnce(&mut Self)) {
        let outer = self.no_query;
        if !has_queries {
            self.no_query = Some(
                "here an aggregate or what `group_by` groups by can't have a query in it; \
                 run the inner query first, or filter by it",
            );
        }
        write(self);
        self.no_query = outer;
    }

    /// Writes a value.
    fn node(&mut self, tree: &Tree, typed: bool) {
        match &**tree {
            _ if self.is_grouped(tree) => self.group_key(tree, typed),
            _ if self.dialect.has_booleans() => self.write(tree, typed),
            Node::Bool(value) => self.sql.push(if *value { '1' } else { '0' }),
            node if node.is_condition() => {
                // Neither is for NULL, which stays that.
                self.sql.push_str("CASE WHEN ");
                self.write(tree, true);
                self.sql.push_str(" THEN 1 WHEN NOT ");
                self.condition_atom(tree);
                self.sql.push_str(" THEN 0 END");
            }
            _ => self.write(tree, typed),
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
            Node::Template(text, ..) => is_call(text),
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

    /// Refuses an empty text where a database would take it for NULL.
    fn not_empty(&mut self, tree: &Tree) {
        if !self.dialect.keeps_empty_text() && can_be_empty(tree) {
            self.problem = Some(EMPTY);
        }
    }

    /// Two sides where one tells the database the type of the other.
    fn sides(&mut self, a: &Tree, operator: &str, b: &Tree) {
        self.not_empty(a);
        self.not_empty(b);
        let both = matches!((&**a, &**b), (Node::Param(..), Node::Param(..)));
        self.atom(a, both);
        self.sql.push_str(operator);
        self.atom(b, both);
        if operator == LIKE {
            self.sql.push_str(self.dialect.like_escape());
        }
    }

    fn write(&mut self, tree: &Tree, typed: bool) {
        match &**tree {
            Node::Column(source, name) => self.column(*source, name),
            Node::Param(value, kind) => self.shared(tree, *kind, typed, || value.clone()),
            Node::Bool(value) => self.sql.push_str(if *value { "TRUE" } else { "FALSE" }),
            Node::Compare(operator, a, b) | Node::Math(operator, a, b) => {
                self.sides(a, operator, b)
            }
            Node::All(list) => self.all(list),
            Node::Any(list) => self.separated(" OR ", list, |r, n| r.condition(n)),
            Node::Not(a) => {
                self.sql.push_str("NOT ");
                self.condition_atom(a);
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
                list.iter().for_each(|item| self.not_empty(item));
                // Where there can't be a query, each value is a parameter.
                if self.no_query.is_none()
                    && let Some(kind) = array_of(list)
                    && self.dialect.lists_are_arrays(list.len(), kind)
                {
                    return self.in_arrays(a, tree, kind, list);
                }
                let most = self.dialect.max_list();
                let several = list.len() > most;
                self.sql.push_str(if several { "(" } else { "" });
                self.separated(" OR ", list.chunks(most), |r, values| {
                    r.atom(a, false);
                    r.sql.push_str(" IN (");
                    r.separated(", ", values, |r, n| r.node(n, false));
                    // Lists are padded to a power of two, so that lists of many lengths
                    // share few statements and the database can reuse their plans. Long ones
                    // aren't, as they could then have more values than the database takes.
                    let padded = list.len().next_power_of_two().min(most);
                    if !several && padded <= r.dialect.max_params() / 4 {
                        r.pad(tree, list, padded - list.len());
                    }
                    r.sql.push(')');
                });
                self.sql.push_str(if several { ")" } else { "" });
            }
            Node::InQuery(a, query) => {
                self.atom(a, false);
                self.sql.push_str(" IN ");
                self.nested(&query.body, &query.columns);
            }
            Node::Exists(query) => {
                self.sql.push_str("EXISTS ");
                self.nested(&query.body, &query.columns);
            }
            Node::Scalar(query) => self.scalar(query),
            Node::Function(function, kind, args) => {
                let text = self.dialect.function(*function, *kind);
                if function.is_aggregate() {
                    let has_queries = self.dialect.aggregates_queries();
                    self.perhaps_without_query(has_queries, |r| r.template(text, args));
                } else {
                    self.template(text, args);
                }
            }
            Node::Template(text, args, _) => {
                if text.contains("SELECT ") {
                    self.problem = self.problem.or(self.no_query);
                }
                self.template(text, args);
            }
            Node::Case(branches, otherwise) => {
                self.sql.push_str("CASE");
                for (when, then) in branches {
                    self.sql.push_str(" WHEN ");
                    self.condition(when);
                    self.sql.push_str(" THEN ");
                    self.node(then, true);
                }
                if let Some(otherwise) = otherwise {
                    self.sql.push_str(" ELSE ");
                    self.node(otherwise, true);
                }
                self.sql.push_str(" END");
            }
            Node::CountRows => self.sql.push_str(self.dialect.count_rows()),
        }
    }

    fn list(&self, this: *const Node, arrays: bool) -> Option<std::ops::Range<usize>> {
        let mut lists = self.lists.iter();
        lists.find(|(node, form, _)| *node == this && *form == arrays).map(|(.., l)| l.clone())
    }

    /// Repeats the last value of a list.
    fn pad(&mut self, tree: &Tree, list: &[Tree], count: usize) {
        let Some(last) = list.last().filter(|_| count > 0) else { return };
        let Node::Param(value, kind) = &**last else {
            return (0..count).for_each(|_| {
                self.sql.push_str(", ");
                self.node(last, false);
            });
        };
        // With a number that is there already, the statement would have fewer parameters than
        // that of a longer list. The same list has the same ones wherever it is written.
        let this = std::sync::Arc::as_ptr(tree);
        let earlier = self.list(this, false);
        let numbers = earlier.filter(|_| self.dialect.numbered()).unwrap_or_else(|| {
            let first = self.params.len() + 1;
            self.params.extend(std::iter::repeat_n(value.clone(), count));
            self.kinds.extend(std::iter::repeat_n(*kind, count));
            self.lists.push((this, false, first..first + count));
            first..first + count
        });
        for index in numbers {
            self.sql.push_str(", ");
            self.dialect.placeholder(&mut self.sql, index, *kind, false);
        }
    }

    /// Looks for something in a list that is one parameter, or a few.
    fn in_arrays(&mut self, of: &Tree, tree: &Tree, kind: Kind, list: &[Tree]) {
        let this = std::sync::Arc::as_ptr(tree);
        let earlier = self.list(this, true);
        let numbers = earlier.filter(|_| self.dialect.numbered()).unwrap_or_else(|| {
            let values = list.iter().filter_map(param_value).cloned().collect();
            let first = self.params.len() + 1;
            let arrays = self.dialect.split_array(kind, values).into_iter().map(Value::Array);
            self.params.extend(arrays);
            let numbers = first..self.params.len() + 1;
            self.kinds.extend(numbers.clone().map(|_| kind));
            self.lists.push((this, true, numbers.clone()));
            numbers
        });
        let several = numbers.len() > 1;
        if several {
            let array = |index: usize| (index, array_values(&self.params[index - 1]));
            let arrays: Vec<_> = numbers.clone().map(array).collect();
            let mut together = String::new();
            if self.dialect.in_arrays(&mut together, kind, &arrays) {
                self.atom(of, matches!(**of, Node::Param(..)));
                self.sql.push_str(&together);
                return;
            }
        }
        self.sql.push_str(if several { "(" } else { "" });
        self.separated(" OR ", numbers, |r, index| {
            // Only another parameter leaves the type of the list open.
            r.atom(of, matches!(**of, Node::Param(..)));
            r.dialect.in_array(&mut r.sql, index, kind, array_values(&r.params[index - 1]));
        });
        self.sql.push_str(if several { ")" } else { "" });
    }

    /// Writes a query with one value. Several rows are an error in the database.
    fn scalar(&mut self, Subquery { body, columns }: &Subquery) {
        let sorted = body.offset == 0 && !body.order.is_empty() && body.group.is_empty();
        if sorted
            && limit_leaves_one(body)
            && self.dialect.slices() == Slices::Rownum
            && self.uses_outside(body, columns)
        {
            // With room for a second row, the order doesn't matter: it would be an error anyway.
            self.first = body.limit == Some(1);
            // The first of the values is the same with and without repeating them.
            let distinct = body.distinct && !self.first;
            let mut body = Body { limit: None, distinct, ..body.clone() };
            if !self.first {
                body.order.clear();
            }
            self.problem = self.problem.or(self.no_query);
            self.sql.push('(');
            self.query(&body, columns, false);
            self.sql.push(')');
            return;
        }
        self.nested(body, columns);
    }

    fn nested(&mut self, body: &Body, columns: &[Tree]) {
        self.problem = self.problem.or(self.no_query);
        let emulated = self.dialect.null_order() == NullOrder::Emulated;
        if emulated
            && body.distinct
            && body.sliced()
            && body.order.iter().any(|sort| sort.nulls_first.is_some())
        {
            // The column that this needs in the result would be one too many.
            self.problem = Some(
                "a query inside another can't have `distinct`, `take` and `nulls_first` or \
                 `nulls_last` together on this database",
            );
        }
        self.sql.push('(');
        self.unordered(body, columns, false);
        self.sql.push(')');
    }

    fn template(&mut self, text: &'static str, args: &[Tree]) {
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let (before, tail) = rest.split_at(start);
            self.sql.push_str(before);
            let argument = tail.find('}').and_then(|end| {
                let inside = &tail[1..end];
                let index = inside.trim_start_matches(['=', '?']);
                Some((end, args.get(index.parse::<usize>().ok()?)?, inside.as_bytes()[0]))
            });
            match argument {
                Some((end, tree, mark)) => {
                    match mark {
                        b'?' => self.condition_atom(tree),
                        mark => self.atom(tree, mark != b'='),
                    }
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

/// Leaves out what sorts by something that was sorted by before. It says nothing, and some
/// databases refuse it.
fn without_repeats(order: &[Sort]) -> Vec<&Sort> {
    let same = |a: &Tree, b: &Tree| match (&**a, &**b) {
        (Node::Column(a, name), Node::Column(b, other)) => {
            let path = |source: &Source| source.path.map(std::ptr::from_ref);
            a.id == b.id && path(a) == path(b) && name == other
        }
        _ => std::sync::Arc::ptr_eq(a, b),
    };
    let mut kept: Vec<&Sort> = Vec::with_capacity(order.len());
    for sort in order {
        if !kept.iter().any(|earlier| same(&earlier.by, &sort.by)) {
            kept.push(sort);
        }
    }
    kept
}

fn limit_leaves_one(body: &Body) -> bool {
    body.limit.is_some_and(|limit| limit > 0)
}

fn largest(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

pub(crate) fn any_computed(rows: &[Vec<Cell>]) -> bool {
    rows.iter().flatten().any(|cell| matches!(cell, Cell::Computed(_)))
}

/// What is wrong with a value for which [`is_empty`] is true.
pub(crate) const EMPTY: &str = "this database keeps an empty text, or empty bytes, as NULL, so it \
                                can't be stored or compared; use `None`, or `is_null()`";

/// Whether [`Dialect::keeps_empty_text`] is about this value.
pub(crate) fn is_empty(value: &Value) -> bool {
    match value {
        Value::Text(text) => text.is_empty(),
        Value::Bytes(bytes) => bytes.is_empty(),
        _ => false,
    }
}

/// Whether an empty text that was written in the query is what an expression can give.
fn can_be_empty(tree: &Tree) -> bool {
    use Function::{Coalesce, Lower, Trim, TrimEnd, TrimStart, Upper};
    match &**tree {
        Node::Param(value, _) => is_empty(value),
        Node::Case(branches, otherwise) => {
            branches.iter().map(|(_, then)| then).chain(otherwise).any(can_be_empty)
        }
        Node::Function(Coalesce | Lower | Trim | TrimEnd | TrimStart | Upper, _, args) => {
            args.iter().any(can_be_empty)
        }
        _ => false,
    }
}

fn array_values(param: &Value) -> &[Value] {
    match param {
        Value::Array(values) => values,
        _ => unreachable!("only a list has the number of a list"),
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
    use super::*;
    use crate::table::ColumnInfo;

    #[test]
    fn calls() {
        assert!(is_call("LOWER({0})"));
        assert!(is_call("CAST(DATE({0}) AS DATETIME)"));
        assert!(!is_call("LOWER({0}) || LOWER({1})"));
        assert!(!is_call("{0} -> {1}"));
        assert!(!is_call("NOT ({0} <=> {1})"));
    }

    /// A database without booleans and `LIMIT`, and with `MERGE`.
    struct Plain;
    impl Dialect for Plain {
        fn quote(&self) -> char {
            '"'
        }
        fn placeholder(&self, sql: &mut String, _: usize, _: Kind, _: bool) {
            sql.push('?');
        }
        fn has_booleans(&self) -> bool {
            false
        }
        fn no_table(&self) -> &'static str {
            " FROM DUAL"
        }
        fn slices(&self) -> Slices {
            Slices::Fetch { needs_order: true }
        }
        fn writes_from(&self) -> bool {
            true
        }
        fn merge(&self) -> Option<Merge> {
            Some(Merge { hint: " WITH (HOLDLOCK)", end: ";" })
        }
        fn null_order(&self) -> NullOrder {
            NullOrder::Emulated
        }
        fn limited_writes(&self) -> LimitedWrites {
            LimitedWrites::ByCheckedSubquery
        }
        fn locks_slices(&self) -> bool {
            false
        }
        fn max_list(&self) -> usize {
            3
        }
        fn lists_are_arrays(&self, length: usize, kind: Kind) -> bool {
            length > 3 && kind == Kind::Text
        }
        fn keeps_empty_text(&self) -> bool {
            false
        }
        fn returned(&self) -> Returned {
            Returned::Into
        }
        fn default_row(&self) -> &'static str {
            " ({0}) VALUES (DEFAULT)"
        }
        fn rows_per_insert(&self, _: usize, _: bool) -> usize {
            1
        }
        fn function(&self, function: Function, _: Kind) -> &'static str {
            match function {
                Function::IsTrue => "CASE WHEN {?0} THEN 1 ELSE 0 END",
                _ => "INSTR({0}, {1}) > 0",
            }
        }
    }

    const fn column(name: &'static str, kind: Kind, key: bool) -> ColumnInfo {
        let (nullable, generated, default) = (false, false, false);
        ColumnInfo { name, field: name, kind, nullable, key, generated, default }
    }
    static JOBS: TableInfo = TableInfo {
        name: "jobs",
        columns: &[column("id", Kind::Int, true), column("on", Kind::Bool, false)],
    };

    #[test]
    fn without_booleans() {
        let from = Source::new(&JOBS);
        let id = || Tree::new(Node::Column(from, "id"));
        let on = || Tree::new(Node::Column(from, "on"));
        let small = || Tree::new(Node::Compare(" < ", id(), id()));
        let mut body = Body::new(from);
        body.filters = vec![
            on(),
            Tree::new(Node::Not(on())),
            Tree::new(Node::Any(vec![small(), Tree::new(Node::Bool(false))])),
            Tree::new(Node::Compare(" = ", on(), small())),
        ];
        (body.limit, body.offset) = (Some(5), 3);
        let chosen = [on(), Tree::new(Node::Function(Function::IsTrue, Kind::Bool, vec![on()]))];
        let sql = |statement: Result<Statement>| statement.unwrap().sql;
        assert_eq!(
            sql(Renderer::new(&Plain).select(&body, &chosen)),
            "SELECT t1.\"on\", CASE WHEN (t1.\"on\" = 1) THEN 1 ELSE 0 END FROM \"jobs\" t1 \
             WHERE t1.\"on\" = 1 AND NOT (t1.\"on\" = 1) AND (t1.\"id\" < t1.\"id\" OR 1 = 0) \
             AND t1.\"on\" = (CASE WHEN t1.\"id\" < t1.\"id\" THEN 1 \
             WHEN NOT (t1.\"id\" < t1.\"id\") THEN 0 END) \
             ORDER BY (SELECT NULL) OFFSET ? ROWS FETCH NEXT ? ROWS ONLY"
        );
        body.locked = true;
        body.filters.truncate(1);
        assert_eq!(
            sql(Renderer::new(&Plain).select(&body, &[id()])),
            "SELECT t1.\"id\" FROM \"jobs\" t1 WHERE t1.\"on\" = 1 AND (t1.\"id\") IN \
             (SELECT t2.\"id\" FROM \"jobs\" t2 WHERE t2.\"on\" = 1 \
             ORDER BY (SELECT NULL) OFFSET ? ROWS FETCH NEXT ? ROWS ONLY) FOR UPDATE"
        );
        assert_eq!(
            sql(Renderer::new(&Plain).delete(&body, &[])),
            "DELETE t1 FROM \"jobs\" AS t1 WHERE t1.\"on\" = 1 AND (t1.\"id\") IN \
             (SELECT t2.\"id\" FROM \"jobs\" t2 WHERE t2.\"on\" = 1 \
             ORDER BY (SELECT NULL) OFFSET ? ROWS FETCH NEXT ? ROWS ONLY)"
        );
        body.locked = false;
        (body.filters, body.offset) = (vec![], 0);
        let slice = |body: &Body| sql(Renderer::new(&Plain).select(body, &[id()]));
        assert_eq!(slice(&body), "SELECT TOP (?) t1.\"id\" FROM \"jobs\" t1");
        (body.offset, body.distinct) = (2, true);
        assert!(slice(&body).ends_with(" t1 ORDER BY 1 OFFSET ? ROWS FETCH NEXT ? ROWS ONLY"));
        body.limit = Some(0);
        assert_eq!(slice(&body), "SELECT DISTINCT TOP (?) t1.\"id\" FROM \"jobs\" t1");
        let mut body = Body::new(from);
        body.order = vec![Sort { by: id(), descending: true, nulls_first: Some(false) }];
        assert_eq!(
            sql(Renderer::new(&Plain).select(&body, &[id()])),
            "SELECT t1.\"id\" FROM \"jobs\" t1 \
             ORDER BY CASE WHEN t1.\"id\" IS NULL THEN 1 ELSE 0 END, t1.\"id\" DESC"
        );
        // What was sorted by before says nothing. With `DISTINCT`, what sorts is in the result.
        body.order.push(Sort { by: id(), descending: false, nulls_first: None });
        body.distinct = true;
        assert_eq!(
            sql(Renderer::new(&Plain).select(&body, &[id()])),
            "SELECT DISTINCT t1.\"id\", CASE WHEN t1.\"id\" IS NULL THEN 1 ELSE 0 END \
             FROM \"jobs\" t1 ORDER BY CASE WHEN t1.\"id\" IS NULL THEN 1 ELSE 0 END, t1.\"id\" DESC"
        );
        body.distinct = false;
        // A condition looks the same wherever the groups are meant.
        let key = small();
        let truth = Node::Function(Function::IsTrue, Kind::Bool, vec![key.clone()]);
        let mut groups = Body::new(from);
        groups.group = vec![key.clone()];
        groups.having = vec![key];
        let value =
            "CASE WHEN t1.\"id\" < t1.\"id\" THEN 1 WHEN NOT (t1.\"id\" < t1.\"id\") THEN 0 END";
        assert_eq!(
            sql(Renderer::new(&Plain).select(&groups, &[truth.into()])),
            format!(
                "SELECT CASE WHEN (({value}) = 1) THEN 1 ELSE 0 END FROM \"jobs\" t1 \
                 GROUP BY {value} HAVING ({value}) = 1"
            )
        );
        body.filters = vec![small()];
        assert_eq!(
            sql(Renderer::new(&Plain).exists(&body)),
            "SELECT CASE WHEN EXISTS (SELECT 1 FROM \"jobs\" t1 WHERE t1.\"id\" < t1.\"id\") \
             THEN 1 ELSE 0 END FROM DUAL"
        );
        assert_eq!(
            sql(Renderer::new(&Plain).update(&body, &[("on", small())], &[])),
            "UPDATE t1 SET \"on\" = CASE WHEN t1.\"id\" < t1.\"id\" THEN 1 \
             WHEN NOT (t1.\"id\" < t1.\"id\") THEN 0 END FROM \"jobs\" AS t1 \
             WHERE t1.\"id\" < t1.\"id\""
        );
        assert_eq!(
            sql(Renderer::new(&Plain).delete(&body, &[])),
            "DELETE t1 FROM \"jobs\" AS t1 WHERE t1.\"id\" < t1.\"id\""
        );
    }

    #[test]
    fn empty_texts() {
        let from = Source::new(&JOBS);
        let id = || Tree::new(Node::Column(from, "id"));
        let empty = || Tree::new(Node::Param(Value::Text(String::new()), Kind::Text));
        let select = |filter: Node| {
            let mut body = Body::new(from);
            body.filters = vec![Tree::new(filter)];
            Renderer::new(&Plain).select(&body, &[id()])
        };
        assert!(select(Node::Compare(" = ", id(), empty())).is_err());
        assert!(select(Node::InList(id(), vec![id(), empty()])).is_err());
        assert!(select(Node::IsNull(empty())).is_ok());
        let body = Body { everything: true, ..Body::new(from) };
        assert!(Renderer::new(&Plain).update(&body, &[("on", empty())], &[]).is_err());
    }

    #[test]
    fn long_lists() {
        let from = Source::new(&JOBS);
        let id = || Tree::new(Node::Column(from, "id"));
        let value = |n| Tree::new(Node::Param(Value::Int(n), Kind::Int));
        let mut body = Body::new(from);
        let list = Tree::new(Node::InList(id(), (0..4).map(value).collect()));
        body.filters = vec![Tree::new(Node::Not(list)), id()];
        let statement = Renderer::new(&Plain).select(&body, &[id()]).unwrap();
        let expected = "WHERE NOT ((t1.\"id\" IN (?, ?, ?) OR t1.\"id\" IN (?))) AND t1.\"id\" = 1";
        assert!(statement.sql.ends_with(expected), "{}", statement.sql);

        let text = |n| Tree::new(Node::Param(Value::Text(format!("{n}")), Kind::Text));
        body.filters = vec![Tree::new(Node::InList(id(), (0..4).map(text).collect()))];
        let statement = Renderer::new(&Plain).select(&body, &[id()]).unwrap();
        assert!(statement.sql.ends_with("WHERE t1.\"id\" = ANY(?)"), "{}", statement.sql);
        assert!(matches!(&statement.params[..], [Value::Array(list)] if list.len() == 4));
    }

    #[test]
    fn returning_into_params() {
        let from = Source::new(&JOBS);
        let column = |name| Tree::new(Node::Column(from, name));
        let insert = |columns: &[&'static str], row, returned: &[Tree]| {
            Renderer::new(&Plain).insert(&JOBS, columns, [row], None, Some((from, returned)))
        };
        let row = vec![Cell::Value(Value::Int(1), Kind::Int)];
        let statement = insert(&["id"], row, &[column("on"), column("id")]).unwrap();
        assert_eq!(
            statement.sql,
            "INSERT INTO \"jobs\" AS t1 (\"id\") VALUES (?) RETURNING t1.\"on\", t1.\"id\" INTO ?, ?"
        );
        assert_eq!(statement.into, [Kind::Bool, Kind::Int]);
        let statement = insert(&[], Vec::new(), &[column("id")]).unwrap();
        assert!(statement.sql.contains("AS t1 (\"id\") VALUES (DEFAULT) RETURNING"));
        let unknown = Tree::new(Node::Template("X({0})", vec![column("id")], false));
        assert!(insert(&[], Vec::new(), &[unknown]).is_err());
    }

    #[test]
    fn merging() {
        let row =
            || vec![Cell::Value(Value::Int(1), Kind::Int), Cell::Computed(Node::Bool(true).into())];
        let conflict = Conflict { key: &["id"], update: &["on"], any: false };
        let insert = |columns: &[&'static str], conflict: &Conflict<'_>| {
            let row = row().into_iter().take(columns.len()).collect();
            Renderer::new(&Plain).insert(&JOBS, columns, [row], Some(conflict), None).unwrap().sql
        };
        assert_eq!(
            insert(&["id", "on"], &conflict),
            "MERGE INTO \"jobs\" WITH (HOLDLOCK) t1 USING (SELECT ? AS \"id\", 1 AS \"on\" FROM DUAL) n \
             ON (t1.\"id\" = n.\"id\") WHEN MATCHED THEN UPDATE SET \"on\" = n.\"on\" \
             WHEN NOT MATCHED THEN INSERT (\"id\", \"on\") VALUES (n.\"id\", n.\"on\");"
        );
        let keep = Conflict { update: &[], any: true, ..conflict };
        assert!(!insert(&["id", "on"], &keep).contains("UPDATE"));
        let plain = |table| {
            let row = vec![Cell::Value(Value::Int(1), Kind::Int)];
            Renderer::new(&Plain).insert(table, &["on"], [row], Some(&keep), None)
        };
        // The key could be the one of a row that exists, unless the database counts it.
        assert!(plain(&JOBS).unwrap_err().to_string().contains("`id` tells whether"));
        static COUNTED: TableInfo = TableInfo {
            name: "counted",
            columns: &[ColumnInfo { generated: true, ..JOBS.columns[0] }],
        };
        assert_eq!(plain(&COUNTED).unwrap().sql, "INSERT INTO \"counted\" (\"on\") VALUES (?)");
        let from = Source::new(&JOBS);
        let id = [Tree::new(Node::Column(from, "id"))];
        let returning = Some((from, &id[..]));
        let merge = Renderer::new(&Plain).insert(&JOBS, &["id"], [row()], Some(&keep), returning);
        assert!(merge.is_err());
    }
}
