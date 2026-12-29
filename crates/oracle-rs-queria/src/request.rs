//! Messages for the server.

use crate::buffer::Output;
use crate::capabilities::Capabilities;
use crate::error::{Error, Result};
use crate::reply::message;
use crate::statement::{Parsed, StatementKind};
use crate::value::{ColumnInfo, Declared, OracleType, Value};

/// The character set of everything this driver sends.
pub const UTF8: u32 = 873;

pub mod function {
    pub const REEXECUTE: u8 = 4;
    pub const FETCH: u8 = 5;
    pub const LOG_OFF: u8 = 9;
    pub const COMMIT: u8 = 14;
    pub const ROLLBACK: u8 = 15;
    pub const REEXECUTE_AND_FETCH: u8 = 78;
    pub const EXECUTE: u8 = 94;
    pub const LOB: u8 = 96;
    pub const CLOSE_CURSORS: u8 = 105;
    pub const LOG_IN_START: u8 = 118;
    pub const LOG_IN: u8 = 115;
    pub const PING: u8 = 147;
}

/// Starts a call.
pub fn call(out: &mut Output, caps: &Capabilities, function: u8, sequence: u8) {
    out.u8(message::FUNCTION);
    header(out, caps, function, sequence);
}

fn header(out: &mut Output, caps: &Capabilities, function: u8, sequence: u8) {
    out.u8(function);
    out.u8(sequence);
    if caps.pipelines() {
        out.number(0u32);
    }
}

/// Goes in front of another call: the statements that nobody will run again.
pub fn close_cursors(out: &mut Output, caps: &Capabilities, sequence: u8, cursors: &[u16]) {
    out.u8(message::PIGGYBACK);
    header(out, caps, function::CLOSE_CURSORS, sequence);
    out.pointer(cursors.len());
    cursors.iter().for_each(|cursor| out.number(*cursor));
}

/// A statement to run.
pub struct Execute<'a> {
    pub sql: &'a str,
    pub parsed: &'a Parsed,
    /// The number the server gave it, or 0.
    pub cursor: u16,
    pub rows: &'a [Vec<Value>],
    /// How each of the parameters is declared, in the order of `rows`.
    pub declared: &'a [Declared],
    /// The server knows these declarations from last time.
    pub known: bool,
    /// How the columns should arrive. The statement was executed already then.
    pub define: Option<&'a [ColumnInfo]>,
    pub prefetch: u32,
}

mod option {
    pub const PARSE: u32 = 0x1;
    pub const BIND: u32 = 0x8;
    pub const DEFINE: u32 = 0x10;
    pub const EXECUTE: u32 = 0x20;
    pub const FETCH: u32 = 0x40;
    pub const PLSQL_BIND: u32 = 0x400;
    pub const NOT_PLSQL: u32 = 0x8000;
}

impl Execute<'_> {
    fn is_query(&self) -> bool {
        self.parsed.kind == StatementKind::Query
    }

    fn runs(&self) -> u32 {
        if self.is_query() { self.prefetch } else { self.rows.len().max(1) as u32 }
    }

    pub fn write(&self, out: &mut Output, caps: &Capabilities, sequence: u8) -> Result<()> {
        if self.known && self.cursor != 0 && self.define.is_none() {
            return self.write_again(out, caps, sequence);
        }
        call(out, caps, function::EXECUTE, sequence);
        let parses = self.cursor == 0;
        let defines = self.define.unwrap_or_default();
        let binds = if self.define.is_some() { &[] } else { &self.parsed.binds[..] };
        let plsql = self.parsed.kind == StatementKind::PlSql;
        let mut options = if plsql { 0 } else { option::NOT_PLSQL };
        for (option, wanted) in [
            (option::PARSE, parses),
            (option::DEFINE, self.define.is_some()),
            (option::EXECUTE, self.define.is_none()),
            (option::FETCH, self.is_query() && self.prefetch > 0),
            (option::BIND, !binds.is_empty()),
            (option::PLSQL_BIND, plsql && !binds.is_empty()),
        ] {
            options |= if wanted { option } else { 0 };
        }
        const MOST_LONG: u32 = 0x7fff_ffff;

        out.number(options);
        out.number(self.cursor);
        out.pointer(if parses { self.sql.len() } else { 0 });
        // What follows is a list of pointers and sizes. Most are for things not used here.
        out.pointer(13);
        out.zeros(3);
        out.number(self.runs());
        out.number(MOST_LONG);
        out.pointer(binds.len());
        out.zeros(5);
        out.pointer(defines.len());
        out.zeros(2);
        out.u8(1);
        out.zeros(5);
        // Counts of rows for each run of a batch.
        out.zeros(3);
        if caps.since_12_2() {
            out.zeros(5);
        }
        if caps.since_12_2_1() {
            out.zeros(2);
        }
        if parses {
            out.bytes(self.sql.as_bytes());
        }
        out.number(u32::from(parses));
        out.number(if self.is_query() && parses { 0 } else { self.runs() });
        out.zeros(5);
        out.number(u32::from(self.is_query()));
        out.zeros(1);
        out.zeros(4);

        for column in defines {
            let ty = Declared { ty: column.oracle_type, size: column.size };
            let lob = if ty.ty.is_lob() { column.size } else { 0 };
            declare(out, caps, ty, column.national, lob);
        }
        for param in binds {
            declare(out, caps, self.declared[*param], false, 0);
        }
        if binds.is_empty() { Ok(()) } else { self.write_rows(out) }
    }

    /// The server still has the statement, and how its parameters were declared.
    fn write_again(&self, out: &mut Output, caps: &Capabilities, sequence: u8) -> Result<()> {
        let fetches = self.is_query() && self.prefetch > 0;
        let function = if fetches { function::REEXECUTE_AND_FETCH } else { function::REEXECUTE };
        call(out, caps, function, sequence);
        out.number(self.cursor);
        out.number(self.runs());
        out.number(if fetches { option::EXECUTE } else { 0 });
        // Whether to commit, for which there is a call of its own.
        out.number(0u32);
        self.write_rows(out)
    }

    fn write_rows(&self, out: &mut Output) -> Result<()> {
        // What `RETURNING` fills has no value to send, but what a block fills has an empty one.
        let sent = &self.parsed.binds[..self.parsed.sent];
        if sent.is_empty() {
            return Ok(());
        }
        // The longest values have to be the last ones.
        let is_long = |param: usize| {
            self.parsed.kind != StatementKind::PlSql && self.declared[param].size > 32_767
        };
        for row in self.rows {
            out.u8(message::ROW_DATA);
            for long in [false, true] {
                for param in sent.iter().filter(|param| is_long(**param) == long) {
                    write_value(out, &row[*param], self.declared[*param].ty)?;
                }
            }
        }
        Ok(())
    }
}

