//! Values and errors on their way in and out of SQLite, which only has whole numbers, floating
//! point numbers, text and bytes.

use std::fmt::Write as _;

use queria::{Constraint, DatabaseError, Error, ErrorKind, Kind, Value, calendar};
use rusqlite::ffi;
use rusqlite::types::{Assign, ToSql, ValueRef};

const SECOND: i64 = 1_000_000;
const DAY: i64 = 86_400 * SECOND;

/// A value for a parameter.
pub struct Param<'a>(pub &'a Value);

impl ToSql for Param<'_> {
    fn to_sql(&self, to: Assign<'_>) -> rusqlite::Result<()> {
        let bad = |message: String| rusqlite::Error::ToSqlConversionFailure(message.into());
        let text = match self.0 {
            Value::Null => return to.assign_null(),
            Value::Bool(v) => return to.assign_int((*v).into()),
            Value::Int(v) => return to.assign_int(*v),
            Value::UInt(v) => {
                let small = i64::try_from(*v);
                let small =
                    small.map_err(|_| bad(format!("SQLite has no numbers as large as {v}")));
                return to.assign_int(small?);
            }
            // SQLite would keep NULL.
            Value::Float(v) if v.is_nan() => return Err(bad("SQLite has no NaN".to_owned())),
            Value::Float(v) => return to.assign_real(*v),
            Value::Decimal(v) => return to.assign_real(decimal(v).map_err(bad)?),
            Value::Text(v) => return v.to_sql(to),
            Value::Bytes(v) => return v.to_sql(to),
            Value::Uuid(v) => uuid(v),
            Value::Date(v) => moment(i64::from(*v) * DAY, 10).map_err(bad)?,
            Value::Time(v) => moment(*v, 0).map_err(bad)?,
            Value::DateTime(v) | Value::Timestamp(v) => moment(*v, 19).map_err(bad)?,
            Value::Array(_) => return Err(bad("SQLite has no arrays".to_owned())),
        };
        text.to_sql(to)
    }
}

/// SQLite keeps 15 digits of a decimal number. More would be lost without anyone noticing.
fn decimal(text: &str) -> Result<f64, String> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_digit).collect();
    // Zeros at either end only say how large it is.
    let first = digits.iter().position(|digit| *digit != b'0').unwrap_or(0);
    let last = digits.iter().rposition(|digit| *digit != b'0').unwrap_or(0);
    if last - first >= 15 {
        return Err(format!("SQLite can't keep all digits of {text}; use a column of text"));
    }
    text.parse().map_err(|_| format!("`{text}` is not a decimal number"))
}

fn uuid(bytes: &[u8; 16]) -> String {
    let mut text = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        text.push_str(if matches!(i, 4 | 6 | 8 | 10) { "-" } else { "" });
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Microseconds since 1970 as text that sorts like the moments do. `length` is 10 for only
/// the date, 19 for both, and 0 for only the time.
fn moment(micros: i64, length: usize) -> Result<String, String> {
    let (days, time) = (micros.div_euclid(DAY), micros.rem_euclid(DAY));
    let mut text = String::with_capacity(26);
    // Two digits. `write!` would take several times as long.
    let two = |text: &mut String, number: i64| {
        text.push(char::from(b'0' + (number / 10 % 10) as u8));
        text.push(char::from(b'0' + (number % 10) as u8));
    };
    if length > 0 {
        let (year, month, day) = calendar::date(days);
        if !(0..=9999).contains(&year) {
            return Err(format!("SQLite's dates have years with four digits, not {year}"));
        }
        two(&mut text, year / 100);
        two(&mut text, year);
        text.push('-');
        two(&mut text, month.into());
        text.push('-');
        two(&mut text, day.into());
        if length == 10 {
            return Ok(text);
        }
        text.push(' ');
    } else if days != 0 {
        return Err("a time of the day is less than 24 hours".to_owned());
    }
    let seconds = time / SECOND;
    two(&mut text, seconds / 3600);
    text.push(':');
    two(&mut text, seconds / 60 % 60);
    text.push(':');
    two(&mut text, seconds % 60);
    let fraction = time % SECOND;
    if fraction != 0 {
        text.push('.');
        two(&mut text, fraction / 10_000);
        two(&mut text, fraction / 100);
        two(&mut text, fraction);
        // The same moment is always the same text.
        text.truncate(text.trim_end_matches('0').len());
    }
    Ok(text)
}

pub fn from_sqlite(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(v) => Value::Int(v),
        ValueRef::Real(v) => Value::Float(v),
        // Text that isn't valid is given as what it is, which no text accepts.
        ValueRef::Text(v) => match std::str::from_utf8(v) {
            Ok(text) => Value::Text(text.to_owned()),
            Err(_) => Value::Bytes(v.to_vec()),
        },
        ValueRef::Blob(v) => Value::Bytes(v.to_vec()),
    }
}

