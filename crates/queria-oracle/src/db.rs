use std::future::Future;

use deadpool::managed::{Object, PoolError};
use oracle_thin::{Config, QueryResult, Value as Wire};
use queria::transaction::{self, Begin, BoxFuture, Savepoint};
use queria::{
    Cells, Dialect, Done, Error, ErrorKind, Reader, Result, Statement, Task, Value, Writer,
};

use crate::Oracle;
use crate::connect::{self, Effect, Manager, Places, Pool, Server, effect};
use crate::convert::{
    commit_error, convert, error, from_oracle, longer_output, output, to_oracle, unify,
};
use crate::dialect::Form;

/// A pool of connections to an Oracle database. Cloning it is cheap, and every clone is the same
/// pool.
///
/// It opens up to 20 connections when needed, and then calls wait for one. To change that:
/// `oracle://user:password@host/service?pool_max=50`. Connections keep their statements ready
/// between calls.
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
    /// A pool for a URL such as `oracle://user:password@host:1521/service`. It connects when
    /// first used.
    ///
    /// These options can follow, as in `?pool_max=50&tls=true`:
    ///
    /// - `pool_max`: how many connections it opens at most.
    /// - `connect_timeout`: how many seconds connecting may take, 10 unless given.
    /// - `sid`: the older name of a database, instead of the service.
    /// - `tls=true`: encrypts, which Oracle calls TCPS. The server's certificate is checked.
    /// - `tls_certificates`: a PEM file with the authorities to trust instead of the public ones.
    ///   It turns encryption on.
    ///
    /// Connections use UTC, and don't depend on any other setting for dates and numbers.
    pub fn connect(url: &str) -> Result<Self> {
        Ok(Db { pool: connect::pool(url)?, serializable: false })
    }

    /// Another user of the same server.
    pub(crate) fn sibling(url: &str, user: &str, password: &str) -> Result<Self> {
        Ok(Db { pool: connect::sibling(url, user, password)?, serializable: false })
    }

    /// A pool of at most `connections`, for a configuration made in code.
    pub fn with_config(config: Config, connections: usize) -> Self {
        Db { pool: connect::pool_with(config, connections), serializable: false }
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

    /// A connection of the driver, for what this library doesn't cover. It is closed afterwards,
    /// as nobody knows what was done with it, and whatever it is still doing is stopped.
    pub async fn client(&self) -> Result<Client> {
        let mut connection = transaction::Pool::connection(self).await?;
        connection.effect = Effect::Unknown;
        Ok(Client(connection))
    }

    /// Closes the connections: the ones in use once they aren't any more. Later calls fail.
    pub async fn close(self) -> Result<()> {
        connect::close(&self.pool).await;
        Ok(())
    }

    /// Runs a transaction: `db.write(async |tx| { ... }).await`. It is saved if the closure
    /// returns `Ok`, and undone if it returns `Err`, panics or is cancelled.
    ///
    /// The closure runs again when another transaction got in the way, so it must not do
    /// anything outside the database. Give that to [`WriteTx::after_commit`]. To leave
    /// with an error of your own, use [`Error::other`] or [`Db::try_write`].
    ///
    /// Statements such as `CREATE TABLE` save the transaction so far, as always in Oracle.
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

    /// Tells the pool that tables may have changed.
    pub(crate) fn expect_change(&self) {
        self.pool.manager().expect_change();
    }

    /// A connection that doesn't count for the pool.
    pub(crate) async fn separate(&self) -> Result<oracle_thin::Connection> {
        self.pool.manager().separate().await.map_err(error)
    }
}

/// A transaction that can only read. See [`Db::read`].
pub type ReadTx = transaction::ReadTx<Connection>;

/// A transaction. See [`Db::write`].
///
/// Calls made at the same time, as with `join!`, wait for each other: a transaction is on
/// one connection.
pub type WriteTx = transaction::WriteTx<Connection>;

/// The driver's own connection, from [`Db::client`]. Nothing is saved until its `commit`.
pub struct Client(Connection);

impl std::ops::Deref for Client {
    type Target = oracle_thin::Connection;
    fn deref(&self) -> &oracle_thin::Connection {
        &self.0.server.as_ref().expect("it is there until dropped").connection
    }
}

impl transaction::Pool for Db {
    type Connection = Connection;

