//! Making sense of what the server answers.

use std::sync::Arc;

use crate::buffer::{Input, Length, text};
use crate::capabilities::Capabilities;
use crate::date::{DateTime, Interval};
use crate::error::{Error, OracleError, Result};
use crate::lob::{Lob, Operation};
use crate::number::Number;
use crate::oson;
use crate::request::read_float;
use crate::value::{ColumnInfo, OracleType, Row, Value};
use crate::wire::Response;

/// The parts that calls and answers have.
pub mod message {
    pub const PROTOCOL: u8 = 1;
    pub const DATA_TYPES: u8 = 2;
    pub const FUNCTION: u8 = 3;
    pub const ERROR: u8 = 4;
    pub const ROW_HEADER: u8 = 6;
    pub const ROW_DATA: u8 = 7;
    pub const PARAMETER: u8 = 8;
    pub const STATUS: u8 = 9;
    pub const IO_VECTOR: u8 = 11;
    pub const LOB_DATA: u8 = 14;
    pub const WARNING: u8 = 15;
    pub const DESCRIBE_INFO: u8 = 16;
    pub const PIGGYBACK: u8 = 17;
    pub const FLUSH_OUT_BINDS: u8 = 19;
    pub const BIT_VECTOR: u8 = 21;
    pub const SERVER_PIGGYBACK: u8 = 23;
}

/// What a call asked for, which decides how some parts look.
#[derive(Debug)]
pub enum Asked {
    /// Only whether it worked.
    Nothing,
    /// The names and values for logging in.
    LogIn,
    /// Rows, but not more than this.
    Rows {
        most: u32,
    },
    /// The rows that a statement changed, of which it puts something into each place.
    Returned(Vec<ColumnInfo>),
    /// What a block puts into its places. `filled` has the number of each parameter, in the order
    /// that the block has them, and whether it is one of them.
    Filled {
        places: Vec<ColumnInfo>,
        filled: Vec<(usize, bool)>,
    },
    Lob {
        operation: Operation,
        locator: usize,
    },
}

/// How a call ended.
#[derive(Debug, Default)]
pub struct End {
    pub error: Option<OracleError>,
    /// The number the server gave to the statement.
    pub cursor: u16,
    /// How many rows were changed.
    pub rows: u64,
    pub in_transaction: bool,
    /// The statement made a procedure or the like that doesn't compile.
    pub compilation_errors: bool,
}

/// An answer, as far as it arrived.
#[derive(Debug)]
pub struct Reply {
    caps: Capabilities,
    asked: Asked,
    /// Known from the last time the statement ran, or from this answer.
    pub columns: Arc<[ColumnInfo]>,
    /// The server was told to send some columns in another way than it describes them. This is
    /// how it described them then.
    pub described: Option<Arc<[ColumnInfo]>>,
    /// The statement ran before, so the server only describes columns that aren't the same.
    pub runs_again: bool,
    pub rows: Vec<Row>,
    /// The row before the first one, when these aren't the first of a query.
    pub before: Option<Row>,
    /// For each place, what was put there.
    pub outputs: Vec<Vec<Value>>,
    pub pairs: Vec<(String, String, u32)>,
    pub lob_data: Vec<u8>,
    pub locator: Vec<u8>,
    pub end: End,
    /// The server waits for a sign before it goes on.
    pub flushes: bool,
    /// The columns whose value isn't the same as in the row before, a bit for each.
    changed: Option<Vec<u8>>,
    row: Option<PartialRow>,
    /// A long value, as far as it arrived.
    long: Option<Vec<u8>>,
    /// The LOB that is arriving.
    lob: Option<PartialLob>,
}

#[derive(Clone, Debug)]
struct PartialLob {
    size: u64,
    is_utf16: bool,
    /// What came of it, when all of that is here.
    data: Option<Vec<u8>>,
}

/// A row, as far as it arrived.
#[derive(Debug, Default)]
struct PartialRow {
    values: Vec<Value>,
    /// The value after them was read, but not what follows it.
    value: Option<Value>,
    /// How many values a place still gets.
    left: Option<usize>,
}

impl Response for Reply {
    fn read(&mut self, input: &mut Input) -> Result<()> {
        loop {
            if self.row.is_some() {
                self.row(input)?;
                continue;
            }
            if self.long.is_some() {
                self.lob_data(input)?;
                continue;
            }
            let kind = input.u8()?;
            let ends = self.part(kind, input)?;
            input.mark();
            if ends {
                return Ok(());
            }
        }
    }

