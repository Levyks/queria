use std::hash::{Hash, Hasher};

/// A parameter or a cell, independent of the database.
#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    /// Plain decimal text, such as `-12.50`.
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    Uuid([u8; 16]),
    /// Days since 1970-01-01.
    Date(i32),
    /// Microseconds since midnight.
    Time(i64),
    /// Microseconds since 1970-01-01 00:00 on a wall clock, without a time zone.
    DateTime(i64),
    /// Microseconds since 1970-01-01 00:00 UTC.
    Timestamp(i64),
    /// Only some databases have arrays, such as Postgres.
    Array(Vec<Value>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        use Value::*;
        match (self, other) {
            (Null, Null) => true,
            (Bool(a), Bool(b)) => a == b,
            (Int(a), Int(b)) => a == b,
            (UInt(a), UInt(b)) => a == b,
            (Int(a), UInt(b)) | (UInt(b), Int(a)) => u64::try_from(*a) == Ok(*b),
            (Float(a), Float(b)) => a.to_bits() == b.to_bits(),
            (Decimal(a), Decimal(b)) | (Text(a), Text(b)) => a == b,
            (Bytes(a), Bytes(b)) => a == b,
            (Uuid(a), Uuid(b)) => a == b,
            (Date(a), Date(b)) => a == b,
            (Time(a), Time(b)) | (DateTime(a), DateTime(b)) | (Timestamp(a), Timestamp(b)) => {
                a == b
            }
            (Array(a), Array(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Value::Null => 0u8.hash(state),
            Value::Bool(v) => v.hash(state),
            // Equal numbers must hash alike whichever integer form holds them.
            Value::Int(v) => (*v as u64).hash(state),
            Value::UInt(v) => v.hash(state),
            Value::Float(v) => v.to_bits().hash(state),
            Value::Decimal(v) | Value::Text(v) => v.hash(state),
            Value::Bytes(v) => v.hash(state),
            Value::Uuid(v) => v.hash(state),
            Value::Date(v) => v.hash(state),
            Value::Time(v) | Value::DateTime(v) | Value::Timestamp(v) => v.hash(state),
            Value::Array(v) => v.hash(state),
        }
    }
}

/// The family a type belongs to. Used to compare structs with a real schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Float,
    Decimal,
    Text,
    Bytes,
    Uuid,
    Date,
    Time,
    DateTime,
    Timestamp,
    /// JSON, which travels as [`Value::Text`].
    Json,
    Array(&'static Kind),
    /// A type the database gave a name, such as an enum of Postgres. It travels as
    /// [`Value::Text`].
    Named(&'static str),
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Kind::Named(name) => f.write_str(name),
            Kind::Array(of) => write!(f, "an array of {of}"),
            other => write!(f, "{other:?}"),
        }
    }
}

/// A cell that does not fit the Rust type it is read into.
#[derive(Debug, Clone)]
pub struct Mismatch(pub String);

impl Mismatch {
    pub fn new(expected: &str, found: &Value) -> Self {
        let found = match found {
            Value::Null => "NULL".to_owned(),
            other => format!("{other:?}"),
        };
        Mismatch(format!("expected {expected}, found {found}"))
    }
}

/// A Rust type that can be stored in a column.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be stored in a column",
    note = "derive `SqlEnum` for a text enum or `SqlType` for a wrapper around another type"
)]
pub trait SqlType: Sized + Send + 'static {
    /// The type without `Option`.
    type Base: SqlType<Base = Self::Base>;
    /// The type with `Option`.
    type Null: SqlType<Base = Self::Base>;
    /// `U`, or `Option<U>` when this type is an `Option`. A function of a nullable
    /// column is nullable too.
    type Map<U: SqlType<Base = U>>: SqlType<Base = U>;
    /// `U`, or its nullable form when this type is an `Option`. A column reached through
    /// a nullable key is nullable too.
    type Carry<U: SqlType>: SqlType;
    const KIND: Kind;
    const NULLABLE: bool = false;

    fn to_value(&self) -> Value;
    fn from_value(value: Value) -> Result<Self, Mismatch>;
}

impl<T: SqlType<Base = T>> SqlType for Option<T> {
    type Base = T;
    type Null = Option<T>;
    type Map<U: SqlType<Base = U>> = Option<U>;
    type Carry<U: SqlType> = U::Null;
    const KIND: Kind = T::KIND;
    const NULLABLE: bool = true;

