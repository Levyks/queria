use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use queria::{
    Atomic, Cells, Done, Error, ErrorKind, Reader, Result, Statement, Task, Value, Writer,
};
use trixdb::{Outcome, Session, SessionConfig};

use crate::TrixDb;
use crate::convert::{error, from_engine, to_engine};

/// A TrixDB database. Cloning it is cheap, and every clone is the same database.
///
/// Used directly, each call is its own transaction. Use [`Db::write`] or [`Db::read`] to
/// make several calls one.
#[derive(Clone)]
pub struct Db {
    database: trixdb::Database,
    /// Sessions to use again, as each keeps the plans of the queries it ran: first the ones
    /// that can write, then the ones that can't.
    idle: Arc<Mutex<[Vec<Session>; 2]>>,
    serializable: bool,
    strict_mysql: bool,
}

impl Db {
    /// A new database that disappears with its last handle.
    pub fn in_memory() -> Result<Self> {
        trixdb::Database::in_memory().map(Db::new).map_err(error)
    }

    /// Opens a database file, creating it if needed.
    #[cfg(feature = "file")]
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        trixdb::Database::open(path).map(Db::new).map_err(error)
    }

    /// Uses a database that was opened with TrixDB's own API.
    pub fn new(database: trixdb::Database) -> Self {
        Db { database, idle: Arc::default(), serializable: false, strict_mysql: false }
    }

    /// The same database, with stricter transactions: each one in [`Db::write`] behaves as
    /// if it ran alone.
    ///
    /// By default, as in MySQL, a transaction that reads a value and writes it back can
    /// overwrite a change made in between, unless it read with `for_update()`. Here it is
    /// noticed, and the transaction runs again. Other transactions wait more often.
    pub fn serializable(mut self) -> Self {
        self.serializable = true;
        self
    }

    /// The same database, without what TrixDB adds to MySQL, such as `UUID` columns. For
    /// finding out whether MySQL would accept a schema.
    pub fn strict_mysql(mut self) -> Self {
        self.strict_mysql = true;
        // The sessions so far aren't strict.
        self.idle = Arc::default();
        self
    }

    /// The engine underneath.
    pub fn database(&self) -> &trixdb::Database {
        &self.database
    }

    /// A connection to the engine, for what this library doesn't cover.
    pub fn session(&self) -> Result<Session> {
        let config = SessionConfig { strict_vendor: self.strict_mysql, ..SessionConfig::mysql() };
        self.database.session_with(config).map_err(error)
    }

    fn take(&self, read_only: bool) -> Result<Connection> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let session = idle[usize::from(read_only)].pop();
        drop(idle);
        let session = match session {
            Some(session) => session,
            None => {
                let mut session = self.session()?;
                session.set_read_only(read_only);
                session
            }
        };
        Ok(Connection { session: Some(session), altered: false, db: self.clone() })
    }

    /// Runs a transaction. It is saved if the closure returns `Ok`, and undone if it
    /// returns `Err` or panics.
    ///
    /// The closure runs again when another transaction got in the way, so it must not do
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
        const ATTEMPTS: u32 = 10;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let tx = self.begin()?;
            let result = f(&tx);
            let conflict = tx.conflict.get();
            let error = match result {
                Ok(value) => match tx.commit() {
                    Ok(()) => return Ok(value),
                    Err(e) if !is_conflict(&e) => return Err(e.into()),
                    Err(e) => e.into(),
                },
                Err(e) => {
                    drop(tx);
                    if !conflict {
                        return Err(e);
                    }
                    e
                }
            };
            if attempt == ATTEMPTS {
                return Err(error);
            }
            // Gives the other transaction time to finish: 0, 1, 2, 4, ... ms.
            std::thread::sleep(Duration::from_millis((1 << attempt >> 2).min(100)));
        }
    }

    /// Starts a transaction to end with [`WriteTx::commit`]. Dropping it undoes it.
    ///
    /// Prefer [`Db::write`], which also tries again after a conflict.
    pub fn begin<'env>(&self) -> Result<WriteTx<'env>> {
        let mut connection = self.take(false)?;
        let session = connection.session();
        if self.serializable {
            let set = "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE";
            session.execute(set, &[]).map_err(error)?;
        }
        session.begin_explicit_transaction().map_err(error)?;
        Ok(WriteTx {
            connection: RefCell::new(connection),
            after_commit: RefCell::default(),
            conflict: Cell::new(false),
            savepoints: Cell::new(0),
        })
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
        let mut connection = self.take(true)?;
        connection.session().begin_explicit_transaction().map_err(error)?;
        f(&ReadTx { connection: RefCell::new(connection) })
    }
}

