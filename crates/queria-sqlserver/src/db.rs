use std::future::Future;
use std::ops::{Deref, DerefMut};

use deadpool::managed::{Object, PoolError};
use futures_util::TryStreamExt as _;
use queria::transaction::{self, Begin, BoxFuture, Savepoint};
use queria::{
    Backend, Cells, Dialect, Done, Error, Reader, Result, Statement, Task, Value, Writer,
};
use tiberius::error::Error as DriverError;
use tiberius::{Column, ColumnData, CommandItem, Config, Row};

use crate::SqlServer;
use crate::call::{Call, parts};
use crate::connect::{self, Manager, Pool, ROLLBACK, Server};
use crate::convert::{breaks, cell, commit_error, error, wants_into};

/// A pool of connections to a SQL Server. Cloning it is cheap, and every clone is the same
/// pool.
///
/// It opens up to 20 connections when needed, and then calls wait for one. To change that:
/// `sqlserver://user:password@host/database?pool_max=50`. After a statement that could change
/// how a connection behaves, such as `SET`, it is reset before anyone else gets it.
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
    /// A pool for a URL such as `sqlserver://user:password@host:1433/database`. It connects
    /// when first used.
    ///
    /// Characters such as `@` and `/` in the password are written as `%40` and `%2F`. The
    /// options are:
    ///
    /// - `pool_max`: how many connections it opens at most.
    /// - `encrypt`: `true` unless given. With `false` only signing in is encrypted.
    /// - `trust_server_certificate=true`: doesn't check who the server is. Only for one on
    ///   your own computer.
    /// - `ca_certificate`: a PEM file with an authority to trust besides those of the system.
    /// - `app_name`: what the server calls this program in its lists.
    pub fn connect(url: &str) -> Result<Self> {
        Ok(Db { pool: connect::pool(url)?, serializable: false })
    }

    /// Another database of the same server.
    pub(crate) fn sibling(url: &str, database: &str) -> Result<Self> {
        Ok(Db { pool: connect::sibling(url, database)?, serializable: false })
    }

    /// A pool of at most `connections`, for a configuration of the driver, such as one that
    /// signs in with Windows or with a token of Azure.
    ///
    /// The driver gives up on a statement after 30 seconds. To wait as long as it takes, as
    /// [`Db::connect`] does, call `config.command_timeout(None)`.
    pub fn with_config(config: Config, connections: usize) -> Self {
        Db { pool: connect::pool_with(config, connections), serializable: false }
    }

    /// The same database, with stricter transactions: each one in [`Db::write`] behaves as
    /// if it ran alone.
    ///
    /// By default a transaction that reads a value and writes it back can overwrite a
    /// change made in between, unless it read with `for_update()`. Here others have to wait,
    /// and if two wait for each other, one of them runs again.
    pub fn serializable(mut self) -> Self {
        self.serializable = true;
        self
    }

    /// A connection of the driver, for what this library doesn't cover, such as bulk copy. It
    /// is closed afterwards, as nobody knows what was done with it.
    pub async fn client(&self) -> Result<Client> {
        let mut connection = transaction::Pool::connection(self).await?;
        connection.broken = true;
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
    /// After a statement fails, nothing of the transaction is saved, even if the closure
    /// carries on. Run a part that may fail inside [`WriteTx::nested`].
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
    ///
    /// The database must allow snapshots, which is an error otherwise:
    /// `ALTER DATABASE CURRENT SET ALLOW_SNAPSHOT_ISOLATION ON`. In Azure it does.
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

impl Deref for Client {
    type Target = connect::Client;
    fn deref(&self) -> &connect::Client {
        &self.0.server.as_ref().expect("it is there until dropped").client
    }
}

impl DerefMut for Client {
    fn deref_mut(&mut self) -> &mut connect::Client {
        &mut self.0.server().client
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
            savepoints: Vec::new(),
            names: 0,
            transaction: Transaction::None,
            unread: false,
            altered: false,
            broken: false,
        })
    }
}

#[derive(Debug, PartialEq)]
enum Transaction {
    None,
    Open,
    /// The server undid it, or handwritten SQL ended it. Anything later would be saved by
    /// itself, so there is nothing later.
    Lost(String),
}