    fn to_value(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_value)
    }

    fn from_value(value: Value) -> Result<Self, Mismatch> {
        match value {
            Value::Null => Ok(None),
            value => T::from_value(value).map(Some),
        }
    }
}

/// A type that arrays can hold.
#[diagnostic::on_unimplemented(message = "a column can't hold an array of `{Self}`")]
pub trait Element: SqlType {}
impl<T: Element<Base = T>> Element for Option<T> {}

impl<T: Element> SqlType for Vec<T> {
    type Base = Vec<T>;
    type Null = Option<Vec<T>>;
    type Map<U: SqlType<Base = U>> = U;
    type Carry<U: SqlType> = U;
    const KIND: Kind = Kind::Array(&T::KIND);

    fn to_value(&self) -> Value {
        Value::Array(self.iter().map(T::to_value).collect())
    }

    fn from_value(value: Value) -> Result<Self, Mismatch> {
        match value {
            Value::Array(list) => list.into_iter().map(T::from_value).collect(),
            other => Err(Mismatch::new("an array", &other)),
        }
    }
}

macro_rules! elements {
    ($($(#[$attribute:meta])* $t:ty),*) => { $($(#[$attribute])* impl Element for $t {})* };
}
// Not `u8`: a `Vec<u8>` is bytes.
elements!(
    bool, i8, i16, i32, i64, u16, u32, u64, f32, f64, String, Vec<u8>,
    #[cfg(feature = "uuid")] uuid::Uuid,
    #[cfg(feature = "decimal")] rust_decimal::Decimal,
    #[cfg(feature = "json")] serde_json::Value,
    #[cfg(feature = "jiff")] jiff::civil::DateTime,
    #[cfg(feature = "jiff")] jiff::civil::Date,
    #[cfg(feature = "jiff")] jiff::civil::Time,
    #[cfg(feature = "jiff")] jiff::Timestamp,
    #[cfg(feature = "chrono")] chrono::NaiveDateTime,
    #[cfg(feature = "chrono")] chrono::NaiveDate,
    #[cfg(feature = "chrono")] chrono::NaiveTime,
    #[cfg(feature = "chrono")] chrono::DateTime<chrono::Utc>
);

/// Types that support arithmetic, `sum` and `avg`.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a number")]
pub trait Number: SqlType {
    /// What a sum of these has: `i64` for integers, `f64` for floats.
    type Sum: SqlType<Base = Self::Sum>;
}
impl<T: Number<Base = T>> Number for Option<T> {
    type Sum = T::Sum;
}

macro_rules! sql_type {
    ($t:ty, $kind:ident, |$s:ident| $to:expr, $v:ident => $from:expr) => {
        impl SqlType for $t {
            type Base = $t;
            type Null = Option<$t>;
            type Map<U: SqlType<Base = U>> = U;
            type Carry<U: SqlType> = U;
            const KIND: Kind = Kind::$kind;
            fn to_value(&self) -> Value {
                let $s = self;
                $to
            }
            fn from_value($v: Value) -> Result<Self, Mismatch> {
                $from
            }
        }
    };
}

macro_rules! integers {
    ($($t:ty)*) => { $(
        sql_type!($t, Int, |s| match i64::try_from(*s) {
            Ok(v) => Value::Int(v),
            Err(_) => Value::UInt(*s as u64),
        }, value => {
            let whole = match &value {
                Value::Int(v) => <$t>::try_from(*v).ok(),
                Value::UInt(v) => <$t>::try_from(*v).ok(),
                Value::Bool(v) => Some(<$t>::from(*v)),
                // SUM of integers is a decimal in most databases.
                Value::Decimal(v) => v.parse().ok(),
                _ => None,
            };
            whole.ok_or_else(|| Mismatch::new(stringify!($t), &value))
        });
        impl Number for $t {
            type Sum = i64;
        }
    )* };
}
integers!(i8 i16 i32 i64 u8 u16 u32 u64);

macro_rules! floats {
    ($($t:ty)*) => { $(
        sql_type!($t, Float, |s| Value::Float(f64::from(*s)), value => match &value {
            Value::Float(v) => Ok(*v as $t),
            Value::Int(v) => Ok(*v as $t),
            Value::UInt(v) => Ok(*v as $t),
            Value::Decimal(v) => v.parse().map_err(|_| Mismatch::new(stringify!($t), &value)),
            _ => Err(Mismatch::new(stringify!($t), &value)),
        });
        impl Number for $t {
            type Sum = f64;
        }
    )* };
}
floats!(f32 f64);

sql_type!(bool, Bool, |s| Value::Bool(*s), value => match value {
    Value::Bool(v) => Ok(v),
    Value::Int(v) => Ok(v != 0),
    Value::UInt(v) => Ok(v != 0),
    other => Err(Mismatch::new("bool", &other)),
});
sql_type!(String, Text, |s| Value::Text(s.clone()), value => match value {
    Value::Text(v) => Ok(v),
    other => Err(Mismatch::new("text", &other)),
});
sql_type!(Vec<u8>, Bytes, |s| Value::Bytes(s.clone()), value => match value {
    Value::Bytes(v) => Ok(v),
    Value::Text(v) => Ok(v.into_bytes()),
    other => Err(Mismatch::new("bytes", &other)),
});

#[cfg(feature = "uuid")]
sql_type!(uuid::Uuid, Uuid, |s| Value::Uuid(s.into_bytes()), value => match &value {
    Value::Uuid(v) => Ok(uuid::Uuid::from_bytes(*v)),
    Value::Text(v) => v.parse().map_err(|_| Mismatch::new("uuid", &value)),
    Value::Bytes(v) => uuid::Uuid::from_slice(v).map_err(|_| Mismatch::new("uuid", &value)),
    _ => Err(Mismatch::new("uuid", &value)),
});

#[cfg(feature = "decimal")]
sql_type!(rust_decimal::Decimal, Decimal, |s| Value::Decimal(s.to_string()), value => match &value {
    Value::Decimal(v) => v.parse().map_err(|_| Mismatch::new("decimal", &value)),
    Value::Int(v) => Ok((*v).into()),
    Value::UInt(v) => Ok((*v).into()),
    _ => Err(Mismatch::new("decimal", &value)),
});
#[cfg(feature = "decimal")]
impl Number for rust_decimal::Decimal {
    type Sum = rust_decimal::Decimal;
}

#[cfg(feature = "json")]
sql_type!(serde_json::Value, Json, |s| Value::Text(s.to_string()), value => match &value {
    Value::Text(v) => serde_json::from_str(v).map_err(|_| Mismatch::new("JSON", &value)),
    _ => Err(Mismatch::new("JSON", &value)),
});

/// A column of JSON that holds a type of your own, one that serde can write and read:
/// `settings: Json<Settings>`.
#[cfg(feature = "json")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Json<T>(pub T);

#[cfg(feature = "json")]
impl<T> SqlType for Json<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
{
    type Base = Self;
    type Null = Option<Self>;
    type Map<U: SqlType<Base = U>> = U;
    type Carry<U: SqlType> = U;
    const KIND: Kind = Kind::Json;

    fn to_value(&self) -> Value {
        // Fails only for types that JSON has no form for, such as a map whose keys are
        // structs. That is a mistake in the program, and no value could be stored for it.
        let text = serde_json::to_string(&self.0);
        Value::Text(text.unwrap_or_else(|e| panic!("this type can't be written as JSON: {e}")))
    }

    fn from_value(value: Value) -> Result<Self, Mismatch> {
        match &value {
            Value::Text(text) => serde_json::from_str(text)
                .map(Json)
                .map_err(|e| Mismatch(format!("the JSON doesn't fit: {e}"))),
            _ => Err(Mismatch::new("JSON", &value)),
        }
    }
}

/// The types of columns that hold JSON.
#[cfg(feature = "json")]
#[diagnostic::on_unimplemented(message = "`{Self}` is not JSON")]
pub trait JsonType: SqlType {}
#[cfg(feature = "json")]
impl JsonType for serde_json::Value {}
#[cfg(feature = "json")]
impl<T> JsonType for Json<T> where Json<T>: SqlType {}

/// Marks the types date functions accept.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a date")]
pub trait Temporal: SqlType {}
impl<T: Temporal<Base = T>> Temporal for Option<T> {}

#[cfg(any(feature = "jiff", feature = "chrono"))]
const DAY: i64 = 86_400_000_000;

#[cfg(feature = "jiff")]
mod jiff_types {
    use super::*;
    use jiff::{SignedDuration, Timestamp, civil};

    fn micros(d: SignedDuration) -> i64 {
        d.as_micros() as i64
    }
    fn epoch() -> civil::DateTime {
        civil::date(1970, 1, 1).at(0, 0, 0, 0)
    }
    fn datetime(us: i64) -> Option<civil::DateTime> {
        epoch().checked_add(SignedDuration::from_micros(us)).ok()
    }

    sql_type!(civil::DateTime, DateTime, |s| Value::DateTime(micros(s.duration_since(epoch()))), value => match value {
        Value::DateTime(v) => datetime(v).ok_or_else(|| Mismatch::new("date and time", &value)),
        Value::Date(v) => datetime(i64::from(v) * DAY).ok_or_else(|| Mismatch::new("date and time", &value)),
        other => Err(Mismatch::new("date and time", &other)),
    });
    sql_type!(civil::Date, Date, |s| Value::Date((micros(s.at(0, 0, 0, 0).duration_since(epoch())) / DAY) as i32), value => match value {
        Value::Date(v) => datetime(i64::from(v) * DAY).map(|d| d.date()).ok_or_else(|| Mismatch::new("date", &value)),
        Value::DateTime(v) => datetime(v).map(|d| d.date()).ok_or_else(|| Mismatch::new("date", &value)),
        other => Err(Mismatch::new("date", &other)),
    });
    sql_type!(civil::Time, Time, |s| Value::Time(micros(s.duration_since(civil::Time::midnight()))), value => match value {
        Value::Time(v) => civil::Time::midnight()
            .checked_add(SignedDuration::from_micros(v))
            .map_err(|_| Mismatch::new("time", &Value::Time(v))),
        other => Err(Mismatch::new("time", &other)),
    });
    sql_type!(Timestamp, Timestamp, |s| Value::Timestamp(s.as_microsecond()), value => match value {
        // MySQL-style databases return UTC timestamps without a zone.
        Value::Timestamp(v) | Value::DateTime(v) => {
            Timestamp::from_microsecond(v).map_err(|_| Mismatch::new("timestamp", &value))
        }
        other => Err(Mismatch::new("timestamp", &other)),
    });
    impl Temporal for civil::DateTime {}
    impl Temporal for civil::Date {}
    impl Temporal for Timestamp {}
}

#[cfg(feature = "chrono")]
mod chrono_types {
    use super::*;
    use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};

    fn datetime(us: i64) -> Option<NaiveDateTime> {
        DateTime::from_timestamp_micros(us).map(|d| d.naive_utc())
    }

    sql_type!(NaiveDateTime, DateTime, |s| Value::DateTime(s.and_utc().timestamp_micros()), value => match value {
        Value::DateTime(v) => datetime(v).ok_or_else(|| Mismatch::new("date and time", &value)),
        Value::Date(v) => datetime(i64::from(v) * DAY).ok_or_else(|| Mismatch::new("date and time", &value)),
        other => Err(Mismatch::new("date and time", &other)),
    });
    sql_type!(NaiveDate, Date, |s| Value::Date((*s - NaiveDate::default()).num_days() as i32), value => match value {
        Value::Date(v) => NaiveDate::default()
            .checked_add_signed(Duration::days(i64::from(v)))
            .ok_or_else(|| Mismatch::new("date", &value)),
        Value::DateTime(v) => datetime(v).map(|d| d.date()).ok_or_else(|| Mismatch::new("date", &value)),
        other => Err(Mismatch::new("date", &other)),
    });
    sql_type!(NaiveTime, Time, |s| Value::Time(
        i64::from(s.num_seconds_from_midnight()) * 1_000_000 + i64::from(s.nanosecond() / 1_000)
    ), value => match value {
        Value::Time(v) if (0..DAY).contains(&v) => NaiveTime::from_num_seconds_from_midnight_opt(
            (v / 1_000_000) as u32, (v % 1_000_000) as u32 * 1_000,
        ).ok_or_else(|| Mismatch::new("time", &value)),
        other => Err(Mismatch::new("time", &other)),
    });
    sql_type!(DateTime<Utc>, Timestamp, |s| Value::Timestamp(s.timestamp_micros()), value => match value {
        Value::Timestamp(v) | Value::DateTime(v) => {
            DateTime::from_timestamp_micros(v).ok_or_else(|| Mismatch::new("timestamp", &value))
        }
        other => Err(Mismatch::new("timestamp", &other)),
    });
    impl Temporal for NaiveDateTime {}
    impl Temporal for NaiveDate {}
    impl Temporal for DateTime<Utc> {}
}
