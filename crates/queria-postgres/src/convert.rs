//! Values and errors on their way to and from the server.

use std::error::Error as StdError;
use std::fmt::Write as _;

use bytes::BytesMut;
use queria::{Constraint, DatabaseError, Error, ErrorKind, Result, Value};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{Format, FromSql, IsNull, Kind, ToSql, Type};

type Failure = Box<dyn StdError + Sync + Send>;

/// Days and microseconds from 1970 to 2000, where Postgres starts counting.
const DAYS: i32 = 10_957;
const MICROS: i64 = 946_684_800_000_000;
const DAY: i64 = 86_400_000_000;

/// A value for a parameter, whose type the server chose.
#[derive(Debug)]
pub struct Param<'a>(pub &'a Value);

/// A value that the type of its parameter can't hold.
#[derive(Debug)]
struct Unfit(String);

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl StdError for Unfit {}

fn unfit(value: &Value, ty: &Type) -> Failure {
    let value = match value {
        Value::Bytes(v) => format!("{} bytes", v.len()),
        other => format!("{other:?}"),
    };
    Box::new(Unfit(format!("{value} doesn't fit the type {}", ty.name())))
}

/// The type below any domains.
fn base(ty: &Type) -> &Type {
    match ty.kind() {
        Kind::Domain(inner) => base(inner),
        _ => ty,
    }
}

/// Types whose binary form is their text.
fn is_text(ty: &Type) -> bool {
    matches!(
        *ty,
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN | Type::XML
    ) || matches!(ty.kind(), Kind::Enum(_))
        || ty.name() == "citext"
}

/// Whether [`write_binary`] can write this. Otherwise the server reads the value as text,
/// which works for every type.
fn has_binary(value: &Value, ty: &Type) -> bool {
    let ty = base(ty);
    match value {
        Value::Null | Value::Bytes(_) => true,
        Value::Bool(_) => *ty == Type::BOOL,
        Value::Int(_) | Value::UInt(_) => {
            matches!(*ty, Type::INT8 | Type::INT4 | Type::INT2 | Type::OID)
        }
        Value::Float(_) => matches!(*ty, Type::FLOAT8 | Type::FLOAT4),
        Value::Decimal(_) => false,
        Value::Text(_) => is_text(ty) || matches!(*ty, Type::JSONB | Type::JSON),
        Value::Uuid(_) => *ty == Type::UUID,
        Value::Date(_) | Value::Time(_) | Value::DateTime(_) | Value::Timestamp(_) => true,
        Value::Array(list) => match ty.kind() {
            Kind::Array(of) => list.iter().all(|v| has_binary(v, of)),
            _ => true,
        },
    }
}

fn write_binary(value: &Value, ty: &Type, out: &mut BytesMut) -> Result<IsNull, Failure> {
    let ty = base(ty);
    let bad = || unfit(value, ty);
    match (value, ty) {
        (Value::Null, _) => return Ok(IsNull::Yes),
        (Value::Bool(v), &Type::BOOL) => out.extend_from_slice(&[u8::from(*v)]),
        (Value::Int(_) | Value::UInt(_), _) => {
            let number = match value {
                Value::Int(v) => i128::from(*v),
                Value::UInt(v) => i128::from(*v),
                _ => return Err(bad()),
            };
            match *ty {
                Type::INT8 => {
                    out.extend_from_slice(&i64::try_from(number).map_err(|_| bad())?.to_be_bytes())
                }
                Type::INT4 => {
                    out.extend_from_slice(&i32::try_from(number).map_err(|_| bad())?.to_be_bytes())
                }
                Type::INT2 => {
                    out.extend_from_slice(&i16::try_from(number).map_err(|_| bad())?.to_be_bytes())
                }
                Type::OID => {
                    out.extend_from_slice(&u32::try_from(number).map_err(|_| bad())?.to_be_bytes())
                }
                _ => return Err(bad()),
            }
        }
        (Value::Float(v), &Type::FLOAT8) => out.extend_from_slice(&v.to_be_bytes()),
        (Value::Float(v), &Type::FLOAT4) => out.extend_from_slice(&(*v as f32).to_be_bytes()),
        (Value::Text(v), ty) => {
            if *ty == Type::JSONB {
                // The version of the format.
                out.extend_from_slice(&[1]);
            }
            out.extend_from_slice(v.as_bytes());
        }
        (Value::Bytes(v), &Type::BYTEA) => out.extend_from_slice(v),
        (Value::Uuid(v), &Type::UUID) => out.extend_from_slice(v),
        (Value::Date(v), &Type::DATE) => {
            let days = v.checked_sub(DAYS).ok_or_else(bad)?;
            out.extend_from_slice(&days.to_be_bytes());
        }
        (Value::Time(v), &Type::TIME) if (0..=DAY).contains(v) => {
            out.extend_from_slice(&v.to_be_bytes());
        }
        (
            Value::Date(_) | Value::DateTime(_) | Value::Timestamp(_),
            &(Type::TIMESTAMP | Type::TIMESTAMPTZ),
        ) => {
            let micros = match value {
                Value::Date(v) => i64::from(*v) * DAY,
                Value::DateTime(v) | Value::Timestamp(v) => *v,
                _ => return Err(bad()),
            };
            let micros = micros.checked_sub(MICROS).ok_or_else(bad)?;
            out.extend_from_slice(&micros.to_be_bytes());
        }
        (Value::Array(list), ty) if matches!(ty.kind(), Kind::Array(_)) => {
            let list: Vec<_> = list.iter().map(Param).collect();
            return list.to_sql(ty, out);
        }
        _ => return Err(bad()),
    }
    Ok(IsNull::No)
}

