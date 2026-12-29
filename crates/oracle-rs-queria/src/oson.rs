//! Oracle's binary form of JSON, from which text is made. Numbers keep every digit.

use std::cell::Cell;
use std::fmt::Write as _;

use crate::buffer::{Input, text};
use crate::date::DateTime;
use crate::error::{Error, Result};
use crate::number::Number;
use crate::request::read_float;

/// Values deeper than this could use up the stack, and `serde` refuses them too.
const DEEPEST: u32 = 128;

fn bad(what: impl std::fmt::Display) -> Error {
    Error::Data(format!("JSON in an unknown form: {what}"))
}

struct Document<'a> {
    names: Vec<String>,
    /// The values, which refer to each other by their places in here.
    tree: &'a [u8],
    /// How many bytes the number of a name has.
    id_size: usize,
    /// Places count from the object or list that has them.
    relative: bool,
    /// How many bytes of the values may still be read. Each belongs to one value, so nothing is
    /// read twice, unless somebody made a document that grows without end.
    left: Cell<usize>,
    /// The longest text that can come out of it, as names are repeated.
    most: usize,
}

pub fn to_text(data: &[u8]) -> Result<String> {
    // All of it is here, so nothing more can arrive.
    read(data).map_err(|e| if let Error::Incomplete = e { bad("it ends early") } else { e })
}

fn read(data: &[u8]) -> Result<String> {
    const RELATIVE: u16 = 0x1;
    const ID_U32: u16 = 0x8;
    const SCALAR: u16 = 0x10;
    const ID_U16: u16 = 0x400;
    const NAMES_U32: u16 = 0x800;
    const TREE_U32: u16 = 0x1000;
    const LONG_NAMES_U16: u16 = 0x100;

    let mut input = Input::new(data.to_vec());
    let input = &mut input;
    let version = match input.take(4)? {
        [0xff, b'J', b'Z', version @ (1 | 3)] => *version,
        other => return Err(bad(format!("it starts with {other:?}"))),
    };
    let flags = input.u16()?;
    let has = |flag: u16| flags & flag != 0;
    let size = |wide: bool, input: &mut Input| -> Result<usize> {
        Ok(if wide { input.u32()? as usize } else { input.u16()?.into() })
    };
    let mut document = Document {
        names: Vec::new(),
        tree: &[],
        id_size: 1,
        relative: false,
        left: Cell::new(data.len()),
        // A member takes three bytes, and its name has up to 255.
        most: data.len().saturating_mul(256).min(1 << 30),
    };
    if !has(SCALAR) {
        document.relative = has(RELATIVE);
        let count = if has(ID_U32) {
            document.id_size = 4;
            input.u32()? as usize
        } else if has(ID_U16) {
            document.id_size = 2;
            input.u16()?.into()
        } else {
            input.u8()?.into()
        };
        let names_size = size(has(NAMES_U32), input)?;
        let (mut long_count, mut long_size, mut long_wide) = (0, 0, false);
        if version == 3 {
            long_wide = input.u16()? & LONG_NAMES_U16 == 0;
            (long_count, long_size) = (input.u32()? as usize, input.u32()? as usize);
        }
        size(has(TREE_U32), input)?;
        // How many small values there are.
        input.skip(2)?;
        document.names = names(input, count, 1, has(NAMES_U32), names_size)?;
        document.names.extend(names(input, long_count, 2, long_wide, long_size)?);
    } else {
        size(has(TREE_U32), input)?;
    }
    document.tree = &data[data.len() - input.left()..];
    let mut out = String::with_capacity(data.len());
    document.value(0, &mut out, 0)?;
    Ok(out)
}

