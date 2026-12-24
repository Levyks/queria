//! Values and errors on their way to and from the server.

use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::{Column, Value as Wire};
use queria::{Constraint, DatabaseError, Error, ErrorKind, Result, Value};

const SECOND: i64 = 1_000_000;
const DAY: i64 = 86_400 * SECOND;
/// The character set of columns that hold bytes instead of text.
const BINARY: u16 = 63;

pub fn to_wire(value: Value) -> Result<Wire> {
    Ok(match value {
        Value::Null => Wire::NULL,
        Value::Bool(v) => Wire::Int(v.into()),
        Value::Int(v) => Wire::Int(v),
        Value::UInt(v) => Wire::UInt(v),
        Value::Float(v) => Wire::Double(v),
        Value::Decimal(v) | Value::Text(v) => Wire::Bytes(v.into_bytes()),
        Value::Bytes(v) => Wire::Bytes(v),
        // MySQL has no type for these. Text fits CHAR and VARCHAR; for BINARY(16), use a
        // column of bytes.
        Value::Uuid(v) => Wire::Bytes(uuid_text(v).into_bytes()),
        Value::Date(days) => date(i64::from(days) * DAY),
        Value::DateTime(v) | Value::Timestamp(v) => date(v),
        Value::Time(v) => {
            let (seconds, micros) = (v.unsigned_abs() / 1_000_000, v.unsigned_abs() % 1_000_000);
            let part = |unit: u64, limit: u64| (seconds / unit % limit) as u8;
            let days = (seconds / 86_400) as u32;
            Wire::Time(v < 0, days, part(3600, 24), part(60, 60), part(1, 60), micros as u32)
        }
        Value::Array(_) => return Err(Error::Unsupported("MySQL has no arrays".to_owned())),
    })
}

