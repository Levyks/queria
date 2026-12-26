//! Connections to one database, and who may use them.
//!
//! In a file, SQLite lets any number of connections read while one writes, so there is one
//! connection for writing and as many for reading as are needed at once. Who wants to write
//! waits here for the ones before, instead of asking the file again and again.
//!
//! A database in memory belongs to a single connection, which everybody shares.

use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::Duration;

use queria::{Error, Result};
use rusqlite::Connection;

use crate::convert::error;

/// Prepared statements that each connection keeps.
const STATEMENTS: usize = 256;
/// Connections for reading that stay open while nobody uses them.
const READERS: usize = 16;

type Setup = Box<dyn Fn(&Connection) -> rusqlite::Result<()> + Send + Sync>;

pub struct Database {
    /// `None` when it is in memory.
    path: Option<PathBuf>,
    /// What the application does with every new connection.
    setup: Setup,
    writer: Mutex<Writer>,
    /// The writer isn't taken any more.
    free: Condvar,
    readers: Mutex<Vec<Connection>>,
}

enum Writer {
    Free(Connection),
    /// It must be opened anew.
    Absent,
    Taken(ThreadId),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Database {
    pub fn open(path: Option<PathBuf>, setup: Setup) -> Result<Self> {
        let database = Database {
            path,
            setup,
            writer: Mutex::new(Writer::Absent),
            free: Condvar::new(),
            readers: Mutex::default(),
        };
        // Now, so that a wrong path is reported by `open`.
        let writer = database.new_writer()?;
        *lock(&database.writer) = Writer::Free(writer);
        Ok(database)
    }

    pub fn in_memory(&self) -> bool {
        self.path.is_none()
    }

    fn new_writer(&self) -> Result<Connection> {
        self.connect().map_err(error)
    }

    fn connect(&self) -> rusqlite::Result<Connection> {
        let connection = match &self.path {
            Some(path) => Connection::open(path)?,
            None => Connection::open_in_memory()?,
        };
        connection.set_prepared_statement_cache_capacity(STATEMENTS);
        // For other programs that write to the same file.
        connection.busy_timeout(Duration::from_secs(5))?;
        if self.path.is_some() {
            // With a write-ahead log, reading and writing don't wait for each other, and it
            // is enough to wait for the disk now and then. A crash of the computer can undo
            // the latest transactions, but never damages the file.
            connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL")?;
        }
        connection.execute_batch("PRAGMA foreign_keys = ON")?;
        (self.setup)(&connection)?;
        Ok(connection)
    }

    /// The connection for writing, once nobody else has it.
    pub fn take_writer(&self) -> Result<Connection> {
        let me = std::thread::current().id();
        let mut writer = lock(&self.writer);
        loop {
            match std::mem::replace(&mut *writer, Writer::Taken(me)) {
                Writer::Free(connection) => return Ok(connection),
                Writer::Absent => {
                    drop(writer);
                    return self.new_writer().inspect_err(|_| self.give_back_writer(None));
                }
                Writer::Taken(owner) => {
                    *writer = Writer::Taken(owner);
                    if owner == me {
                        return Err(busy(self.in_memory()));
                    }
                    writer = self.free.wait(writer).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    /// Lets the next one write. `None` means that this connection can't be used again.
    pub fn give_back_writer(&self, connection: Option<Connection>) {
        *lock(&self.writer) = connection.map_or(Writer::Absent, Writer::Free);
        self.free.notify_one();
    }

    pub fn take_reader(&self) -> Result<Connection> {
        if let Some(connection) = lock(&self.readers).pop() {
            return Ok(connection);
        }
        let connection = self.new_writer()?;
        connection.execute_batch("PRAGMA query_only = ON").map_err(error)?;
        Ok(connection)
    }

    pub fn give_back_reader(&self, connection: Connection) {
        let mut readers = lock(&self.readers);
        if readers.len() < READERS {
            readers.push(connection);
        }
    }
}

/// Waiting would never end, as this thread itself has the connection.
fn busy(in_memory: bool) -> Error {
    let message = if in_memory {
        "this thread is using the database already, and one in memory has a single connection: \
         inside a transaction use its `tx`, and inside `each` collect the rows first"
    } else {
        "this thread is in a transaction that writes already; use its `tx` instead of the `Db`"
    };
    Error::Unsupported(message.to_owned())
}