    async fn connection(&self) -> Result<Connection> {
        let server = self.pool.get().await.map_err(|e| match e {
            PoolError::Backend(e) => error(e),
            PoolError::Closed => closed(),
            other => Error::other(other),
        })?;
        Ok(Connection {
            server: Some(server),
            open: false,
            special: false,
            reads: None,
            effect: Effect::Nothing,
        })
    }
}

fn closed() -> Error {
    Error::Unsupported("this `Db` was closed".to_owned())
}

const SERIALIZABLE: &str = "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE";

/// A connection taken from the pool. Dropping it gives it back, after undoing whatever
/// wasn't finished.
pub struct Connection {
    /// `None` only while dropping it.
    server: Option<Object<Manager>>,
    /// A transaction was started, so nothing is saved until its end.
    open: bool,
    /// The server was told that it is a special one, which has to end even if it did nothing.
    special: bool,
    /// The transaction may only read, and has done so this often.
    reads: Option<u32>,
    /// What some statement may have done to the connection.
    effect: Effect,
}

impl Connection {
    fn server(&mut self) -> &mut Server {
        self.server.as_mut().expect("it is there until dropped")
    }

    /// How SQL is written for the version of its server.
    pub(crate) fn form(&self) -> Form {
        *self.server.as_ref().expect("it is there until dropped").form
    }

    /// `None` once the pool is gone.
    fn pool(&self) -> Option<Pool> {
        Object::pool(self.server.as_ref()?)
    }

    async fn command(&mut self, sql: &str) -> Result<()> {
        self.server().connection.execute(sql, &[]).await.map(drop).map_err(error)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let Some(server) = self.server.take() else { return };
        // Whether something would be left undone.
        let dirty = self.special || server.connection.in_transaction();
        if self.effect == Effect::Unknown {
            // This may be the client of somebody who made tables.
            if let Some(pool) = Object::pool(&server) {
                pool.manager().expect_change();
            }
            connect::stop(server);
        } else if dirty || self.effect > Effect::Nothing || server.connection.is_closed() {
            connect::clean_later(server, self.effect);
        }
    }
}

impl transaction::Connection for Connection {
    // Only the failed statement is undone.
    const FAILURE_SPOILS: bool = false;

    fn dialect(&self) -> &'static dyn Dialect {
        self.server.as_ref().expect("it is there until dropped").form
    }

    async fn begin(&mut self, begin: Begin) -> Result<()> {
        self.open = true;
        self.special = begin != Begin::Write;
        match begin {
            // It starts with the first change.
            Begin::Write => Ok(()),
            Begin::Read => {
                self.reads = Some(0);
                // `READ ONLY` can't see tables that were made or changed during the last
                // seconds. The other level sees one moment too, but keeps more of the server busy.
                let changed = self.pool().is_some_and(|pool| pool.manager().changed_lately());
                self.command(if changed { SERIALIZABLE } else { "SET TRANSACTION READ ONLY" }).await
            }
            Begin::Serializable => self.command(SERIALIZABLE).await,
        }
    }

    async fn savepoint(&mut self, step: Savepoint, number: u32) -> Result<()> {
        match step {
            // Oracle keeps them until the end, and one with the same name replaces the older.
            Savepoint::Release => Ok(()),
            _ => self.command(&step.sql(number)).await,
        }
    }

    async fn run<K: Task>(&mut self, mut task: K) -> Result<K::Output> {
        let mut fresh = self.reads == Some(0);
        while let Some(statement) = task.next()? {
            match self.send(statement, &mut task).await {
                Ok(done) => task.done(done)?,
                // A table of a later statement is too new for the moment that the transaction
                // sees. Nobody has seen anything else of it.
                Err(e) if fresh && is_conflict(&e) && task.start_over() => {
                    fresh = false;
                    self.see_now().await?;
                }
                Err(e) => return Err(e),
            }
        }
        task.finish()
    }

    async fn commit(mut self) -> Result<()> {
        let special = std::mem::take(&mut self.special);
        let connection = &self.server().connection;
        // The server tells with each answer whether there is something to save.
        if special || connection.in_transaction() || connection.is_closed() {
            connection.commit().await.map_err(commit_error)?;
        }
        Ok(())
    }

    async fn rollback(mut self) -> Result<()> {
        let special = std::mem::take(&mut self.special);
        let connection = &self.server().connection;
        if !connection.is_closed() && (special || connection.in_transaction()) {
            connection.rollback().await.map_err(error)?;
        }
        Ok(())
    }

    /// Nobody waits for the server to end it. Dropping it takes care of that.
    async fn end_read(self) {}

    fn release(self) {}
}

