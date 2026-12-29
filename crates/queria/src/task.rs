//! Running things. An operation is a small state machine that asks for statements, so
//! that a blocking and an asynchronous adapter can both drive it.

use crate::error::{Error, Result};
use crate::render::{Backend, Dialect, Renderer};
use crate::select::{Cells, Decode};
use crate::value::{Kind, Value};

/// One statement to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub sql: String,
    pub params: Vec<Value>,
    /// What each parameter is, which a NULL doesn't tell. Empty where nobody knows.
    pub kinds: Vec<Kind>,
    /// More parameter lists to run the same statement with.
    pub repeat: Vec<Vec<Value>>,
    /// The rows it returns, for a database with [`Returned::Output`](crate::Returned::Output).
    pub output: Option<Output>,
    /// The types of the parameters after `params`, which the statement fills. Their values are
    /// passed on as rows. For a database with [`Returned::Into`](crate::Returned::Into).
    pub into: Vec<Kind>,
}

/// The list after `OUTPUT`.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// The table that is written.
    pub table: &'static str,
    /// Where the list ends in the SQL. `INTO` would stand there.
    pub end: usize,
    /// What each item is, as far as anyone knows.
    pub kinds: Vec<Option<Kind>>,
}

impl Statement {
    pub fn new(sql: String, params: Vec<Value>) -> Self {
        let (kinds, repeat, into) = (Vec::new(), Vec::new(), Vec::new());
        Statement { sql, params, kinds, repeat, output: None, into }
    }

    /// Whether it reads or changes rows. Others, such as `CREATE` and `SET`, can't always
    /// be prepared, and may change how later statements behave.
    pub fn is_about_rows(&self) -> bool {
        let words =
            ["SELECT", "INSERT", "UPDATE", "DELETE", "REPLACE", "WITH", "MERGE", "VALUES", "TABLE"];
        words.iter().any(|word| self.starts_with(word))
    }

    /// Whether the first word of the SQL is this one, after comments and parentheses.
    pub fn starts_with(&self, word: &str) -> bool {
        let mut rest = self.sql.as_str();
        loop {
            rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
            let end = if rest.starts_with("--") || rest.starts_with('#') {
                rest.find('\n')
            } else if rest.starts_with("/*") && !rest.starts_with("/*!") {
                // `/*! ... */` is code for MySQL.
                rest.find("*/").map(|end| end + 1)
            } else {
                let first = rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).next();
                return first.is_some_and(|first| first.eq_ignore_ascii_case(word));
            };
            match end {
                Some(end) => rest = &rest[end + 1..],
                None => return false,
            }
        }
    }
}

/// The SQL, and its parameters in a comment. They aren't put into the text: this is for
/// reading, not for running.
impl std::fmt::Display for Statement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.sql)?;
        for (i, param) in self.params.iter().enumerate() {
            let before = if i == 0 { "\n-- " } else { ", " };
            write!(f, "{before}{param:?}")?;
        }
        match self.repeat.len() {
            0 => Ok(()),
            1 => f.write_str("\n-- and once more with other values"),
            more => write!(f, "\n-- and {more} more times with other values"),
        }
    }
}

/// What a statement did, besides returning rows.
#[derive(Debug, Clone, Default)]
pub struct Done {
    /// Rows that were changed, inserted or deleted.
    pub affected: u64,
    /// Rows an update found, if the database counts them apart from `affected`.
    pub matched: Option<u64>,
    /// The key generated for an inserted row, when the database reports it separately.
    pub generated: Option<Value>,
}

/// What the statements of an operation need from each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Atomic {
    /// It sends one statement, which needs nothing.
    No,
    /// It only reads, and every statement must see the same moment.
    Read,
    /// All of its changes are saved, or none.
    Write,
}

/// An operation, driven by an adapter in this order:
///
/// 1. `next` until it returns `None`.
/// 2. After each statement, `names` and one `row` per row, stopping when it returns
///    `false`, then `done`.
/// 3. `finish`.
///
/// After an error the adapter passes it to `failed`, and undoes what the operation did
/// unless it is [`Atomic::No`].
pub trait Task: Send {
    type Output: Send;

    fn atomic(&self) -> Atomic {
        Atomic::No
    }

    /// Whether `next` doesn't depend on what earlier statements returned. Then an adapter may
    /// call it until the end first, and send every statement without waiting in between.
    fn independent(&self) -> bool {
        false
    }

    /// Whether `names` is needed.
    fn wants_names(&self) -> bool {
        false
    }

    fn next(&mut self) -> Result<Option<Statement>>;

    fn names(&mut self, _names: &[String]) -> Result<()> {
        Ok(())
    }

    fn row(&mut self, _cells: &mut Cells<'_>) -> Result<bool> {
        Ok(true)
    }

    fn done(&mut self, _done: Done) -> Result<()> {
        Ok(())
    }

    /// Forgets everything that was read, so that `next` begins with the first statement again.
    /// Returns whether it can do that.
    fn start_over(&mut self) -> bool {
        false
    }

    /// Adds what the operation knows to an error from the database.
    fn failed(&self, error: Error) -> Error {
        error
    }