fn uuid_text(bytes: [u8; 16]) -> String {
    let mut text = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Microseconds since 1970 as calendar fields, by Howard Hinnant's `civil_from_days`.
fn date(micros: i64) -> Wire {
    let (days, time) = (micros.div_euclid(DAY), micros.rem_euclid(DAY));
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    let seconds = time / SECOND;
    Wire::Date(
        year as u16,
        month as u8,
        day as u8,
        (seconds / 3600) as u8,
        (seconds / 60 % 60) as u8,
        (seconds % 60) as u8,
        (time % SECOND) as u32,
    )
}

/// Days since 1970, by Howard Hinnant's `days_from_civil`.
fn days(year: u16, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

pub fn from_wire(value: Wire, column: &Column) -> Result<Value> {
    let bad = |message: String| Error::Decode { column: column.name_str().into_owned(), message };
    Ok(match value {
        Wire::NULL => Value::Null,
        Wire::Int(v) => Value::Int(v),
        Wire::UInt(v) => Value::UInt(v),
        Wire::Float(v) => Value::Float(v.into()),
        Wire::Double(v) => Value::Float(v),
        Wire::Date(year, month, day, hour, minute, second, micros) => {
            if month == 0 || day == 0 {
                return Err(bad(format!("{year:04}-{month:02}-{day:02} isn't a date")));
            }
            let days = days(year, month, day);
            if column.column_type() == ColumnType::MYSQL_TYPE_DATE {
                return Ok(Value::Date(days as i32));
            }
            let seconds = i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
            Value::DateTime(days * DAY + seconds * SECOND + i64::from(micros))
        }
        Wire::Time(negative, days, hour, minute, second, micros) => {
            let hours = i64::from(days) * 24 + i64::from(hour);
            let seconds = (hours * 60 + i64::from(minute)) * 60 + i64::from(second);
            let micros = seconds * SECOND + i64::from(micros);
            Value::Time(if negative { -micros } else { micros })
        }
        Wire::Bytes(bytes) => {
            use ColumnType::*;
            let kind = column.column_type();
            let blob = matches!(
                kind,
                MYSQL_TYPE_STRING
                    | MYSQL_TYPE_VAR_STRING
                    | MYSQL_TYPE_VARCHAR
                    | MYSQL_TYPE_TINY_BLOB
                    | MYSQL_TYPE_BLOB
                    | MYSQL_TYPE_MEDIUM_BLOB
                    | MYSQL_TYPE_LONG_BLOB
            );
            if (blob && column.character_set() == BINARY)
                || matches!(kind, MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY)
            {
                return Ok(Value::Bytes(bytes));
            }
            let text = String::from_utf8(bytes).map_err(|_| bad("isn't UTF-8 text".to_owned()))?;
            match kind {
                MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => Value::Decimal(text),
                // Numbers come as text from the few statements the server can't prepare.
                MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG
                | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_YEAR => {
                    let unsigned = column.flags().contains(ColumnFlags::UNSIGNED_FLAG);
                    let number = if unsigned {
                        text.parse().map(Value::UInt)
                    } else {
                        text.parse().map(Value::Int)
                    };
                    number.map_err(|e| bad(e.to_string()))?
                }
                _ => Value::Text(text),
            }
        }
    })
}

pub fn error(error: mysql_async::Error) -> Error {
    let kind = match &error {
        mysql_async::Error::Server(e) => server_kind(e.code, &e.message),
        _ => ErrorKind::Other,
    };
    let message = match &error {
        mysql_async::Error::Server(e) => e.message.clone(),
        other => other.to_string(),
    };
    Error::Database(DatabaseError { kind, message, source: Some(Box::new(error)) })
}

/// An error of `COMMIT`. If the connection broke, the server may have done it.
pub fn commit_error(e: mysql_async::Error) -> Error {
    let answered = matches!(e, mysql_async::Error::Server(_));
    match error(e) {
        Error::Database(mut e) if !answered => {
            e.kind = ErrorKind::OutcomeUnknown;
            Error::Database(e)
        }
        other => other,
    }
}

/// The names are only in the message, which has the same form in every language.
fn server_kind(code: u16, message: &str) -> ErrorKind {
    let last = |quote: char| message.rsplit(quote).nth(1).map(str::to_owned);
    match code {
        // Duplicate entry 'm1' for key 'meters.PRIMARY'
        1062 | 1586 => {
            let key = last('\'').unwrap_or_default();
            let (table, name) = match key.split_once('.') {
                Some((table, name)) => (Some(table.to_owned()), name.to_owned()),
                None => (None, key),
            };
            ErrorKind::Unique(Constraint { table, name: Some(name).filter(|n| !n.is_empty()) })
        }
        // ... fails (`db`.`changes`, CONSTRAINT `changes_meter` FOREIGN KEY ...
        1216 | 1217 | 1451 | 1452 => {
            let (before, after) = message.split_once("CONSTRAINT `").unwrap_or((message, ""));
            let table = before.rsplit('`').nth(1).filter(|_| !after.is_empty());
            let name = after.split('`').next().filter(|n| !n.is_empty());
            ErrorKind::ForeignKey(Constraint {
                table: table.map(str::to_owned),
                name: name.map(str::to_owned),
            })
        }
        // Column 'model' cannot be null
        1048 => {
            let name = message.split('\'').nth(1).map(str::to_owned);
            ErrorKind::NotNull(Constraint { table: None, name })
        }
        // Check constraint 'positive' is violated.
        3819 => {
            let name = message.split('\'').nth(1).map(str::to_owned);
            ErrorKind::Check(Constraint { table: None, name })
        }
        // A deadlock, and waiting for a lock for too long.
        1205 | 1213 => ErrorKind::Conflict,
        _ => ErrorKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), Wire::Date(1970, 1, 1, 0, 0, 0, 0));
        assert_eq!(date(-1), Wire::Date(1969, 12, 31, 23, 59, 59, 999_999));
        for day in (-141_428..2_932_896).step_by(17) {
            let Wire::Date(y, m, d, ..) = date(day * DAY) else { panic!() };
            assert_eq!(days(y, m, d), day, "{y}-{m}-{d}");
        }
        assert_eq!(date(2_932_896 * DAY), Wire::Date(9999, 12, 31, 0, 0, 0, 0));
        assert_eq!(days(2024, 2, 29) + 1, days(2024, 3, 1));
    }

    #[test]
    fn times() {
        let time = to_wire(Value::Time(-90_061_000_001)).unwrap();
        assert_eq!(time, Wire::Time(true, 1, 1, 1, 1, 1));
    }

    #[test]
    fn kinds() {
        let named = |table: Option<&str>, name: &str| Constraint {
            table: table.map(Into::into),
            name: Some(name.into()),
        };
        let unique = server_kind(1062, "Duplicate entry 'it's' for key 'meters.PRIMARY'");
        assert_eq!(unique, ErrorKind::Unique(named(Some("meters"), "PRIMARY")));
        let text = "Cannot add or update a child row: a foreign key constraint fails \
                    (`db`.`changes`, CONSTRAINT `changes_meter` FOREIGN KEY (`meter_id`) \
                    REFERENCES `meters` (`id`))";
        let foreign = server_kind(1452, text);
        assert_eq!(foreign, ErrorKind::ForeignKey(named(Some("changes"), "changes_meter")));
        assert_eq!(
            server_kind(1048, "Column 'x' cannot be null"),
            ErrorKind::NotNull(named(None, "x"))
        );
        assert_eq!(server_kind(1213, "Deadlock found"), ErrorKind::Conflict);
    }

    #[test]
    fn uuids() {
        let text = uuid_text(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef_u128.to_be_bytes());
        assert_eq!(text, "01234567-89ab-cdef-0123-456789abcdef");
    }
}
