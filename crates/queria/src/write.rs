use std::collections::VecDeque;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::expr::{Assign, Col};
use crate::node::{Cell, Node, Source, Tree};
use crate::query::Query;
use crate::render::{
    Backend, Conflict, ConflictTarget, Dialect, EMPTY, Renderer, Returning, any_computed, is_empty,
};
use crate::select::{Cells, Decode, Select};
use crate::table::{Table, TableInfo};
use crate::task::{Atomic, Collect, Done, ExactlyOne, Optional, Statement, Task, Writer};
use crate::value::{Kind, SqlType};

/// Rows to insert. Made by `insert!`.
#[must_use = "an insert does nothing until `run` or `id`"]
#[derive(Clone)]
pub struct Insert<T> {
    cols: T,
    columns: Vec<&'static str>,
    rows: Vec<Vec<Cell>>,
    ignore: bool,
}

impl<T: Table> Insert<T> {
    #[doc(hidden)]
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let cols = T::at(Source::new(T::INFO));
        Insert { cols, columns: Vec::new(), rows: Vec::new(), ignore: false }
    }

    /// Adds a row. Every row must set the same columns, which `insert!` guarantees.
    #[doc(hidden)]
    pub fn push<const N: usize>(&mut self, f: impl FnOnce(T) -> [Assign<T::Backend>; N]) {
        let row = f(self.cols);
        if self.columns.is_empty() {
            self.columns = row.iter().map(|a| a.column).collect();
        }
        self.rows.push(row.into_iter().map(|a| a.value.into()).collect());
    }

    /// Leaves out rows whose key already exists.
    pub fn or_ignore(mut self) -> Self {
        self.ignore = true;
        self
    }

    /// Inserts and returns how many rows were added. All of them are, or none.
    pub fn run<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, u64>
    where
        D: Writer<T::Backend> + 'a,
    {
        db.run(move |dialect| InsertAll {
            statements: self.plain_statements(dialect, None),
            inserted: 0,
        })
    }

    /// The SQL and parameters of `run`, for logging and tests. A long list can need several
    /// statements.
    pub fn to_sql(&self) -> Result<Vec<Statement>> {
        self.clone().plain_statements(T::Backend::DIALECT, None).into_iter().collect()
    }

    /// Inserts one row and returns the value the database made for it: a generated column,
    /// or a key with a default.
    pub fn id<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, T::Generated>
    where
        D: Writer<T::Backend> + 'a,
        T::Generated: SqlType,
    {
        db.run(move |dialect| InsertId::<T::Generated> {
            statement: Some(self.id_statement(dialect)),
            id: None,
        })
    }

    fn id_statement(self, dialect: &'static dyn Dialect) -> Result<Statement> {
        let source = Source::new(T::INFO);
        let returns = dialect.returning();
        let generated = T::INFO.generated();
        // Told now, and not after the row was added.
        if let Some(column) = generated.filter(|column| !returns && !column.generated) {
            return Err(Error::Unsupported(format!(
                "this database only tells numbers that it counts itself, and not `{}`; make the \
                 key in the app",
                column.name
            )));
        }
        if self.rows.len() != 1 || self.ignore {
            let message = "`id` needs an insert of exactly one row";
            return Err(Error::Unsupported(message.to_owned()));
        }
        let returning = generated.filter(|_| returns);
        let returning = returning.map(|c| [Tree::new(Node::Column(source, c.name))]);
        let returning = returning.as_ref().map(|columns| (source, &columns[..]));
        Renderer::new(dialect).insert(T::INFO, &self.columns, self.rows, None, returning)
    }

    /// Without an upsert, but perhaps leaving out rows that exist.
    fn plain_statements(
        self,
        dialect: &'static dyn Dialect,
        returning: Option<(Source, &[Tree])>,
    ) -> VecDeque<Result<Statement>> {
        let key: Vec<_> = T::INFO.key().collect();
        let ignore = Conflict { key: &key, update: &[], any: true };
        let ignore = self.ignore.then_some(&ignore);
        self.statements(dialect, ignore, returning)
    }

    fn statements(
        self,
        dialect: &'static dyn Dialect,
        conflict: Option<&Conflict<'_>>,
        returning: Option<(Source, &[Tree])>,
    ) -> VecDeque<Result<Statement>> {
        statements(dialect, T::INFO, &self.columns, self.rows, conflict, returning)
    }

    /// Also returns something of each row that was added, such as the values the database
    /// filled in: `insert!(...).returning(|c| (c.seq, c.at)).one(db)`.
    pub fn returning<S>(self, f: impl FnOnce(T) -> S) -> InsertReturning<S::Out, T::Backend>
    where
        T::Backend: Returning,
        S: Select<T::Backend>,
    {
        let source = Source::new(T::INFO);
        let mut columns = Vec::new();
        let decoder = f(T::at(source)).columns(&mut columns);
        InsertReturning {
            rows: self.rows.len(),
            statements: Box::new(move |dialect| {
                self.plain_statements(dialect, Some((source, &columns)))
            }),
            decoder: Arc::new(decoder),
            of: std::marker::PhantomData,
        }
    }

    /// Overwrites rows whose key already exists, except the columns in `keep`.
    #[doc(hidden)]
    pub fn upsert<const N: usize>(self, keep: impl FnOnce(T) -> [&'static str; N]) -> Upsert<T> {
        let keep = keep(self.cols).to_vec();
        Upsert { insert: self, keep, on: T::INFO.key().collect() }
    }
}

