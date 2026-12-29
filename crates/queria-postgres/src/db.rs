use std::future::{Future, poll_fn};
use std::pin::pin;
use std::task::Poll;

use deadpool::managed::{Object, PoolError};
use futures_util::StreamExt as _;
use futures_util::future::{join, maybe_done};
use queria::transaction::{self, Begin, BoxFuture, Savepoint};
use queria::{
    Backend, Cells, DatabaseError, Dialect, Done, Error, ErrorKind, Reader, Result, Statement,
    Task, Value, Writer,
};
use tokio_postgres::{Config, Row, RowStream, SimpleQueryMessage};

use crate::Postgres;
use crate::connect::{self, Manager, Pool, Server, Statements};
use crate::convert::{Cell, Param, commit_error, error, is_outdated, is_removed, may_be_outdated};

/// A pool of connections to a Postgres server. Cloning it is cheap, and every clone is the
/// same pool.
///
/// It opens up to 20 connections when needed, and then calls wait for one. To change that:
/// `postgres://user@host/database?pool_max=50`. Connections keep their prepared statements
/// between calls. After a statement that could change how a connection behaves, such as
/// `SET`, it is reset before anyone else gets it.
///
/// Used directly, each call is its own transaction. Use [`Db::write`] or [`Db::read`] to
/// make several calls one.
#[derive(Clone)]
pub struct Db {
    pool: Pool,
    serializable: bool,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("serializable", &self.serializable).finish_non_exhaustive()
    }
}

impl Db {
    /// A pool for a URL such as `postgres://user:password@host:5432/database`. It connects
    /// when first used.
    ///
    /// It takes the options that `tokio_postgres::Config` documents, and:
    ///
    /// - `pool_max`: how many connections it opens at most.
    /// - `sslmode`: `prefer` unless given. `require` never connects without encryption, and
    ///   `disable` always does. When encrypted, the server's certificate is checked.
    /// - `sslrootcert`: a PEM file with the authorities to trust instead of the public ones.
    ///
    /// Connections use UTC, unless the URL has `options=-c%20timezone=...`.
    pub fn connect(url: &str) -> Result<Self> {
        Ok(Db { pool: connect::pool(url)?, serializable: false })
    }

    /// Another database of the same server.
    pub(crate) fn sibling(url: &str, database: &str) -> Result<Self> {
        Ok(Db { pool: connect::sibling(url, database)?, serializable: false })
    }

    /// A pool of at most `connections`, for a configuration made in code.
    pub fn with_config(config: Config, connections: usize) -> Result<Self> {
        Ok(Db { pool: connect::pool_with(config, connections)?, serializable: false })
    }

    /// The same database, with stricter transactions: each one in [`Db::write`] behaves as
    /// if it ran alone.
    ///
    /// By default a transaction that reads a value and writes it back can overwrite a
    /// change made in between, unless it read with `for_update()`. Here it is noticed, and
    /// the transaction runs again.
    pub fn serializable(mut self) -> Self {
        self.serializable = true;
        self
    }

    /// A connection of the driver, for what this library doesn't cover, such as `COPY`. It
    /// is closed afterwards, as nobody knows what was done with it, and whatever it is still
    /// doing is stopped.
    pub async fn client(&self) -> Result<Client> {
        let mut connection = transaction::Pool::connection(self).await?;
        connection.busy = true;
        Ok(Client(connection))
    }

    /// Closes every connection once it isn't used any more. Later calls fail.
    pub async fn close(self) -> Result<()> {
        self.pool.close();
        Ok(())
    }

    /// Runs a transaction: `db.write(async |tx| { ... }).await`. It is saved if the closure
    /// returns `Ok`, and undone if it returns `Err`, panics or is cancelled.
    ///
    /// The closure runs again when another transaction got in the way, so it must not do
    /// anything outside the database. Give that to [`WriteTx::after_commit`]. To leave
    /// with an error of your own, use [`Error::other`] or [`Db::try_write`].
    ///
    /// In Postgres, a statement that fails ends its transaction, even if the closure carries
    /// on. Run a part that may fail inside [`WriteTx::nested`].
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

/// The driver's own client, from [`Db::client`].
pub struct Client(Connection);

impl std::ops::Deref for Client {
    type Target = tokio_postgres::Client;
    fn deref(&self) -> &tokio_postgres::Client {
        &self.0.server().client
    }
}

impl transaction::Pool for Db {
    type Connection = Connection;

