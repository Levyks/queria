use std::collections::VecDeque;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::expr::{Assign, Col};
use crate::node::{Node, Source, Tree};
use crate::query::Query;
use crate::render::{Backend, Conflict, ConflictTarget, Dialect, Renderer, Returning};
use crate::select::{Cells, Decode, Select};
use crate::table::{Table, TableInfo};
use crate::task::{self, Atomic, Collect, Done, ExactlyOne, Optional, Statement, Task, Writer};
use crate::value::{SqlType, Value};

/// Rows to insert. Made by `insert!`.
#[must_use = "an insert does nothing until `run` or `id`"]
#[derive(Clone)]
pub struct Insert<T> {
    cols: T,
    columns: Vec<&'static str>,
    rows: Vec<Vec<Tree>>,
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
        self.rows.push(row.into_iter().map(|a| a.value).collect());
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
        let key: Vec<_> = T::INFO.key().collect();
        let ignore = Conflict { key: &key, update: &[], any: true };
        db.run(self.task(self.ignore.then_some(&ignore)))
    }

    /// The SQL and parameters of `run`, for logging and tests. A long list can need several
    /// statements.
    pub fn to_sql(&self) -> Result<Vec<Statement>> {
        let key: Vec<_> = T::INFO.key().collect();
        let ignore = Conflict { key: &key, update: &[], any: true };
        self.statements(self.ignore.then_some(&ignore), None).into_iter().collect()
    }

    /// Inserts one row and returns the value the database generated for it.
    pub fn id<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, T::Generated>
    where
        D: Writer<T::Backend> + 'a,
        T::Generated: SqlType,
    {
        let source = Source::new(T::INFO);
        let generated = T::INFO.generated().filter(|_| T::Backend::DIALECT.returning());
        let returning = generated.map(|c| [Tree::new(Node::Column(source, c.name))]);
        let statement = if self.rows.len() == 1 && !self.ignore {
            task::renderer::<T::Backend>().insert(
                T::INFO,
                &self.columns,
                &self.rows,
                None,
                returning.as_ref().map(|columns| (source, &columns[..])),
            )
        } else {
            Err(Error::Unsupported("`id` needs an insert of exactly one row".to_owned()))
        };
        db.run(InsertId::<T::Generated> { statement: Some(statement), id: None })
    }

    fn task(&self, conflict: Option<&Conflict<'_>>) -> InsertAll {
        InsertAll { statements: self.statements(conflict, None), inserted: 0 }
    }

    fn statements(
        &self,
        conflict: Option<&Conflict<'_>>,
        returning: Option<(Source, &[Tree])>,
    ) -> VecDeque<Result<Statement>> {
        let dialect = T::Backend::DIALECT;
        statements(dialect, T::INFO, &self.columns, &self.rows, conflict, returning)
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
        let key: Vec<_> = T::INFO.key().collect();
        let ignore = Conflict { key: &key, update: &[], any: true };
        InsertReturning {
            rows: self.rows.len(),
            statements: self.statements(self.ignore.then_some(&ignore), Some((source, &columns))),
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

/// An insert that returns something of each new row. Made by [`Insert::returning`].
#[must_use = "an insert does nothing until `one` or `to_vec`"]
pub struct InsertReturning<R, B> {
    rows: usize,
    statements: VecDeque<Result<Statement>>,
    decoder: Arc<dyn Decode<Out = R>>,
    of: std::marker::PhantomData<fn() -> B>,
}

impl<R: Send + 'static, B: Backend> InsertReturning<R, B> {
    /// Inserts one row and returns what was asked of it.
    pub fn one<'a, D: Writer<B> + 'a>(self, db: D) -> B::Output<'a, R> {
        let rows = self.rows;
        let mut task = self.task(ExactlyOne(Optional(None)));
        if rows != 1 {
            let message = "`one` needs an insert of exactly one row".to_owned();
            task.statements = [Err(Error::Unsupported(message))].into();
        }
        db.run(task)
    }

    /// Inserts every row, or none, and returns what was asked of the ones that were added.
    pub fn to_vec<'a, D: Writer<B> + 'a>(self, db: D) -> B::Output<'a, Vec<R>> {
        db.run(self.task(Vec::new()))
    }

    /// The SQL and parameters, for logging and tests. A long list can need several
    /// statements.
    pub fn to_sql(self) -> Result<Vec<Statement>> {
        self.statements.into_iter().collect()
    }

    fn task<C: Collect<R>>(self, collect: C) -> Written<R, C> {
        Written { statements: self.statements, decoder: self.decoder, collect }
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
        db.run(Quiet(self.task()))
    }

    /// The SQL and parameters of `run`, for logging and tests. A list can need several
    /// statements.
    pub fn to_sql(&self) -> Result<Vec<Statement>> {
        self.task().statements.into_iter().collect()
    }

    fn task(&self) -> InsertAll {
        let key: Vec<_> = T::INFO.key().collect();
        let columns = &self.insert.columns;
        let known = !self.on.is_empty() && self.on.iter().all(|c| columns.contains(c));
        if T::Backend::DIALECT.needs_conflict_target() && !known && !columns.is_empty() {
            let message = "an upsert must set the columns that tell whether a row exists: the \
                           primary key, or the ones chosen with `.on(|t| t.column)`";
            let problem = Err(Error::Unsupported(message.to_owned()));
            return InsertAll { statements: [problem].into(), inserted: 0 };
        }
        let fixed = |c: &&str| key.contains(c) || self.on.contains(c) || self.keep.contains(c);
        let update: Vec<_> = columns.iter().copied().filter(|c| !fixed(c)).collect();
        self.insert.task(Some(&Conflict { key: &self.on, update: &update, any: false }))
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
        let written = || T::INFO.columns.iter().filter(|c| !c.generated);
        let row = |row| {
            let values = T::values(row).into_iter().zip(written());
            values.map(|(value, column)| Tree::new(Node::Param(value, column.kind))).collect()
        };
        let insert = Insert {
            cols: self.cols,
            columns: written().map(|c| c.name).collect(),
            rows: rows.into_iter().map(row).collect(),
            ignore: false,
        };
        insert.run(db)
    }
}