struct Saved {
    /// Never used before in this transaction. The server keeps old savepoints, and would go
    /// back to one of them if this one wasn't made.
    name: String,
    /// The server may have it. It goes there together with the next statement, which saves
    /// waiting for it.
    sent: bool,
}

/// A connection taken from the pool. Dropping it gives it back, after undoing whatever
/// wasn't finished.
pub struct Connection {
    /// `None` only while dropping it.
    server: Option<Object<Manager>>,
    /// The savepoints that are open, the outermost first.
    savepoints: Vec<Saved>,
    /// How many names savepoints have had.
    names: u32,
    transaction: Transaction,
    /// Rows that nobody wanted may still arrive.
    unread: bool,
    /// Some statement may have changed how later ones behave.
    altered: bool,
    /// It can't be used any more. Set while a call waits for the server, so that a cancelled
    /// one leaves it so.
    broken: bool,
}

impl Connection {
    fn server(&mut self) -> &mut Server {
        self.server.as_mut().expect("it is there until dropped")
    }

    /// Runs SQL as it is.
    pub(crate) async fn batch(&mut self, sql: &str) -> Result<Vec<Row>, DriverError> {
        self.broken = true;
        let result = self.server().batch(sql).await;
        self.broken = result.as_ref().is_err_and(breaks);
        result
    }

    pub(crate) fn altered(&mut self) {
        self.altered = true;
    }

    fn lost(&self) -> Result<()> {
        match &self.transaction {
            Transaction::Lost(why) => Err(Error::Unsupported(why.clone())),
            _ => Ok(()),
        }
    }

    /// Asks whether the transaction is still there. After some errors the server undoes all of
    /// it, and after others it only waits for that.
    async fn check(&mut self, why: impl FnOnce() -> String) -> Result<()> {
        if self.transaction != Transaction::Open {
            return Ok(());
        }
        if self.broken {
            self.transaction = Transaction::Lost(why());
            return Ok(());
        }
        let row = self.batch("SELECT @@TRANCOUNT, XACT_STATE()").await.map_err(error)?;
        let numbers = row.into_iter().flatten().collect::<Vec<_>>();
        if !matches!(numbers[..], [ColumnData::I32(Some(1)), ColumnData::I16(Some(1))]) {
            self.transaction = Transaction::Lost(why());
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let Some(server) = self.server.take() else { return };
        if self.broken {
            connect::close(server);
        } else if self.transaction != Transaction::None || self.altered || self.unread {
            connect::clean_later(server, self.altered, self.unread);
        }
    }
}

impl transaction::Connection for Connection {
    /// Some errors undo the whole transaction, and others only the statement, or the rest of a
    /// batch. Going on without looking would save one part and not the other.
    const FAILURE_SPOILS: bool = true;

    fn dialect(&self) -> &'static dyn Dialect {
        SqlServer::DIALECT
    }

    async fn begin(&mut self, begin: Begin) -> Result<()> {
        let level = match begin {
            Begin::Read => "SNAPSHOT",
            Begin::Write => "READ COMMITTED",
            Begin::Serializable => "SERIALIZABLE",
        };
        // By itself, a statement that fails stops the ones after it. In a transaction that
        // would undo everything, and savepoints would have no use.
        let sql = format!(
            "SET XACT_ABORT OFF; SET TRANSACTION ISOLATION LEVEL {level}; BEGIN TRANSACTION"
        );
        self.transaction = Transaction::Open;
        self.batch(&sql).await.map(drop).map_err(error)
    }

    /// The server has no command to forget one.
    async fn savepoint(&mut self, step: Savepoint, number: u32) -> Result<()> {
        self.lost()?;
        let number = number as usize;
        match step {
            Savepoint::Open => {
                self.save().await.map_err(error)?;
                self.names += 1;
                self.savepoints.push(Saved { name: format!("queria_{}", self.names), sent: false });
            }
            Savepoint::Undo => {
                self.savepoints.truncate(number);
                let Some(Saved { name, sent: true }) = self.savepoints.last() else {
                    return Ok(());
                };
                match self.batch(&format!("ROLLBACK TRANSACTION {name}")).await {
                    // The server refused to even begin with what it was sent with, so there is
                    // nothing to undo.
                    Err(e) if e.code() == Some(NO_SUCH_SAVEPOINT) => {}
                    result => result.map(drop).map_err(error)?,
                }
            }
            Savepoint::Release => self.savepoints.truncate(number - 1),
        }
        Ok(())
    }

