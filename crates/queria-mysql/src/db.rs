use std::future::Future;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, Params, Pool};
use queria::transaction::{self, Begin, BoxFuture, Savepoint};
use queria::{
    Backend, Cells, Dialect, Done, Error, Reader, Result, Statement, Task, Value, Writer,
};

use crate::convert::{commit_error, error, from_wire, to_wire};

/// MySQL 8, over the network.
#[derive(Debug)]
pub struct MySql;

impl Backend for MySql {
    type Output<'a, T: Send + 'a> = BoxFuture<'a, T>;
    const DIALECT: &'static dyn Dialect = &queria_mysql_dialect::MySql { rows_per_insert: 500 };
}

/// A pool of connections to a MySQL server. Cloning it is cheap, and every clone is the
/// same pool.
///
/// It opens up to 100 connections when needed and keeps 10 of them open. To change that:
/// `mysql://user@host/database?pool_min=5&pool_max=20`. When all are busy, calls wait.
/// Connections keep their prepared statements between calls. After a statement that could
/// change how a connection behaves, such as `SET`, it is reset before anyone else gets it.
///
/// Used directly, each call is its own transaction. Use [`Db::write`] or [`Db::read`] to
/// make several calls one.
#[derive(Clone, Debug)]
pub struct Db {
    pool: Pool,
    serializable: bool,
}

impl Db {
    /// A pool for a URL such as `mysql://user:password@host:3306/database`. It connects
    /// when first used.
    ///
    /// Connections use UTC, so `TIMESTAMP` columns read as they are.
    pub fn connect(url: &str) -> Result<Self> {
        let opts = Opts::from_url(url).map_err(|e| error(e.into()))?;
        let mut setup = vec!["SET time_zone = '+00:00'".to_owned()];
        setup.extend(opts.setup().iter().cloned());
        // The default of 32 prepared statements for each connection is soon full.
        let cache = opts.stmt_cache_size().max(256);
        let opts = OptsBuilder::from_opts(opts).setup(setup).stmt_cache_size(cache);
        Ok(Db::new(Pool::new(opts)))
    }

    /// Uses a pool made with `mysql_async`. Its connections should use UTC, and must not
    /// have `client_found_rows`. Its `reset_connection` option has no effect here.
    pub fn new(pool: Pool) -> Self {
        Db { pool, serializable: false }
    }

    /// The same database, with stricter transactions: each one in [`Db::write`] behaves as
    /// if it ran alone.
    ///
    /// By default a transaction that reads a value and writes it back can overwrite a
    /// change made in between, unless it read with `for_update()`. Here it is noticed, and
    /// the transaction runs again. Other transactions wait more often.
    pub fn serializable(mut self) -> Self {
        self.serializable = true;
        self
    }

    /// The pool underneath, for what this library doesn't cover.
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Closes every connection. Without this, the server logs them as aborted.
    pub async fn close(self) -> Result<()> {
        self.pool.disconnect().await.map_err(error)
    }

    /// Runs a transaction: `db.write(async |tx| { ... }).await`. It is saved if the closure
    /// returns `Ok`, and undone if it returns `Err`, panics or is cancelled.
    ///
    /// The closure runs again when another transaction got in the way, so it must not do
    /// anything outside the database. Give that to [`WriteTx::after_commit`]. To leave
    /// with an error of your own, use [`Error::other`] or [`Db::try_write`].
    pub async fn write<T, F>(&self, f: impl Fn(WriteTx) -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        self.try_write(f).await
    }

    /// [`Db::write`] with any error type. The compiler often can't work out which one, so
    /// say it at the end of the closure: `Ok::<_, MyError>(())`.
    pub async fn try_write<T, E, F>(&self, f: impl Fn(WriteTx) -> F) -> Result<T, E>
    where
        E: From<Error>,
        F: Future<Output = Result<T, E>>,
    {
        transaction::write(self, self.kind(), f).await
    }

    /// Starts a transaction to end with [`WriteTx::commit`]. Dropping it undoes it.
    ///
    /// Prefer [`Db::write`], which also tries again after a conflict.
    pub async fn begin(&self) -> Result<WriteTx> {
        transaction::begin(self, self.kind()).await
    }

    fn kind(&self) -> Begin {
        if self.serializable { Begin::Serializable } else { Begin::Write }
    }

    /// Runs several reads that see the same moment, whatever others write meanwhile:
    /// `db.read(async |tx| { ... }).await`.
    pub async fn read<T, F>(&self, f: impl FnOnce(ReadTx) -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        self.try_read(f).await
    }

    /// [`Db::read`] with any error type.
    pub async fn try_read<T, E, F>(&self, f: impl FnOnce(ReadTx) -> F) -> Result<T, E>
    where
        E: From<Error>,
        F: Future<Output = Result<T, E>>,
    {
        transaction::read(self, f).await
    }
}

/// A transaction that can only read. See [`Db::read`].
pub type ReadTx = transaction::ReadTx<Connection>;

/// A transaction. See [`Db::write`].
///
/// Calls made at the same time, as with `join!`, wait for each other: a transaction is on
/// one connection.
pub type WriteTx = transaction::WriteTx<Connection>;

impl transaction::Pool for Db {
    type Connection = Connection;

    async fn connection(&self) -> Result<Connection> {
        let mut conn = self.pool.get_conn().await.map_err(error)?;
        conn.reset_connection(true);
        Ok(Connection { conn, altered: false })
    }
}

/// A connection from the pool.
///
/// The pool resets it afterwards, unless its work ended in an orderly way. Resetting undoes
/// an open transaction and forgets variables, but also every prepared statement. So
/// whatever stops halfway, such as a cancelled future, leaves nothing for the next user,
/// and usually the statements stay.
pub struct Connection {
    conn: Conn,
    /// Some statement may have changed how later ones behave.
    altered: bool,
}