/// Tells the type of a parameter, or the one a column should arrive as. `with_locator` is how
/// much of a LOB comes together with its locator.
fn declare(
    out: &mut Output,
    caps: &Capabilities,
    declared: Declared,
    national: bool,
    with_locator: u32,
) {
    const HAS_INDICATOR: u8 = 1;
    const PREFETCH: u32 = 0x200_0000;
    let Declared { ty, size } = declared;
    out.u8(ty as u8);
    out.u8(HAS_INDICATOR);
    // Precision and scale.
    out.zeros(2);
    out.number(if ty.is_lob() { size.max(112) } else { size });
    out.zeros(1);
    out.number(if ty.is_lob() { PREFETCH } else { 0 });
    // The name and version of an object type.
    out.zeros(2);
    out.number(if ty.is_text() { UTF8 } else { 0 });
    out.u8(match (ty.is_text(), national) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    });
    out.number(with_locator);
    if caps.since_12_2() {
        out.zeros(1);
    }
}

fn write_value(out: &mut Output, value: &Value, ty: OracleType) -> Result<()> {
    match value {
        // It has two bytes elsewhere.
        Value::Null | Value::NullOf(_) | Value::Out(..) if ty == OracleType::Boolean => {
            out.raw(&[0xfd, 1]);
        }
        Value::Null | Value::NullOf(_) | Value::Out(..) => out.u8(0),
        Value::String(text) => out.bytes(text.as_bytes()),
        Value::Bytes(bytes) => out.bytes(bytes),
        Value::Integer(number) => out.bytes(crate::Number::from(*number).as_bytes()),
        Value::Number(number) => out.bytes(number.as_bytes()),
        Value::Float(number) => out.bytes(&float_bytes(*number)),
        Value::Boolean(true) => out.bytes(&[1, 1]),
        Value::Boolean(false) => out.bytes(&[0]),
        Value::Date(date) => {
            date.check()?;
            out.bytes(&date.date_bytes());
        }
        Value::Timestamp(date) => {
            date.check()?;
            let mut bytes = date.date_bytes().to_vec();
            bytes.extend(date.nanosecond.to_be_bytes());
            if date.zone.is_some() {
                bytes.extend(date.zone_bytes());
            }
            out.bytes(&bytes);
        }
        Value::Interval(interval) => out.bytes(&interval.to_bytes()?),
        Value::Lob(lob) => {
            out.size(lob.locator.len());
            out.bytes(&lob.locator);
        }
    }
    Ok(())
}

/// The bytes sort as the numbers do: the sign is the other way round, and negative numbers
/// have every bit changed. Oracle compares them as they are, so what is equal needs one form.
fn float_bytes(number: f64) -> [u8; 8] {
    let bits = match number {
        0.0 => 0.0_f64.to_bits(),
        n if n.is_nan() => 0x7ff8 << 48,
        n => n.to_bits(),
    };
    let bits = if bits >> 63 == 0 { bits | 1 << 63 } else { !bits };
    bits.to_be_bytes()
}

pub fn read_float(bytes: &[u8]) -> Result<f64> {
    if let Ok(bytes) = <[u8; 8]>::try_from(bytes) {
        let bits = u64::from_be_bytes(bytes);
        return Ok(f64::from_bits(if bits >> 63 == 1 { bits & !(1 << 63) } else { !bits }));
    }
    if let Ok(bytes) = <[u8; 4]>::try_from(bytes) {
        let bits = u32::from_be_bytes(bytes);
        return Ok(f32::from_bits(if bits >> 31 == 1 { bits & !(1 << 31) } else { !bits }).into());
    }
    Err(Error::Data(format!("{bytes:?} isn't a floating point number")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats() {
        assert_eq!(float_bytes(-0.0), float_bytes(0.0));
        assert_eq!(float_bytes(-f64::NAN), [0xff, 0xf8, 0, 0, 0, 0, 0, 0]);
        for number in [0.0, 1.5, -1.5, f64::MAX, f64::MIN_POSITIVE, f64::NEG_INFINITY] {
            let back = read_float(&float_bytes(number)).unwrap();
            assert_eq!(back.to_bits(), number.to_bits());
        }
        assert_eq!(read_float(&[0xbf, 0xc0, 0, 0]).unwrap(), 1.5);
        assert!(read_float(&[1]).is_err());
    }
}