    async fn run<K: Task>(&mut self, mut task: K) -> Result<K::Output> {
        while let Some(statement) = task.next()? {
            let mut done = Done::default();
            for part in parts(statement) {
                done.affected += self.send(&part, &mut task).await?.affected;
            }
            task.done(done)?;
        }
        task.finish()
    }

    async fn commit(mut self) -> Result<()> {
        self.lost()?;
        let sql = "COMMIT TRANSACTION; SET XACT_ABORT ON; \
                   SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        self.batch(sql).await.map_err(commit_error)?;
        self.transaction = Transaction::None;
        Ok(())
    }

    async fn rollback(mut self) -> Result<()> {
        if !self.broken {
            self.batch(ROLLBACK).await.map_err(error)?;
            self.transaction = Transaction::None;
        }
        Ok(())
    }

    /// Nobody waits for the server to end it. Dropping it takes care of that.
    async fn end_read(self) {}

    fn release(self) {}
}

const NO_SUCH_SAVEPOINT: u32 = 6401;

/// What went wrong with a statement.
enum Failure {
    Server(DriverError),
    /// Its result didn't fit, or it can't be sent.
    Ours(Error),
}

impl From<DriverError> for Failure {
    fn from(e: DriverError) -> Self {
        Failure::Server(e)
    }
}

impl Connection {
    async fn send(&mut self, statement: &Statement, task: &mut impl Task) -> Result<Done> {
        self.lost()?;
        let about_rows = is_about_rows(statement);
        // Known before it is sent, in case this is cancelled.
        self.altered |= !about_rows || may_alter(&statement.sql);
        let result = if about_rows || !statement.params.is_empty() || task.wants_names() {
            self.call(statement, task).await
        } else {
            self.script(&statement.sql).await
        };
        let e = match result {
            Ok(done) => {
                if self.altered {
                    self.check(|| {
                        "this transaction was ended by handwritten SQL, so it can't go on"
                            .to_owned()
                    })
                    .await?;
                }
                return Ok(done);
            }
            Err(Failure::Ours(e)) => return Err(e),
            Err(Failure::Server(e)) => e,
        };
        let e = task.failed(error(e));
        self.check(|| {
            format!(
                "after this error SQL Server undid the whole transaction, so it can't go on: {e}"
            )
        })
        .await?;
        Err(e)
    }

    /// Sends the last savepoint by itself, if it didn't go with a statement yet.
    async fn save(&mut self) -> Result<(), DriverError> {
        if let Some(saved) = self.savepoints.last_mut().filter(|saved| !saved.sent) {
            saved.sent = true;
            let sql = format!("SAVE TRANSACTION {}", saved.name);
            self.batch(&sql).await?;
        }
        Ok(())
    }

    /// Runs SQL whose settings last until the end of the transaction. In a call they would end
    /// with it.
    async fn script(&mut self, sql: &str) -> Result<Done, Failure> {
        // Some commands must be alone in what is sent.
        self.save().await?;
        self.batch(sql).await?;
        // The driver doesn't tell for SQL that goes like this, but the server remembers.
        let rows = self.batch("SELECT ROWCOUNT_BIG()").await?;
        let affected = match rows.into_iter().flatten().next() {
            Some(ColumnData::I64(Some(count))) => count as u64,
            _ => 0,
        };
        Ok(Done { affected, ..Done::default() })
    }

    async fn call(&mut self, statement: &Statement, task: &mut impl Task) -> Result<Done, Failure> {
        let unsent = self.savepoints.last().filter(|saved| !saved.sent);
        let savepoint = unsent.map(|saved| saved.name.clone());
        let mut into = self.server().with_triggers.contains(&statement.sql);
        loop {
            let alone = self.transaction == Transaction::None;
            let call = Call::new(statement, savepoint.as_deref(), into, alone);
            let call = call.map_err(Failure::Ours)?;
            self.savepoints.last_mut().into_iter().for_each(|saved| saved.sent = true);
            // In a transaction, an error after the rows that were wanted must not go unnoticed,
            // and neither must one of a statement that writes.
            let whole = self.transaction == Transaction::Open || !only_reads(statement);
            self.broken = true;
            let result = read(self.server(), call, whole, limit(statement), task).await;
            self.broken = matches!(&result, Err(Failure::Server(e)) if breaks(e));
            match result {
                Err(Failure::Server(e))
                    if wants_into(&e) && statement.output.is_some() && !into =>
                {
                    self.refuse_instead_of(statement).await?;
                    into = true;
                    let known = &mut self.server().with_triggers;
                    if known.len() >= 1000 {
                        known.clear();
                    }
                    known.insert(statement.sql.clone());
                }
                Err(e) => return Err(e),
                Ok(outcome) => {
                    self.unread |= outcome.unread;
                    return outcome.result.map_err(Failure::Ours);
                }
            }
        }
    }
}

