//! Values and errors on their way to and from the server.

use std::borrow::Cow;
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use queria::{Constraint, DatabaseError, Error, ErrorKind, Kind, Value, calendar};
use tiberius::error::TokenError;
use tiberius::numeric::Numeric;
use tiberius::time::{Date, DateTime2, DateTimeOffset, Time};
use tiberius::{ColumnData, ColumnType, IntoSql};

const SECOND: i64 = 1_000_000;
const DAY: i64 = 86_400 * SECOND;
/// 1970-01-01, counted from 0001-01-01, where most types begin.
const EPOCH: i64 = 719_162;
/// The same counted from 1900-01-01, where the old ones begin.
const OLD_EPOCH: i64 = 25_567;
/// The last day there is, 9999-12-31, counted from 0001-01-01.
const LAST: i64 = 3_652_058;
/// The longest text that isn't sent as a type without a limit, which can't use an index.
const SHORT: usize = 4000;

/// A value for a parameter, and the type to declare for it.
#[derive(Debug)]
pub struct Param<'a> {
    pub data: ColumnData<'a>,
    pub ty: Cow<'static, str>,
}

/// The driver only takes types of Rust.
pub struct Raw<'a>(pub ColumnData<'a>);

impl<'a> IntoSql<'a> for Raw<'a> {
    fn into_sql(self) -> ColumnData<'a> {
        self.0
    }
}

pub fn unfit(message: String) -> Error {
    Error::Decode { column: "a parameter".to_owned(), message }
}

/// Text that is only ASCII goes as `VARCHAR`. It is the same in every code page, and compared
/// with a `VARCHAR` column it can use an index, which `NVARCHAR` often can't.
fn text_type(short: bool, ascii: bool) -> &'static str {
    match (short, ascii) {
        (true, true) => "VARCHAR(8000)",
        (false, true) => "VARCHAR(MAX)",
        (true, false) => "NVARCHAR(4000)",
        (false, false) => "NVARCHAR(MAX)",
    }
}

/// The type for all of these values.
pub fn widest<'v>(kind: Kind, values: impl Iterator<Item = &'v Value>) -> Cow<'static, str> {
    match kind {
        Kind::Text | Kind::Json | Kind::Named(_) => {
            let texts = values.filter_map(|value| match value {
                Value::Text(text) => Some(text),
                _ => None,
            });
            let (short, ascii) = texts.fold((true, true), |(short, ascii), text| {
                (short && text.len() <= SHORT, ascii && text.is_ascii())
            });
            text_type(short, ascii).into()
        }
        Kind::Decimal => {
            let places = values.map(Places::of).fold(Places::default(), Places::and);
            format!("DECIMAL(38, {})", places.after.min(38)).into()
        }
        kind => in_json(kind).into(),
    }
}

/// How much room decimal numbers need.
#[derive(Clone, Copy, Debug, Default)]
pub struct Places {
    before: usize,
    pub after: usize,
}

impl Places {
    pub fn of(value: &Value) -> Self {
        let Value::Decimal(text) = value else { return Places::default() };
        let (whole, places) = text.split_once('.').unwrap_or((text, ""));
        let before = whole.trim_start_matches(['-', '+', '0']).len();
        Places { before, after: places.len() }
    }

    /// The room for these and others.
    pub fn and(self, other: Self) -> Self {
        Places { before: self.before.max(other.before), after: self.after.max(other.after) }
    }

    /// Whether one type can hold all of them.
    pub fn fit(self) -> bool {
        self.before + self.after <= 38
    }
}

/// The type to read a value of this kind as from JSON, on its way into a column.
pub fn in_json(kind: Kind) -> &'static str {
    match kind {
        Kind::Bool => "BIT",
        Kind::Int => "BIGINT",
        Kind::Float => "FLOAT",
        // The column knows how many digits it has, and takes them from the text.
        Kind::Decimal => "VARCHAR(50)",
        Kind::Text | Kind::Json | Kind::Named(_) | Kind::Array(_) => "NVARCHAR(MAX)",
        Kind::Bytes => "VARBINARY(MAX)",
        Kind::Uuid => "UNIQUEIDENTIFIER",
        Kind::Date => "DATE",
        Kind::Time => "TIME",
        Kind::DateTime => "DATETIME2",
        Kind::Timestamp => "DATETIMEOFFSET",
    }
}