/// The names of members. In front are hashes of them, as long as `length_size`, and where each
/// starts.
fn names(
    input: &mut Input,
    count: usize,
    length_size: usize,
    wide: bool,
    size: usize,
) -> Result<Vec<String>> {
    input.skip(count.checked_mul(length_size).ok_or(Error::Incomplete)?)?;
    let starts = (0..count)
        .map(|_| Ok(if wide { input.u32()? as usize } else { usize::from(input.u16()?) }));
    let starts = starts.collect::<Result<Vec<_>>>()?;
    let all = input.take(size)?;
    let names = starts.into_iter().map(|start| {
        let mut name = Input::new(all.get(start..).unwrap_or_default().to_vec());
        let length = if length_size == 1 { name.u8()?.into() } else { usize::from(name.u16()?) };
        text(name.take(length)?.to_vec())
    });
    names.collect()
}

/// A place in the tree.
struct At<'a> {
    tree: &'a [u8],
    at: usize,
}

impl<'a> At<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(count);
        let bytes = end.and_then(|end| self.tree.get(self.at..end));
        let bytes = bytes.ok_or(Error::Incomplete)?;
        self.at += count;
        Ok(bytes)
    }

    fn number(&mut self, bytes: usize) -> Result<usize> {
        Ok(self.take(bytes)?.iter().fold(0, |sum, byte| sum << 8 | usize::from(*byte)))
    }
}

impl<'a> Document<'a> {
    fn value(&self, start: usize, out: &mut String, depth: u32) -> Result<()> {
        if depth > DEEPEST {
            return Err(bad("it is too deep"));
        }
        let mut at = At { tree: self.tree, at: start };
        let kind = at.number(1)? as u8;
        if kind & 0x80 != 0 {
            self.used(1, out)?;
            return self.container(kind, start, at, out, depth);
        }
        let quoted = |bytes: &[u8], out: &mut String| -> Result<()> {
            quote(&text(bytes.to_vec())?, out);
            Ok(())
        };
        let number = |bytes: &[u8], out: &mut String| -> Result<()> {
            let _ = write!(out, "{}", Number::from_bytes(bytes)?);
            Ok(())
        };
        let date = |bytes: &[u8], out: &mut String| -> Result<()> {
            let date = DateTime::from_bytes(bytes, bytes.len() == 13)?;
            let zone = if date.zone.is_some() { "Z" } else { "" };
            let text = DateTime { zone: None, ..date }.to_string();
            let _ = write!(out, "\"{}{zone}\"", text.replace(' ', "T"));
            Ok(())
        };
        match kind {
            0x00..=0x1f => quoted(at.take(kind.into())?, out)?,
            0x20..=0x2f | 0x60..=0x6f => number(at.take(usize::from(kind & 0xf) + 1)?, out)?,
            0x40..=0x5f => number(at.take(usize::from(kind & 0xf))?, out)?,
            0x30 => out.push_str("null"),
            0x31 => out.push_str("true"),
            0x32 => out.push_str("false"),
            0x33 | 0x37 | 0x38 => {
                let length = at.number(match kind {
                    0x33 => 1,
                    0x37 => 2,
                    _ => 4,
                })?;
                quoted(at.take(length)?, out)?;
            }
            0x34 | 0x74 => {
                let length = at.number(1)?;
                number(at.take(length)?, out)?;
            }
            0x36 | 0x7f => {
                let float = read_float(at.take(if kind == 0x36 { 8 } else { 4 })?)?;
                if !float.is_finite() {
                    return Err(bad(float));
                }
                // Hundreds of zeros aren't a number for everybody who reads JSON.
                let _ = match float.abs() {
                    0.0 | 1e-5..1e16 => write!(out, "{float}"),
                    _ => write!(out, "{float:e}"),
                };
            }
            0x3c | 0x7d => date(at.take(7)?, out)?,
            0x39 => date(at.take(11)?, out)?,
            0x7c => date(at.take(13)?, out)?,
            // Bytes, which JSON's text has as hexadecimal digits.
            0x3a | 0x3b | 0x7e => {
                let length = at.number(match kind {
                    0x7e => 1,
                    0x3a => 2,
                    _ => 4,
                })?;
                let _ = write!(out, "\"{}\"", crate::crypto::hex(at.take(length)?));
            }
            other => return Err(bad(format!("a value of type {other:#x}"))),
        }
        self.used(at.at - start, out)
    }

