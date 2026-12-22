use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, Params, Pool};
use queria::{
    Backend, Cells, Dialect, Done, Error, ErrorKind, Reader, Result, Statement, Task, Value, Writer,
};

use crate::convert::{commit_error, error, from_wire, to_wire};

/// MySQL 8, over the network.
#[derive(Debug)]
pub struct MySql;

impl Backend for MySql {
    type Output<'a, T: Send + 'a> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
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
        const ATTEMPTS: u32 = 10;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let tx = self.begin().await?;
            let result = f(tx.share()).await;
            let conflict = tx.0.conflict.load(Ordering::Relaxed);
            let error = match result {
                Ok(value) => match tx.commit().await {
                    Ok(()) => return Ok(value),
                    Err(e) if !is_conflict(&e) => return Err(e.into()),
                    Err(e) => e.into(),
                },
                Err(e) => {
                    let undone = tx.rollback().await;
                    if !conflict {
                        return Err(e);
                    }
                    undone?;
                    e
                }
            };
            if attempt == ATTEMPTS {
                return Err(error);
            }
            // Gives the other transaction time to finish: 0, 1, 2, 4, ... ms.
            tokio::time::sleep(Duration::from_millis((1 << attempt >> 2).min(100))).await;
        }
    }

    /// Starts a transaction to end with [`WriteTx::commit`]. Dropping it undoes it.
    ///
    /// Prefer [`Db::write`], which also tries again after a conflict.
    pub async fn begin(&self) -> Result<WriteTx> {
        let isolation = self.serializable.then_some("SERIALIZABLE");
        let connection = Connection::start(&self.pool, isolation, "START TRANSACTION").await?;
        Ok(WriteTx(Arc::new(Shared {
            connection: tokio::sync::Mutex::new(Some(connection)),
            after_commit: Mutex::default(),
            conflict: AtomicBool::new(false),
            savepoints: AtomicU32::new(0),
        })))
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
        let start = "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY";
        let connection = Connection::start(&self.pool, Some("REPEATABLE READ"), start).await?;
        let shared = Arc::new(tokio::sync::Mutex::new(Some(connection)));
        let result = f(ReadTx(Arc::clone(&shared))).await;
        if let Some(connection) = shared.lock().await.take() {
            // There is nothing to lose. If this fails, the connection isn't used again.
            let _ = connection.end("COMMIT").await;
        }
        result
    }
}

/// A connection from the pool.
///
/// The pool resets it afterwards, unless its work ended in an orderly way. Resetting undoes
/// an open transaction and forgets variables, but also every prepared statement. So
/// whatever stops halfway, such as a cancelled future, leaves nothing for the next user,
/// and usually the statements stay.
struct Connection {
    conn: Conn,
    /// Some statement may have changed how later ones behave.
    altered: bool,
}

impl Connection {
    async fn get(pool: &Pool) -> Result<Self> {
        let mut conn = pool.get_conn().await.map_err(error)?;
        conn.reset_connection(true);
        Ok(Connection { conn, altered: false })
    }

    async fn start(pool: &Pool, isolation: Option<&str>, start: &str) -> Result<Self> {
        let mut connection = Connection::get(pool).await?;
        if let Some(level) = isolation {
            // Only for the next transaction.
            connection.control(&format!("SET TRANSACTION ISOLATION LEVEL {level}")).await?;
        }
        connection.control(start).await?;
        Ok(connection)
    }

    async fn control(&mut self, sql: &str) -> Result<()> {
        self.conn.query_drop(sql).await.map_err(error)
    }

    /// Ends a transaction with `COMMIT` or `ROLLBACK`.
    async fn end(mut self, how: &str) -> Result<()> {
        self.conn.query_drop(how).await.map_err(commit_error)?;
        self.finished();
        Ok(())
    }

    /// Outside a transaction, nothing is left open.
    fn finished(mut self) {
        self.conn.reset_connection(self.altered);
    }
}

fn is_conflict(error: &Error) -> bool {
    matches!(error.kind(), Some(ErrorKind::Conflict))
}

/// A transaction that can only read. See [`Db::read`].
pub struct ReadTx(Arc<tokio::sync::Mutex<Option<Connection>>>);

/// A transaction. See [`Db::write`].
///
/// Calls made at the same time, as with `join!`, wait for each other: a transaction is on
/// one connection.
pub struct WriteTx(Arc<Shared>);

struct Shared {
    /// `None` once it has ended.
    connection: tokio::sync::Mutex<Option<Connection>>,
    after_commit: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    /// Some statement failed because of another transaction.
    conflict: AtomicBool,
    /// How many `nested` are running. If one is cancelled, it stays counted, and what it
    /// did must not be saved.
    savepoints: AtomicU32,
}

/// The handle was kept somewhere after its closure returned.
fn ended() -> Error {
    Error::Unsupported("this transaction has ended".to_owned())
}

struct Savepoint {
    depth: u32,
    /// How many `after_commit` there were.
    actions: usize,
}

impl WriteTx {
    /// Does something once this transaction is saved, such as notifying someone. It is
    /// forgotten if the transaction is undone or tried again.
    pub fn after_commit(&self, action: impl FnOnce() + Send + 'static) {
        self.actions().push(Box::new(action));
    }