/// NULL has a type too: the server doesn't put every one into every column.
fn null(kind: Option<Kind>) -> Param<'static> {
    let data = match kind {
        None | Some(Kind::Text | Kind::Json | Kind::Named(_) | Kind::Array(_)) => {
            return Param { data: ColumnData::String(None), ty: text_type(true, true).into() };
        }
        Some(Kind::Bytes) => {
            return Param { data: ColumnData::Binary(None), ty: "VARBINARY(8000)".into() };
        }
        Some(Kind::Decimal) => {
            return Param { data: ColumnData::Numeric(None), ty: "DECIMAL(9, 0)".into() };
        }
        Some(Kind::Bool) => ColumnData::Bit(None),
        Some(Kind::Int) => ColumnData::I64(None),
        Some(Kind::Float) => ColumnData::F64(None),
        Some(Kind::Uuid) => ColumnData::Guid(None),
        Some(Kind::Date) => ColumnData::Date(None),
        Some(Kind::Time) => ColumnData::Time(None),
        Some(Kind::DateTime) => ColumnData::DateTime2(None),
        Some(Kind::Timestamp) => ColumnData::DateTimeOffset(None),
    };
    Param { data, ty: in_json(kind.unwrap_or(Kind::Text)).into() }
}

pub fn param(value: &Value, kind: Option<Kind>) -> queria::Result<Param<'_>> {
    let simple = |data, kind| Param { data, ty: in_json(kind).into() };
    Ok(match value {
        Value::Null => null(kind),
        Value::Bool(v) => simple(ColumnData::Bit(Some(*v)), Kind::Bool),
        Value::Int(v) => simple(ColumnData::I64(Some(*v)), Kind::Int),
        Value::UInt(v) => simple(ColumnData::I64(Some(whole(*v)?)), Kind::Int),
        Value::Float(v) => simple(ColumnData::F64(Some(finite(*v)?)), Kind::Float),
        Value::Decimal(text) => {
            let (number, scale) = decimal(text)?;
            // The fewer digits, the more places are left in a product, and a few steps let
            // many numbers share a statement.
            let digits = number.unsigned_abs().checked_ilog10().map_or(1, |n| n as u8 + 1);
            let digits = digits.max(scale);
            let digits = [9, 18, 28, 38].into_iter().find(|most| digits <= *most).unwrap_or(38);
            Param {
                // The driver counts one digit too many in numbers such as 0.5, and so can't send
                // those with 38 places. The server reads the text exactly.
                data: ColumnData::String(Some(text.into())),
                ty: format!("DECIMAL({digits}, {scale})").into(),
            }
        }
        Value::Text(text) => Param {
            data: ColumnData::String(Some(text.into())),
            ty: text_type(text.len() <= SHORT, text.is_ascii()).into(),
        },
        Value::Bytes(bytes) => Param {
            data: ColumnData::Binary(Some(bytes.into())),
            ty: if bytes.len() <= 8000 { "VARBINARY(8000)" } else { "VARBINARY(MAX)" }.into(),
        },
        Value::Uuid(v) => {
            simple(ColumnData::Guid(Some(tiberius::Uuid::from_bytes(*v))), Kind::Uuid)
        }
        Value::Date(v) => simple(ColumnData::Date(Some(date(i64::from(*v))?)), Kind::Date),
        Value::Time(v) => simple(ColumnData::Time(Some(time(*v)?)), Kind::Time),
        Value::DateTime(v) => simple(ColumnData::DateTime2(Some(date_time(*v)?)), Kind::DateTime),
        Value::Timestamp(v) => {
            let moment = DateTimeOffset::new(date_time(*v)?, 0);
            simple(ColumnData::DateTimeOffset(Some(moment)), Kind::Timestamp)
        }
        Value::Array(_) if matches!(kind, Some(Kind::Array(_))) => return Err(no_arrays()),
        // The values of a list, or the rows of an insert.
        Value::Array(list) => {
            let mut text = String::with_capacity(list.len() * 8);
            write_list(list, &mut text, |item, text| match item {
                Value::Array(row) => write_list(row, text, write_json),
                value => write_json(value, text),
            })?;
            Param { data: ColumnData::String(Some(text.into())), ty: "NVARCHAR(MAX)".into() }
        }
    })
}

