use std::path::Path;
use std::sync::Arc;

use queria::blocking::{self, Begin, Savepoint};
use queria::{
    Atomic, Backend, Cells, Dialect, Done, Error, Reader, Result, Statement, Task, Value, Writer,
};
use rusqlite::fallible_iterator::FallibleIterator;

use crate::Sqlite;
use crate::connect::Database;
use crate::convert::{Param, convert, error, from_sqlite};

/// An SQLite database. Cloning it is cheap, and every clone is the same database.
///
/// Used directly, each call is its own transaction. Use [`Db::write`] or [`Db::read`] to
/// make several calls one.
///
/// In a file, any number of threads can read at the same time, also while one writes. Writing
/// is one after the other, and calls wait for their turn. In memory there is a single
/// connection, so everything is one after the other.
#[derive(Clone)]
pub struct Db {
    pub(crate) database: Arc<Database>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("in_memory", &self.database.in_memory()).finish_non_exhaustive()
    }
}

impl Db {
    /// Opens a database file, creating it if needed.
    ///
    /// It uses a write-ahead log, which adds the files `-wal` and `-shm` next to it, checks
    /// foreign keys, and waits up to five seconds for other programs that write to the file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Db::open_with(path, |_| Ok(()))
    }

    /// [`Db::open`], with something to do for every connection it makes, such as other
    /// settings, or functions of your own for `sql_fn!`:
    ///
    /// `Db::open_with("app.db", |c| c.execute_batch("PRAGMA synchronous = FULL"))`
    pub fn open_with(
        path: impl AsRef<Path>,
        setup: impl Fn(&rusqlite::Connection) -> rusqlite::Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        let path = Some(path.as_ref().to_owned());
        Ok(Db { database: Arc::new(Database::open(path, Box::new(setup))?) })
    }

    /// A new database that disappears with its last handle. The path `:memory:` does the same.
    pub fn in_memory() -> Result<Self> {
        Db::in_memory_with(|_| Ok(()))
    }

    /// [`Db::in_memory`], with something to do for its connection. See [`Db::open_with`].
    pub fn in_memory_with(
        setup: impl Fn(&rusqlite::Connection) -> rusqlite::Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        Ok(Db { database: Arc::new(Database::open(None, Box::new(setup))?) })
    }

    /// The same database. In SQLite, a transaction that writes always runs alone, so this
    /// changes nothing. It is here because the other adapters have it.
    pub fn serializable(self) -> Self {
        self
    }

    /// Uses the connection that writes, for what this library doesn't cover, such as a
    /// backup. It isn't reset afterwards.
    pub fn with_connection<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let connection = blocking::Pool::connection(self, Begin::Write)?;
        f(connection.inner()).map_err(error)
    }

    /// Runs a transaction. It is saved if the closure returns `Ok`, and undone if it
    /// returns `Err` or panics.
    ///
    /// The closure can run again when another program got in the way, so it must not do
    /// anything outside the database. Give that to [`WriteTx::after_commit`]. To leave
    /// with an error of your own, use [`Error::other`] or [`Db::try_write`].
    pub fn write<'env, T>(&self, f: impl Fn(&WriteTx<'env>) -> Result<T>) -> Result<T> {
        self.try_write(f)
    }

    /// [`Db::write`] with any error type. The compiler often can't work out which one, so
    /// name it: `db.try_write::<_, MyError>(|tx| ...)`.
    pub fn try_write<'env, T, E: From<Error>>(
        &self,
        f: impl Fn(&WriteTx<'env>) -> Result<T, E>,
    ) -> Result<T, E> {
        blocking::write(self, Begin::Write, f)
    }

    /// Starts a transaction to end with [`WriteTx::commit`]. Dropping it undoes it. Until
    /// then, nobody else can write.
    ///
    /// Prefer [`Db::write`].
    pub fn begin<'env>(&self) -> Result<WriteTx<'env>> {
        blocking::begin(self, Begin::Write)
    }

    /// Runs several reads that see the same moment, whatever others write meanwhile.
    pub fn read<T>(&self, f: impl FnOnce(&ReadTx) -> Result<T>) -> Result<T> {
        self.try_read(f)
    }

    /// [`Db::read`] with any error type.
    pub fn try_read<T, E: From<Error>>(
        &self,
        f: impl FnOnce(&ReadTx) -> Result<T, E>,
    ) -> Result<T, E> {
        blocking::read(self, f)
    }
}

/// A transaction that can only read. See [`Db::read`].
pub type ReadTx = blocking::ReadTx<Connection>;

/// A transaction. See [`Db::write`] and [`Db::begin`].
pub type WriteTx<'env> = blocking::WriteTx<'env, Connection>;