    async fn connection(&self) -> Result<Connection> {
        let server = self.pool.get().await.map_err(|e| match e {
            PoolError::Backend(e) => error(e),
            PoolError::Closed => Error::Unsupported("this `Db` was closed".to_owned()),
            other => Error::other(other),
        })?;
        Ok(Connection {
            server: Some(server),
            waiting: String::new(),
            open: false,
            busy: false,
            unread: false,
            altered: false,
            broken: false,
        })
    }
}

/// A connection taken from the pool. Dropping it gives it back, after undoing whatever
/// wasn't finished.
pub struct Connection {
    /// `None` only while dropping it.
    server: Option<Object<Manager>>,
    /// Commands that go to the server together with the next statement, which saves waiting
    /// for each: `BEGIN`, and the ones about savepoints.
    waiting: String,
    /// The server is in a transaction.
    open: bool,
    /// A call is waiting for the server, or was cancelled while it did.
    busy: bool,
    /// Rows that nobody wanted may still arrive, or an error in their place.
    unread: bool,
    /// Some statement may have changed how later ones behave.
    altered: bool,
    /// The driver can't use it any more.
    broken: bool,
}

impl Connection {
    fn server(&self) -> &Server {
        self.server.as_ref().expect("it is there until dropped")
    }

    /// Runs commands that return nothing.
    pub(crate) async fn command(&mut self, sql: &str) -> Result<(), tokio_postgres::Error> {
        self.busy = true;
        let result = self.server().client.batch_execute(sql).await;
        self.busy = false;
        result
    }

    pub(crate) async fn query(&mut self, sql: &str) -> Result<Vec<Row>> {
        self.busy = true;
        let result = self.server().client.query(sql, &[]).await;
        self.busy = false;
        result.map_err(error)
    }

    /// Undoes every `SET`.
    pub(crate) async fn reset_settings(&mut self) -> Result<(), tokio_postgres::Error> {
        self.command(connect::RESET_SETTINGS).await?;
        let server = self.server.as_ref().expect("it is there until dropped");
        match Object::pool(server) {
            Some(pool) => pool.manager().setup(&server.client).await,
            None => Ok(()),
        }
    }

    fn wait(&mut self, command: &str) {
        if !self.waiting.is_empty() {
            self.waiting.push(';');
        }
        self.waiting.push_str(command);
    }

    pub(crate) fn altered(&mut self) {
        self.altered = true;
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let Some(server) = self.server.take() else { return };
        if self.busy {
            connect::stop(server);
        } else if self.broken {
            drop(Object::take(server));
        } else if self.open || self.altered || self.unread {
            connect::clean_later(server, self.altered, self.unread);
        }
    }
}

impl transaction::Connection for Connection {
    const FAILURE_SPOILS: bool = true;

    fn dialect(&self) -> &'static dyn Dialect {
        Postgres::DIALECT
    }

    async fn begin(&mut self, begin: Begin) -> Result<()> {
        self.wait(match begin {
            Begin::Read => "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY",
            Begin::Write => "BEGIN",
            Begin::Serializable => "BEGIN ISOLATION LEVEL SERIALIZABLE",
        });
        Ok(())
    }

    async fn savepoint(&mut self, step: Savepoint, number: u32) -> Result<()> {
        self.wait(&step.sql(number));
        Ok(())
    }

    async fn run<K: Task>(&mut self, mut task: K) -> Result<K::Output> {
        while let Some(statement) = task.next()? {
            let mut batch = vec![statement];
            while task.independent()
                && let Some(statement) = task.next()?
            {
                batch.push(statement);
            }
            for done in self.send(&batch, &mut task).await? {
                task.done(done)?;
            }
        }
        task.finish()
    }

    async fn commit(mut self) -> Result<()> {
        if self.open {
            if self.unread {
                // If those rows ended in an error, the server would undo everything and still
                // answer `COMMIT` with success. This fails then.
                self.wait("SELECT 1");
            }
            self.wait("COMMIT");
            let commands = std::mem::take(&mut self.waiting);
            self.command(&commands).await.map_err(commit_error)?;
            self.open = false;
        }
        Ok(())
    }

    async fn rollback(mut self) -> Result<()> {
        if self.open && !self.busy && !self.unread {
            self.command("ROLLBACK").await.map_err(error)?;
            self.open = false;
        }
        Ok(())
    }

    /// Nobody waits for the server to end it. Dropping it takes care of that.
    async fn end_read(self) {}

    fn release(self) {}
}