/// Writes the statements for a server.
type Statements = Box<dyn FnOnce(&'static dyn Dialect) -> VecDeque<Result<Statement>> + Send>;

/// An insert that returns something of each new row. Made by [`Insert::returning`].
#[must_use = "an insert does nothing until `one` or `to_vec`"]
pub struct InsertReturning<R, B> {
    rows: usize,
    statements: Statements,
    decoder: Arc<dyn Decode<Out = R>>,
    of: std::marker::PhantomData<fn() -> B>,
}

impl<R: Send + 'static, B: Backend> InsertReturning<R, B> {
    /// Inserts one row and returns what was asked of it.
    pub fn one<'a, D: Writer<B> + 'a>(self, db: D) -> B::Output<'a, R> {
        db.run(move |dialect| {
            let rows = self.rows;
            let mut task = self.task(dialect, ExactlyOne(Optional(None)));
            if rows != 1 {
                let message = "`one` needs an insert of exactly one row".to_owned();
                task.statements = [Err(Error::Unsupported(message))].into();
            }
            task
        })
    }

    /// Inserts every row, or none, and returns what was asked of the ones that were added.
    pub fn to_vec<'a, D: Writer<B> + 'a>(self, db: D) -> B::Output<'a, Vec<R>> {
        db.run(move |dialect| self.task(dialect, Vec::new()))
    }

    /// The SQL and parameters, for logging and tests. A long list can need several
    /// statements.
    pub fn to_sql(self) -> Result<Vec<Statement>> {
        (self.statements)(B::DIALECT).into_iter().collect()
    }

    fn task<C: Collect<R>>(self, dialect: &'static dyn Dialect, collect: C) -> Written<R, C> {
        Written { statements: (self.statements)(dialect), decoder: self.decoder, collect }
    }
}

/// Statements that write rows and return something of each.
pub(crate) struct Written<R, C> {
    pub statements: VecDeque<Result<Statement>>,
    pub decoder: Arc<dyn Decode<Out = R>>,
    pub collect: C,
}

impl<R: 'static, C: Collect<R>> Task for Written<R, C> {
    type Output = C::Output;
    fn atomic(&self) -> Atomic {
        several(&self.statements)
    }
    fn independent(&self) -> bool {
        true
    }
    fn next(&mut self) -> Result<Option<Statement>> {
        self.statements.pop_front().transpose()
    }
    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        self.collect.push(self.decoder.decode(cells)?)
    }
    fn finish(self) -> Result<C::Output> {
        self.collect.finish()
    }
}

/// Rows to insert or overwrite. Made by `upsert!`.
#[must_use = "an upsert does nothing until `run`"]
#[derive(Clone)]
pub struct Upsert<T> {
    insert: Insert<T>,
    keep: Vec<&'static str>,
    /// The columns that tell whether a row exists.
    on: Vec<&'static str>,
}

impl<T: Table> Upsert<T> {
    /// Chooses the columns that tell whether a row exists, instead of the primary key. They
    /// need a unique constraint: `upsert!(...).on(|m| m.asset_no).run(db)`.
    pub fn on<K: Columns<T::Backend>>(mut self, f: impl FnOnce(T) -> K) -> Self
    where
        T::Backend: ConflictTarget,
    {
        self.on = f(self.insert.cols).names();
        self
    }