    /// Counts what was read and written.
    fn used(&self, bytes: usize, out: &str) -> Result<()> {
        let left = self.left.get().checked_sub(bytes).filter(|_| out.len() <= self.most);
        self.left.set(left.ok_or_else(|| bad("its values are used several times"))?);
        Ok(())
    }

    fn container(
        &self,
        kind: u8,
        start: usize,
        mut at: At<'_>,
        out: &mut String,
        depth: u32,
    ) -> Result<()> {
        let is_object = kind & 0x40 == 0;
        let place_size = if kind & 0x20 == 0 { 2 } else { 4 };
        /// The size of the number of children, unless another object has it.
        fn count_size(kind: u8) -> Option<usize> {
            match kind & 0x18 {
                0x00 => Some(1),
                0x08 => Some(2),
                0x10 => Some(4),
                _ => None,
            }
        }
        // Where the numbers of the names are, and where the places of the values.
        let (count, mut ids, mut places);
        match count_size(kind) {
            Some(size) => {
                count = at.number(size)?;
                ids = at.at;
                places = if is_object { ids + self.id_size * count } else { ids };
            }
            None => {
                // It has the same names as another object, which come from there.
                let shared = at.number(place_size)?;
                places = at.at;
                let mut other = At { tree: self.tree, at: shared };
                let kind = other.number(1)? as u8;
                let size = count_size(kind).ok_or_else(|| bad("shared names of shared names"))?;
                count = other.number(size)?;
                ids = other.at;
            }
        }
        out.push(if is_object { '{' } else { '[' });
        for i in 0..count {
            out.push_str(if i > 0 { "," } else { "" });
            if is_object {
                let id = At { tree: self.tree, at: ids }.number(self.id_size)?;
                ids += self.id_size;
                let name = id.checked_sub(1).and_then(|id| self.names.get(id));
                quote(name.ok_or_else(|| bad("a member without a name"))?, out);
                out.push(':');
            }
            let place = At { tree: self.tree, at: places }.number(place_size)?;
            places += place_size;
            let place = place.checked_add(if self.relative { start } else { 0 });
            self.value(place.ok_or(Error::Incomplete)?, out, depth + 1)?;
        }
        out.push(if is_object { '}' } else { ']' });
        Ok(())
    }
}

fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_json() {
        assert!(to_text(b"{}").is_err());
        assert!(to_text(&[0xff, b'J', b'Z', 9, 0, 0]).is_err());
        let mut deep = vec![0xff, b'J', b'Z', 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for level in 1..=200_u16 {
            let [a, b] = (level * 4).to_be_bytes();
            deep.extend([0xc0, 1, a, b]);
        }
        deep.push(0x30);
        assert!(to_text(&deep).unwrap_err().to_string().contains("too deep"));
    }

    #[test]
    fn hostile() {
        let start = [0xff, b'J', b'Z', 1, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        for length in 0..start.len() {
            let error = to_text(&start[..length]).unwrap_err();
            assert!(matches!(error, Error::Data(_)), "{length}: {error:?}");
        }
        // A list that contains itself.
        let endless = [&start[..], &[0xc0, 1, 0, 0]].concat();
        assert!(to_text(&endless).unwrap_err().to_string().contains("several times"));
        // Each list has the next one twice.
        let mut doubles = start.to_vec();
        for level in 1..=100_u16 {
            let [a, b] = (level * 6).to_be_bytes();
            doubles.extend([0xc0, 2, a, b, a, b]);
        }
        doubles.push(0x30);
        assert!(to_text(&doubles).unwrap_err().to_string().contains("several times"));
    }

    #[test]
    fn quotes() {
        let mut out = String::new();
        quote("a\"\\\n\u{1}é", &mut out);
        assert_eq!(out, "\"a\\\"\\\\\\n\\u0001é\"");
    }
}