    fn actions(&self) -> std::sync::MutexGuard<'_, Vec<Box<dyn FnOnce() + Send>>> {
        self.0.after_commit.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Saves everything.
    pub async fn commit(self) -> Result<()> {
        if self.0.conflict.load(Ordering::Relaxed) {
            return Err(Error::lost_conflict());
        }
        if self.0.savepoints.load(Ordering::Relaxed) > 0 {
            let message = "part of this transaction was cancelled halfway, so it can't be saved";
            return Err(Error::Unsupported(message.to_owned()));
        }
        self.take().await?.end("COMMIT").await?;
        let actions = std::mem::take(&mut *self.actions());
        actions.into_iter().for_each(|action| action());
        Ok(())
    }

    /// Undoes everything. So does dropping it, a little later.
    pub async fn rollback(self) -> Result<()> {
        self.take().await?.end("ROLLBACK").await
    }

    fn share(&self) -> WriteTx {
        WriteTx(Arc::clone(&self.0))
    }

    async fn take(&self) -> Result<Connection> {
        self.0.connection.lock().await.take().ok_or_else(ended)
    }

    /// Runs part of a transaction that can fail on its own: an error undoes only what the
    /// closure did. Don't run two at the same time.
    pub async fn nested<T, E, F>(&self, f: impl FnOnce(WriteTx) -> F) -> Result<T, E>
    where
        E: From<Error>,
        F: Future<Output = Result<T, E>>,
    {
        let savepoint = self.open_savepoint().await?;
        let result = f(self.share()).await;
        self.close_savepoint(savepoint, result.is_ok()).await?;
        result
    }

    async fn open_savepoint(&self) -> Result<Savepoint> {
        let depth = self.0.savepoints.fetch_add(1, Ordering::Relaxed) + 1;
        let actions = self.actions().len();
        self.control(format!("SAVEPOINT queria_{depth}")).await?;
        Ok(Savepoint { depth, actions })
    }

    async fn close_savepoint(&self, savepoint: Savepoint, keep: bool) -> Result<()> {
        let Savepoint { depth, actions } = savepoint;
        // After a conflict, nothing of this transaction will be saved.
        if !self.0.conflict.load(Ordering::Relaxed) {
            if !keep {
                self.actions().truncate(actions);
                self.control(format!("ROLLBACK TO SAVEPOINT queria_{depth}")).await?;
            }
            self.control(format!("RELEASE SAVEPOINT queria_{depth}")).await?;
        }
        self.0.savepoints.fetch_sub(1, Ordering::Relaxed);
        Ok(())
    }

    async fn drive<K: Task>(&self, task: K) -> Result<K::Output> {
        if self.0.conflict.load(Ordering::Relaxed) {
            return Err(Error::lost_conflict());
        }
        let result = {
            let mut connection = self.0.connection.lock().await;
            drive(connection.as_mut().ok_or_else(ended)?, task).await
        };
        if result.as_ref().is_err_and(is_conflict) {
            self.0.conflict.store(true, Ordering::Relaxed);
        }
        result
    }

    async fn control(&self, sql: String) -> Result<()> {
        let mut connection = self.0.connection.lock().await;
        connection.as_mut().ok_or_else(ended)?.control(&sql).await
    }
}

impl Reader<MySql> for &Db {
    fn run<'a, K: Task + 'a>(self, task: K) -> <MySql as Backend>::Output<'a, K::Output>
    where
        Self: 'a,
    {
        Box::pin(async move {
            if !task.atomic() {
                let mut connection = Connection::get(&self.pool).await?;
                let result = drive(&mut connection, task).await;
                connection.finished();
                return result;
            }
            let mut connection = Connection::start(&self.pool, None, "START TRANSACTION").await?;
            let output = match drive(&mut connection, task).await {
                Ok(output) => output,
                Err(e) => {
                    // If this fails too, resetting the connection undoes it.
                    let _ = connection.end("ROLLBACK").await;
                    return Err(e);
                }
            };
            connection.end("COMMIT").await?;
            Ok(output)
        })
    }
}
impl Writer<MySql> for &Db {}

impl Reader<MySql> for &ReadTx {
    fn run<'a, K: Task + 'a>(self, task: K) -> <MySql as Backend>::Output<'a, K::Output>
    where
        Self: 'a,
    {
        Box::pin(async move { drive(self.0.lock().await.as_mut().ok_or_else(ended)?, task).await })
    }
}

impl Reader<MySql> for &WriteTx {
    fn run<'a, K: Task + 'a>(self, task: K) -> <MySql as Backend>::Output<'a, K::Output>
    where
        Self: 'a,
    {
        Box::pin(async move {
            if !task.atomic() {
                return self.drive(task).await;
            }
            let savepoint = self.open_savepoint().await?;
            let result = self.drive(task).await;
            self.close_savepoint(savepoint, result.is_ok()).await?;
            result
        })
    }
}
impl Writer<MySql> for &WriteTx {}

async fn drive<K: Task>(connection: &mut Connection, mut task: K) -> Result<K::Output> {
    while let Some(statement) = task.next()? {
        connection.altered |= !statement.is_about_rows();
        // The server sees `repeat` as one prepared statement sent several times.
        let as_text = statement.params.is_empty() && !statement.is_about_rows();
        let Statement { sql, params, repeat } = statement;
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
        _ => Params::Positional(params.into_iter().map(to_wire).collect()),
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
