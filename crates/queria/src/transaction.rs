//! Transactions of asynchronous adapters. An adapter supplies a [`Pool`] of
//! [`Connection`]s; when to begin, save, undo and try again is decided here, once.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use crate::blocking::{ATTEMPTS, is_conflict, pause};
pub use crate::blocking::{Begin, Savepoint};
use crate::error::{Error, Result};
use crate::render::Dialect;
use crate::task::{Atomic, Task};

/// What the running methods of an asynchronous adapter return.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Where connections come from.
pub trait Pool: Sync {
    type Connection: Connection;

    fn connection(&self) -> impl Future<Output = Result<Self::Connection>> + Send;
}

/// A connection taken from a pool.
///
/// Dropping it, for example because a future was cancelled, must undo what it was doing and
/// keep that from the next user. `release`, `commit` and `rollback` are the orderly ends.
pub trait Connection: Sized + Send + 'static {
    /// Whether a failed statement makes the rest of its transaction fail too, until it goes
    /// back to a savepoint.
    const FAILURE_SPOILS: bool;

    /// How to write SQL for the server that this is connected to.
    fn dialect(&self) -> &'static dyn Dialect;

    fn begin(&mut self, begin: Begin) -> impl Future<Output = Result<()>> + Send;

    /// It may wait with sending the command until the next statement.
    fn savepoint(
        &mut self,
        step: Savepoint,
        number: u32,
    ) -> impl Future<Output = Result<()>> + Send;

    fn run<K: Task>(&mut self, task: K) -> impl Future<Output = Result<K::Output>> + Send;

    fn commit(self) -> impl Future<Output = Result<()>> + Send;

    fn rollback(self) -> impl Future<Output = Result<()>> + Send;

    /// Ends a transaction that only read, so there is nothing to lose if it fails.
    fn end_read(self) -> impl Future<Output = ()> + Send;

    /// Gives it back outside a transaction.
    fn release(self);
}