impl Connection {
    /// A trigger `INSTEAD OF` a write does it in its own way, and what the write returns are the
    /// values it would have had. A new key is 0 then.
    async fn refuse_instead_of(&mut self, statement: &Statement) -> Result<(), Failure> {
        let Some(output) = &statement.output else { return Ok(()) };
        let event = ["INSERT", "UPDATE"].into_iter().find(|event| {
            // An insert can begin with `BEGIN TRY`.
            has_word(&statement.sql[..output.end], &[event])
        });
        let mut table = String::new();
        for (i, part) in output.table.split('.').enumerate() {
            table.push_str(if i > 0 { "." } else { "" });
            SqlServer.name(&mut table, part);
        }
        let find = format!(
            "SELECT t.name FROM sys.triggers t JOIN sys.trigger_events e ON e.object_id = t.object_id \
             WHERE t.parent_id = OBJECT_ID(N'{}') AND t.is_instead_of_trigger = 1 \
             AND t.is_disabled = 0 AND e.type_desc = '{}'",
            table.replace('\'', "''"),
            event.unwrap_or("DELETE"),
        );
        if self.batch(&find).await?.is_empty() {
            return Ok(());
        }
        let message = format!(
            "`{}` has an INSTEAD OF trigger, so what this returns, such as a new key, wouldn't be \
             what is in the table",
            output.table
        );
        Err(Failure::Ours(Error::Unsupported(message)))
    }
}

struct Outcome {
    result: Result<Done>,
    /// The rest of the rows is still to come.
    unread: bool,
}

/// Runs a call and hands its rows to the task. With `whole`, it waits for the end even if the
/// task doesn't want any more rows. It does so too if there can't be more than `limit`.
async fn read(
    server: &mut Server,
    call: Call<'_>,
    whole: bool,
    limit: Option<i64>,
    task: &mut impl Task,
) -> Result<Outcome, Failure> {
    let counts = call.counts;
    let mut stream = call.into_command().exec(&mut server.client).await?;
    let mut columns = Vec::new();
    let mut done = Done::default();
    // What the task made of the rows, once it wants no more.
    let mut stopped = None;
    let mut rows = 0;
    while let Some(item) = stream.try_next().await? {
        let step = match item {
            // Triggers count before the statement does.
            CommandItem::RowsAffected(count) if !counts => {
                done.affected = count;
                Ok(true)
            }
            CommandItem::ReturnValue(value) if counts => {
                if let ColumnData::I64(Some(count)) = value.data() {
                    done.affected = *count as u64;
                }
                Ok(true)
            }
            CommandItem::Metadata(result) if stopped.is_none() => {
                columns = result.columns().to_vec();
                if task.wants_names() {
                    let names = columns.iter().map(|column| column.name().to_owned());
                    task.names(&names.collect::<Vec<_>>()).map(|()| true)
                } else {
                    Ok(true)
                }
            }
            CommandItem::Row(row) if stopped.is_none() => {
                rows += 1;
                give(row, &columns, task)
            }
            _ => Ok(true),
        };
        match step {
            Ok(true) => continue,
            Ok(false) => stopped = Some(Ok(())),
            Err(e) => stopped = Some(Err(e)),
        }
        if !whole && limit.is_none_or(|limit| rows < limit) {
            let result = stopped.unwrap_or(Ok(())).map(|()| done);
            return Ok(Outcome { result, unread: true });
        }
    }
    let result = stopped.unwrap_or(Ok(())).map(|()| done);
    Ok(Outcome { result, unread: false })
}