    /// Writes every row, or none.
    pub fn run<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, ()>
    where
        D: Writer<T::Backend> + 'a,
    {
        db.run(move |dialect| Quiet(self.task(dialect)))
    }

    /// The SQL and parameters of `run`, for logging and tests. A list can need several
    /// statements.
    pub fn to_sql(&self) -> Result<Vec<Statement>> {
        self.clone().task(T::Backend::DIALECT).statements.into_iter().collect()
    }

    fn task(self, dialect: &'static dyn Dialect) -> InsertAll {
        let key: Vec<_> = T::INFO.key().collect();
        let columns = &self.insert.columns;
        let known = !self.on.is_empty() && self.on.iter().all(|c| columns.contains(c));
        if dialect.needs_conflict_target() && !known && !columns.is_empty() {
            let message = "an upsert must set the columns that tell whether a row exists: the \
                           primary key, or the ones chosen with `.on(|t| t.column)`";
            let problem = Err(Error::Unsupported(message.to_owned()));
            return InsertAll { statements: [problem].into(), inserted: 0 };
        }
        let fixed = |c: &&str| key.contains(c) || self.on.contains(c) || self.keep.contains(c);
        let update: Vec<_> = columns.iter().copied().filter(|c| !fixed(c)).collect();
        let conflict = Conflict { key: &self.on, update: &update, any: false };
        let statements = self.insert.statements(dialect, Some(&conflict), None);
        InsertAll { statements, inserted: 0 }
    }
}

/// What [`Upsert::on`] accepts: a column or a tuple of them.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a column")]
pub trait Columns<B> {
    #[doc(hidden)]
    fn names(&self) -> Vec<&'static str>;
}

impl<C, B> Columns<B> for Col<C, B> {
    fn names(&self) -> Vec<&'static str> {
        vec![self.name]
    }
}

macro_rules! column_tuple {
    ($($name:ident $index:tt),*) => {
        impl<B, $($name: Columns<B>),*> Columns<B> for ($($name,)*) {
            fn names(&self) -> Vec<&'static str> {
                let mut all = Vec::new();
                $(all.extend(self.$index.names());)*
                all
            }
        }
    };
}
column_tuple!(C0 0, C1 1);
column_tuple!(C0 0, C1 1, C2 2);
column_tuple!(C0 0, C1 1, C2 2, C3 3);

impl<T: Table> Query<T> {
    /// Inserts whole rows, without the columns the database generates. All or none.
    pub fn insert<'a, 'r, D>(
        self,
        db: D,
        rows: impl IntoIterator<Item = &'r T::Row>,
    ) -> <T::Backend as Backend>::Output<'a, u64>
    where
        D: Writer<T::Backend> + 'a,
    {
        let written = T::INFO.columns.iter().filter(|c| !c.generated);
        let insert = Insert {
            cols: self.cols,
            columns: written.map(|c| c.name).collect(),
            rows: rows.into_iter().map(T::values).collect(),
            ignore: false,
        };
        insert.run(db)
    }
}