fn whole(number: u64) -> queria::Result<i64> {
    i64::try_from(number).map_err(|_| unfit(format!("BIGINT has no numbers as large as {number}")))
}

fn finite(number: f64) -> queria::Result<f64> {
    if number.is_finite() { Ok(number) } else { Err(unfit(format!("SQL Server has no {number}"))) }
}

/// The digits without the point, and how many of them are after it.
fn decimal(text: &str) -> queria::Result<(i128, u8)> {
    let (whole, places) = text.split_once('.').unwrap_or((text, ""));
    let digits = whole.trim_start_matches(['-', '+']).trim_start_matches('0').len();
    let number = format!("{whole}{places}").parse();
    match number {
        Ok(number) if digits + places.len() <= 38 && !places.starts_with(['-', '+']) => {
            Ok((number, places.len() as u8))
        }
        _ => Err(unfit(format!("DECIMAL has at most 38 digits, which {text} doesn't fit"))),
    }
}

fn date(days: i64) -> queria::Result<Date> {
    match days + EPOCH {
        days @ 0..=LAST => Ok(Date::new(days as u32)),
        _ => Err(unfit("SQL Server only has the years 1 to 9999".to_owned())),
    }
}

fn time(micros: i64) -> queria::Result<Time> {
    match micros {
        0..DAY => Ok(Time::new(micros as u64 * 10, 7)),
        _ => Err(unfit("a time must be within one day".to_owned())),
    }
}

fn date_time(micros: i64) -> queria::Result<DateTime2> {
    Ok(DateTime2::new(date(micros.div_euclid(DAY))?, time(micros.rem_euclid(DAY))?))
}

/// Writes a value as `OPENJSON` reads it with the types of [`in_json`].
pub fn write_json(value: &Value, out: &mut String) -> queria::Result<()> {
    // Writing to a `String` can't fail.
    let _ = match value {
        Value::Null => write!(out, "null"),
        Value::Bool(v) => write!(out, "{v}"),
        Value::Int(v) => write!(out, "{v}"),
        Value::UInt(v) => write!(out, "{}", whole(*v)?),
        // From text, the server makes 0 of these.
        Value::Float(v) if v.is_subnormal() => {
            return Err(unfit(format!(
                "{v:e} is too small to be sent in a list; it can only be sent by itself"
            )));
        }
        Value::Float(v) => write!(out, "{:e}", finite(*v)?),
        Value::Decimal(v) => {
            decimal(v)?;
            write!(out, "\"{v}\"")
        }
        Value::Text(v) => {
            write_text(v, out);
            Ok(())
        }
        Value::Bytes(v) => write!(out, "\"{}\"", BASE64.encode(v)),
        Value::Uuid(v) => write!(out, "\"{}\"", tiberius::Uuid::from_bytes(*v)),
        Value::Date(v) => {
            date(i64::from(*v))?;
            let (year, month, day) = calendar::date(i64::from(*v));
            write!(out, "\"{year:04}-{month:02}-{day:02}\"")
        }
        Value::Time(v) => {
            time(*v)?;
            write!(out, "\"{}\"", clock(*v))
        }
        Value::DateTime(v) | Value::Timestamp(v) => {
            date_time(*v)?;
            let (year, month, day) = calendar::date(v.div_euclid(DAY));
            let zone = if matches!(value, Value::Timestamp(_)) { "+00:00" } else { "" };
            let clock = clock(v.rem_euclid(DAY));
            write!(out, "\"{year:04}-{month:02}-{day:02}T{clock}{zone}\"")
        }
        Value::Array(_) => return Err(no_arrays()),
    };
    Ok(())
}

fn write_list(
    list: &[Value],
    out: &mut String,
    each: impl Fn(&Value, &mut String) -> queria::Result<()>,
) -> queria::Result<()> {
    out.push('[');
    for (i, item) in list.iter().enumerate() {
        out.push_str(if i > 0 { "," } else { "" });
        each(item, out)?;
    }
    out.push(']');
    Ok(())
}

fn no_arrays() -> Error {
    unfit("SQL Server has no arrays; a `Json<Vec<...>>` can hold one".to_owned())
}

