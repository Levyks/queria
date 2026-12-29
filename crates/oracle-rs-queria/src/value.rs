use std::sync::Arc;

use crate::date::{DateTime, Interval};
use crate::error::{Error, Result};
use crate::lob::Lob;
use crate::number::Number;

/// A type of the database, by the number it has in the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[repr(u8)]
pub enum OracleType {
    Varchar = 1,
    Number = 2,
    BinaryInteger = 3,
    Long = 8,
    Rowid = 11,
    Date = 12,
    Raw = 23,
    LongRaw = 24,
    Char = 96,
    BinaryFloat = 100,
    BinaryDouble = 101,
    Clob = 112,
    Blob = 113,
    Json = 119,
    Timestamp = 180,
    TimestampTz = 181,
    IntervalYm = 182,
    IntervalDs = 183,
    TimestampLtz = 231,
    /// Since Oracle 23.
    Boolean = 252,
}

impl OracleType {
    pub(crate) fn from_number(number: u8) -> Option<Self> {
        use OracleType::*;
        let all = [
            Varchar,
            Number,
            BinaryInteger,
            Long,
            Rowid,
            Date,
            Raw,
            LongRaw,
            Char,
            BinaryFloat,
            BinaryDouble,
            Clob,
            Blob,
            Json,
            Timestamp,
            TimestampTz,
            IntervalYm,
            IntervalDs,
            TimestampLtz,
            Boolean,
        ];
        all.into_iter().find(|ty| *ty as u8 == number)
    }

    /// Whether it holds text, which has a character set.
    pub(crate) fn is_text(self) -> bool {
        use OracleType::*;
        matches!(self, Varchar | Char | Long | Clob)
    }

    /// Whether a statement can fill a place of this type.
    pub(crate) fn can_be_filled(self) -> bool {
        use OracleType::*;
        matches!(
            self,
            Varchar
                | Number
                | Date
                | Raw
                | BinaryDouble
                | Clob
                | Blob
                | Timestamp
                | TimestampTz
                | IntervalDs
                | Boolean
        )
    }

    pub fn is_lob(self) -> bool {
        matches!(self, OracleType::Clob | OracleType::Blob | OracleType::Json)
    }
}

/// A value to send, or one that arrived.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Value {
    /// NULL. As a parameter it is a text, which the database turns into any other type.
    Null,
    /// NULL as a parameter of a certain type, where a text isn't accepted.
    NullOf(OracleType),
    /// The database doesn't tell an empty text from NULL.
    String(String),
    Bytes(Vec<u8>),
    /// A whole number to send. The ones that arrive are always a [`Value::Number`].
    Integer(i64),
    Number(Number),
    /// `BINARY_DOUBLE` or `BINARY_FLOAT`.
    Float(f64),
    /// Only for Oracle 23 or later.
    Boolean(bool),
    /// A `DATE`, which has no fractions of a second.
    Date(DateTime),
    /// A `TIMESTAMP`, or one `WITH TIME ZONE` if it has a zone.
    Timestamp(DateTime),
    Interval(Interval),
    Lob(Lob),
    /// Only as a parameter: a place that the statement fills, of a type and with the most
    /// bytes it may have. For `RETURNING ... INTO`, and for the `OUT` parameters of blocks. One
    /// that is `IN OUT` needs two parameters.
    Out(OracleType, u32),
}

/// How a parameter is declared to the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declared {
    pub ty: OracleType,
    pub size: u32,
}

impl Declared {
    /// NULL is a text unless something else is known.
    pub const NULL: Declared = Declared { ty: OracleType::Varchar, size: 32 };