fn statements(
    dialect: &'static dyn Dialect,
    table: &'static TableInfo,
    columns: &[&'static str],
    rows: Vec<Vec<Cell>>,
    conflict: Option<&Conflict<'_>>,
    returning: Option<(Source, &[Tree])>,
) -> VecDeque<Result<Statement>> {
    let empty = |cell: &Cell| match cell {
        Cell::Value(value, _) => is_empty(value),
        Cell::Computed(_) => false,
    };
    if !dialect.keeps_empty_text() && rows.iter().flatten().any(empty) {
        return [Err(Error::Unsupported(EMPTY.to_owned()))].into();
    }
    let computed = any_computed(&rows);
    let most = match dialect.max_params() / columns.len().max(1) {
        _ if dialect.rows_are_arrays() && !computed => usize::MAX,
        most => most.max(1),
    };
    let overwrites = conflict.is_some_and(|c| !c.update.is_empty());
    // Several rows with one key in a list are only right one after the other.
    let alone = conflict.is_some_and(|c| match dialect.leaves_out() {
        Some(_) if c.any => true,
        _ => dialect.merge().is_some(),
    });
    // Beside a computed value, a column can get a type that has no room for another row's. These
    // types have only one size.
    let steady = |name: &str| {
        use Kind::{Bool, Date, DateTime, Int, Time, Timestamp, Uuid};
        let kind = table.columns.iter().find(|c| c.name == name).map(|c| c.kind);
        matches!(kind, Some(Bool | Int | Uuid | Date | Time | DateTime | Timestamp))
    };
    let has_computed = |i: usize| rows.iter().any(|row| matches!(row[i], Cell::Computed(_)));
    let alone = alone
        || computed
            && dialect.rows_share_types()
            && (0..columns.len()).any(|i| !steady(columns[i]) && has_computed(i));
    let next = |left: usize| dialect.rows_per_insert(left.min(most), overwrites).clamp(1, left);
    let one_by_one = rows.len() > 1 && (columns.is_empty() || alone || next(rows.len()) == 1);
    // The same statement for every row.
    let same = one_by_one && !computed;

    let nulls = |row: &Vec<Cell>| dialect.nulls_of_key(conflict?.key, columns, row);
    let mut rows = rows.into_iter().peekable();
    let mut statements = VecDeque::new();
    while let Some(next_row) = rows.peek() {
        let kind = nulls(next_row);
        let now = if one_by_one { 1 } else { next(rows.len()) };
        let render = Renderer::new(dialect);
        let first = render.insert(table, columns, rows.by_ref().take(now), conflict, returning);
        statements.push_back(first.map(|mut statement| {
            if same {
                let value = |cell| match cell {
                    Cell::Value(value, _) => value,
                    Cell::Computed(_) => unreachable!("it was checked above"),
                };
                let values = |row: Vec<Cell>| row.into_iter().map(value).collect();
                let alike = std::iter::from_fn(|| rows.next_if(|row| nulls(row) == kind));
                statement.repeat = alike.map(values).collect();
            }
            statement
        }));
        if matches!(statements.back(), Some(Err(_))) {
            break;
        }
    }
    statements
}

fn several(statements: &VecDeque<Result<Statement>>) -> Atomic {
    let repeats = |s: &Result<Statement>| s.as_ref().is_ok_and(|s| !s.repeat.is_empty());
    let several = statements.len() > 1 || statements.front().is_some_and(repeats);
    if several { Atomic::Write } else { Atomic::No }
}

struct InsertAll {
    statements: VecDeque<Result<Statement>>,
    inserted: u64,
}

impl Task for InsertAll {
    type Output = u64;
    fn atomic(&self) -> Atomic {
        several(&self.statements)
    }
    fn independent(&self) -> bool {
        true
    }
    fn next(&mut self) -> Result<Option<Statement>> {
        self.statements.pop_front().transpose()
    }
    fn done(&mut self, done: Done) -> Result<()> {
        self.inserted += done.affected;
        Ok(())
    }
    fn finish(self) -> Result<u64> {
        Ok(self.inserted)
    }
}

/// The same operation without its result.
struct Quiet<K>(K);

impl<K: Task> Task for Quiet<K> {
    type Output = ();
    fn atomic(&self) -> Atomic {
        self.0.atomic()
    }
    fn independent(&self) -> bool {
        self.0.independent()
    }
    fn next(&mut self) -> Result<Option<Statement>> {
        self.0.next()
    }
    fn done(&mut self, done: Done) -> Result<()> {
        self.0.done(done)
    }
    fn finish(self) -> Result<()> {
        self.0.finish().map(drop)
    }
}

struct InsertId<T> {
    statement: Option<Result<Statement>>,
    id: Option<T>,
}

impl<T: SqlType> Task for InsertId<T> {
    type Output = T;
    fn next(&mut self) -> Result<Option<Statement>> {
        self.statement.take().transpose()
    }
    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        self.id = Some(cells.read("generated key")?);
        Ok(true)
    }
    fn done(&mut self, done: Done) -> Result<()> {
        if let (Some(value), None) = (done.generated, &self.id) {
            self.id = Some(Cells::new(&mut std::iter::once(value)).read("generated key")?);
        }
        Ok(())
    }
    fn finish(self) -> Result<T> {
        self.id.ok_or_else(|| Error::Unsupported("the database generated no key".to_owned()))
    }
}
