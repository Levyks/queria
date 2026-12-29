//! Transactions of adapters whose calls block. An adapter supplies a [`Pool`] of
//! [`Connection`]s; when to begin, save, undo and try again is decided here, once. It is the
//! counterpart of `transaction`, for asynchronous adapters.

use std::cell::{Cell, RefCell, RefMut};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::{Duration, Instant};

use crate::error::{Error, ErrorKind, Result};
use crate::task::{Atomic, Task};

/// How a transaction behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begin {
    /// It only reads, and sees one moment.
    Read,
    /// The database's usual one.
    Write,
    /// As if it ran alone.
    Serializable,
}

/// What to do with a savepoint. Each has a number, starting at 1 for the outermost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Savepoint {
    Open,
    /// Undo what happened since. It stays open.
    Undo,
    Release,
}

impl Savepoint {
    /// The command as standard SQL has it.
    pub fn sql(self, number: u32) -> String {
        let command = match self {
            Savepoint::Open => "SAVEPOINT",
            Savepoint::Undo => "ROLLBACK TO SAVEPOINT",
            Savepoint::Release => "RELEASE SAVEPOINT",
        };
        format!("{command} queria_{number}")
    }
}

/// How many times a transaction runs at most.
pub(crate) const ATTEMPTS: u32 = 10;

/// How long to wait before trying again. Transactions that lost to each other must not all
/// come back at once, so it is random, and from a wider range each time.
pub(crate) fn pause(attempt: u32, transaction: Duration) -> Duration {
    // The standard library's only source of random numbers.
    let random = RandomState::new().build_hasher().finish() as f64 / u64::MAX as f64;
    let range = transaction.max(Duration::from_millis(1)) * (1 << attempt.min(10));
    range.min(Duration::from_secs(1)).mul_f64(random)
}

pub(crate) fn is_conflict(error: &Error) -> bool {
    matches!(error.kind(), Some(ErrorKind::Conflict))
}

/// Where connections come from.
pub trait Pool {
    type Connection: Connection;

    /// A connection for something that begins like this, but hasn't begun yet.
    fn connection(&self, begin: Begin) -> Result<Self::Connection>;
}

/// A connection taken from a pool. Dropping it undoes what wasn't committed, and gives it to
/// the next user.
pub trait Connection: Sized {
    fn begin(&mut self, begin: Begin) -> Result<()>;

    fn savepoint(&mut self, step: Savepoint, number: u32) -> Result<()>;

    fn run<K: Task>(&mut self, task: K) -> Result<K::Output>;

    fn commit(&mut self) -> Result<()>;

    /// Whether the transaction that began is still open. Some databases end it by themselves
    /// after certain errors.
    fn is_open(&self) -> bool {
        true
    }
}

/// Runs one operation on a connection that nobody else uses, in a transaction if it needs one.
pub fn run<C: Connection, K: Task>(connection: &mut C, task: K) -> Result<K::Output> {
    let begin = match task.atomic() {
        Atomic::No => return connection.run(task),
        Atomic::Read => Begin::Read,
        Atomic::Write => Begin::Write,
    };
    connection.begin(begin)?;
    let output = connection.run(task)?;
    connection.commit()?;
    Ok(output)
}

/// Starts a transaction to end with [`WriteTx::commit`].
pub fn begin<'env, P: Pool>(pool: &P, begin: Begin) -> Result<WriteTx<'env, P::Connection>> {
    let mut connection = pool.connection(begin)?;
    connection.begin(begin)?;
    Ok(WriteTx {
        connection: RefCell::new(connection),
        after_commit: RefCell::default(),
        conflict: Cell::new(false),
        ended: Cell::new(false),
        savepoints: Cell::new(0),
    })
}

/// Runs a closure in a transaction, and again when another transaction got in the way.
pub fn write<'env, P: Pool, T, E: From<Error>>(
    pool: &P,
    kind: Begin,
    f: impl Fn(&WriteTx<'env, P::Connection>) -> Result<T, E>,
) -> Result<T, E> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        // In a browser there is no clock here, and no other thread to wait for either.
        let start = (!cfg!(all(target_family = "wasm", target_os = "unknown"))).then(Instant::now);
        let tx = begin(pool, kind)?;
        let result = f(&tx);
        let conflict = tx.conflict.get();
        let error = match result {
            Ok(value) => match tx.commit() {
                Ok(()) => return Ok(value),
                Err(e) if !is_conflict(&e) => return Err(e.into()),
                Err(e) => e.into(),
            },
            Err(e) => {
                tx.rollback();
                if !conflict {
                    return Err(e);
                }
                e
            }
        };
        if attempt == ATTEMPTS {
            return Err(error);
        }
        if let Some(start) = start {
            std::thread::sleep(pause(attempt, start.elapsed()));
        }
    }
}