/// How many rows a query has at most, where Queria writes that. The end is there then as soon as
/// the last row.
fn limit(statement: &Statement) -> Option<i64> {
    let Statement { sql, params, .. } = statement;
    let top = ["SELECT TOP (@P1) ", "SELECT DISTINCT TOP (@P1) "];
    let param = if top.iter().any(|top| sql.starts_with(top)) {
        params.first()
    } else if sql.ends_with(&format!(" FETCH NEXT @P{} ROWS ONLY", params.len())) {
        params.last()
    } else {
        None
    };
    match param {
        Some(Value::Int(limit)) => Some(*limit),
        _ => None,
    }
}

/// Hands a row to the task, reading each cell when it is asked for.
fn give(row: Row, columns: &[Column], task: &mut impl Task) -> Result<bool> {
    let mut problem = None;
    let cells = row.into_iter().zip(columns);
    let mut values = cells.map(|(data, column)| match cell(data, column.column_type()) {
        Ok(value) => value,
        Err(message) => {
            let column = column.name().to_owned();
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

/// Whether it reads or changes rows. Others, such as `SET`, are for the connection.
fn is_about_rows(statement: &Statement) -> bool {
    // An insert that leaves out rows which exist.
    statement.is_about_rows() || statement.sql.starts_with("BEGIN TRY ")
}

/// Whether SQL that begins like a query may have something else in it that outlasts it. A word
/// that is there for another reason only costs time.
fn may_alter(sql: &str) -> bool {
    const WORDS: &[&str] = &[
        "USE",
        "EXEC",
        "EXECUTE",
        "OPEN",
        "CURSOR",
        "TRAN",
        "TRANSACTION",
        "COMMIT",
        "ROLLBACK",
        "REVERT",
        "SETUSER",
        "CONTEXT_INFO",
        "DBCC",
    ];
    has_word(sql, WORDS) || sql.contains("##")
}

/// Whether nothing is lost if the rest of its rows isn't waited for, as far as the text tells.
fn only_reads(statement: &Statement) -> bool {
    !has_word(&statement.sql, &["INSERT", "UPDATE", "DELETE", "MERGE", "EXEC", "EXECUTE", "INTO"])
}

/// Whether SQL has one of these words, besides as a name in brackets.
fn has_word(sql: &str, words: &[&str]) -> bool {
    let part_of_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$');
    let mut rest = sql;
    while let Some(start) = rest.find(part_of_name) {
        let word = &rest[start..];
        let (word, after) = word.split_at(word.find(|c| !part_of_name(c)).unwrap_or(word.len()));
        rest = after;
        // `SELECT 1USE other` is a number and a word.
        let number = word.starts_with(|c: char| c.is_ascii_digit() || c == '$');
        let is = |wanted: &&str| {
            let start = word.len().checked_sub(wanted.len()).filter(|start| number || *start == 0);
            let end = start.and_then(|start| word.get(start..));
            end.is_some_and(|end| end.eq_ignore_ascii_case(wanted))
        };
        if !rest.starts_with(']') && words.iter().any(is) {
            return true;
        }
    }
    false
}

impl Reader<SqlServer> for &Db {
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
impl Writer<SqlServer> for &Db {}

impl Reader<SqlServer> for &ReadTx {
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

impl Reader<SqlServer> for &WriteTx {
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
impl Writer<SqlServer> for &WriteTx {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_that_change_the_connection() {
        for sql in [
            "SELECT 1 use x",
            "SELECT 1;EXEC[dbo].[f]",
            "SELECT 1USE x",
            "SELECT 1e5USE x",
            "SELECT $1EXEC f",
            "SELECT '[' USE x SELECT ']'",
            "SELECT 1/**/USE/**/x",
            "SELECT * INTO ##all FROM a",
            "BEGIN TRY SELECT 1 EXEC f END TRY",
        ] {
            assert!(may_alter(sql), "{sql}");
        }
        for sql in [
            "SELECT [use], t1.[transaction] FROM [open] WHERE used = @use AND opened = 1",
            "BEGIN TRY INSERT INTO [a] ([b]) VALUES (@P1) END TRY BEGIN CATCH THROW; END CATCH",
            "SELECT 1",
        ] {
            assert!(!may_alter(sql), "{sql}");
        }
    }
}