    fn restart(&mut self) {
        (self.row, self.long, self.lob, self.changed) = (None, None, None, None);
    }
}

impl Reply {
    pub fn new(caps: Capabilities, asked: Asked, columns: Arc<[ColumnInfo]>) -> Self {
        let places = match &asked {
            Asked::Returned(places) | Asked::Filled { places, .. } => places.len(),
            _ => 0,
        };
        Reply {
            caps,
            asked,
            columns,
            described: None,
            runs_again: false,
            rows: Vec::new(),
            before: None,
            outputs: vec![Vec::new(); places],
            pairs: Vec::new(),
            lob_data: Vec::new(),
            locator: Vec::new(),
            end: End::default(),
            flushes: false,
            changed: None,
            row: None,
            long: None,
            lob: None,
        }
    }

    /// Reads one part. Returns whether it is the last.
    fn part(&mut self, kind: u8, input: &mut Input) -> Result<bool> {
        match kind {
            message::ERROR => {
                self.end = self.error(input)?;
                return Ok(true);
            }
            message::STATUS => {
                self.end.in_transaction = in_transaction(input.number()?);
                input.skip_numbers(1)?;
                return Ok(true);
            }
            message::FLUSH_OUT_BINDS => {
                self.flushes = true;
                return Ok(true);
            }
            message::PARAMETER => self.parameters(input)?,
            message::DESCRIBE_INFO => {
                input.bytes()?;
                let columns = describe(input, &self.caps)?;
                match &self.described {
                    Some(before) if **before == columns => {}
                    // The rows that follow are for the columns from before, and some of their
                    // values are missing.
                    Some(_) => return Err(Error::Outdated),
                    // Nobody told the server how to send these.
                    None if self.runs_again && columns.iter().any(|c| c.oracle_type.is_lob()) => {
                        return Err(Error::Outdated);
                    }
                    None => self.columns = columns.into(),
                }
            }
            message::ROW_HEADER => {
                input.skip(1)?;
                input.skip_numbers(4)?;
                self.changed = input.sized_bytes()?;
                input.sized_bytes()?;
            }
            message::BIT_VECTOR => {
                input.skip_numbers(1)?;
                self.changed = Some(input.take(self.columns.len().div_ceil(8))?.to_vec());
            }
            message::ROW_DATA => self.row = Some(PartialRow::default()),
            message::LOB_DATA => match input.length()? {
                None => {}
                Some(Length::Bytes(length)) => self.lob_data = input.take(length)?.to_vec(),
                Some(Length::Chunked) => self.long = Some(Vec::new()),
            },
            message::IO_VECTOR => self.io_vector(input)?,
            message::WARNING => {
                input.skip_numbers(1)?;
                let length = input.size()?;
                input.skip_numbers(1)?;
                if length > 0 {
                    input.bytes()?;
                }
            }
            message::SERVER_PIGGYBACK => server_piggyback(input)?,
            other => return Err(Error::Protocol(format!("a part of type {other}"))),
        }
        Ok(false)
    }

    fn parameters(&mut self, input: &mut Input) -> Result<()> {
        match &self.asked {
            Asked::LogIn => {
                let count = input.size()?;
                let mut pairs = Vec::new();
                for _ in 0..count {
                    let (name, value) = (input.sized_text()?, input.sized_text()?);
                    pairs.push((name, value, input.number()? as u32));
                }
                self.pairs = pairs;
            }
            Asked::Lob { operation, locator } => self.locator = operation.read(input, *locator)?,
            _ => {
                let count = input.size()?;
                input.skip_numbers(count)?;
                let length = input.size()?;
                input.skip(length)?;
                // What changed in the session, such as its schema.
                for _ in 0..input.size()? {
                    input.sized_bytes()?;
                    input.sized_bytes()?;
                    input.skip_numbers(1)?;
                }
                let length = input.size()?;
                input.skip(length)?;
            }
        }
        Ok(())
    }