fn is_conflict(e: &Error) -> bool {
    e.kind() == Some(&ErrorKind::Conflict)
}

impl Connection {
    /// Starts a transaction that only reads again, in a way that sees tables that were made or
    /// changed during the last seconds.
    async fn see_now(&mut self) -> Result<()> {
        self.server().connection.rollback().await.map_err(error)?;
        self.command(SERIALIZABLE).await
    }

    /// Tells the pool that tables may have changed.
    fn expect_change(&self) {
        if let Some(pool) = self.pool() {
            pool.manager().expect_change();
        }
    }

    async fn send(&mut self, statement: Statement, task: &mut impl Task) -> Result<Done> {
        let reads = statement.starts_with("SELECT") || statement.starts_with("WITH");
        if self.reads.is_some() && !reads {
            let message = "a transaction of `db.read` can only run a `SELECT`; use `db.write`";
            return Err(Error::Unsupported(message.to_owned()));
        }
        let may_change_tables = !statement.is_about_rows();
        if may_change_tables {
            // In case nobody waits for its end.
            self.expect_change();
        }
        let changes = effect(&statement);
        if changes > self.effect {
            if changes == Effect::Packages {
                self.server().expect_changes().await.map_err(error)?;
            }
            // Known before it is sent, in case this is cancelled.
            self.effect = changes;
        }
        let mut rows = Vec::with_capacity(1 + statement.repeat.len());
        for params in std::iter::once(&statement.params).chain(&statement.repeat) {
            let mut row = Vec::with_capacity(params.len() + statement.into.len());
            for (i, param) in params.iter().enumerate() {
                row.push(match (param, statement.kinds.get(i)) {
                    (Value::Array(list), Some(kind)) => {
                        self.server().list(*kind, list.clone()).await?
                    }
                    (value, _) => to_oracle(value.clone())?,
                });
            }
            rows.push(row);
        }
        unify(&mut rows, &statement.kinds);
        for row in &mut rows {
            row.extend(statement.into.iter().copied().map(output));
        }
        let serializable = self.special && self.reads.is_none();
        let failed = |task: &mut _, e: oracle_thin::Error| {
            let exists = e.code() == Some(EXISTS);
            let mut error = error(e);
            // A row that another transaction added after this one started is in the way, but can't
            // be seen. The next try sees it.
            if let Error::Database(e) = &mut error
                && exists
                && serializable
                && statement.starts_with("MERGE")
            {
                e.kind = ErrorKind::Conflict;
            }
            Task::failed(task, error)
        };
        let mut result = self.execute(&statement, &mut rows).await;
        if matches!(&result, Err(e) if e.code() == Some(TOO_NEW)) && self.reads == Some(0) {
            // Another program made or changed a table during the last seconds. Nothing was read
            // yet that is of another moment.
            self.see_now().await?;
            result = self.execute(&statement, &mut rows).await;
        }
        if may_change_tables {
            self.expect_change();
        }
        let result = result.map_err(|e| failed(task, e))?;
        self.reads = self.reads.map(|reads| reads + 1);
        if !self.open && !reads && self.server().connection.in_transaction() {
            // Not together with the statement, which takes no notice of a cancelled call while it
            // waits for a lock. It would be saved when nobody expects it any more.
            self.server().connection.commit().await.map_err(commit_error)?;
        }
        if result.compilation_errors {
            return Err(Error::Unsupported(
                "it was made, but has mistakes, which the view `user_errors` tells".to_owned(),
            ));
        }

        if task.wants_names() {
            let names: Vec<_> = result.columns.iter().map(|c| c.name.clone()).collect();
            task.names(&names)?;
        }
        let done = Done { affected: result.rows_affected, ..Done::default() };
        if !statement.into.is_empty() {
            // Each place has one value for every row.
            for row in 0..result.outputs[0].len() {
                let values = result.outputs.iter().filter_map(|place| place.get(row));
                let values = values.map(|value| from_oracle(value.into()));
                let values = values.collect::<Result<Vec<_>>>()?;
                if !give(&mut values.into_iter(), task)? {
                    break;
                }
            }
            return Ok(done);
        }
        let mut rows = result.into_rows(&self.server().connection);
        let mut values = Vec::new();
        while let Some(row) = rows.next().await.map_err(|e| failed(task, e))? {
            // All of them before the first is given out, as one that can't be read is an error.
            for value in row.values() {
                values.push(from_oracle(value.map_err(|e| failed(task, e))?)?);
            }
            if !give(&mut values.drain(..), task)? {
                break;
            }
        }
        Ok(done)
    }