fn write_text(value: &Value, ty: &Type, out: &mut String) -> Result<(), Failure> {
    // Writing to a `String` can't fail.
    let _ = match value {
        Value::Bool(v) => write!(out, "{v}"),
        Value::Int(v) => write!(out, "{v}"),
        Value::UInt(v) => write!(out, "{v}"),
        Value::Float(v) => write!(out, "{v}"),
        Value::Decimal(v) | Value::Text(v) => write!(out, "{v}"),
        Value::Uuid(bytes) => {
            for (i, byte) in bytes.iter().enumerate() {
                out.push_str(if matches!(i, 4 | 6 | 8 | 10) { "-" } else { "" });
                let _ = write!(out, "{byte:02x}");
            }
            Ok(())
        }
        Value::Array(list) => {
            let of = match base(ty).kind() {
                Kind::Array(of) => of,
                _ => return Err(unfit(value, ty)),
            };
            out.push('{');
            for (i, item) in list.iter().enumerate() {
                out.push_str(if i > 0 { "," } else { "" });
                if matches!(item, Value::Null) {
                    out.push_str("NULL");
                    continue;
                }
                let mut text = String::new();
                write_text(item, of, &mut text)?;
                out.push('"');
                for c in text.chars() {
                    out.push_str(if matches!(c, '"' | '\\') { "\\" } else { "" });
                    out.push(c);
                }
                out.push('"');
            }
            out.push('}');
            Ok(())
        }
        Value::Null
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::DateTime(_)
        | Value::Timestamp(_) => return Err(unfit(value, ty)),
    };
    Ok(())
}

