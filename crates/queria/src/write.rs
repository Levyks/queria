use std::collections::VecDeque;

use crate::error::{Error, Result};
use crate::expr::Assign;
use crate::node::{Node, Source, Tree};
use crate::query::Query;
use crate::render::{Backend, Conflict};
use crate::select::Cells;
use crate::table::{Table, TableInfo};
use crate::task::{self, Done, Statement, Task, Writer};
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
        let ignore = Conflict { key: &key, update: &[] };
        db.run(self.task(self.ignore.then_some(&ignore)))
    }

    /// Inserts one row and returns the value the database generated for it.
    pub fn id<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, T::Generated>
    where
        D: Writer<T::Backend> + 'a,
        T::Generated: SqlType,
    {
        let generated = T::INFO.columns.iter().find(|c| c.generated).map(|c| c.name);
        let returning = generated.filter(|_| T::Backend::DIALECT.returning());
        let statement = if self.rows.len() == 1 && !self.ignore {
            task::renderer::<T::Backend>().insert(
                T::INFO,
                &self.columns,
                &self.rows,
                None,
                returning,
            )
        } else {
            Err(Error::Unsupported("`id` needs an insert of exactly one row".to_owned()))
        };
        db.run(InsertId::<T::Generated> { statement: Some(statement), id: None })
    }

    fn task(&self, conflict: Option<&Conflict<'_>>) -> InsertAll {
        InsertAll {
            statements: statements::<T::Backend>(T::INFO, &self.columns, &self.rows, conflict),
            inserted: 0,
        }
    }

    /// Overwrites rows whose key already exists, except the columns in `keep`.
    #[doc(hidden)]
    pub fn upsert<const N: usize>(self, keep: impl FnOnce(T) -> [&'static str; N]) -> Upsert<T> {
        let keep = keep(self.cols).to_vec();
        Upsert { insert: self, keep }
    }
}

/// Rows to insert or overwrite. Made by `upsert!`.
#[must_use = "an upsert does nothing until `run`"]
#[derive(Clone)]
pub struct Upsert<T> {
    insert: Insert<T>,
    keep: Vec<&'static str>,
}

impl<T: Table> Upsert<T> {
    /// Writes every row, or none.
    pub fn run<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, ()>
    where
        D: Writer<T::Backend> + 'a,
    {
        let key: Vec<_> = T::INFO.key().collect();
        let update: Vec<_> = self
            .insert
            .columns
            .iter()
            .copied()
            .filter(|c| !key.contains(c) && !self.keep.contains(c))
            .collect();
        let conflict = Conflict { key: &key, update: &update };
        db.run(Quiet(self.insert.task(Some(&conflict))))
    }
}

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

fn statements<B: Backend>(
    table: &'static TableInfo,
    columns: &[&'static str],
    rows: &[Vec<Tree>],
    conflict: Option<&Conflict<'_>>,
) -> VecDeque<Result<Statement>> {
    let render =
        |rows: &[Vec<Tree>]| task::renderer::<B>().insert(table, columns, rows, conflict, None);
    // Databases allow up to 65 535 parameters.
    let size = B::DIALECT.rows_per_insert().min(65_535 / columns.len().max(1)).max(1);
    if size > 1 {
        return rows.chunks(size).map(render).collect();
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

struct InsertAll {
    statements: VecDeque<Result<Statement>>,
    inserted: u64,
}

impl Task for InsertAll {
    type Output = u64;
    fn atomic(&self) -> bool {
        self.statements.len() > 1
            || self
                .statements
                .front()
                .is_some_and(|s| s.as_ref().is_ok_and(|s| !s.repeat.is_empty()))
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
    fn atomic(&self) -> bool {
        self.0.atomic()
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