/// Makes a value of a type that SQLite doesn't have.
pub fn convert(value: Value, kind: Kind) -> Value {
    let found = match (&value, kind) {
        (Value::Text(text), Kind::Date | Kind::DateTime) => match read_moment(text) {
            Some((micros, None)) => Some(Value::DateTime(micros)),
            _ => None,
        },
        // Without an offset it is UTC, as what `CURRENT_TIMESTAMP` gives.
        (Value::Text(text), Kind::Timestamp) => read_moment(text)
            .map(|(micros, offset)| Value::Timestamp(micros - offset.unwrap_or_default())),
        (Value::Text(text), Kind::Time) => read_time(text).map(Value::Time),
        (Value::Text(text), Kind::Decimal) => Some(Value::Decimal(text.clone())),
        (Value::Float(v), Kind::Decimal) => Some(Value::Decimal(fifteen_digits(*v).to_string())),
        // A column declared as JSON makes a number of a document that is only a number.
        (Value::Int(v), Kind::Json) => Some(Value::Text(v.to_string())),
        (Value::Float(v), Kind::Json) => Some(Value::Text(format!("{v:?}"))),
        _ => None,
    };
    found.unwrap_or(value)
}

/// Without what computing added at the end, as in 0.1 + 0.2 = 0.30000000000000004.
fn fifteen_digits(number: f64) -> f64 {
    format!("{number:.14e}").parse().unwrap_or(number)
}

/// `2026-03-05`, or with a time after a space or a `T`, and then perhaps `Z` or an offset such
/// as `-03:00`. Returns microseconds, and those of the offset.
fn read_moment(text: &str) -> Option<(i64, Option<i64>)> {
    let date = text.get(..10)?;
    let bytes = date.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let part = |from: usize, to: usize| number(&date[from..to]);
    let (year, month, day) = (part(0, 4)?, part(5, 7)? as u8, part(8, 10)? as u8);
    let days = calendar::days(year, month, day);
    // The 31st of a shorter month would be a day of the next one.
    if !(1..=12).contains(&month) || calendar::date(days) != (year, month, day) {
        return None;
    }
    let rest = &text[10..];
    if rest.is_empty() {
        return Some((days * DAY, None));
    }
    let time = rest.strip_prefix([' ', 'T'])?;
    let (time, offset) = match time.find(['Z', 'z', '+', '-']) {
        None => (time, None),
        Some(at) => {
            let offset = match &time[at..] {
                "Z" | "z" => 0,
                signed => {
                    let micros = read_offset(&signed[1..])?;
                    if signed.starts_with('-') { -micros } else { micros }
                }
            };
            (time[..at].trim_end(), Some(offset))
        }
    };
    Some((days * DAY + read_time(time)?, offset))
}

/// `03:00`, `0300` or `03`, in microseconds.
fn read_offset(text: &str) -> Option<i64> {
    match (text.len(), number(text)) {
        (2, Some(hours)) => read_time(&format!("{hours}:00")),
        (4, Some(both)) => read_time(&format!("{}:{}", both / 100, both % 100)),
        _ => read_time(text),
    }
}