    fn finish(self) -> Result<Self::Output>;
}

/// A database or a transaction that can read.
#[diagnostic::on_unimplemented(message = "`{Self}` can't run queries")]
pub trait Reader<B: Backend>: Copy {
    /// Runs what `make` returns. It gets the dialect of the server, which can depend on its
    /// version, so nothing is written before there is a connection.
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> B::Output<'a, K::Output>
    where
        Self: 'a;
}

/// A database or a transaction that can also write.
#[diagnostic::on_unimplemented(
    message = "only a `Db`, or a transaction that writes, can run this",
    label = "this can't write",
    note = "use `db.write(|tx| ...)` for a transaction that writes"
)]
pub trait Writer<B: Backend>: Reader<B> {}

/// How the rows of a query become its result.
pub(crate) trait Collect<T>: Send {
    type Output: Send;
    /// Takes one row. Returns whether it wants more.
    fn push(&mut self, row: T) -> Result<bool>;
    fn finish(self) -> Result<Self::Output>;
}

impl<T: Send> Collect<T> for Vec<T> {
    type Output = Vec<T>;
    fn push(&mut self, row: T) -> Result<bool> {
        Vec::push(self, row);
        Ok(true)
    }
    fn finish(self) -> Result<Vec<T>> {
        Ok(self)
    }
}

pub(crate) struct First<T>(pub Option<T>);

impl<T: Send> Collect<T> for First<T> {
    type Output = Option<T>;
    fn push(&mut self, row: T) -> Result<bool> {
        self.0 = Some(row);
        Ok(false)
    }
    fn finish(self) -> Result<Option<T>> {
        Ok(self.0)
    }
}

pub(crate) struct Optional<T>(pub Option<T>);

impl<T: Send> Collect<T> for Optional<T> {
    type Output = Option<T>;
    fn push(&mut self, row: T) -> Result<bool> {
        if self.0.is_some() {
            return Err(Error::TooManyRows);
        }
        self.0 = Some(row);
        Ok(true)
    }
    fn finish(self) -> Result<Option<T>> {
        Ok(self.0)
    }
}

pub(crate) struct ExactlyOne<T>(pub Optional<T>);

impl<T: Send> Collect<T> for ExactlyOne<T> {
    type Output = T;
    fn push(&mut self, row: T) -> Result<bool> {
        self.0.push(row)
    }
    fn finish(self) -> Result<T> {
        self.0.0.ok_or(Error::NoRows)
    }
}

pub(crate) struct Each<F>(pub F);

impl<T, F: FnMut(T) -> Result<()> + Send> Collect<T> for Each<F> {
    type Output = ();
    fn push(&mut self, row: T) -> Result<bool> {
        (self.0)(row).map(|()| true)
    }
    fn finish(self) -> Result<()> {
        Ok(())
    }
}

/// One query whose rows are decoded and collected.
pub(crate) struct Fetch<T, C> {
    pub statement: Option<Result<Statement>>,
    pub decoder: std::sync::Arc<dyn Decode<Out = T>>,
    pub collect: C,
}

impl<T: 'static, C: Collect<T>> Task for Fetch<T, C> {
    type Output = C::Output;
    fn next(&mut self) -> Result<Option<Statement>> {
        self.statement.take().transpose()
    }
    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        self.collect.push(self.decoder.decode(cells)?)
    }
    fn finish(self) -> Result<C::Output> {
        self.collect.finish()
    }
}

/// One statement that changes rows, and what to make of the number.
pub(crate) struct Change<F> {
    pub statement: Option<Result<Statement>>,
    pub affected: u64,
    pub atomic: Atomic,
    pub finish: F,
}

impl<T: Send, F: FnOnce(u64) -> Result<T> + Send> Task for Change<F> {
    type Output = T;
    fn atomic(&self) -> Atomic {
        self.atomic
    }
    fn next(&mut self) -> Result<Option<Statement>> {
        self.statement.take().transpose()
    }
    fn done(&mut self, done: Done) -> Result<()> {
        // An update that finds a row already as wanted has still found it.
        self.affected += done.matched.unwrap_or(done.affected);
        Ok(())
    }
    fn finish(self) -> Result<T> {
        (self.finish)(self.affected)
    }
}

pub(crate) fn renderer<B: Backend>() -> Renderer {
    Renderer::new(B::DIALECT)
}

#[cfg(test)]
mod tests {
    use super::Statement;

    #[test]
    fn rows_or_something_else() {
        let about = |sql: &str| Statement::new(sql.to_owned(), Vec::new()).is_about_rows();
        for sql in [
            "SELECT 1",
            " select(1)",
            "-- a (b\n# c\nSELECT 1",
            "/* a */ (/* b */(Select 1) UNION SELECT 2)",
            "TABLE notes",
            "with x as (select 1) select 2",
        ] {
            assert!(about(sql), "{sql}");
        }
        for sql in
            ["", "SET x = 1", "/*! SELECT */ 1", "-- SELECT", "/* SELECT", "SELECTED", "CALL f()"]
        {
            assert!(!about(sql), "{sql}");
        }
    }
}