    /// Runs a statement for each list of values, and gets its first rows.
    async fn execute(
        &mut self,
        statement: &Statement,
        rows: &mut [Vec<Wire>],
    ) -> Result<QueryResult, oracle_thin::Error> {
        let has_long = rows.iter().flatten().any(is_long);
        let grows = rows[0].iter().any(|value| longer_output(value).is_some());
        let server = self.server.as_ref().expect("it is there until dropped");
        if grows {
            for place in server.places.of(&statement.sql) {
                for value in rows.iter_mut().filter_map(|row| row.get_mut(place)) {
                    if let Some(longer) = longer_output(value) {
                        *value = longer;
                    }
                }
            }
        }
        let call = Call {
            places: &server.places,
            connection: &server.connection,
            statement,
            several: rows.len() > 1,
            open: self.open,
        };
        if has_long || grows {
            call.may_start_over().await?;
        }
        let direct = statement.starts_with("INSERT") || statement.starts_with("UPDATE");
        match call.run(rows, has_long && !direct).await {
            Err(e) if has_long && direct && needs_lob(&e) => {
                call.start_over().await?;
                call.run(rows, true).await
            }
            result => result,
        }
    }
}

/// Whether a value can be too long for its place in a statement.
fn is_long(value: &Wire) -> bool {
    const MOST: usize = 32_767;
    match value {
        Wire::String(text) => text.len() > MOST,
        Wire::Bytes(bytes) => bytes.len() > MOST,
        _ => false,
    }
}

/// Whether the reason is a value that [`is_long`]. Directly in an `INSERT` or an
/// `UPDATE` any length works, except for several of them and for JSON. Elsewhere only a LOB does.
fn needs_lob(e: &oracle_thin::Error) -> bool {
    matches!(e.code(), Some(1460 | 1461 | 22_835 | 24_816 | 40_441))
}

/// The code when a table changed after the moment that a transaction sees, as far as Oracle knows.
const TOO_NEW: u32 = 1466;
/// The code when a unique key exists already.
const EXISTS: u32 = 1;
/// The code when a place has another type than what should fill it.
const OTHER_TYPE: u32 = 932;
/// The code when a LOB doesn't exist.
const LOST_LOB: u32 = 22_922;

/// Whether a value was too long for the place that `RETURNING` puts it in. For several rows,
/// Oracle calls that an internal error and tells the reason in the next line.
fn doesnt_fit(e: &oracle_thin::Error) -> bool {
    const CODES: [u32; 3] = [22_835, 40_478, 64_203];
    let oracle_thin::Error::Oracle(e) = e else { return false };
    CODES.iter().any(|code| e.code == *code || e.message.contains(&format!("ORA-{code}")))
}

/// A statement on its way, which may need more than one try.
struct Call<'a> {
    /// What earlier ones found out.
    places: &'a Places,
    connection: &'a oracle_thin::Connection,
    statement: &'a Statement,
    /// It runs for several lists of values, so some may have worked before one that didn't.
    several: bool,
    /// In a transaction that has to keep what came before.
    open: bool,
}