/// What went wrong with a statement.
enum Failure {
    /// The server refused it.
    Server(tokio_postgres::Error),
    /// Its result didn't fit. `finished` says whether all of it has arrived.
    Result { error: Error, finished: bool },
}

impl From<tokio_postgres::Error> for Failure {
    fn from(e: tokio_postgres::Error) -> Self {
        Failure::Server(e)
    }
}

/// What statements did, and whether all of their results have arrived.
type Outcome<T> = Result<(T, bool), Failure>;

/// How far a batch came, for making sense of its error.
struct Progress<'a> {
    /// It was preparing a statement.
    preparing: bool,
    /// Some statement was prepared by an earlier call.
    reused: bool,
    /// Some statement changes something for the rest of the connection. Known before it is
    /// sent, in case this is cancelled.
    altered: &'a mut bool,
    /// The task has rows already, so starting over would give it some twice.
    given: bool,
}

impl Connection {
    /// Sends statements all at once, together with the commands that waited for them.
    async fn send(&mut self, batch: &[Statement], task: &mut impl Task) -> Result<Vec<Done>> {
        let about_rows = batch.iter().all(Statement::is_about_rows);
        self.altered |= !about_rows;
        // The driver and we would go on with names that aren't there, or that are taken.
        self.broken |= !about_rows && batch.iter().any(|s| connect::changes_statements(&s.sql));
        // The simple protocol accepts several statements, but its results are only text.
        let script = match batch {
            [only] if !about_rows && only.params.is_empty() && !task.wants_names() => Some(only),
            _ => None,
        };
        // Then nothing is lost by starting over.
        let mut first = !self.open;
        loop {
            self.busy = true;
            let commands = std::mem::take(&mut self.waiting);
            let server = self.server.as_mut().expect("it is there until dropped");
            let Server { client, statements } = &mut **server;
            let mut progress = Progress {
                preparing: false,
                reused: false,
                altered: &mut self.altered,
                given: false,
            };
            let run = async {
                match script {
                    Some(script) => run_script(client, &script.sql).await,
                    None => run_batch(client, statements, batch, task, &mut progress).await,
                }
            };
            let outcome = if commands.is_empty() {
                run.await
            } else {
                self.open = true;
                // Both are sent at once, in this order.
                let (before, outcome) = join(client.batch_execute(&commands), run).await;
                before.map_err(Failure::from).and(outcome)
            };
            self.busy = false;
            let e = match outcome {
                Ok((done, finished)) => {
                    self.unread |= !finished;
                    return Ok(done);
                }
                Err(Failure::Result { error, finished }) => {
                    self.unread |= !finished;
                    return Err(error);
                }
                Err(Failure::Server(e)) => e,
            };
            // Then it was one of the driver's own statements.
            self.broken |= is_removed(&e) && progress.preparing;
            let surely = is_removed(&e) || is_outdated(&e);
            if !surely && !(progress.reused && may_be_outdated(&e)) {
                return Err(task.failed(error(e)));
            }
            // The others are probably in the same state.
            server.statements.forget_all();
            // Outside a transaction, a procedure may have saved something before it failed.
            if !about_rows && !progress.preparing && !self.open {
                return Err(task.failed(error(e)));
            }
            if !first || self.broken || progress.given {
                return Err(if surely { changed(e) } else { task.failed(error(e)) });
            }
            first = false;
            if self.open {
                self.command("ROLLBACK").await.map_err(error)?;
                self.open = false;
                self.waiting = commands;
            }
        }
    }
}

/// `db.write` runs its closure again after this.
fn changed(e: tokio_postgres::Error) -> Error {
    Error::Database(DatabaseError {
        kind: ErrorKind::Conflict,
        message: "a table changed since this connection used it last; it works when run again"
            .to_owned(),
        source: Some(Box::new(e)),
    })
}

/// Runs SQL that may have several statements.
async fn run_script(client: &tokio_postgres::Client, sql: &str) -> Outcome<Vec<Done>> {
    let mut done = Done::default();
    for message in client.simple_query(sql).await? {
        if let SimpleQueryMessage::CommandComplete(affected) = message {
            done.affected = affected;
        }
    }
    Ok((vec![done], true))
}

