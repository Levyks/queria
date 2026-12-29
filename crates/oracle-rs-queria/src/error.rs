use std::io;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The server refused a statement.
    Oracle(OracleError),
    /// The server refused the connection, for example because it doesn't know the service.
    Refused {
        code: Option<u32>,
        message: String,
    },
    /// The connection string or the configuration can't be used.
    Config(String),
    /// The password was accepted, but the server couldn't prove that it knows it too.
    Authentication(String),
    /// The connection is closed, or a call on it was cancelled halfway.
    Closed,
    Timeout,
    /// The columns of a query with LOBs aren't the ones from the last time it ran, because
    /// somebody changed a table. The connection is closed, and the query works on another.
    Outdated,
    Io(io::Error),
    /// The server sent something that this driver doesn't understand. The connection is
    /// closed then.
    Protocol(String),
    /// A value can't be sent or read.
    Data(String),
    /// Used inside the driver: more of a response has to arrive.
    #[doc(hidden)]
    Incomplete,
}

/// An error of the database, such as `ORA-00001`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OracleError {
    /// The number after `ORA-`.
    pub code: u32,
    pub message: String,
    /// The byte in the SQL, starting at 0, where the database found a mistake.
    pub position: Option<usize>,
    /// How many lists of a batch worked before the one that failed.
    pub worked: usize,
    /// How many rows those changed.
    pub rows_affected: u64,
}

impl Error {
    /// The number after `ORA-`.
    pub fn code(&self) -> Option<u32> {
        match self {
            Error::Oracle(e) => Some(e.code),
            Error::Refused { code, .. } => *code,
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Oracle(e) => f.write_str(&e.message),
            Error::Refused { message, .. } => write!(f, "the server refused: {message}"),
            Error::Config(message) | Error::Data(message) => f.write_str(message),
            Error::Authentication(message) => write!(f, "can't log in: {message}"),
            Error::Closed => f.write_str("the connection is closed"),
            Error::Timeout => f.write_str("the server didn't answer in time"),
            Error::Outdated => f.write_str("a table changed since this query ran last"),
            Error::Io(e) => write!(f, "the connection failed: {e}"),
            Error::Protocol(message) => write!(f, "the server sent something unknown: {message}"),
            Error::Incomplete => f.write_str("the response isn't complete"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}