fn statements(
    dialect: &'static dyn Dialect,
    table: &'static TableInfo,
    columns: &[&'static str],
    rows: &[Vec<Tree>],
    conflict: Option<&Conflict<'_>>,
    returning: Option<(Source, &[Tree])>,
) -> VecDeque<Result<Statement>> {
    let render = |rows: &[Vec<Tree>]| {
        Renderer::new(dialect).insert(table, columns, rows, conflict, returning)
    };
    // Databases allow up to 65 535 parameters.
    let most = (65_535 / columns.len().max(1)).max(1);
    let overwrites = conflict.is_some_and(|c| !c.update.is_empty());
    let next = |left: usize| dialect.rows_per_insert(left.min(most), overwrites).clamp(1, left);
    if rows.len() > 1 && next(rows.len()) > 1 {
        let (mut statements, mut left) = (VecDeque::new(), rows);
        while !left.is_empty() {
            let (now, later) = left.split_at(next(left.len()));
            statements.push_back(render(now));
            left = later;
        }
        return statements;
    }
    let values: Option<Vec<Vec<Value>>> = rows
        .iter()
        .map(|row| {
            let value = |tree: &Tree| match &**tree {
                Node::Param(value, _) => Some(value.clone()),
                _ => None,
            };
            row.iter().map(value).collect()
        })
        .collect();
    match values {
        // The same statement for every row.
        Some(mut values) if values.len() > 1 => {
            let first = render(&rows[..1]).map(|mut statement| {
                values.remove(0);
                statement.repeat = values;
                statement
            });
            VecDeque::from([first])
        }
        _ => rows.chunks(1).map(render).collect(),
    }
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

impl<T: SqlType> InsertId<T> {
    fn read(&mut self, value: Value) -> Result<()> {
        let id = T::from_value(value)
            .map_err(|e| Error::Decode { column: "generated key".to_owned(), message: e.0 })?;
        self.id = Some(id);
        Ok(())
    }
}

impl<T: SqlType> Task for InsertId<T> {
    type Output = T;
    fn next(&mut self) -> Result<Option<Statement>> {
        self.statement.take().transpose()
    }
    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        self.read(cells.raw())?;
        Ok(true)
    }
    fn done(&mut self, done: Done) -> Result<()> {
        match done.generated {
            Some(value) if self.id.is_none() => self.read(value),
            _ => Ok(()),
        }
    }
    fn finish(self) -> Result<T> {
        self.id.ok_or_else(|| Error::Unsupported("the database generated no key".to_owned()))
    }
}