impl Connection {
    async fn command(&mut self, sql: &str) -> Result<()> {
        self.conn.query_drop(sql).await.map_err(error)
    }

    async fn end(mut self, how: &str) -> Result<()> {
        self.conn.query_drop(how).await.map_err(commit_error)?;
        transaction::Connection::release(self);
        Ok(())
    }
}

impl transaction::Connection for Connection {
    // Only the failed statement is undone.
    const FAILURE_SPOILS: bool = false;

    fn dialect(&self) -> &'static dyn Dialect {
        MySql::DIALECT
    }

    async fn begin(&mut self, begin: Begin) -> Result<()> {
        const SNAPSHOT: &str = "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY";
        // A level is only for the next transaction.
        const LEVEL: &str = "SET TRANSACTION ISOLATION LEVEL";
        match begin {
            Begin::Write => self.command("START TRANSACTION").await,
            Begin::Serializable => {
                self.command(&format!("{LEVEL} SERIALIZABLE")).await?;
                self.command("START TRANSACTION").await
            }
            Begin::Read => {
                self.command(SNAPSHOT).await?;
                // The usual level gives a snapshot. On a server that has another one, MySQL
                // starts without it and says so in a warning.
                if self.conn.get_warnings() > 0 {
                    self.command("ROLLBACK").await?;
                    self.command(&format!("{LEVEL} REPEATABLE READ")).await?;
                    self.command(SNAPSHOT).await?;
                }
                Ok(())
            }
        }
    }

    async fn savepoint(&mut self, step: Savepoint, number: u32) -> Result<()> {
        self.command(&step.sql(number)).await
    }

    async fn run<K: Task>(&mut self, task: K) -> Result<K::Output> {
        drive(self, task).await
    }

    async fn commit(self) -> Result<()> {
        self.end("COMMIT").await
    }

    async fn rollback(self) -> Result<()> {
        self.end("ROLLBACK").await
    }

    async fn end_read(self) {
        // If this fails, the connection isn't used again.
        let _ = self.end("COMMIT").await;
    }

    /// Outside a transaction, nothing is left open.
    fn release(mut self) {
        self.conn.reset_connection(self.altered);
    }
}

impl Reader<MySql> for &Db {
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> BoxFuture<'a, K::Output>
    where
        Self: 'a,
    {
        Box::pin(transaction::run(self, make))
    }
}
impl Writer<MySql> for &Db {}

impl Reader<MySql> for &ReadTx {
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> BoxFuture<'a, K::Output>
    where
        Self: 'a,
    {
        Box::pin(self.run_task(make))
    }
}

impl Reader<MySql> for &WriteTx {
    fn run<'a, K: Task + 'a>(
        self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send + 'a,
    ) -> BoxFuture<'a, K::Output>
    where
        Self: 'a,
    {
        Box::pin(self.run_task(make))
    }
}
impl Writer<MySql> for &WriteTx {}

async fn drive<K: Task>(connection: &mut Connection, mut task: K) -> Result<K::Output> {
    while let Some(statement) = task.next()? {
        connection.altered |= !statement.is_about_rows();
        // The server sees `repeat` as one prepared statement sent several times.
        let as_text = statement.params.is_empty() && !statement.is_about_rows();
        let Statement { sql, params, repeat, .. } = statement;
        let mut done = execute(&mut connection.conn, &sql, params, as_text, &mut task).await?;
        for params in repeat {
            let next = execute(&mut connection.conn, &sql, params, false, &mut task).await?;
            done.affected += next.affected;
        }
        task.done(done)?;
    }
    task.finish()
}

async fn execute(
    connection: &mut Conn,
    sql: &str,
    params: Vec<Value>,
    as_text: bool,
    task: &mut impl Task,
) -> Result<Done> {
    if as_text {
        let result = connection.query_iter(sql).await;
        return read(result.map_err(|e| task.failed(error(e)))?, task).await;
    }
    let params = match params.len() {
        0 => Params::Empty,
        _ => Params::Positional(params.into_iter().map(to_wire).collect::<Result<_>>()?),
    };
    // Prepared once for each connection, which keeps the latest ones.
    let result = connection.exec_iter(sql, params).await;
    read(result.map_err(|e| task.failed(error(e)))?, task).await
}

async fn read<P: mysql_async::prelude::Protocol>(
    mut result: mysql_async::QueryResult<'_, '_, P>,
    task: &mut impl Task,
) -> Result<Done> {
    let info = result.info();
    // Rows matched: 1  Changed: 0  Warnings: 0
    let matched = info.strip_prefix("Rows matched: ").and_then(|rest| rest.split(' ').next());
    let done = Done {
        affected: result.affected_rows(),
        matched: matched.and_then(|count| count.parse().ok()),
        generated: result.last_insert_id().filter(|id| *id != 0).map(Value::UInt),
    };
    if let Some(columns) = result.columns() {
        if task.wants_names() {
            let names: Vec<_> = columns.iter().map(|c| c.name_str().into_owned()).collect();
            task.names(&names)?;
        }
        while let Some(row) = result.next().await.map_err(|e| task.failed(error(e)))? {
            let values = row.unwrap().into_iter().zip(columns.iter());
            let values = values.map(|(value, column)| from_wire(value, column));
            let mut values = values.collect::<Result<Vec<_>>>()?.into_iter();
            if !task.row(&mut Cells::new(&mut values))? {
                break;
            }
        }
    }
    result.drop_result().await.map_err(|e| task.failed(error(e)))?;
    Ok(done)
}
