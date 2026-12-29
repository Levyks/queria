//! Values and errors on their way to and from the server.

use std::fmt::Write as _;

use oracle_thin::{DateTime, Interval, Number, OracleType, Value as Wire, ValueRef};
use queria::{Constraint, DatabaseError, Error, ErrorKind, Kind, Result, Value, calendar};

use crate::dialect::unfolded;

const SECOND: i64 = 1_000_000;
const DAY: i64 = 86_400 * SECOND;

/// The most bytes that a statement can fill a place with, except with a LOB.
const LONG: u32 = 32_767;

pub fn to_oracle(value: Value) -> Result<Wire> {
    Ok(match value {
        Value::Null => Wire::Null,
        Value::Bool(v) => Wire::Integer(v.into()),
        Value::Int(v) => Wire::Integer(v),
        Value::UInt(v) => Wire::Number(v.into()),
        Value::Float(v) => float(v),
        Value::Decimal(v) => Wire::Number(
            v.parse().map_err(|e: oracle_thin::Error| Error::Unsupported(e.to_string()))?,
        ),
        // An empty one is NULL for Oracle, which is refused earlier where it isn't the same.
        Value::Text(v) => Wire::String(v),
        Value::Bytes(v) => Wire::Bytes(v),
        Value::Uuid(v) => Wire::Bytes(v.to_vec()),
        Value::Date(days) => date(i64::from(days) * DAY)?,
        Value::DateTime(v) | Value::Timestamp(v) => date(v)?,
        Value::Time(v) => Wire::Interval(Interval { days: 0, nanoseconds: v * 1000 }),
        Value::Array(list) => {
            let mut json = String::with_capacity(list.len() * 8);
            json.push('[');
            for (i, item) in list.iter().enumerate() {
                json.push_str(if i > 0 { "," } else { "" });
                write_json(item, &mut json)?;
            }
            json.push(']');
            Wire::String(json)
        }
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Writes an item of a long list, for `JSON_TABLE`.
fn write_json(value: &Value, out: &mut String) -> Result<()> {
    let quoted = |text: &str, out: &mut String| {
        out.push('"');
        for c in text.chars() {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                c if c < ' ' => {
                    let _ = write!(out, "\\u{:04x}", u32::from(c));
                }
                c => out.push(c),
            }
        }
        out.push('"');
    };
    match value {
        Value::Null => out.push_str("null"),
        Value::Text(text) => quoted(text, out),
        Value::Bytes(bytes) => quoted(&hex(bytes), out),
        Value::Uuid(bytes) => quoted(&hex(bytes), out),
        value => match to_oracle(value.clone())? {
            Wire::Integer(number) => {
                let _ = write!(out, "{number}");
            }
            Wire::Number(number) => {
                let _ = write!(out, "{number}");
            }
            Wire::Date(date) | Wire::Timestamp(date) => {
                quoted(&date.to_string().replace(' ', "T"), out);
            }
            _ => {
                let message = format!("{value:?} can't be in a list of more than 1000 values");
                return Err(Error::Unsupported(message));
            }
        },
    }
    Ok(())
}

/// As the shortest decimal number that means the same. A column of `BINARY_DOUBLE` gets exactly
/// `v` from it, one of `NUMBER` keeps no noise, and both can use their index.
fn float(v: f64) -> Wire {
    match format!("{v:e}").parse::<Number>() {
        Ok(number) => Wire::Number(number),
        // Infinity, and numbers that are too large or too small.
        Err(_) => Wire::Float(v),
    }
}

/// Microseconds since 1970 as calendar fields. A `DATE` if there is no fraction: a column of
/// that type can use its index then, and every other type accepts it too.
///
/// Years before 1 are refused, as Oracle's calendar has no year 0.
fn date(micros: i64) -> Result<Wire> {
    let (days, time) = (micros.div_euclid(DAY), micros.rem_euclid(DAY));
    let (year, month, day) = calendar::date(days);
    let year = i16::try_from(year).ok().filter(|year| (1..=9999).contains(year));
    let seconds = time / SECOND;
    let date = DateTime {
        year: year.ok_or_else(|| {
            Error::Unsupported("Oracle's dates are between the years 1 and 9999".to_owned())
        })?,
        month,
        day,
        hour: (seconds / 3600) as u8,
        minute: (seconds / 60 % 60) as u8,
        second: (seconds % 60) as u8,
        nanosecond: (time % SECOND) as u32 * 1000,
        zone: None,
    };
    Ok(if date.nanosecond == 0 { Wire::Date(date) } else { Wire::Timestamp(date) })
}

/// Gives the values of each parameter one type, where the rows of a batch have different ones or
/// all are NULL. `kinds` has the types in Rust, as far as they are known.
pub fn unify(rows: &mut [Vec<Wire>], kinds: &[Kind]) {
    for index in 0..rows[0].len() {
        let has = |test: fn(&Wire) -> bool| rows.iter().any(|row| test(&row[index]));
        if has(|v| matches!(v, Wire::Timestamp(_))) {
            for row in rows.iter_mut() {
                if let Wire::Date(date) = row[index] {
                    row[index] = Wire::Timestamp(date);
                }
            }
        } else if has(|v| matches!(v, Wire::Float(_))) {
            for row in rows.iter_mut() {
                if let Wire::Number(number) = row[index] {
                    row[index] = Wire::Float(number.to_f64());
                }
            }
        } else if !has(|v| !v.is_null())
            && let Some(ty) = kinds.get(index).copied().and_then(type_of_null)
        {
            rows[0][index] = Wire::NullOf(ty);
        }
    }
}

/// A NULL is a text otherwise, which can't stand beside other types everywhere.
fn type_of_null(kind: Kind) -> Option<OracleType> {
    match kind {
        Kind::Bool | Kind::Int | Kind::Decimal | Kind::Float => Some(OracleType::Number),
        Kind::Date => Some(OracleType::Date),
        // Beside a `DATE`, Oracle would take the fraction away from a value of this kind.
        Kind::DateTime | Kind::Timestamp => Some(OracleType::Timestamp),
        Kind::Time => Some(OracleType::IntervalDs),
        Kind::Bytes | Kind::Uuid => Some(OracleType::Raw),
        _ => None,
    }
}

/// The place that a statement fills with a value of this kind.
pub fn output(kind: Kind) -> Wire {
    let (ty, size) = match kind {
        Kind::Bool | Kind::Int | Kind::Decimal => (OracleType::Number, 22),
        Kind::Float => (OracleType::BinaryDouble, 8),
        Kind::Text | Kind::Json | Kind::Array(_) | Kind::Named(_) => (OracleType::Varchar, LONG),
        Kind::Bytes => (OracleType::Raw, LONG),
        Kind::Uuid => (OracleType::Raw, 16),
        Kind::Date => (OracleType::Date, 7),
        Kind::DateTime => (OracleType::Timestamp, 11),
        Kind::Timestamp => (OracleType::TimestampTz, 13),
        Kind::Time => (OracleType::IntervalDs, 11),
    };
    Wire::Out(ty, size)
}

/// The same place for a value of any length, which costs some trips to the server for each.
/// `None` if it has only one length.
pub fn longer_output(output: &Wire) -> Option<Wire> {
    match output {
        Wire::Out(OracleType::Varchar, _) => Some(Wire::Out(OracleType::Clob, 0)),
        Wire::Out(OracleType::Raw, LONG) => Some(Wire::Out(OracleType::Blob, 0)),
        _ => None,
    }
}

/// Such as an object is an error, as it would look like a NULL otherwise.
pub fn from_oracle(value: ValueRef<'_>) -> Result<Value> {
    use ValueRef as Wire;

    Ok(match value {
        Wire::Null => Value::Null,
        Wire::Number(v) => match v.to_i64() {
            Some(whole) => Value::Int(whole),
            None => Value::Decimal(v.to_string()),
        },
        Wire::Float(v) => Value::Float(v),
        Wire::Boolean(v) => Value::Bool(v),
        Wire::String(v) => Value::Text(v.to_owned()),
        Wire::Bytes(v) => Value::Bytes(v.to_vec()),
        Wire::Date(v) | Wire::Timestamp(v) => {
            // The year before 1 is -1 for Oracle.
            let year = if v.year < 0 { v.year + 1 } else { v.year };
            let days = calendar::days(year.into(), v.month, v.day);
            let seconds = (i64::from(v.hour) * 60 + i64::from(v.minute)) * 60 + i64::from(v.second);
            let micros = days * DAY + seconds * SECOND + i64::from(v.nanosecond / 1000);
            if v.zone.is_some() { Value::Timestamp(micros) } else { Value::DateTime(micros) }
        }
        Wire::Interval(v) if v.days == 0 && v.nanoseconds >= 0 => Value::Time(v.nanoseconds / 1000),
        Wire::Interval(v) => Value::Text(v.to_string()),
        Wire::YearMonth(v) => Value::Text(v.to_string()),
        other => {
            let message =
                format!("{other:?} can't be read, so convert it in SQL, such as to a text");
            return Err(Error::Unsupported(message));
        }
    })
}

/// Turns a value into the one that a type of this kind is read from.
pub fn convert(value: Value, kind: Kind, nullable: bool) -> Value {
    match (value, kind) {
        // What trimming or replacing leaves of a text may be empty, which is NULL here.
        (Value::Null, Kind::Text) if !nullable => Value::Text(String::new()),
        // The same goes for bytes, also for an empty LOB, whose contents are NULL.
        (Value::Null, Kind::Bytes) if !nullable => Value::Bytes(Vec::new()),
        // A `Date` would lose the time, and not find the row again. This is reported as a value
        // that doesn't fit.
        (Value::DateTime(micros), Kind::Date) if micros % DAY != 0 => {
            let time = date(micros).map(|date| match date {
                Wire::Date(date) | Wire::Timestamp(date) => date.to_string(),
                _ => String::new(),
            });
            Value::Text(time.unwrap_or_default())
        }
        (Value::Time(micros), Kind::Text) => {
            Value::Text(Interval { days: 0, nanoseconds: micros * 1000 }.to_string())
        }
        (value, _) => value,
    }
}

pub fn error(e: oracle_thin::Error) -> Error {
    let kind = match &e {
        oracle_thin::Error::Oracle(e) => kind(e.code, &e.message),
        _ => ErrorKind::Other,
    };
    Error::Database(DatabaseError { kind, message: e.to_string(), source: Some(Box::new(e)) })
}

/// An error of `COMMIT`. If the connection broke, the server may have done it.
pub fn commit_error(e: oracle_thin::Error) -> Error {
    let answered = matches!(e, oracle_thin::Error::Oracle(_));
    match error(e) {
        Error::Database(mut e) if !answered => {
            e.kind = ErrorKind::OutcomeUnknown;
            Error::Database(e)
        }
        other => other,
    }
}

fn kind(code: u32, message: &str) -> ErrorKind {
    match code {
        // `COMMIT` checks constraints that were deferred, and the server runs statements of its
        // own. The reason is in the next line.
        604 | 2091 => {
            let reason = message.lines().skip(1).find_map(|line| {
                let code = line.strip_prefix("ORA-")?.split(':').next()?.parse().ok()?;
                Some(kind(code, line)).filter(|kind| *kind != ErrorKind::Other)
            });
            reason.unwrap_or(ErrorKind::Other)
        }
        // unique constraint (LAB.BOOKS_PK) violated on table LAB.BOOKS columns (ID), where only
        // Oracle 23 tells the table.
        1 => {
            let table = message.split_once(" on table ").and_then(|(_, rest)| {
                let name = rest.split(' ').next()?;
                name.rsplit('.').next()
            });
            ErrorKind::Unique(Constraint { table: table.map(unfolded), name: constraint(message) })
        }
        2291 | 2292 => ErrorKind::ForeignKey(Constraint { table: None, name: constraint(message) }),
        2290 => ErrorKind::Check(Constraint { table: None, name: constraint(message) }),
        // cannot insert NULL into ("LAB"."BOOKS"."TITLE")
        1400 | 1407 => {
            let mut names = message.split('"').skip(3).step_by(2);
            let mut name = || names.next().map(unfolded);
            ErrorKind::NotNull(Constraint { table: name(), name: name() })
        }
        // A deadlock, a transaction of one moment that lost or whose tables changed, and a package
        // that was compiled again.
        60 | 1466 | 8176 | 8177 | 4061 | 4068 => ErrorKind::Conflict,
        _ => ErrorKind::Other,
    }
}

/// The name in `(LAB.BOOKS_PK)`.
fn constraint(message: &str) -> Option<String> {
    let name = message.split_once('(')?.1.split(')').next()?;
    Some(unfolded(name.split_once('.').map_or(name, |(_, name)| name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let back = |micros: i64| {
            from_oracle((&to_oracle(Value::DateTime(micros)).unwrap()).into()).unwrap()
        };
        for micros in [0, -1, 1, -DAY, 1_772_706_615_123_456, 253_402_300_799_999_999] {
            assert_eq!(back(micros), Value::DateTime(micros));
        }
        assert!(matches!(to_oracle(Value::DateTime(SECOND)).unwrap(), Wire::Date(_)));
        assert!(matches!(to_oracle(Value::DateTime(1)).unwrap(), Wire::Timestamp(_)));
        assert!(to_oracle(Value::DateTime(i64::MAX)).is_err());
        assert!(to_oracle(Value::Date(4_000_000)).is_err());
        assert!(to_oracle(Value::Date(calendar::days(0, 12, 31) as i32)).is_err());
        let first = calendar::days(1, 1, 1) * DAY;
        assert_eq!(back(first), Value::DateTime(first));

        let read = |micros| convert(Value::DateTime(micros), Kind::Date, false);
        assert_eq!(read(-DAY), Value::DateTime(-DAY));
        assert!(
            matches!(read(SECOND), Value::Text(text) if text.starts_with("1970-01-01 00:00:01"))
        );
    }

    #[test]
    fn numbers() {
        assert!(matches!(float(0.1), Wire::Number(n) if n.to_string() == "0.1"));
        assert!(matches!(float(f64::NAN), Wire::Float(_)));
        assert!(matches!(float(1e300), Wire::Float(_)));
        let half = Wire::Number("0.5".parse().unwrap());
        assert_eq!(from_oracle((&half).into()).unwrap(), Value::Decimal("0.5".to_owned()));
        assert_eq!(from_oracle(ValueRef::Number(7.into())).unwrap(), Value::Int(7));
        assert!(to_oracle(Value::Decimal("NaN".to_owned())).is_err());
    }

    #[test]
    fn empty_texts_come_back() {
        assert_eq!(convert(Value::Null, Kind::Text, false), Value::Text(String::new()));
        assert_eq!(convert(Value::Null, Kind::Text, true), Value::Null);
        assert_eq!(convert(Value::Null, Kind::Int, false), Value::Null);
    }

    #[test]
    fn one_type_for_each_parameter() {
        let row = |value| vec![to_oracle(value).unwrap()];
        let mut rows = [row(Value::DateTime(0)), row(Value::DateTime(1)), row(Value::Null)];
        unify(&mut rows, &[Kind::DateTime]);
        assert!(matches!(rows[0][0], Wire::Timestamp(_)));
        assert!(rows[2][0].is_null());
        let mut rows = [row(Value::Float(0.1)), row(Value::Float(f64::INFINITY))];
        unify(&mut rows, &[Kind::Float]);
        assert!(matches!(rows[0][0], Wire::Float(v) if v == 0.1));
        let mut rows = [row(Value::Null), row(Value::Null)];
        unify(&mut rows, &[Kind::Float]);
        assert!(matches!(rows[0][0], Wire::NullOf(OracleType::Number)));
    }

    #[test]
    fn kinds() {
        let named = |table: Option<&str>, name: &str| Constraint {
            table: table.map(Into::into),
            name: Some(name.into()),
        };
        let old = "ORA-00001: unique constraint (LAB.BOOKS_PK) violated";
        assert_eq!(kind(1, old), ErrorKind::Unique(named(None, "books_pk")));
        let new = "ORA-00001: unique constraint (LAB.BOOKS_PK) violated on table LAB.BOOKS \
                   columns (ID)\nORA-03301: (ORA-00001 details) row with column values (ID:1)";
        assert_eq!(kind(1, new), ErrorKind::Unique(named(Some("books"), "books_pk")));
        let null = "ORA-01400: cannot insert NULL into (\"LAB\".\"BOOKS\".\"TITLE\")";
        assert_eq!(kind(1400, null), ErrorKind::NotNull(named(Some("books"), "title")));
        let deferred = "ORA-02091: transaction rolled back\nORA-02291: integrity constraint \
                        (LAB.LOANS_BOOK) violated - parent key not found";
        assert_eq!(kind(2091, deferred), ErrorKind::ForeignKey(named(None, "loans_book")));
        let inner = "ORA-00604: Error occurred at recursive SQL level 1.\nORA-08177: can't \
                     serialize access for this transaction";
        assert_eq!(kind(604, inner), ErrorKind::Conflict);
        assert_eq!(kind(60, "ORA-00060: deadlock"), ErrorKind::Conflict);
        assert_eq!(kind(942, "ORA-00942: no table"), ErrorKind::Other);
    }
}