impl Call<'_> {
    async fn may_start_over(&self) -> Result<(), oracle_thin::Error> {
        if self.several && self.open {
            self.connection.execute("SAVEPOINT queria_again", &[]).await?;
        }
        Ok(())
    }

    /// Undoes what the last try did.
    async fn start_over(&self) -> Result<(), oracle_thin::Error> {
        match (self.several, self.open) {
            // A single statement that fails does nothing.
            (false, _) => Ok(()),
            (true, true) => {
                let back = "ROLLBACK TO SAVEPOINT queria_again";
                self.connection.execute(back, &[]).await.map(drop)
            }
            (true, false) => self.connection.rollback().await,
        }
    }

    /// Runs it, and again with longer places for what `RETURNING` gives if they don't fit.
    async fn run(
        &self,
        rows: &mut [Vec<Wire>],
        lobs: bool,
    ) -> Result<QueryResult, oracle_thin::Error> {
        let mut result = self.attempt(rows, lobs).await;
        for place in 0..rows[0].len() {
            if !matches!(&result, Err(e) if doesnt_fit(e)) {
                break;
            }
            let short = rows[0][place].clone();
            let Some(longer) = longer_output(&short) else { continue };
            rows.iter_mut().for_each(|row| row[place] = longer.clone());
            self.start_over().await?;
            let next = self.attempt(rows, lobs).await;
            if matches!(&next, Err(e) if e.code() == Some(OTHER_TYPE)) {
                // It isn't a LOB, so it isn't what was too long.
                rows.iter_mut().for_each(|row| row[place] = short.clone());
            } else {
                self.places.learn(&self.statement.sql, place);
                result = next;
            }
        }
        // Oracle loses a long JSON that comes back from several rows, but not from a single one.
        if self.several && matches!(&result, Err(e) if e.code() == Some(LOST_LOB)) {
            self.start_over().await?;
            return self.one_by_one(rows, lobs).await;
        }
        result
    }

    async fn one_by_one(
        &self,
        rows: &[Vec<Wire>],
        lobs: bool,
    ) -> Result<QueryResult, oracle_thin::Error> {
        let mut all = self.attempt(&rows[..1], lobs).await?;
        for row in &rows[1..] {
            let next = self.attempt(std::slice::from_ref(row), lobs).await?;
            all.rows_affected += next.rows_affected;
            for (values, more) in all.outputs.iter_mut().zip(next.outputs) {
                values.extend(more);
            }
        }
        Ok(all)
    }

    /// With `lobs`, puts long values into some first, which takes a few trips to the server for
    /// each. They don't survive an error, so another attempt needs new ones.
    async fn attempt(
        &self,
        rows: &[Vec<Wire>],
        lobs: bool,
    ) -> Result<QueryResult, oracle_thin::Error> {
        if !lobs {
            return run(self.connection, self.statement, rows).await;
        }
        let mut rows = rows.to_vec();
        let mut made = Vec::new();
        for index in 0..rows[0].len() {
            if !rows.iter().any(|row| is_long(&row[index])) {
                continue;
            }
            // All of them, as a parameter has one type.
            for row in rows.iter_mut().filter(|row| !row[index].is_null()) {
                let lob = self.connection.create_lob(&row[index]).await?;
                row[index] = Wire::Lob(lob.clone());
                made.push(lob);
            }
        }
        let result = run(self.connection, self.statement, &rows).await;
        for lob in made {
            // It may be gone. If the connection broke, what the statement did isn't saved.
            let _ = self.connection.free_lob(lob).await;
        }
        result
    }
}

/// Runs a statement for each list of values. An upsert goes on after losing a race.
async fn run(
    connection: &oracle_thin::Connection,
    statement: &Statement,
    rows: &[Vec<Wire>],
) -> Result<QueryResult, oracle_thin::Error> {
    let merges = statement.starts_with("MERGE");
    let (mut start, mut affected, mut lost) = (0, 0, 0);
    loop {
        match connection.execute_batch(&statement.sql, &rows[start..]).await {
            Ok(mut result) => {
                result.rows_affected += affected;
                return Ok(result);
            }
            // Another transaction inserted the same row after this one looked for it. The next
            // time it is found, unless it is about another unique key.
            Err(oracle_thin::Error::Oracle(e)) if merges && e.code == EXISTS && lost < 3 => {
                lost = if e.worked > 0 { 1 } else { lost + 1 };
                start += e.worked;
                affected += e.rows_affected;
            }
            Err(e) => return Err(e),
        }
    }
}

fn give(values: &mut dyn Iterator<Item = Value>, task: &mut impl Task) -> Result<bool> {
    task.row(&mut Cells::converting(values, convert))
}

impl Reader<Oracle> for &Db {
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
impl Writer<Oracle> for &Db {}

impl Reader<Oracle> for &ReadTx {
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

impl Reader<Oracle> for &WriteTx {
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
impl Writer<Oracle> for &WriteTx {}