/// A session in use. Dropping it undoes what wasn't committed, and keeps it for the next
/// call.
struct Connection {
    /// `None` only while dropping it.
    session: Option<Session>,
    /// Handwritten SQL may have changed the session's settings, so nobody else gets it.
    altered: bool,
    db: Db,
}

impl Connection {
    fn session(&mut self) -> &mut Session {
        self.session.as_mut().expect("it is there until dropped")
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        const MOST: usize = 32;
        let Some(mut session) = self.session.take() else { return };
        if self.altered || session.rollback().is_err() {
            return;
        }
        let read_only = usize::from(session.is_read_only());
        let mut idle = self.db.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle[read_only].len() < MOST {
            idle[read_only].push(session);
        }
    }
}

fn is_conflict(error: &Error) -> bool {
    matches!(error.kind(), Some(ErrorKind::Conflict))
}

/// A transaction that can only read. See [`Db::read`].
pub struct ReadTx {
    connection: RefCell<Connection>,
}

/// A transaction. See [`Db::write`] and [`Db::begin`].
pub struct WriteTx<'env> {
    connection: RefCell<Connection>,
    after_commit: RefCell<Vec<Box<dyn FnOnce() + 'env>>>,
    /// Some statement failed because of another transaction.
    conflict: Cell<bool>,
    savepoints: Cell<u32>,
}

impl<'env> WriteTx<'env> {
    /// Does something once this transaction is saved, such as notifying someone. It is
    /// forgotten if the transaction is undone or tried again.
    pub fn after_commit(&self, action: impl FnOnce() + 'env) {
        self.after_commit.borrow_mut().push(Box::new(action));
    }

    /// Saves everything. Only for a transaction from [`Db::begin`].
    pub fn commit(self) -> Result<()> {
        if self.conflict.get() {
            return Err(Error::lost_conflict());
        }
        if self.savepoints.get() > 0 {
            // Its closure panicked, and somebody caught that.
            let message = "a part of this transaction stopped halfway, so it can't be saved";
            return Err(Error::Unsupported(message.to_owned()));
        }
        let mut connection = self.connection.into_inner();
        connection.session().commit().map_err(error)?;
        // The actions may use the database, and get this session.
        drop(connection);
        self.after_commit.into_inner().into_iter().for_each(|action| action());
        Ok(())
    }

    /// Undoes everything. So does dropping it.
    pub fn rollback(self) {}

    /// Runs part of a transaction that can fail on its own: an error undoes only what the
    /// closure did.
    pub fn nested<T, E: From<Error>>(&self, f: impl FnOnce(&Self) -> Result<T, E>) -> Result<T, E> {
        let depth = self.savepoints.get() + 1;
        let name = format!("queria_{depth}");
        let actions = self.after_commit.borrow().len();
        self.connection()?.session().savepoint(&name).map_err(error)?;
        self.savepoints.set(depth);
        let result = f(self);
        self.savepoints.set(depth - 1);
        if self.conflict.get() {
            // Nothing of this transaction will be saved.
            return result;
        }
        let mut connection = self.connection()?;
        let session = connection.session();
        if result.is_err() {
            self.after_commit.borrow_mut().truncate(actions);
            session.rollback_to_savepoint(&name).map_err(error)?;
        }
        session.release_savepoint(&name).map_err(error)?;
        result
    }