impl blocking::Pool for Db {
    type Connection = Connection;

    fn connection(&self, begin: Begin) -> Result<Connection> {
        let writes = begin != Begin::Read || self.database.in_memory();
        let inner = match writes {
            true => self.database.take_writer()?,
            false => self.database.take_reader()?,
        };
        let database = Arc::clone(&self.database);
        Ok(Connection { inner: Some(inner), database, writes, altered: false })
    }
}

/// A connection in use. Dropping it undoes what wasn't committed, and gives it to the next
/// one.
pub struct Connection {
    /// `None` only while dropping it.
    inner: Option<rusqlite::Connection>,
    database: Arc<Database>,
    writes: bool,
    /// Handwritten SQL may have changed its settings, so nobody else gets it.
    pub(crate) altered: bool,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else { return };
        let undone = inner.is_autocommit() || inner.execute_batch("ROLLBACK").is_ok();
        // One in memory is the database, so it stays whatever was done to it.
        let usable = undone && (!self.altered || self.database.in_memory());
        match self.writes {
            true => self.database.give_back_writer(usable.then_some(inner)),
            false if usable => self.database.give_back_reader(inner),
            false => {}
        }
    }
}

impl Connection {
    pub(crate) fn inner(&self) -> &rusqlite::Connection {
        self.inner.as_ref().expect("it is there until dropped")
    }

    pub(crate) fn inner_mut(&mut self) -> &mut rusqlite::Connection {
        self.inner.as_mut().expect("it is there until dropped")
    }

    /// Runs a command that has no parameters and returns nothing.
    fn command(&self, sql: &str) -> Result<()> {
        let mut statement = self.inner().prepare_cached(sql).map_err(error)?;
        statement.raw_execute().map(drop).map_err(error)
    }
}

impl blocking::Connection for Connection {
    fn begin(&mut self, begin: Begin) -> Result<()> {
        self.command(match begin {
            Begin::Read => "BEGIN",
            // Takes its turn now. Later, a transaction that has read something couldn't
            // write any more if somebody else did in between.
            Begin::Write | Begin::Serializable => "BEGIN IMMEDIATE",
        })
    }

    fn savepoint(&mut self, step: Savepoint, number: u32) -> Result<()> {
        self.command(&step.sql(number))
    }

    fn run<K: Task>(&mut self, mut task: K) -> Result<K::Output> {
        while let Some(statement) = task.next()? {
            self.altered |= changes_settings(&statement);
            let done = execute(self.inner(), &statement, &mut task)?;
            task.done(done)?;
        }
        task.finish()
    }

    fn commit(&mut self) -> Result<()> {
        self.command("COMMIT")
    }

    fn is_open(&self) -> bool {
        !self.inner().is_autocommit()
    }
}

/// Whether a statement may leave something on the connection, such as a temporary table. If it
/// doesn't, a new connection is made for nothing, which is all.
fn changes_settings(statement: &Statement) -> bool {
    if statement.is_about_rows() {
        return false;
    }
    let sql = statement.sql.to_ascii_lowercase();
    ["pragma", "attach", "detach", "temp"].iter().any(|word| sql.contains(word))
}

/// Whether a statement can go to a connection that only reads. A word that is there for
/// another reason only makes it wait for its turn to write.
fn only_reads(statement: &Statement) -> bool {
    if statement.starts_with("SELECT") || statement.starts_with("VALUES") {
        return true;
    }
    let writes = || {
        let mut words = statement.sql.split(|c: char| !(c.is_alphanumeric() || c == '_'));
        words.any(|word| {
            ["INSERT", "UPDATE", "DELETE", "REPLACE"].iter().any(|w| w.eq_ignore_ascii_case(word))
        })
    };
    statement.starts_with("WITH") && !writes()
}

fn execute(
    connection: &rusqlite::Connection,
    statement: &Statement,
    task: &mut impl Task,
) -> Result<Done> {
    let Statement { sql, params, repeat, .. } = statement;
    if params.is_empty() && !statement.is_about_rows() && !task.wants_names() {
        // This may be several statements.
        let before = connection.total_changes();
        run_script(connection, sql).map_err(|e| task.failed(error(e)))?;
        let affected = connection.total_changes() - before;
        return Ok(Done { affected, ..Done::default() });
    }
    let mut prepared = connection.prepare_cached(sql).map_err(|e| task.failed(error(e)))?;
    let count = prepared.parameter_count();
    if count != params.len() {
        // SQLite would take NULL for the ones that are missing.
        let given = params.len();
        let message = format!("the SQL has {count} parameters, and {given} values were bound");
        return Err(Error::Unsupported(message));
    }
    let before = connection.total_changes();
    let mut done = Done::default();
    for params in std::iter::once(params).chain(repeat) {
        done.affected += once(connection, &mut prepared, params, task)?;
    }
    if connection.total_changes() == before {
        // SQLite only counts for some statements, and still tells the number of the one
        // before after others.
        done.affected = 0;
    }
    Ok(done)
}

