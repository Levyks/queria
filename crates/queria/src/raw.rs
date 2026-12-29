//! SQL written by hand. Nothing about it is checked before it runs.

use std::marker::PhantomData;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::render::Backend;
use crate::select::{Cells, Convert};
use crate::task::{
    Atomic, Change, Collect, Each, ExactlyOne, First, Optional, Reader, Statement, Task, Writer,
};
use crate::value::{Kind, SqlType, Value};

/// Handwritten SQL and its parameters.
#[derive(Clone)]
#[must_use = "SQL does nothing until it runs, for example with `to_vec`"]
pub struct Sql<B> {
    statement: Statement,
    of: PhantomData<fn() -> B>,
}

/// Runs SQL written by hand, with the database's own placeholders.
pub fn sql<B>(text: impl Into<String>) -> Sql<B> {
    Sql { statement: Statement::new(text.into(), Vec::new()), of: PhantomData }
}

impl<B: Backend> Sql<B> {
    /// Adds the value of the next placeholder. Values are sent apart from the text.
    pub fn bind<T, V: Bind<T>>(mut self, value: V) -> Self {
        self.statement.kinds.push(V::BOUND);
        self.statement.params.push(value.bind());
        self
    }

    fn fetch<T: FromRow, C: Collect<T>>(self, collect: C) -> FetchRaw<T, C> {
        FetchRaw { statement: Some(self.statement), names: Arc::new([]), collect, of: PhantomData }
    }

    /// Every row.
    pub fn to_vec<'a, T: FromRow>(self, db: impl Reader<B> + 'a) -> B::Output<'a, Vec<T>> {
        db.run(|_| self.fetch(Vec::new()))
    }

    /// The first row, or `None`. The rest of the result isn't waited for, so don't use this
    /// for a `SELECT` whose functions write something.
    pub fn first<'a, T: FromRow>(self, db: impl Reader<B> + 'a) -> B::Output<'a, Option<T>> {
        db.run(|_| self.fetch(First(None)))
    }

    /// The only row. None or several are an error.
    pub fn one<'a, T: FromRow>(self, db: impl Reader<B> + 'a) -> B::Output<'a, T> {
        db.run(|_| self.fetch(ExactlyOne(Optional(None))))
    }

    /// The only row, or `None`. Several are an error.
    pub fn optional<'a, T: FromRow>(self, db: impl Reader<B> + 'a) -> B::Output<'a, Option<T>> {
        db.run(|_| self.fetch(Optional(None)))
    }

    /// Calls a function for each row, without keeping them all in memory. An error stops
    /// it.
    pub fn each<'a, T: FromRow>(
        self,
        db: impl Reader<B> + 'a,
        f: impl FnMut(T) -> Result<()> + Send + 'a,
    ) -> B::Output<'a, ()> {
        db.run(|_| self.fetch(Each(f)))
    }

    /// Runs a statement that returns no rows, and returns how many it changed.
    pub fn execute<'a>(self, db: impl Writer<B> + 'a) -> B::Output<'a, u64> {
        db.run(|_| Change {
            statement: Some(Ok(self.statement)),
            affected: 0,
            atomic: Atomic::No,
            finish: Ok,
        })
    }
}

/// A value for [`Sql::bind`]. `T` is its type without references.
pub trait Bind<T> {
    #[doc(hidden)]
    const BOUND: Kind;
    #[doc(hidden)]
    fn bind(self) -> Value;
}
impl<T: SqlType> Bind<T> for T {
    const BOUND: Kind = T::KIND;
    fn bind(self) -> Value {
        self.to_value()
    }
}
impl<T: SqlType> Bind<T> for &T {
    const BOUND: Kind = T::KIND;
    fn bind(self) -> Value {
        self.to_value()
    }
}
impl<T: SqlType<Base = T>> Bind<Option<T>> for Option<&T> {
    const BOUND: Kind = T::KIND;
    fn bind(self) -> Value {
        self.map_or(Value::Null, T::to_value)
    }
}
impl Bind<Option<String>> for Option<&str> {
    const BOUND: Kind = Kind::Text;
    fn bind(self) -> Value {
        self.map_or(Value::Null, |text| Value::Text(text.to_owned()))
    }
}
impl Bind<String> for &str {
    const BOUND: Kind = Kind::Text;
    fn bind(self) -> Value {
        Value::Text(self.to_owned())
    }
}

/// A row of handwritten SQL.
pub struct RawRow {
    names: Arc<[String]>,
    values: Vec<Value>,
    convert: Convert,
}

impl RawRow {
    /// Takes a column by name, ignoring case. Each can be taken once.
    pub fn take<T: SqlType>(&mut self, name: &str) -> Result<T> {
        let index = self.names.iter().position(|n| n.eq_ignore_ascii_case(name));
        let index = index.ok_or_else(|| Error::Decode {
            column: name.to_owned(),
            message: format!("the query doesn't return it, only {}", self.names.join(", ")),
        })?;
        self.take_at(index)
    }

    /// Takes a column by position, starting at 0.
    pub fn take_at<T: SqlType>(&mut self, index: usize) -> Result<T> {
        let column =
            || self.names.get(index).cloned().unwrap_or_else(|| format!("number {}", index + 1));
        let Some(value) = self.values.get_mut(index) else {
            return Err(Error::Decode {
                column: column(),
                message: format!("the query returns {} columns", self.values.len()),
            });
        };
        let value = (self.convert)(std::mem::replace(value, Value::Null), T::KIND, T::NULLABLE);
        T::from_value(value).map_err(|e| Error::Decode { column: column(), message: e.0 })
    }
}

/// A result of handwritten SQL: one value, a tuple, or a struct with `#[derive(FromRow)]`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be read from a row",
    note = "add `#[derive(FromRow)]`"
)]
pub trait FromRow: Send + 'static + Sized {
    fn from_row(row: &mut RawRow) -> Result<Self>;
}

impl<T: SqlType> FromRow for T {
    fn from_row(row: &mut RawRow) -> Result<T> {
        row.take_at(0)
    }
}

macro_rules! tuples {
    ($($name:ident $index:tt),*) => {
        impl<$($name: SqlType),*> FromRow for ($($name,)*) {
            fn from_row(row: &mut RawRow) -> Result<Self> {
                Ok(($(row.take_at::<$name>($index)?,)*))
            }
        }
    };
}
tuples!(A 0);
tuples!(A 0, B 1);
tuples!(A 0, B 1, C 2);
tuples!(A 0, B 1, C 2, D 3);
tuples!(A 0, B 1, C 2, D 3, E 4);
tuples!(A 0, B 1, C 2, D 3, E 4, F 5);
tuples!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuples!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

struct FetchRaw<T, C> {
    statement: Option<Statement>,
    names: Arc<[String]>,
    collect: C,
    of: PhantomData<fn() -> T>,
}

impl<T: FromRow, C: Collect<T>> Task for FetchRaw<T, C> {
    type Output = C::Output;
    fn wants_names(&self) -> bool {
        true
    }
    fn next(&mut self) -> Result<Option<Statement>> {
        Ok(self.statement.take())
    }
    fn names(&mut self, names: &[String]) -> Result<()> {
        self.names = names.into();
        Ok(())
    }
    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        let values = (0..self.names.len()).map(|_| cells.raw()).collect();
        let mut row = RawRow { names: self.names.clone(), values, convert: cells.convert };
        self.collect.push(T::from_row(&mut row)?)
    }
    fn finish(self) -> Result<C::Output> {
        self.collect.finish()
    }
}