    fn connection(&self) -> Result<std::cell::RefMut<'_, Connection>> {
        if self.conflict.get() {
            return Err(Error::lost_conflict());
        }
        borrow(&self.connection)
    }
}

fn borrow(connection: &RefCell<Connection>) -> Result<std::cell::RefMut<'_, Connection>> {
    connection.try_borrow_mut().map_err(|_| {
        let message =
            "the transaction is busy: inside `each`, collect the rows first with `to_vec`";
        Error::Unsupported(message.to_owned())
    })
}

impl Reader<TrixDb> for &Db {
    fn run<'a, K: Task + 'a>(self, task: K) -> Result<K::Output>
    where
        Self: 'a,
    {
        let mut connection = self.take(false)?;
        let atomic = task.atomic() != Atomic::No;
        if atomic {
            connection.session().begin_explicit_transaction().map_err(error)?;
        }
        let output = drive(&mut connection, task)?;
        if atomic {
            connection.session().commit().map_err(error)?;
        }
        Ok(output)
    }
}
impl Writer<TrixDb> for &Db {}

impl Reader<TrixDb> for &ReadTx {
    fn run<'a, K: Task + 'a>(self, task: K) -> Result<K::Output>
    where
        Self: 'a,
    {
        drive(&mut *borrow(&self.connection)?, task)
    }
}

impl Reader<TrixDb> for &WriteTx<'_> {
    fn run<'a, K: Task + 'a>(self, task: K) -> Result<K::Output>
    where
        Self: 'a,
    {
        let result = if task.atomic() == Atomic::Write {
            self.nested(|tx| drive(&mut *tx.connection()?, task))
        } else {
            drive(&mut *self.connection()?, task)
        };
        if result.as_ref().is_err_and(is_conflict) {
            self.conflict.set(true);
        }
        result
    }
}
impl Writer<TrixDb> for &WriteTx<'_> {}

fn drive<K: Task>(connection: &mut Connection, mut task: K) -> Result<K::Output> {
    while let Some(statement) = task.next()? {
        connection.altered |= !statement.is_about_rows();
        let Statement { sql, params, repeat } = statement;
        let session = connection.session();
        let params = engine_values(params)?;
        let failed = |e| task.failed(error(e));
        let done = if repeat.is_empty() {
            let execution = session.execute(&sql, &params).map_err(failed)?;
            finish(execution.outcome, &mut task)?
        } else {
            let mut rows = Vec::with_capacity(repeat.len() + 1);
            rows.push(params);
            for row in repeat {
                rows.push(engine_values(row)?);
            }
            let prepared = session.prepare(&sql).map_err(failed)?;
            let mutation = session.execute_many(&prepared, &rows).map_err(|e| failed(e.error))?;
            Done { affected: mutation.affected, ..Done::default() }
        };
        task.done(done)?;
    }
    task.finish()
}

fn engine_values(values: Vec<Value>) -> Result<Vec<trixdb::Value>> {
    values.into_iter().map(to_engine).collect()
}

fn finish(outcome: Outcome, task: &mut impl Task) -> Result<Done> {
    match outcome {
        Outcome::Rows(mut cursor) => {
            if task.wants_names() {
                let names: Vec<_> = cursor.columns().iter().map(|c| c.name.clone()).collect();
                task.names(&names)?;
            }
            while let Some(row) = cursor.next_row().map_err(error)? {
                let mut values = row.values.into_iter().map(from_engine);
                if !task.row(&mut Cells::new(&mut values))? {
                    break;
                }
            }
            Ok(Done::default())
        }
        Outcome::Mutation(mutation) => Ok(Done {
            affected: mutation.affected,
            matched: mutation.matched,
            generated: mutation.generated_id.or(mutation.supplied_id).map(Value::UInt),
        }),
        _ => Ok(Done::default()),
    }
}