    /// Whether values of `other` can be sent after declaring this.
    pub fn covers(self, other: Declared) -> bool {
        self.ty == other.ty && self.size >= other.size
    }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null | Value::NullOf(_))
    }

    /// `None` for NULL without a type.
    pub(crate) fn declared(&self) -> Option<Declared> {
        // Few sizes, so that a longer value seldom needs a new declaration.
        let round = |length: usize| match length {
            0..=32 => 32,
            33..=128 => 128,
            129..=2000 => 2000,
            2001..=4000 => 4000,
            4001..=32_767 => 32_767,
            _ => u32::try_from(length).unwrap_or(u32::MAX),
        };
        let (ty, size) = match self {
            Value::Null => return None,
            Value::NullOf(ty) => (*ty, fixed_size(*ty).unwrap_or(32)),
            Value::String(text) => (OracleType::Varchar, round(text.len())),
            Value::Bytes(bytes) => (OracleType::Raw, round(bytes.len())),
            Value::Integer(_) | Value::Number(_) => (OracleType::Number, 22),
            Value::Float(_) => (OracleType::BinaryDouble, 8),
            Value::Boolean(_) => (OracleType::Boolean, 4),
            Value::Date(_) => (OracleType::Date, 7),
            Value::Timestamp(DateTime { zone: None, .. }) => (OracleType::Timestamp, 11),
            Value::Timestamp(_) => (OracleType::TimestampTz, 13),
            Value::Interval(_) => (OracleType::IntervalDs, 11),
            Value::Lob(lob) => (lob.ty(), 112),
            Value::Out(ty, size) => (*ty, fixed_size(*ty).unwrap_or(*size)),
        };
        Some(Declared { ty, size })
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    /// A whole number that fits.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Integer(number) => Some(*number),
            Value::Number(number) => number.to_i64(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Float(number) => Some(*number),
            Value::Integer(number) => Some(*number as f64),
            Value::Number(number) => Some(number.to_f64()),
            _ => None,
        }
    }
}

/// The size of the types that always have the same.
fn fixed_size(ty: OracleType) -> Option<u32> {
    Some(match ty {
        OracleType::Number | OracleType::BinaryInteger => 22,
        OracleType::Date => 7,
        OracleType::BinaryFloat => 4,
        OracleType::BinaryDouble => 8,
        OracleType::Timestamp | OracleType::TimestampLtz => 11,
        OracleType::IntervalDs => 11,
        OracleType::IntervalYm => 5,
        OracleType::TimestampTz => 13,
        OracleType::Clob | OracleType::Blob => 112,
        OracleType::Boolean => 4,
        _ => return None,
    })
}

/// Finds one declaration for the values of a parameter in every row of a batch. `None` if all of
/// them are NULL and don't say of what type.
pub fn declare(rows: &[Vec<Value>], index: usize) -> Result<Option<Declared>> {
    let mut declared: Option<Declared> = None;
    for value in rows.iter().filter_map(|row| row.get(index)?.declared()) {
        match &mut declared {
            None => declared = Some(value),
            Some(first) if first.ty == value.ty => first.size = first.size.max(value.size),
            Some(first) => {
                let number = index + 1;
                let message = format!(
                    "parameter {number} is a {:?} in one row and a {:?} in another",
                    first.ty, value.ty
                );
                return Err(Error::Data(message));
            }
        }
    }
    Ok(declared)
}

macro_rules! from {
    ($($t:ty: $v:ident => $value:expr),* $(,)?) => { $(
        impl From<$t> for Value {
            fn from($v: $t) -> Self {
                $value
            }
        }
    )* };
}
from!(
    &str: v => Value::String(v.to_owned()),
    String: v => Value::String(v),
    Vec<u8>: v => Value::Bytes(v),
    &[u8]: v => Value::Bytes(v.to_vec()),
    i32: v => Value::Integer(v.into()),
    u32: v => Value::Integer(v.into()),
    i64: v => Value::Integer(v),
    u64: v => Value::Number(v.into()),
    f64: v => Value::Float(v),
    bool: v => Value::Boolean(v),
    Number: v => Value::Number(v),
);
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Value::Null, T::into)
    }
}

/// A column of a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    /// In upper case, unless the statement has it in quotes.
    pub name: String,
    pub oracle_type: OracleType,
    /// The digits of a `NUMBER`, 0 if not limited.
    pub precision: i8,
    /// The digits after the point, -127 if not limited.
    pub scale: i8,
    pub nullable: bool,
    /// In bytes. 0 for a column that is always NULL.
    pub size: u32,
    /// Its text is in the character set for `NCHAR`.
    pub(crate) national: bool,
}

/// One row of a result.
#[derive(Clone, Debug)]
pub struct Row {
    pub(crate) columns: Arc<[ColumnInfo]>,
    pub(crate) values: Vec<Value>,
}

impl Row {
    pub fn get(&self, index: usize) -> Option<&Value> {
        self.values.get(index)
    }

    /// Ignores upper and lower case.
    pub fn get_by_name(&self, name: &str) -> Option<&Value> {
        let index = self.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))?;
        self.values.get(index)
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values
    }
}

impl std::ops::Index<usize> for Row {
    type Output = Value;

    fn index(&self, index: usize) -> &Value {
        &self.values[index]
    }
}