/// Runs prepared statements, each once for every list of its parameters.
async fn run_batch(
    client: &tokio_postgres::Client,
    statements: &mut Statements,
    batch: &[Statement],
    task: &mut impl Task,
    progress: &mut Progress<'_>,
) -> Outcome<Vec<Done>> {
    /// How many are on their way at once, which limits the memory they need.
    const SENT: usize = 1024;
    let mut prepared = Vec::with_capacity(batch.len());
    for statement in batch {
        let ready = match statements.get(&statement.sql) {
            Some(ready) => {
                progress.reused = true;
                ready
            }
            None => {
                progress.preparing = true;
                let ready = statements.prepare(client, &statement.sql).await?;
                progress.preparing = false;
                ready
            }
        };
        *progress.altered |= ready.alters;
        prepared.push(ready.statement);
    }
    let send = async |statement: &tokio_postgres::Statement, params: &[Value]| {
        client.query_raw(statement, params.iter().map(Param).collect::<Vec<_>>()).await
    };
    if let ([only], [statement]) = (batch, &prepared[..])
        && only.repeat.is_empty()
    {
        if task.wants_names() {
            let names: Vec<_> = statement.columns().iter().map(|c| c.name().to_owned()).collect();
            let named = task.names(&names);
            named.map_err(|error| Failure::Result { error, finished: true })?;
        }
        let only_reads = connect::only_reads(only);
        let stream = send(statement, &only.params).await?;
        let (done, finished) = read(stream, only_reads, task, &mut progress.given).await?;
        return Ok((vec![done], finished));
    }
    let mut done = vec![Done::default(); batch.len()];
    // Handed out at the end, because an error starts all of it over.
    let mut found = Vec::new();
    let runs = batch.iter().zip(&prepared).enumerate().flat_map(|(i, (statement, prepared))| {
        let all = std::iter::once(&statement.params).chain(&statement.repeat);
        all.map(move |params| (i, prepared, params.as_slice()))
    });
    let runs: Vec<_> = runs.collect();
    for some in runs.chunks(SENT) {
        let mut sent = Vec::with_capacity(some.len());
        for (i, statement, params) in some {
            let mut running = Box::pin(maybe_done(send(statement, params)));
            // The first poll sends it, so they arrive in this order.
            poll_fn(|cx| Poll::Ready(_ = running.as_mut().poll(cx))).await;
            sent.push((*i, running));
        }
        for (i, mut running) in sent {
            running.as_mut().await;
            let stream = running.as_mut().take_output().expect("it has finished");
            let mut stream = pin!(stream?);
            while let Some(row) = stream.next().await {
                found.push(row?);
            }
            done[i].affected += stream.rows_affected().unwrap_or_default();
        }
    }
    for row in &found {
        match give(row, task) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => return Err(Failure::Result { error, finished: true }),
        }
    }
    Ok((done, true))
}

async fn read(
    stream: RowStream,
    only_reads: bool,
    task: &mut impl Task,
    given: &mut bool,
) -> Outcome<Done> {
    let mut stream = pin!(stream);
    while let Some(row) = stream.next().await {
        let row = row?;
        *given = true;
        let stopped = match give(&row, task) {
            Ok(true) => continue,
            Ok(false) => Ok(Done::default()),
            Err(error) => Err(error),
        };
        // What only reads can be left unread. Anything else is saved when it ends, and may
        // still fail.
        let finished = loop {
            match stream.next().await {
                None => break true,
                Some(Err(e)) => return Err(Failure::Server(e)),
                Some(Ok(_)) if only_reads => break false,
                Some(Ok(_)) => {}
            }
        };
        return match stopped {
            Ok(done) => Ok((done, finished)),
            Err(error) => Err(Failure::Result { error, finished }),
        };
    }
    let affected = stream.rows_affected().unwrap_or_default();
    Ok((Done { affected, ..Done::default() }, true))
}

/// Hands a row to the task, reading each cell when it is asked for.
fn give(row: &Row, task: &mut impl Task) -> Result<bool> {
    let mut problem = None;
    let mut values = (0..row.len()).map(|i| match row.try_get(i) {
        Ok(Cell(value)) => value,
        Err(e) => {
            let message = std::error::Error::source(&e).map_or(e.to_string(), |s| s.to_string());
            let column = row.columns()[i].name().to_owned();
            problem.get_or_insert(Error::Decode { column, message });
            Value::Null
        }
    });
    let result = task.row(&mut Cells::new(&mut values));
    match problem {
        Some(problem) => Err(problem),
        None => result,
    }
}

impl Reader<Postgres> for &Db {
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
impl Writer<Postgres> for &Db {}

impl Reader<Postgres> for &ReadTx {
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

impl Reader<Postgres> for &WriteTx {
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
impl Writer<Postgres> for &WriteTx {}