impl ToSql for Param<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, Failure> {
        if has_binary(self.0, ty) {
            return write_binary(self.0, ty, out);
        }
        let mut text = String::new();
        write_text(self.0, ty, &mut text)?;
        out.extend_from_slice(text.as_bytes());
        Ok(IsNull::No)
    }

    fn encode_format(&self, ty: &Type) -> Format {
        if has_binary(self.0, ty) { Format::Binary } else { Format::Text }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn to_sql_checked(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, Failure> {
        self.to_sql(ty, out)
    }
}

/// A cell of any type.
pub struct Cell(pub Value);

impl<'a> FromSql<'a> for Cell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Failure> {
        read(ty, raw).map(Cell)
    }

    fn from_sql_null(_: &Type) -> Result<Self, Failure> {
        Ok(Cell(Value::Null))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

fn read(ty: &Type, raw: &[u8]) -> Result<Value, Failure> {
    let ty = base(ty);
    let text = |raw: &[u8]| Ok(Value::Text(std::str::from_utf8(raw)?.to_owned()));
    Ok(match *ty {
        Type::BOOL => Value::Bool(fixed::<1>(raw)? != [0]),
        Type::INT8 => Value::Int(i64::from_be_bytes(fixed(raw)?)),
        Type::INT4 => Value::Int(i32::from_be_bytes(fixed(raw)?).into()),
        Type::INT2 => Value::Int(i16::from_be_bytes(fixed(raw)?).into()),
        Type::OID => Value::Int(u32::from_be_bytes(fixed(raw)?).into()),
        Type::FLOAT8 => Value::Float(f64::from_be_bytes(fixed(raw)?)),
        Type::FLOAT4 => Value::Float(f32::from_be_bytes(fixed(raw)?).into()),
        Type::NUMERIC => Value::Decimal(numeric(raw)?),
        Type::BYTEA => Value::Bytes(raw.to_vec()),
        Type::UUID => Value::Uuid(fixed(raw)?),
        Type::DATE => match i32::from_be_bytes(fixed(raw)?) {
            i32::MAX | i32::MIN => return Err("infinity isn't a date here".into()),
            days => Value::Date(days.checked_add(DAYS).ok_or("the date is too late")?),
        },
        Type::TIME => Value::Time(i64::from_be_bytes(fixed(raw)?)),
        Type::TIMESTAMP => Value::DateTime(moment(raw)?),
        Type::TIMESTAMPTZ => Value::Timestamp(moment(raw)?),
        Type::JSON => return text(raw),
        Type::JSONB => match raw.split_first() {
            Some((1, json)) => return text(json),
            _ => return Err("an unknown version of jsonb".into()),
        },
        Type::CHAR => Value::Text(char::from(fixed::<1>(raw)?[0]).to_string()),
        Type::INET | Type::CIDR => Value::Text(network(raw)?),
        Type::MACADDR | Type::MACADDR8 => {
            let bytes: Vec<_> = raw.iter().map(|b| format!("{b:02x}")).collect();
            Value::Text(bytes.join(":"))
        }
        Type::INTERVAL => Value::Text(interval(raw)?),
        _ if is_text(ty) => return text(raw),
        _ if ty.name() == "ltree" => match raw.split_first() {
            Some((1, path)) => return text(path),
            _ => return Err("an unknown version of ltree".into()),
        },
        _ if matches!(ty.kind(), Kind::Array(_)) => {
            let cells = Vec::<Cell>::from_sql(ty, raw)?;
            Value::Array(cells.into_iter().map(|cell| cell.0).collect())
        }
        _ => {
            let message = "queria can't read this type; convert it in SQL, for example to text";
            return Err(format!("{}: {message}", ty.name()).into());
        }
    })
}

fn fixed<const N: usize>(raw: &[u8]) -> Result<[u8; N], Failure> {
    raw.try_into().map_err(|_| "a value has the wrong size".into())
}

fn moment(raw: &[u8]) -> Result<i64, Failure> {
    match i64::from_be_bytes(fixed(raw)?) {
        i64::MAX | i64::MIN => Err("infinity isn't a date here".into()),
        micros => micros.checked_add(MICROS).ok_or_else(|| "the date is too late".into()),
    }
}

/// Four decimal digits in each pair of bytes, the first of which has the given weight.
fn numeric(raw: &[u8]) -> Result<String, Failure> {
    let mut words = raw.as_chunks().0.iter().map(|pair| u16::from_be_bytes(*pair));
    let mut header = || words.next().ok_or("a numeric value is too short");
    let (count, weight, sign, scale) = (header()?, header()? as i16, header()?, header()?);
    match sign {
        0 | 0x4000 => {}
        0xC000 => return Ok("NaN".to_owned()),
        0xD000 => return Ok("Infinity".to_owned()),
        0xF000 => return Ok("-Infinity".to_owned()),
        _ => return Err("a numeric value has an unknown sign".into()),
    }
    let digits: Vec<u16> = words.collect();
    if digits.len() != usize::from(count) {
        return Err("a numeric value has the wrong size".into());
    }
    let weight = i32::from(weight);
    let group = |power: i32| {
        let index = usize::try_from(weight - power).ok();
        index.and_then(|i| digits.get(i)).copied().unwrap_or(0)
    };
    let mut text = String::with_capacity(digits.len() * 4 + 3);
    text.push_str(if sign == 0x4000 { "-" } else { "" });
    let _ = write!(text, "{}", group(weight.max(0)));
    for power in (0..weight.max(0)).rev() {
        let _ = write!(text, "{:04}", group(power));
    }
    if scale > 0 {
        text.push('.');
        let end = text.len() + usize::from(scale);
        for power in 1..=i32::from(scale.div_ceil(4)) {
            let _ = write!(text, "{:04}", group(-power));
        }
        text.truncate(end);
    }
    Ok(text)
}

/// `10.0.0.0/8`, without the length when it is a single address of type `inet`.
fn network(raw: &[u8]) -> Result<String, Failure> {
    let [_, bits, cidr, _, address @ ..] = raw else {
        return Err("a network address is too short".into());
    };
    let address = match address.len() {
        4 => std::net::IpAddr::from(fixed::<4>(address)?),
        16 => std::net::IpAddr::from(fixed::<16>(address)?),
        _ => return Err("a network address has the wrong size".into()),
    };
    let whole = if address.is_ipv4() { 32 } else { 128 };
    Ok(if *bits == whole && *cidr == 0 { address.to_string() } else { format!("{address}/{bits}") })
}

/// As ISO 8601 has it, such as `P1Y2M3DT4H5M6.5S`, which Postgres reads too.
fn interval(raw: &[u8]) -> Result<String, Failure> {
    let raw: [u8; 16] = fixed(raw)?;
    let micros = i64::from_be_bytes(fixed(&raw[..8])?);
    let days = i32::from_be_bytes(fixed(&raw[8..12])?);
    let months = i32::from_be_bytes(fixed(&raw[12..])?);
    let mut text = String::from("P");
    let mut part = |amount: i64, unit: &str| {
        if amount != 0 {
            let _ = write!(text, "{amount}{unit}");
        }
    };
    part((months / 12).into(), "Y");
    part((months % 12).into(), "M");
    part(days.into(), "D");
    if micros != 0 || text == "P" {
        text.push('T');
        let mut part = |amount: i64, unit: &str| {
            if amount != 0 {
                let _ = write!(text, "{amount}{unit}");
            }
        };
        part(micros / 3_600_000_000, "H");
        part(micros / 60_000_000 % 60, "M");
        let (seconds, rest) = (micros / 1_000_000 % 60, (micros % 1_000_000).unsigned_abs());
        if seconds != 0 || rest != 0 || micros == 0 {
            let sign = if micros < 0 && seconds == 0 { "-" } else { "" };
            let _ = write!(text, "{sign}{seconds}");
            if rest != 0 {
                let _ = write!(text, ".{}", format!("{rest:06}").trim_end_matches('0'));
            }
            text.push('S');
        }
    }
    Ok(text)
}

pub fn error(error: tokio_postgres::Error) -> Error {
    if let Some(unfit) = error.source().and_then(|e| e.downcast_ref::<Unfit>()) {
        return Error::Decode { column: "a parameter".to_owned(), message: unfit.to_string() };
    }
    let (kind, message) = match error.as_db_error() {
        Some(e) => {
            let detail = e.detail().map(|text| format!(" ({text})")).unwrap_or_default();
            (server_kind(e), format!("{}{detail}", e.message()))
        }
        None => (ErrorKind::Other, client_message(&error)),
    };
    Error::Database(DatabaseError { kind, message, source: Some(Box::new(error)) })
}

/// The driver's own text only says what it was doing.
fn client_message(error: &tokio_postgres::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.contains(&text) {
            let _ = write!(message, ": {text}");
        }
        source = cause.source();
    }
    if message.contains("invalid peer certificate") {
        message.push_str(
            "; name the server's own authority with `sslrootcert=file.pem`, or connect without \
             encryption with `sslmode=disable`",
        );
    }
    message
}

/// An error of `COMMIT`. If the connection broke, the server may have done it.
pub fn commit_error(e: tokio_postgres::Error) -> Error {
    let refused = e.as_db_error().is_some_and(|e| {
        use tokio_postgres::error::Severity;
        !matches!(e.parsed_severity(), Some(Severity::Fatal | Severity::Panic))
    });
    match error(e) {
        Error::Database(mut e) if !refused => {
            e.kind = ErrorKind::OutcomeUnknown;
            Error::Database(e)
        }
        other => other,
    }
}

/// Whether the server doesn't have a prepared statement any more, because someone removed it.
pub fn is_removed(error: &tokio_postgres::Error) -> bool {
    error.code() == Some(&SqlState::INVALID_SQL_STATEMENT_NAME)
}

/// Whether the server can't run a prepared statement any more, because the columns it
/// returns have other types now.
pub fn is_outdated(error: &tokio_postgres::Error) -> bool {
    // The message is translated, but not the name of the function.
    error.as_db_error().is_some_and(|e| {
        *e.code() == SqlState::FEATURE_NOT_SUPPORTED && e.routine() == Some("RevalidateCachedQuery")
    })
}

/// Whether an error can come from a statement that was prepared before a table changed: its
/// parameters keep the types that the columns had.
pub fn may_be_outdated(error: &tokio_postgres::Error) -> bool {
    let unfit = error.source().is_some_and(|e| e.is::<Unfit>());
    // Class 42 has unknown names, and types that don't go together.
    unfit || error.code().is_some_and(|code| code.code().starts_with("42"))
}

fn server_kind(e: &tokio_postgres::error::DbError) -> ErrorKind {
    let named = |name: Option<&str>| Constraint {
        table: e.table().map(str::to_owned),
        name: name.map(str::to_owned),
    };
    match *e.code() {
        SqlState::UNIQUE_VIOLATION => ErrorKind::Unique(named(e.constraint())),
        SqlState::FOREIGN_KEY_VIOLATION | SqlState::RESTRICT_VIOLATION => {
            ErrorKind::ForeignKey(named(e.constraint()))
        }
        SqlState::NOT_NULL_VIOLATION => ErrorKind::NotNull(named(e.column())),
        SqlState::CHECK_VIOLATION => ErrorKind::Check(named(e.constraint())),
        SqlState::EXCLUSION_VIOLATION => ErrorKind::Exclusion(named(e.constraint())),
        // The last one is waiting for a lock longer than `lock_timeout`.
        SqlState::T_R_SERIALIZATION_FAILURE
        | SqlState::T_R_DEADLOCK_DETECTED
        | SqlState::LOCK_NOT_AVAILABLE => ErrorKind::Conflict,
        _ => ErrorKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let words =
            |words: &[u16]| -> Vec<u8> { words.iter().flat_map(|w| w.to_be_bytes()).collect() };
        let text = |list: &[u16]| numeric(&words(list)).unwrap();
        assert_eq!(text(&[0, 0, 0, 0]), "0");
        assert_eq!(text(&[0, 0, 0, 2]), "0.00");
        assert_eq!(text(&[2, 0, 0x4000, 2, 12, 5000]), "-12.50");
        assert_eq!(text(&[1, 1, 0, 0, 1]), "10000");
        assert_eq!(text(&[1, 0xFFFF, 0, 4, 1]), "0.0001");
        assert_eq!(text(&[1, 0xFFFE, 0, 6, 100]), "0.000001");
        assert_eq!(text(&[3, 1, 0, 3, 1, 2, 3450]), "10002.345");
        assert_eq!(text(&[0, 0, 0xC000, 0]), "NaN");
        assert!(numeric(&words(&[2, 0, 0, 0, 1])).is_err());
        assert!(numeric(&[0]).is_err());
    }

    #[test]
    fn intervals() {
        let text = |micros: i64, days: i32, months: i32| {
            let mut raw = micros.to_be_bytes().to_vec();
            raw.extend(days.to_be_bytes());
            raw.extend(months.to_be_bytes());
            interval(&raw).unwrap()
        };
        assert_eq!(text(0, 0, 0), "PT0S");
        assert_eq!(text(14_706_500_000, 3, 14), "P1Y2M3DT4H5M6.5S");
        assert_eq!(text(-500_000, 0, 0), "PT-0.5S");
        assert_eq!(text(-90_500_000, -1, 0), "P-1DT-1M-30.5S");
    }

    #[test]
    fn arrays_as_text() {
        let list = Value::Array(vec![
            Value::Text("a\"b\\,{".to_owned()),
            Value::Null,
            Value::Decimal("1.5".to_owned()),
        ]);
        let mut text = String::new();
        write_text(&list, &Type::NUMERIC_ARRAY, &mut text).unwrap();
        assert_eq!(text, r#"{"a\"b\\,{",NULL,"1.5"}"#);
    }
}