    fn io_vector(&mut self, input: &mut Input) -> Result<()> {
        input.skip(1)?;
        let count = input.size()?;
        let count = input.size()?.saturating_mul(256).saturating_add(count);
        input.skip_numbers(2)?;
        for _ in 0..2 {
            let length = input.size()?;
            input.skip(length)?;
        }
        let directions = input.take(count)?;
        let Asked::Filled { filled, .. } = &self.asked else { return Ok(()) };
        if directions.len() != filled.len() {
            return Err(Error::Protocol(format!("{count} parameters of {}", filled.len())));
        }
        const INPUT: u8 = 32;
        const OUTPUT: u8 = 16;
        for (direction, (number, filled)) in directions.iter().zip(filled) {
            let problem = match (*direction, filled) {
                (INPUT, false) | (OUTPUT, true) => continue,
                (INPUT, true) => "is read by the block, but a `Value::Out` has no value",
                (OUTPUT, false) => "is filled by the block, which needs a `Value::Out`",
                _ => "is IN OUT for the block, which needs two parameters: one for each way",
            };
            return Err(Error::Data(format!("parameter {number} {problem}")));
        }
        Ok(())
    }

    fn lob_data(&mut self, input: &mut Input) -> Result<()> {
        if let Some(data) = self.chunks(input)? {
            self.lob_data = data;
        }
        Ok(())
    }

    /// Goes on with a long value. Each chunk is used when it arrives, as starting over for
    /// each packet would take forever.
    fn chunks(&mut self, input: &mut Input) -> Result<Option<Vec<u8>>> {
        let long = self.long.get_or_insert_default();
        loop {
            let length = input.size()?;
            if length == 0 {
                input.mark();
                return Ok(self.long.take());
            }
            long.extend_from_slice(input.take(length)?);
            input.mark();
        }
    }

    /// Goes on with the row that is arriving.
    fn row(&mut self, input: &mut Input) -> Result<()> {
        let mut row = self.row.take().unwrap_or_default();
        let result = match self.asked {
            Asked::Returned(_) | Asked::Filled { .. } => self.output_values(&mut row, input),
            _ => self.column_values(&mut row, input),
        };
        if result.is_err() {
            self.row = Some(row);
        }
        result
    }

    fn column_values(&mut self, row: &mut PartialRow, input: &mut Input) -> Result<()> {
        let most = if let Asked::Rows { most } = self.asked { most } else { 0 };
        if self.rows.len() >= most as usize {
            return Err(Error::Protocol(format!("more than {most} rows")));
        }
        let columns = Arc::clone(&self.columns);
        while let Some(column) = columns.get(row.values.len()) {
            let index = row.values.len();
            let bit =
                |bits: &Vec<u8>| bits.get(index / 8).is_none_or(|b| b >> (index % 8) & 1 == 1);
            let value = if self.changed.as_ref().is_none_or(bit) {
                if row.value.is_none() {
                    row.value = Some(self.value(column, true, input)?);
                    input.mark();
                }
                if matches!(column.oracle_type, OracleType::Long | OracleType::LongRaw) {
                    // Its indicator and a code.
                    input.skip_numbers(2)?;
                }
                row.value.take().unwrap_or(Value::Null)
            } else {
                let before = self.rows.last().or(self.before.as_ref());
                let before = before.and_then(|row| row.values.get(index));
                before.cloned().ok_or_else(|| {
                    Error::Protocol("a value like one in the row before the first".to_owned())
                })?
            };
            row.values.push(value);
            input.mark();
        }
        self.changed = None;
        self.rows.push(Row { columns, values: std::mem::take(&mut row.values) });
        Ok(())
    }

    fn output_values(&mut self, row: &mut PartialRow, input: &mut Input) -> Result<()> {
        let (places, returning) = match &self.asked {
            Asked::Returned(places) => (places.clone(), true),
            Asked::Filled { places, .. } => (places.clone(), false),
            _ => return Ok(()),
        };
        while let Some(place) = places.get(row.values.len()) {
            let place_index = row.values.len();
            let mut left = match row.left {
                Some(left) => left,
                None if returning => input.size()?,
                None => 1,
            };
            row.left = Some(left);
            input.mark();
            while left > 0 {
                if row.value.is_none() {
                    row.value = Some(self.value(place, false, input)?);
                    input.mark();
                }
                let size = input.signed()?;
                input.mark();
                let value = row.value.take().unwrap_or(Value::Null);
                if size > 0 {
                    let most = place.size;
                    let message = format!("a value of {size} bytes doesn't fit in {most} bytes");
                    return Err(Error::Data(message));
                }
                // This is how a Boolean says that it is NULL.
                let value = if size < 0 { Value::Null } else { value };
                self.outputs[place_index].push(value);
                left -= 1;
                row.left = Some(left);
            }
            row.left = None;
            row.values.push(Value::Null);
        }
        Ok(())
    }

