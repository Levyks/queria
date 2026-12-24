//! What can go wrong when a query runs.

use std::fmt;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// `one` found nothing.
    NoRows,
    /// `one`, `optional`, `update_one` or `delete_one` matched several rows.
    TooManyRows,
    /// `update` or `delete` was called without a filter.
    Unfiltered,
    /// A cell didn't fit the Rust type it was read into.
    Decode { column: String, message: String },
    /// The query can't be expressed, for example an update with `take`.
    Unsupported(String),
    /// The structs and the real schema differ.
    Schema(Vec<String>),
    /// A migration can't be applied.
    Migration(String),
    /// The database refused.
    Database(DatabaseError),
    /// An error of the application, to leave a transaction with. See [`Error::other`].
    Other(Box<dyn std::error::Error + Send + Sync>),
}

/// An error reported by the database.
#[derive(Debug)]
pub struct DatabaseError {
    pub kind: ErrorKind,
    pub message: String,
    /// The adapter's own error, for `downcast_ref`.
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    Unique(Constraint),
    ForeignKey(Constraint),
    NotNull(Constraint),
    Check(Constraint),
    /// Two rows that an exclusion constraint of Postgres doesn't allow together.
    Exclusion(Constraint),
    /// Another transaction got in the way. Running the transaction again may work.
    Conflict,
    /// The commit may or may not have been saved. Never retry blindly.
    OutcomeUnknown,
    Other,
}

/// What was violated, as far as the database says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Constraint {
    pub table: Option<String>,
    /// The constraint, index or column. The primary key of MySQL and TrixDB is always
    /// `PRIMARY`, and the one of Postgres usually `table_pkey`.
    pub name: Option<String>,
}

impl Error {
    /// Wraps an error of the application. Returning it from `db.write` rolls back.
    pub fn other(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Error::Other(error.into())
    }

    /// What adapters answer in a transaction after a [`ErrorKind::Conflict`]. The database
    /// may have undone everything already, so going on would save only the rest.
    pub fn lost_conflict() -> Self {
        Error::Database(DatabaseError {
            kind: ErrorKind::Conflict,
            message: "this transaction lost a conflict with another one, so it can't go on"
                .to_owned(),
            source: None,
        })
    }

    pub fn kind(&self) -> Option<&ErrorKind> {
        match self {
            Error::Database(error) => Some(&error.kind),
            _ => None,
        }
    }

    /// Whether a unique key was violated.
    pub fn is_unique_violation(&self) -> bool {
        matches!(self.kind(), Some(ErrorKind::Unique(_)))
    }

    /// Whether the constraint, index or column with this name was violated.
    pub fn violates(&self, name: &str) -> bool {
        match self.kind() {
            Some(
                ErrorKind::Unique(c)
                | ErrorKind::ForeignKey(c)
                | ErrorKind::NotNull(c)
                | ErrorKind::Check(c)
                | ErrorKind::Exclusion(c),
            ) => c.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoRows => f.write_str("expected one row, found none"),
            Error::TooManyRows => f.write_str("expected at most one row, found several"),
            Error::Unfiltered => f.write_str(
                "update or delete without a filter; call `.everything()` to change every row",
            ),
            Error::Decode { column, message } => write!(f, "column {column}: {message}"),
            Error::Unsupported(message) => f.write_str(message),
            Error::Schema(problems) => {
                write!(f, "the structs don't match the database:")?;
                problems.iter().try_for_each(|p| write!(f, "\n  - {p}"))
            }
            Error::Migration(message) => write!(f, "migration failed: {message}"),
            Error::Database(error) => f.write_str(&error.message),
            Error::Other(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Other(e) => Some(&**e),
            Error::Database(e) => {
                e.source.as_ref().map(|s| &**s as &(dyn std::error::Error + 'static))
            }
            _ => None,
        }
    }
}