/// Runs any number of statements, each to its end.
pub(crate) fn run_script(connection: &rusqlite::Connection, sql: &str) -> rusqlite::Result<()> {
    let mut statements = rusqlite::Batch::new(connection, sql);
    while let Some(mut statement) = statements.next()? {
        let mut rows = statement.raw_query();
        while rows.next()?.is_some() {}
    }
    Ok(())
}

/// Runs a prepared statement with one list of parameters. Returns how many rows it changed.
fn once(
    connection: &rusqlite::Connection,
    prepared: &mut rusqlite::Statement<'_>,
    params: &[Value],
    task: &mut impl Task,
) -> Result<u64> {
    for (i, param) in params.iter().enumerate() {
        prepared.raw_bind_parameter(i + 1, Param(param)).map_err(error)?;
    }
    if prepared.column_count() == 0 {
        let changed = prepared.raw_execute().map_err(|e| task.failed(error(e)))?;
        return Ok(changed as u64);
    }
    let writes = !prepared.readonly();
    let mut rows = prepared.raw_query();
    // Only known once it runs: if a table changed since it was prepared, SQLite prepares it
    // again then, and `SELECT *` has other columns.
    let mut columns = None;
    while let Some(row) = rows.next().map_err(|e| task.failed(error(e)))? {
        let columns = match columns {
            Some(columns) => columns,
            None => {
                name_columns(row.as_ref(), task)?;
                *columns.insert(row.as_ref().column_count())
            }
        };
        // Every column is there, as they come from the same statement.
        let mut values = (0..columns).map(|i| row.get_ref(i).map_or(Value::Null, from_sqlite));
        if !task.row(&mut Cells::converting(&mut values, |value, kind, _| convert(value, kind)))? {
            // What writes has to come to its end.
            while writes && rows.next().map_err(|e| task.failed(error(e)))?.is_some() {}
            break;
        }
    }
    drop(rows);
    if columns.is_none() {
        name_columns(prepared, task)?;
    }
    Ok(if writes { connection.changes() } else { 0 })
}

fn name_columns(prepared: &rusqlite::Statement<'_>, task: &mut impl Task) -> Result<()> {
    if !task.wants_names() {
        return Ok(());
    }
    let names: Vec<_> = prepared.column_names().map(str::to_owned).collect();
    task.names(&names)
}

/// A task whose first statement was asked for already.
struct Started<K> {
    first: Option<Statement>,
    task: K,
}

impl<K: Task> Task for Started<K> {
    type Output = K::Output;
    fn wants_names(&self) -> bool {
        self.task.wants_names()
    }
    fn next(&mut self) -> Result<Option<Statement>> {
        self.first.take().map_or_else(|| self.task.next(), |first| Ok(Some(first)))
    }
    fn names(&mut self, names: &[String]) -> Result<()> {
        self.task.names(names)
    }
    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        self.task.row(cells)
    }
    fn done(&mut self, done: Done) -> Result<()> {
        self.task.done(done)
    }
    fn failed(&self, error: Error) -> Error {
        self.task.failed(error)
    }
    fn finish(self) -> Result<K::Output> {
        self.task.finish()
    }
}

impl Reader<Sqlite> for &Db {
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> Result<K::Output>
    where
        Self: 'a,
    {
        let mut task = make(Sqlite::DIALECT);
        let begin = match task.atomic() {
            Atomic::No => {
                let Some(first) = task.next()? else { return task.finish() };
                let begin = if only_reads(&first) { Begin::Read } else { Begin::Write };
                let mut connection = blocking::Pool::connection(self, begin)?;
                let task = Started { first: Some(first), task };
                return blocking::Connection::run(&mut connection, task);
            }
            Atomic::Read => Begin::Read,
            Atomic::Write => Begin::Write,
        };
        blocking::run(&mut blocking::Pool::connection(self, begin)?, task)
    }
}
impl Writer<Sqlite> for &Db {}

impl Reader<Sqlite> for &ReadTx {
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> Result<K::Output>
    where
        Self: 'a,
    {
        self.run_task(make(Sqlite::DIALECT))
    }
}

impl Reader<Sqlite> for &WriteTx<'_> {
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> Result<K::Output>
    where
        Self: 'a,
    {
        self.run_task(make(Sqlite::DIALECT))
    }
}
impl Writer<Sqlite> for &WriteTx<'_> {}