    /// Reads one value of a column, or of a place that was filled.
    fn value(&mut self, column: &ColumnInfo, fetches: bool, input: &mut Input) -> Result<Value> {
        use OracleType::*;

        let ty = column.oracle_type;
        if ty.is_lob() {
            return self.lob_value(column, input);
        }
        if column.size == 0 && !matches!(ty, Long | LongRaw) {
            return Ok(Value::Null);
        }
        if ty == Rowid && fetches {
            return rowid(input);
        }
        let bytes = self.long_bytes(input)?;
        match bytes {
            None => Ok(Value::Null),
            // Taken as it is, as it may be large.
            Some(bytes) if matches!(ty, Raw | LongRaw) => Ok(Value::Bytes(bytes)),
            Some(bytes) if ty.is_text() && !column.national => text(bytes).map(Value::String),
            Some(bytes) => decode(column, &bytes, &self.caps),
        }
    }

    /// Reads or goes on with bytes that may be many.
    fn long_bytes(&mut self, input: &mut Input) -> Result<Option<Vec<u8>>> {
        if self.long.is_none() {
            match input.length()? {
                None => return Ok(None),
                Some(Length::Bytes(length)) => return Ok(Some(input.take(length)?.to_vec())),
                Some(Length::Chunked) => {
                    self.long = Some(Vec::new());
                    input.mark();
                }
            }
        }
        self.chunks(input)
    }

    /// Reads or goes on with a LOB: its first part, if that was asked for, and a locator, which
    /// stands for all of it.
    fn lob_value(&mut self, column: &ColumnInfo, input: &mut Input) -> Result<Value> {
        let ty = column.oracle_type;
        let mut lob = match self.lob.take() {
            Some(lob) => lob,
            None => {
                if input.size()? == 0 {
                    return Ok(Value::Null);
                }
                let size = input.number()?;
                input.skip_numbers(1)?;
                let mut is_utf16 = false;
                if ty == OracleType::Clob && column.size > 0 {
                    const UTF16: u64 = 2000;
                    let charset = if input.u8()? > 0 { input.number()? } else { 0 };
                    let national = input.u8()? == 2;
                    is_utf16 = charset == UTF16 || national && self.caps.national_utf16;
                }
                input.mark();
                PartialLob { size, is_utf16, data: None }
            }
        };
        if lob.data.is_none() {
            lob.data = if column.size == 0 {
                Some(Vec::new())
            } else {
                match self.long_bytes(input) {
                    Ok(data) => Some(data.unwrap_or_default()),
                    Err(e) => {
                        self.lob = Some(lob);
                        return Err(e);
                    }
                }
            };
            input.mark();
        }
        let locator = match input.bytes() {
            Ok(locator) => locator.unwrap_or_default().into(),
            Err(e) => {
                self.lob = Some(lob);
                return Err(e);
            }
        };
        let PartialLob { size, is_utf16, data } = lob;
        let data = data.unwrap_or_default();
        let whole = |length: usize| column.size > 0 && length as u64 == size;
        match ty {
            OracleType::Json => return oson::to_text(&data).map(Value::String),
            OracleType::Blob if whole(data.len()) => return Ok(Value::Bytes(data)),
            OracleType::Clob if is_utf16 && whole(data.len() / 2) => {
                return utf16(&data).map(Value::String);
            }
            OracleType::Clob if !is_utf16 && column.size > 0 => {
                let text = text(data)?;
                if whole(text.chars().count()) {
                    return Ok(Value::String(text));
                }
            }
            _ => {}
        }
        Ok(Value::Lob(Lob { locator, ty, size }))
    }