/// Runs a closure whose reads all see the same moment.
pub fn read<P: Pool, T, E: From<Error>>(
    pool: &P,
    f: impl FnOnce(&ReadTx<P::Connection>) -> Result<T, E>,
) -> Result<T, E> {
    let mut connection = pool.connection(Begin::Read)?;
    connection.begin(Begin::Read)?;
    f(&ReadTx { connection: RefCell::new(connection) })
}

fn borrow<C>(connection: &RefCell<C>) -> Result<RefMut<'_, C>> {
    connection.try_borrow_mut().map_err(|_| {
        let message =
            "the transaction is busy: inside `each`, collect the rows first with `to_vec`";
        Error::Unsupported(message.to_owned())
    })
}

/// A transaction that can only read, made by `db.read`.
pub struct ReadTx<C> {
    connection: RefCell<C>,
}

impl<C: Connection> ReadTx<C> {
    #[doc(hidden)]
    pub fn run_task<K: Task>(&self, task: K) -> Result<K::Output> {
        borrow(&self.connection)?.run(task)
    }
}

/// A transaction, made by `db.write` or `db.begin`.
pub struct WriteTx<'env, C> {
    connection: RefCell<C>,
    after_commit: RefCell<Vec<Box<dyn FnOnce() + 'env>>>,
    /// Some statement failed because of another transaction.
    conflict: Cell<bool>,
    /// The database ended it after an error, or a `COMMIT` in handwritten SQL did, so later
    /// statements would run outside it.
    ended: Cell<bool>,
    savepoints: Cell<u32>,
}

impl<'env, C: Connection> WriteTx<'env, C> {
    /// Does something once this transaction is saved, such as notifying someone. It is
    /// forgotten if the transaction is undone or tried again.
    pub fn after_commit(&self, action: impl FnOnce() + 'env) {
        self.after_commit.borrow_mut().push(Box::new(action));
    }

    /// Saves everything. Only for a transaction from `db.begin`.
    pub fn commit(self) -> Result<()> {
        self.usable()?;
        if self.savepoints.get() > 0 {
            // Its closure panicked, and somebody caught that.
            let message = "a part of this transaction stopped halfway, so it can't be saved";
            return Err(Error::Unsupported(message.to_owned()));
        }
        let mut connection = self.connection.into_inner();
        connection.commit()?;
        // The actions may use the database, and get this connection.
        drop(connection);
        self.after_commit.into_inner().into_iter().for_each(|action| action());
        Ok(())
    }

    /// Undoes everything. So does dropping it.
    pub fn rollback(self) {}

    fn usable(&self) -> Result<()> {
        if self.conflict.get() {
            return Err(Error::lost_conflict());
        }
        if self.ended.get() {
            let message = "this transaction ended early, through an error or handwritten SQL, so it can't \
                           go on";
            return Err(Error::Unsupported(message.to_owned()));
        }
        Ok(())
    }

    fn connection(&self) -> Result<RefMut<'_, C>> {
        self.usable()?;
        borrow(&self.connection)
    }

    /// Runs part of a transaction that can fail on its own: an error undoes only what the
    /// closure did.
    pub fn nested<T, E: From<Error>>(&self, f: impl FnOnce(&Self) -> Result<T, E>) -> Result<T, E> {
        let number = self.savepoints.get() + 1;
        let actions = self.after_commit.borrow().len();
        self.connection()?.savepoint(Savepoint::Open, number)?;
        self.savepoints.set(number);
        let result = f(self);
        self.savepoints.set(number - 1);
        if self.usable().is_err() {
            // Nothing of this transaction will be saved.
            return result;
        }
        let mut connection = self.connection()?;
        if result.is_err() {
            self.after_commit.borrow_mut().truncate(actions);
            connection.savepoint(Savepoint::Undo, number)?;
        }
        connection.savepoint(Savepoint::Release, number)?;
        result
    }

    #[doc(hidden)]
    pub fn run_task<K: Task>(&self, task: K) -> Result<K::Output> {
        if task.atomic() == Atomic::Write {
            return self.nested(|tx| tx.drive(task));
        }
        self.drive(task)
    }

    fn drive<K: Task>(&self, task: K) -> Result<K::Output> {
        let mut connection = self.connection()?;
        let result = connection.run(task);
        if let Err(e) = &result {
            self.conflict.set(self.conflict.get() || is_conflict(e));
        }
        self.ended.set(!connection.is_open());
        result
    }
}