/// Runs one operation, in a transaction if it needs one.
pub async fn run<P: Pool, K: Task>(
    pool: &P,
    make: impl FnOnce(&'static dyn Dialect) -> K + Send,
) -> Result<K::Output> {
    let mut connection = pool.connection().await?;
    let task = make(connection.dialect());
    let begin = match task.atomic() {
        Atomic::No => {
            let result = connection.run(task).await;
            connection.release();
            return result;
        }
        Atomic::Read => Begin::Read,
        Atomic::Write => Begin::Write,
    };
    connection.begin(begin).await?;
    match connection.run(task).await {
        Ok(output) if begin == Begin::Read => {
            connection.end_read().await;
            Ok(output)
        }
        Ok(output) => {
            connection.commit().await?;
            Ok(output)
        }
        Err(e) => {
            // If this fails too, the connection isn't used again, which undoes it as well.
            let _ = connection.rollback().await;
            Err(e)
        }
    }
}

/// Starts a transaction to end with [`WriteTx::commit`].
pub async fn begin<P: Pool>(pool: &P, begin: Begin) -> Result<WriteTx<P::Connection>> {
    let mut connection = pool.connection().await?;
    connection.begin(begin).await?;
    let shared = Arc::new(Shared {
        connection: tokio::sync::Mutex::new(Some(connection)),
        after_commit: Mutex::default(),
        conflict: AtomicBool::new(false),
        spoiled: AtomicBool::new(false),
        running: AtomicBool::new(false),
        savepoints: AtomicU32::new(0),
        lost: OnceLock::new(),
    });
    Ok(WriteTx { shared, depth: 0, lent: false })
}

/// Runs a closure in a transaction, and again when another transaction got in the way.
pub async fn write<P, T, E, F>(
    pool: &P,
    kind: Begin,
    f: impl Fn(WriteTx<P::Connection>) -> F,
) -> Result<T, E>
where
    P: Pool,
    E: From<Error>,
    F: Future<Output = Result<T, E>>,
{
    let mut attempt = 0;
    loop {
        attempt += 1;
        let start = Instant::now();
        let tx = begin(pool, kind).await?;
        let result = f(tx.share(0)).await;
        let conflict = tx.shared.conflict.load(Ordering::Relaxed);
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
        tokio::time::sleep(pause(attempt, start.elapsed())).await;
    }
}

/// Runs a closure whose reads all see the same moment.
pub async fn read<P, T, E, F>(pool: &P, f: impl FnOnce(ReadTx<P::Connection>) -> F) -> Result<T, E>
where
    P: Pool,
    E: From<Error>,
    F: Future<Output = Result<T, E>>,
{
    let mut connection = pool.connection().await?;
    connection.begin(Begin::Read).await?;
    let shared = Arc::new(SharedRead {
        connection: tokio::sync::Mutex::new(Some(connection)),
        running: AtomicBool::new(false),
    });
    let result = f(ReadTx(Arc::clone(&shared))).await;
    if let Some(connection) = shared.connection.lock().await.take() {
        connection.end_read().await;
    }
    result
}

/// The handle was kept somewhere after its closure returned.
fn ended() -> Error {
    Error::Unsupported("this transaction has ended".to_owned())
}

/// Going on could save one part and lose another.
fn cancelled() -> Error {
    let message = "a call of this transaction was cancelled halfway, so it can't go on, and nothing \
                   of it can be saved";
    Error::Unsupported(message.to_owned())
}

/// The database would only answer that the transaction is aborted.
fn spoiled() -> Error {
    let message = "an earlier statement of this transaction failed, so nothing of it can be \
                   saved; run a part that may fail inside `tx.nested(...)`";
    Error::Unsupported(message.to_owned())
}

/// A transaction that can only read, made by `db.read`.
pub struct ReadTx<C>(Arc<SharedRead<C>>);

struct SharedRead<C> {
    /// `None` once it has ended.
    connection: tokio::sync::Mutex<Option<C>>,
    /// A call is waiting for its answer, or was cancelled while it did.
    running: AtomicBool,
}

impl<C: Connection> ReadTx<C> {
    #[doc(hidden)]
    pub async fn run_task<K: Task>(
        &self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send,
    ) -> Result<K::Output> {
        let mut guard = self.0.connection.lock().await;
        if self.0.running.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let connection = guard.as_mut().ok_or_else(ended)?;
        let task = make(connection.dialect());
        self.0.running.store(true, Ordering::Relaxed);
        let result = connection.run(task).await;
        self.0.running.store(false, Ordering::Relaxed);
        result
    }
}

/// A transaction, made by `db.write` or `db.begin`.
///
/// Calls made at the same time, as with `join!`, wait for each other: a transaction is on
/// one connection.
pub struct WriteTx<C> {
    shared: Arc<Shared<C>>,
    /// How many `nested` this handle is inside of.
    depth: u32,
    /// It was given to a closure, whose result decides whether the transaction is saved.
    lent: bool,
}

struct Shared<C> {
    /// `None` once it has ended.
    connection: tokio::sync::Mutex<Option<C>>,
    after_commit: Mutex<Vec<Action>>,
    /// Some statement failed because of another transaction.
    conflict: AtomicBool,
    /// Some statement failed, and the database accepts no more.
    spoiled: AtomicBool,
    /// A call is waiting for its answer, or was cancelled while it did.
    running: AtomicBool,
    /// How many `nested` are running. If one is cancelled, it stays counted, and what it
    /// did must not be saved.
    savepoints: AtomicU32,
    /// Why a part couldn't be undone. The database may have ended the transaction.
    lost: OnceLock<String>,
}

/// Something to do after the commit, and how many `nested` it was given in.
struct Action {
    depth: u32,
    run: Box<dyn FnOnce() + Send>,
}

impl<C: Connection> WriteTx<C> {
    /// Does something once this transaction is saved, such as notifying someone. It is
    /// forgotten if the transaction is undone or tried again.
    pub fn after_commit(&self, action: impl FnOnce() + Send + 'static) {
        self.actions().push(Action { depth: self.depth, run: Box::new(action) });
    }

    fn actions(&self) -> MutexGuard<'_, Vec<Action>> {
        self.shared.after_commit.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Saves everything. Only for a transaction from `db.begin`: in `db.write` and `nested`,
    /// return `Ok` from the closure instead.
    pub async fn commit(self) -> Result<()> {
        let mut guard = self.shared.connection.lock().await;
        let connection = guard.take().ok_or_else(ended)?;
        let own = if self.lent {
            let message = "a closure can't commit its transaction; it is saved when the closure \
                           returns `Ok`";
            Err(Error::Unsupported(message.to_owned()))
        } else {
            Ok(())
        };
        if let Err(problem) = own.and(self.usable()) {
            // If this fails too, the connection isn't used again, which undoes it as well.
            let _ = connection.rollback().await;
            return Err(problem);
        }
        connection.commit().await?;
        let actions = std::mem::take(&mut *self.actions());
        actions.into_iter().for_each(|action| (action.run)());
        Ok(())
    }

    /// Undoes everything. So does dropping it, a little later.
    pub async fn rollback(self) -> Result<()> {
        let connection = self.shared.connection.lock().await.take();
        connection.ok_or_else(ended)?.rollback().await
    }

    fn share(&self, depth: u32) -> Self {
        WriteTx { shared: Arc::clone(&self.shared), depth, lent: true }
    }

    /// Runs part of a transaction that can fail on its own: an error undoes only what the
    /// closure did. Until it ends, only the handle that the closure gets works, because
    /// anything else done meanwhile would be undone with it.
    pub async fn nested<T, E, F>(&self, f: impl FnOnce(Self) -> F) -> Result<T, E>
    where
        E: From<Error>,
        F: Future<Output = Result<T, E>>,
    {
        {
            let mut guard = self.shared.connection.lock().await;
            self.open_savepoint(guard.as_mut().ok_or_else(ended)?).await?;
        }
        let result = f(self.share(self.depth + 1)).await;
        let mut guard = self.shared.connection.lock().await;
        let connection = guard.as_mut().ok_or_else(ended)?;
        let closed = self.close_savepoint(connection, result.is_ok()).await;
        // The reason of the closure comes first. Nothing of the transaction can be saved then.
        let value = result?;
        closed?;
        Ok(value)
    }

    async fn open_savepoint(&self, connection: &mut C) -> Result<()> {
        self.usable()?;
        let depth = self.shared.savepoints.fetch_add(1, Ordering::Relaxed) + 1;
        connection.savepoint(Savepoint::Open, depth).await
    }

    /// Ends the savepoint that this handle opened.
    async fn close_savepoint(&self, connection: &mut C, keep: bool) -> Result<()> {
        let depth = self.depth + 1;
        let mut result = Ok(());
        if self.shared.running.load(Ordering::Relaxed) {
            // Whatever the closure made of it, one of its calls was cancelled.
            return Err(cancelled());
        }
        // After a conflict, nothing of this transaction will be saved.
        if !self.shared.conflict.load(Ordering::Relaxed) {
            // The closure may have carried on after an error.
            let failed = self.shared.spoiled.swap(false, Ordering::Relaxed);
            if !keep || failed {
                self.actions().retain(|action| action.depth < depth);
                self.end_part(connection, Savepoint::Undo, depth).await?;
            }
            if keep && failed {
                result = Err(spoiled());
            }
            // What is left belongs to the part around it now.
            self.actions().iter_mut().for_each(|a| a.depth = a.depth.min(self.depth));
            self.end_part(connection, Savepoint::Release, depth).await?;
        }
        self.shared.savepoints.fetch_sub(1, Ordering::Relaxed);
        result
    }

    async fn end_part(&self, connection: &mut C, step: Savepoint, depth: u32) -> Result<()> {
        connection.savepoint(step, depth).await.inspect_err(|e| {
            let _ = self.shared.lost.set(e.to_string());
        })
    }

    /// Whether the transaction can still be saved. Only for who has the connection, as
    /// otherwise a call that is `running` may just be somebody else's.
    fn usable(&self) -> Result<()> {
        if self.shared.conflict.load(Ordering::Relaxed) {
            return Err(Error::lost_conflict());
        }
        if self.shared.running.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if let Some(why) = self.shared.lost.get() {
            let message = format!("a part of this transaction couldn't be undone: {why}");
            return Err(Error::Unsupported(message));
        }
        if self.shared.spoiled.load(Ordering::Relaxed) {
            return Err(spoiled());
        }
        if self.shared.savepoints.load(Ordering::Relaxed) != self.depth {
            let message = "a part of this transaction is running in `nested`, or was cancelled \
                           there; until it ends, only the `tx` that its closure gets works";
            return Err(Error::Unsupported(message.to_owned()));
        }
        Ok(())
    }

    #[doc(hidden)]
    pub async fn run_task<K: Task>(
        &self,
        make: impl FnOnce(&'static dyn Dialect) -> K + Send,
    ) -> Result<K::Output> {
        // Kept until the end, so that no other call gets between the savepoints.
        let mut guard = self.shared.connection.lock().await;
        let connection = guard.as_mut().ok_or_else(ended)?;
        self.usable()?;
        let task = make(connection.dialect());
        if task.atomic() != Atomic::Write {
            return self.drive(connection, task).await;
        }
        self.open_savepoint(connection).await?;
        let result = self.drive(connection, task).await;
        let closed = self.close_savepoint(connection, result.is_ok()).await;
        let output = result?;
        closed?;
        Ok(output)
    }

    async fn drive<K: Task>(&self, connection: &mut C, task: K) -> Result<K::Output> {
        // Stays set if this future is dropped: then nobody learned what became of the
        // statement, and it may have ended the transaction.
        self.shared.running.store(true, Ordering::Relaxed);
        let result = connection.run(task).await;
        self.shared.running.store(false, Ordering::Relaxed);
        if C::FAILURE_SPOILS && matches!(result, Err(Error::Database(_))) {
            self.shared.spoiled.store(true, Ordering::Relaxed);
        }
        if result.as_ref().is_err_and(is_conflict) {
            self.shared.conflict.store(true, Ordering::Relaxed);
        }
        result
    }
}