    fn error(&self, input: &mut Input) -> Result<End> {
        let status = input.number()?;
        // The number of the call, the row, the error in its short form, and two of a batch.
        input.skip_numbers(5)?;
        let cursor = input.number()? as u16;
        let position = input.signed()?;
        // The type of the statement, and flags.
        input.skip(5)?;
        let compilation_errors = input.u8()? & 0x20 != 0;
        // The last row that was changed.
        input.skip_numbers(2)?;
        input.skip(1)?;
        input.skip_numbers(2)?;
        // An error of the system, the numbers of the statement and the call, and padding.
        input.skip_numbers(1)?;
        input.skip(2)?;
        input.skip_numbers(1)?;
        let worked = input.size()?;
        input.sized_bytes()?;
        // Errors of a batch that goes on after them, which is never asked for.
        for _ in 0..3 {
            if input.size()? > 0 {
                return Err(Error::Protocol("a list of errors".to_owned()));
            }
        }
        let code = input.number()? as u32;
        let rows = input.number()?;
        if self.caps.since_20() {
            input.skip_numbers(2)?;
        }
        let message = if code == 0 { None } else { input.bytes()? };
        let error = (code != 0).then(|| OracleError {
            code,
            message: message
                .map(|bytes| String::from_utf8_lossy(&bytes).trim_end().to_owned())
                .unwrap_or_else(|| format!("ORA-{code:05}")),
            position: usize::try_from(position).ok(),
            worked,
            rows_affected: rows,
        });
        Ok(End { error, cursor, rows, in_transaction: in_transaction(status), compilation_errors })
    }
}

fn in_transaction(status: u64) -> bool {
    status & 2 != 0
}

/// Things the server tells without being asked.
fn server_piggyback(input: &mut Input) -> Result<()> {
    let pairs = |count: usize, input: &mut Input| {
        (0..count).try_for_each(|_| {
            input.sized_bytes()?;
            input.sized_bytes()?;
            input.skip_numbers(1)
        })
    };
    match input.u8()? {
        // A query cache isn't valid any more, and an event for tracing.
        1 | 3 => {}
        // The process of a shared server.
        2 => {
            input.sized_bytes()?;
        }
        // The session changed.
        4 => {
            input.skip_numbers(1)?;
            input.skip(1)?;
            let count = input.size()?;
            if count > 0 {
                input.skip(1)?;
                pairs(count, input)?;
            }
            input.skip_numbers(3)?;
        }
        5 => {
            input.skip_numbers(1)?;
            input.skip(1)?;
            let count = input.size()?;
            input.skip(1)?;
            pairs(count, input)?;
            input.skip_numbers(1)?;
        }
        // The name of a transaction, for asking later whether it was saved.
        7 => {
            input.sized_bytes()?;
        }
        8 => {
            input.skip_numbers(1)?;
            input.skip(1)?;
            input.skip_numbers(2)?;
            input.skip(1)?;
            input.sized_bytes()?;
        }
        9 => {
            input.skip_numbers(1)?;
            input.skip(1)?;
        }
        other => return Err(Error::Protocol(format!("a piggyback of type {other}"))),
    }
    Ok(())
}

fn describe(input: &mut Input, caps: &Capabilities) -> Result<Vec<ColumnInfo>> {
    input.skip_numbers(1)?;
    let count = input.size()?;
    if count > 0 {
        input.skip(1)?;
    }
    let mut columns = Vec::new();
    for _ in 0..count {
        columns.push(column(input, caps)?);
    }
    // The date, flags and a key for a cache.
    input.sized_bytes()?;
    input.skip_numbers(4)?;
    input.sized_bytes()?;
    Ok(columns)
}