/// `10:30`, `10:30:15` or `10:30:15.25`, in microseconds.
fn read_time(text: &str) -> Option<i64> {
    let mut parts = text.splitn(3, ':');
    let (hour, minute) = (number(parts.next()?)?, number(parts.next()?)?);
    let (second, fraction) = match parts.next() {
        None => (0, 0),
        Some(second) => match second.split_once('.') {
            None => (number(second)?, 0),
            Some((second, fraction)) => {
                // What is smaller than a microsecond is left out.
                let (digits, rest) = fraction.split_at_checked(fraction.len().min(6))?;
                if !rest.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let scale = 10_i64.pow(6 - digits.len() as u32);
                (number(second)?, number(digits)? * scale)
            }
        },
    };
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(((hour * 60 + minute) * 60 + second) * SECOND + fraction)
}

/// Only digits, without a sign.
fn number(text: &str) -> Option<i64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| text.parse().ok())?
}

/// Whether another program had the file.
pub fn is_busy(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(error.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked))
}

pub fn error(error: rusqlite::Error) -> Error {
    let (kind, message) = match &error {
        rusqlite::Error::ToSqlConversionFailure(e) => {
            return Error::Decode { column: "a parameter".to_owned(), message: e.to_string() };
        }
        rusqlite::Error::SqliteFailure(e, message) => {
            let message = message.clone().unwrap_or_else(|| e.to_string());
            (server_kind(e.extended_code.get(), &message), message)
        }
        rusqlite::Error::SqlInputError { msg, .. } => (ErrorKind::Other, msg.clone()),
        other => (ErrorKind::Other, other.to_string()),
    };
    Error::Database(DatabaseError { kind, message, source: Some(Box::new(error)) })
}