fn clock(micros: i64) -> String {
    let (seconds, micros) = (micros / SECOND, micros % SECOND);
    format!("{:02}:{:02}:{:02}.{micros:06}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

fn write_text(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Reads a cell. The type of the column says what the driver leaves out.
pub fn cell(data: ColumnData<'static>, ty: ColumnType) -> Result<Value, String> {
    Ok(match data {
        ColumnData::U8(v) => v.map_or(Value::Null, |v| Value::Int(v.into())),
        ColumnData::I16(v) => v.map_or(Value::Null, |v| Value::Int(v.into())),
        ColumnData::I32(v) => v.map_or(Value::Null, |v| Value::Int(v.into())),
        ColumnData::I64(v) => v.map_or(Value::Null, Value::Int),
        ColumnData::F32(v) => v.map_or(Value::Null, |v| Value::Float(v.into())),
        ColumnData::F64(Some(v)) if matches!(ty, ColumnType::Money | ColumnType::Money4) => {
            money(v)?
        }
        ColumnData::F64(v) => v.map_or(Value::Null, Value::Float),
        ColumnData::Bit(v) => v.map_or(Value::Null, Value::Bool),
        ColumnData::String(v) => v.map_or(Value::Null, |v| Value::Text(v.into_owned())),
        ColumnData::Guid(v) => v.map_or(Value::Null, |v| Value::Uuid(v.into_bytes())),
        ColumnData::Binary(v) => v.map_or(Value::Null, |v| Value::Bytes(v.into_owned())),
        ColumnData::Numeric(v) => v.map_or(Value::Null, |v| Value::Decimal(digits(v))),
        ColumnData::Xml(v) => v.map_or(Value::Null, |v| Value::Text(v.into_owned().into_string())),
        ColumnData::Date(v) => v.map_or(Value::Null, |v| Value::Date(days(v) as i32)),
        ColumnData::Time(v) => v.map_or(Value::Null, |v| Value::Time(micros(v))),
        ColumnData::DateTime2(v) => v.map_or(Value::Null, |v| Value::DateTime(moment(v))),
        ColumnData::DateTimeOffset(v) => {
            // It arrives in UTC, with the offset beside it.
            v.map_or(Value::Null, |v| Value::Timestamp(moment(v.datetime2())))
        }
        ColumnData::DateTime(v) => v.map_or(Value::Null, |v| {
            // It counts in three hundredths of a second.
            let micros = (i64::from(v.seconds_fragments()) * 10_000 + 1) / 3;
            Value::DateTime((i64::from(v.days()) - OLD_EPOCH) * DAY + micros)
        }),
        ColumnData::SmallDateTime(v) => v.map_or(Value::Null, |v| {
            let micros = i64::from(v.seconds_fragments()) * 60 * SECOND;
            Value::DateTime((i64::from(v.days()) - OLD_EPOCH) * DAY + micros)
        }),
    })
}

/// The driver turns MONEY into a floating point number, which keeps all four places only up to
/// this amount.
fn money(amount: f64) -> Result<Value, String> {
    const EXACT: f64 = 900_000_000_000.0;
    if amount.abs() > EXACT {
        return Err(format!(
            "the driver would round {amount} of type MONEY; select it as DECIMAL(19, 4)"
        ));
    }
    Ok(Value::Decimal(format!("{amount:.4}")))
}

fn digits(number: Numeric) -> String {
    let (value, scale) = (number.value(), usize::from(number.scale()));
    let sign = if value < 0 { "-" } else { "" };
    let digits = format!("{:0width$}", value.unsigned_abs(), width = scale + 1);
    let (whole, places) = digits.split_at(digits.len() - scale);
    let point = if scale > 0 { "." } else { "" };
    format!("{sign}{whole}{point}{places}")
}

fn days(date: Date) -> i64 {
    i64::from(date.days()) - EPOCH
}

/// What is smaller than a microsecond is left out.
fn micros(time: Time) -> i64 {
    let (count, scale) = (time.increments() as i64, u32::from(time.scale()));
    match scale {
        0..=6 => count * 10_i64.pow(6 - scale),
        _ => count / 10,
    }
}

fn moment(value: DateTime2) -> i64 {
    days(value.date()) * DAY + micros(value.time())
}

pub fn error(error: tiberius::error::Error) -> Error {
    let (kind, message) = match &error {
        tiberius::error::Error::Server(e) => (server_kind(e), server_message(e)),
        tiberius::error::Error::Tls(text) => (ErrorKind::Other, tls_message(text)),
        e => (ErrorKind::Other, e.to_string()),
    };
    Error::Database(DatabaseError { kind, message, source: Some(Box::new(error)) })
}

fn tls_message(text: &str) -> String {
    let text = format!("can't encrypt the connection: {text}");
    if !text.contains("certificate") {
        return text;
    }
    format!(
        "{text}. Name the server's own authority with `ca_certificate=file.pem`, or trust any \
         server with `trust_server_certificate=true`"
    )
}

/// Error 3952: the database doesn't allow snapshots.
const NO_SNAPSHOT: u32 = 3952;

fn server_message(e: &TokenError) -> String {
    if e.code() == NO_SNAPSHOT {
        return "reading one moment, as `db.read` and `with_many` do, needs snapshots, which this \
                database doesn't allow yet. Allow them once: \
                ALTER DATABASE CURRENT SET ALLOW_SNAPSHOT_ISOLATION ON"
            .to_owned();
    }
    match e.procedure() {
        "" => e.message().to_owned(),
        procedure => format!("{} (in {procedure})", e.message()),
    }
}

/// Whether an error says that `OUTPUT` needs an `INTO`, because the table has triggers. Nothing
/// has run then.
pub fn wants_into(error: &tiberius::error::Error) -> bool {
    error.code() == Some(334)
}

/// Whether the connection can't be used any more after an error.
pub fn breaks(error: &tiberius::error::Error) -> bool {
    match error {
        tiberius::error::Error::Server(e) => e.class() >= 20,
        _ => true,
    }
}

/// An error of `COMMIT`. If the connection broke, the server may have done it.
pub fn commit_error(e: tiberius::error::Error) -> Error {
    let unknown = breaks(&e);
    match error(e) {
        Error::Database(mut e) if unknown => {
            e.kind = ErrorKind::OutcomeUnknown;
            Error::Database(e)
        }
        other => other,
    }
}

fn server_kind(e: &TokenError) -> ErrorKind {
    let names = quoted(e.message());
    let name = |i: usize| names.get(i).map(|name| (*name).to_owned());
    let table = |i: usize| {
        let table = names.get(i)?.rsplit('.').next()?;
        Some(table.to_owned())
    };
    match e.code() {
        // Violation of UNIQUE KEY constraint 'name'. Cannot insert duplicate key in object 'table'.
        2627 => ErrorKind::Unique(Constraint { table: table(1), name: name(0) }),
        // Cannot insert duplicate key row in object 'table' with unique index 'name'.
        2601 => ErrorKind::Unique(Constraint { table: table(0), name: name(1) }),
        // Cannot insert the value NULL into column 'name', table 'table'
        515 => ErrorKind::NotNull(Constraint { table: table(1), name: name(0) }),
        // The INSERT statement conflicted with the CHECK constraint "name". The conflict occurred
        // in database "database", table "table", column 'column'.
        547 if e.message().contains("CHECK") => {
            ErrorKind::Check(Constraint { table: table(2), name: name(0) })
        }
        // For an insert, it names the table that is referred to, and not the constraint's own.
        547 => {
            let own = e.message().contains("REFERENCE constraint");
            let table = if own { table(2) } else { None };
            ErrorKind::ForeignKey(Constraint { table, name: name(0) })
        }
        // A deadlock, a wait longer than LOCK_TIMEOUT, a snapshot that is too old to write or
        // to read, and what tables in memory have instead.
        1205 | 1222 | 3960 | 3961 | 41301 | 41302 | 41305 | 41325 => ErrorKind::Conflict,
        _ => ErrorKind::Other,
    }
}

/// The names in a message, each in quotes. A name can have an apostrophe itself, so the end is
/// a quote before something that isn't a letter.
fn quoted(message: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = message;
    while let Some(start) = rest.find(['\'', '"']) {
        let (quote, inside) = (rest.as_bytes()[start], &rest[start + 1..]);
        // Both quotes are ASCII, so what follows one begins a character.
        let end = inside.bytes().enumerate().find(|&(i, byte)| {
            byte == quote && !inside[i + 1..].starts_with(char::is_alphanumeric)
        });
        let Some((end, _)) = end else { break };
        found.push(&inside[..end]);
        rest = &inside[end + 1..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals() {
        assert_eq!(decimal("12.50").unwrap(), (1250, 2));
        assert_eq!(decimal("-0.001").unwrap(), (-1, 3));
        assert_eq!(decimal("0").unwrap(), (0, 0));
        assert_eq!(decimal(&"9".repeat(38)).unwrap().0, 10_i128.pow(38) - 1);
        assert!(decimal(&"9".repeat(39)).is_err());
        assert!(decimal(&format!("1.{}", "0".repeat(38))).is_err());
        assert!(decimal("NaN").is_err() && decimal("1.-5").is_err() && decimal("").is_err());
        let ty = |text: &str| param(&Value::Decimal(text.to_owned()), None).unwrap().ty;
        assert_eq!(ty("12.50"), "DECIMAL(9, 2)");
        assert_eq!(ty("0.0000000001"), "DECIMAL(18, 10)");
        assert_eq!(ty("-1234567890"), "DECIMAL(18, 0)");
        for text in ["0", "0.00", "-12.50", "0.001", "-0.99", "100"] {
            let (value, scale) = decimal(text).unwrap();
            assert_eq!(digits(Numeric::new_with_scale(value, scale)), text);
        }
    }

    #[test]
    fn as_json() {
        let json = |value: Value| {
            let mut out = String::new();
            write_json(&value, &mut out).map(|()| out)
        };
        let ok = |value| json(value).unwrap();
        assert_eq!(ok(Value::Text("a\"\\\n\u{1}ç😀".into())), "\"a\\\"\\\\\\u000a\\u0001ç😀\"");
        assert_eq!(ok(Value::Bytes(vec![0, 255, 10])), "\"AP8K\"");
        assert_eq!(ok(Value::Float(-1.5e300)), "-1.5e300");
        assert_eq!(ok(Value::Date(-1)), "\"1969-12-31\"");
        assert_eq!(ok(Value::DateTime(-1)), "\"1969-12-31T23:59:59.999999\"");
        assert_eq!(ok(Value::Timestamp(1_500_000)), "\"1970-01-01T00:00:01.500000+00:00\"");
        let list = |items: Vec<Value>| Value::Array(items);
        let rows = list(vec![list(vec![Value::Int(1), Value::Null]), list(vec![])]);
        let text = |value: &Value, kind| match param(value, Some(kind)).map(|param| param.data) {
            Ok(ColumnData::String(Some(text))) => text.into_owned(),
            other => format!("{other:?}"),
        };
        assert_eq!(text(&rows, Kind::Json), "[[1,null],[]]");
        assert_eq!(text(&list(vec![Value::Int(1), Value::Int(2)]), Kind::Int), "[1,2]");
        let arrays = [list(vec![Value::Int(1)]), list(vec![list(vec![list(vec![])])])];
        assert!(text(&arrays[0], Kind::Array(&Kind::Int)).contains("no arrays"));
        assert!(text(&arrays[1], Kind::Json).contains("no arrays"));
        assert!(json(Value::Float(f64::NAN)).is_err());
        assert!(json(Value::Float(5e-324)).is_err());
        assert!(json(Value::UInt(u64::MAX)).is_err());
        assert!(json(Value::Date(2_932_897)).is_err());
        assert!(json(Value::Time(DAY)).is_err());
    }

    #[test]
    fn names_in_messages() {
        assert_eq!(
            quoted("Violation of UNIQUE KEY constraint 'it's'. Cannot insert in object 'dbo.a'."),
            ["it's", "dbo.a"]
        );
        assert_eq!(quoted("the \"b ção\", 'c'."), ["b ção", "c"]);
        assert!(quoted("none, 'open").is_empty());
    }

    #[test]
    fn one_type_for_many() {
        let ty = |kind, values: &[Value]| widest(kind, values.iter()).into_owned();
        let text = |text: &str| Value::Text(text.to_owned());
        assert_eq!(ty(Kind::Text, &[text("a"), Value::Null]), "VARCHAR(8000)");
        assert_eq!(ty(Kind::Text, &[text("a"), text("ç")]), "NVARCHAR(4000)");
        assert_eq!(ty(Kind::Text, &[text(&"a".repeat(4001))]), "VARCHAR(MAX)");
        let numbers = [Value::Decimal("1.25".into()), Value::Decimal("7".into())];
        assert_eq!(ty(Kind::Decimal, &numbers), "DECIMAL(38, 2)");
    }
}
