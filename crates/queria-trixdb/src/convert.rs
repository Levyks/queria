//! Values and errors on their way in and out of the engine.

use queria::{Constraint, DatabaseError, Error, ErrorKind, Value};
use trixdb::{DbError, Retry};

pub fn to_engine(value: Value) -> Result<trixdb::Value, Error> {
    use trixdb::Value as Engine;
    const DAY: i64 = 86_400_000_000;
    Ok(match value {
        Value::Null => Engine::Null,
        // As MySQL has it: BOOLEAN is TINYINT(1).
        Value::Bool(v) => Engine::Int64(v.into()),
        Value::Int(v) => Engine::Int64(v),
        Value::UInt(v) => match i64::try_from(v) {
            Ok(v) => Engine::Int64(v),
            Err(_) => Engine::Decimal(trixdb::Decimal::from(v)),
        },
        Value::Float(v) => Engine::Float64(v),
        Value::Decimal(v) => Engine::Decimal(v.parse().map_err(|_| Error::Decode {
            column: "parameter".to_owned(),
            message: format!("`{v}` is not a decimal number"),
        })?),
        Value::Text(v) => Engine::Varchar(v),
        Value::Bytes(v) => Engine::Bytes(v),
        // MySQL has no type for these. Text fits CHAR and VARCHAR; for BINARY(16), use a
        // column of bytes.
        Value::Uuid(v) => Engine::Varchar(trixdb::Uuid::from_bytes(v).to_string()),
        Value::Date(v) => Engine::Timestamp(i64::from(v) * DAY),
        Value::Time(v) => Engine::Time(v),
        Value::DateTime(v) | Value::Timestamp(v) => Engine::Timestamp(v),
        Value::Array(_) => {
            return Err(Error::Unsupported("TrixDB has no arrays in columns".to_owned()));
        }
    })
}

pub fn from_engine(value: trixdb::Value) -> Value {
    use trixdb::Value as Engine;
    match value {
        Engine::Null => Value::Null,
        Engine::Bool(v) => Value::Bool(v),
        Engine::Int64(v) => Value::Int(v),
        Engine::Float64(v) => Value::Float(v),
        Engine::Decimal(v) => Value::Decimal(v.to_string()),
        Engine::Varchar(v) => Value::Text(v),
        Engine::Bytes(v) => Value::Bytes(v),
        Engine::Uuid(v) => Value::Uuid(v),
        Engine::Timestamp(v) => Value::DateTime(v),
        Engine::TimestampTz { utc_micros, .. } => Value::Timestamp(utc_micros),
        Engine::Time(v) => Value::Time(v),
        // Only the Oracle dialect has intervals.
        Engine::IntervalYm(months) => Value::Int(months.into()),
        Engine::IntervalDs(micros) => Value::Int(micros),
    }
}

pub fn error(error: DbError) -> Error {
    let named = |table: Option<&str>, name: Option<&str>| Constraint {
        table: table.map(str::to_owned),
        name: name.map(str::to_owned),
    };
    let kind = match &error {
        DbError::UniqueViolation(key) => {
            let name = key.index.as_deref().unwrap_or("PRIMARY");
            ErrorKind::Unique(named(key.table.as_deref(), Some(name)))
        }
        DbError::NotNullViolation(column) => {
            ErrorKind::NotNull(named(None, column.column.as_deref()))
        }
        DbError::ForeignKeyParentMissing(key) | DbError::ForeignKeyChildExists(key) => {
            ErrorKind::ForeignKey(named(Some(&key.child_table), Some(&key.constraint)))
        }
        DbError::CheckViolation { table, constraint, .. } => {
            ErrorKind::Check(named(Some(table), Some(constraint)))
        }
        other => match other.retry() {
            Retry::Transaction | Retry::Reprepare => ErrorKind::Conflict,
            Retry::OutcomeUnknown => ErrorKind::OutcomeUnknown,
            _ => ErrorKind::Other,
        },
    };
    Error::Database(DatabaseError {
        kind,
        message: error.to_string(),
        source: Some(Box::new(error)),
    })
}