/// The names are only in the message, such as `UNIQUE constraint failed: jobs.code, jobs.region`.
fn server_kind(code: i32, message: &str) -> ErrorKind {
    let what = message.split_once(": ").map(|(_, what)| what);
    let columns = || {
        let (table, _) = what?.split_once('.')?;
        let names = what?.split(", ").map(|column| column.rsplit('.').next().unwrap_or(column));
        Some((table.to_owned(), names.collect::<Vec<_>>().join(", ")))
    };
    let named = |name: Option<String>, table: Option<String>| Constraint { table, name };
    let of_columns = || match columns() {
        Some((table, names)) => named(Some(names), Some(table)),
        // An index on an expression is named instead: `index 'by_lower_name'`.
        None => named(what.map(|what| what.trim_start_matches("index ").replace('\'', "")), None),
    };
    match code {
        ffi::SQLITE_CONSTRAINT_PRIMARYKEY | ffi::SQLITE_CONSTRAINT_ROWID => {
            let table = columns().map(|(table, _)| table);
            ErrorKind::Unique(named(Some("PRIMARY".to_owned()), table))
        }
        ffi::SQLITE_CONSTRAINT_UNIQUE => ErrorKind::Unique(of_columns()),
        ffi::SQLITE_CONSTRAINT_NOTNULL => ErrorKind::NotNull(of_columns()),
        // SQLite doesn't say which.
        ffi::SQLITE_CONSTRAINT_FOREIGNKEY => ErrorKind::ForeignKey(Constraint::default()),
        // `ON DELETE RESTRICT`.
        ffi::SQLITE_CONSTRAINT_TRIGGER if message == "FOREIGN KEY constraint failed" => {
            ErrorKind::ForeignKey(Constraint::default())
        }
        ffi::SQLITE_CONSTRAINT_CHECK => ErrorKind::Check(named(what.map(str::to_owned), None)),
        // Another program is writing, and didn't finish in time.
        _ if matches!(code & 0xff, ffi::SQLITE_BUSY | ffi::SQLITE_LOCKED) => ErrorKind::Conflict,
        _ => ErrorKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments() {
        let text = |micros| moment(micros, 19).unwrap();
        assert_eq!(text(0), "1970-01-01 00:00:00");
        assert_eq!(text(-1), "1969-12-31 23:59:59.999999");
        assert_eq!(text(1_250_000), "1970-01-01 00:00:01.25");
        assert_eq!(moment(DAY * 59, 10).unwrap(), "1970-03-01");
        assert_eq!(moment(3_600_000_001, 0).unwrap(), "01:00:00.000001");
        assert!(moment(DAY, 0).is_err());
        assert!(moment(calendar::days(10_000, 1, 1) * DAY, 10).is_err());
        for micros in (-62_167_219_200_000_000..253_402_300_799_999_999).step_by(77_777_777_777_777)
        {
            assert_eq!(read_moment(&text(micros)), Some((micros, None)));
        }
    }

    #[test]
    fn reading_dates_of_others() {
        let day = calendar::days(2026, 3, 5) * DAY;
        assert_eq!(read_moment("2026-03-05"), Some((day, None)));
        let half = day + (10 * 60 + 30) * 60 * SECOND;
        assert_eq!(read_moment("2026-03-05 10:30"), Some((half, None)));
        assert_eq!(read_moment("2026-03-05T10:30:00Z"), Some((half, Some(0))));
        let offset = -3 * 3600 * SECOND;
        for text in ["-03", "-0300", " -03:00"] {
            let text = format!("2026-03-05 10:30:00{text}");
            assert_eq!(read_moment(&text), Some((half, Some(offset))), "{text}");
        }
        assert_eq!(read_moment("2026-03-05T10:30:00.000-03:00"), Some((half, Some(offset))));
        assert_eq!(read_moment("2026-03-05 10:30:00.1234567"), Some((half + 123_456, None)));
        for wrong in [
            "",
            "now",
            "2026-02-30",
            "2026-3-05 10",
            "2026-03-05x",
            "2026-03-05 25:00",
            "2026-03-05 10:30:00.",
            "2026-03-05 +1:00",
            "2026-13-01",
            "æ026-03-05",
        ] {
            assert_eq!(read_moment(wrong), None, "{wrong}");
        }
        let utc = convert(Value::Text("2026-03-05T10:30:00-03:00".into()), Kind::Timestamp);
        assert_eq!(utc, Value::Timestamp(half - offset));
        // A wall clock has no offset.
        let zoned = Value::Text("2026-03-05T10:30:00Z".into());
        assert_eq!(convert(zoned.clone(), Kind::DateTime), zoned);
    }

    #[test]
    fn decimals() {
        assert_eq!(decimal("-0.00125"), Ok(-0.00125));
        assert_eq!(decimal("123456789012.345"), Ok(123_456_789_012.345));
        assert!(decimal("1234567890123.4567").is_err());
        assert_eq!(decimal("1.0000000000000000"), Ok(1.0));
        assert_eq!(decimal("-10000000000000000"), Ok(-1e16));
        assert_eq!(decimal("0.00"), Ok(0.0));
        let sum = convert(Value::Float(0.1 + 0.2), Kind::Decimal);
        assert_eq!(sum, Value::Decimal("0.3".into()));
        assert_eq!(convert(Value::Float(12.5), Kind::Decimal), Value::Decimal("12.5".into()));
    }

    #[test]
    fn kinds() {
        let named = |table: Option<&str>, name: &str| Constraint {
            table: table.map(Into::into),
            name: Some(name.into()),
        };
        let kind = |code, message| server_kind(code, message);
        assert_eq!(
            kind(ffi::SQLITE_CONSTRAINT_UNIQUE, "UNIQUE constraint failed: jobs.code, jobs.region"),
            ErrorKind::Unique(named(Some("jobs"), "code, region"))
        );
        assert_eq!(
            kind(ffi::SQLITE_CONSTRAINT_UNIQUE, "UNIQUE constraint failed: index 'by_name'"),
            ErrorKind::Unique(named(None, "by_name"))
        );
        assert_eq!(
            kind(ffi::SQLITE_CONSTRAINT_PRIMARYKEY, "UNIQUE constraint failed: jobs.id"),
            ErrorKind::Unique(named(Some("jobs"), "PRIMARY"))
        );
        assert_eq!(
            kind(ffi::SQLITE_CONSTRAINT_CHECK, "CHECK constraint failed: positive"),
            ErrorKind::Check(named(None, "positive"))
        );
        assert_eq!(kind(ffi::SQLITE_BUSY_SNAPSHOT, "database is locked"), ErrorKind::Conflict);
    }
}