fn column(input: &mut Input, caps: &Capabilities) -> Result<ColumnInfo> {
    let number = input.u8()?;
    input.skip(1)?;
    let (precision, scale) = (input.u8()? as i8, input.u8()? as i8);
    let size = input.number()? as u32;
    input.skip_numbers(2)?;
    let object = input.sized_bytes()?;
    input.skip_numbers(2)?;
    let national = input.u8()? == 2;
    input.skip_numbers(1)?;
    if caps.since_12_2() {
        input.skip_numbers(1)?;
    }
    let nullable = input.u8()? != 0;
    input.skip(1)?;
    let name = input.sized_text()?;
    // The schema and name of an object type.
    let schema = input.sized_text()?;
    let type_name = input.sized_text()?;
    input.skip_numbers(2)?;
    if caps.domains() {
        input.sized_bytes()?;
        input.sized_bytes()?;
    }
    if caps.annotations() && input.number()? > 0 {
        input.skip(1)?;
        let count = input.size()?;
        input.skip(1)?;
        for _ in 0..count {
            input.sized_bytes()?;
            input.sized_bytes()?;
            input.skip_numbers(1)?;
        }
        input.skip_numbers(1)?;
    }
    if caps.vectors() {
        input.skip_numbers(1)?;
        input.skip(2)?;
    }
    let oracle_type = OracleType::from_number(number).ok_or_else(|| {
        let ty = match number {
            _ if object.is_some() && !type_name.is_empty() => format!("{schema}.{type_name}"),
            102 => "REF CURSOR".to_owned(),
            114 => "BFILE".to_owned(),
            127 => "VECTOR".to_owned(),
            // Also the `ROWID` of a table that is organized as an index.
            208 => "UROWID".to_owned(),
            other => format!("number {other}"),
        };
        let message = format!(
            "column {name}: the type {ty} can't be read; convert it in SQL, for example to text"
        );
        Error::Data(message)
    })?;
    Ok(ColumnInfo { name, oracle_type, precision, scale, nullable, size, national })
}

fn decode(column: &ColumnInfo, bytes: &[u8], caps: &Capabilities) -> Result<Value> {
    use OracleType::{
        BinaryDouble, BinaryFloat, BinaryInteger, Blob, Boolean, Char, Clob, Date, IntervalDs,
        IntervalYm, Json, Long, LongRaw, Raw, Rowid, Timestamp, TimestampLtz, TimestampTz, Varchar,
    };

    Ok(match column.oracle_type {
        Varchar | Char | Long | Rowid | Clob => {
            if column.national && caps.national_utf16 {
                return utf16(bytes).map(Value::String);
            }
            Value::String(text(bytes.to_vec())?)
        }
        Raw | LongRaw | Blob => Value::Bytes(bytes.to_vec()),
        OracleType::Number | BinaryInteger => Value::Number(Number::from_bytes(bytes)?),
        BinaryDouble | BinaryFloat => Value::Float(read_float(bytes)?),
        Date => Value::Date(DateTime::from_bytes(bytes, false)?),
        Timestamp => Value::Timestamp(DateTime::from_bytes(bytes, false)?),
        TimestampTz | TimestampLtz => Value::Timestamp(DateTime::from_bytes(bytes, true)?),
        Boolean => Value::Boolean(bytes.last() == Some(&1)),
        Json => return Err(Error::Protocol("JSON without a locator".to_owned())),
        IntervalYm => Value::String(months(sized(bytes)?)),
        IntervalDs => Value::Interval(Interval::from_bytes(sized(bytes)?)),
    })
}

fn sized<const N: usize>(bytes: &[u8]) -> Result<[u8; N]> {
    bytes.try_into().map_err(|_| Error::Data(format!("{bytes:?} isn't an interval")))
}

pub fn utf16(bytes: &[u8]) -> Result<String> {
    let (units, rest) = bytes.as_chunks();
    let units = units.iter().map(|unit| u16::from_be_bytes(*unit));
    let text: Result<String, _> = char::decode_utf16(units).collect();
    let bad = || Error::Data("a text isn't UTF-16".to_owned());
    text.ok().filter(|_| rest.is_empty()).ok_or_else(bad)
}

/// As Oracle writes it: `+01-02`.
fn months(bytes: [u8; 5]) -> String {
    let [a, b, c, d, months] = bytes;
    let years = i64::from(u32::from_be_bytes([a, b, c, d])) - 0x8000_0000;
    let months = years * 12 + i64::from(months) - 60;
    let sign = if months < 0 { '-' } else { '+' };
    format!("{sign}{:02}-{:02}", months.abs() / 12, months.abs() % 12)
}

/// A row's address, in the 18 letters that Oracle writes it with.
fn rowid(input: &mut Input) -> Result<Value> {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if input.length()?.is_none() {
        return Ok(Value::Null);
    }
    let object = input.number()?;
    let file = input.number()?;
    input.skip(1)?;
    let block = input.number()?;
    let slot = input.number()?;
    let mut text = String::with_capacity(18);
    for (number, length) in [(object, 6), (file, 3), (block, 6), (slot, 3)] {
        for i in (0..length).rev() {
            text.push(LETTERS[(number >> (6 * i) & 63) as usize].into());
        }
    }
    Ok(Value::String(text))
}
