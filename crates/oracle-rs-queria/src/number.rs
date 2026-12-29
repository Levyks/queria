use std::fmt;
use std::str::FromStr;

use crate::error::Error;

/// A `NUMBER`, exactly as the database has it: up to 40 digits, and an exponent.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Number {
    /// The exponent, and then the digits in pairs. Both are changed for a negative number,
    /// so that the bytes sort as the numbers do.
    bytes: [u8; Number::MOST],
    length: u8,
}

/// The parts of a number: its value is the sum of `pairs[i] * 100^(exponent - i)`.
struct Parts<'a> {
    negative: bool,
    exponent: i32,
    pairs: &'a [u8],
}

impl Parts<'_> {
    fn pair(&self, index: usize) -> u8 {
        let byte = self.pairs[index];
        if self.negative { 101 - byte } else { byte - 1 }
    }
}

impl Number {
    const MOST: usize = 22;
    const ZERO: u8 = 128;
    /// Ends most negative numbers, so that they sort before the ones with more digits.
    const END: u8 = 102;

    /// Reads it from the bytes the database keeps.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let bad = || Error::Data(format!("{bytes:?} isn't a number"));
        let digits = match bytes {
            [Self::ZERO] => return Ok(Self::build(bytes)),
            [first, digits @ ..] if !digits.is_empty() && bytes.len() <= Self::MOST => {
                if *first < Self::ZERO && digits.last() == Some(&Self::END) {
                    &digits[..digits.len() - 1]
                } else {
                    digits
                }
            }
            // Infinity, which only very old programs could store, and nothing at all.
            _ => return Err(bad()),
        };
        let range = if bytes[0] < Self::ZERO { 2..=101 } else { 1..=100 };
        if digits.iter().all(|b| range.contains(b)) { Ok(Self::build(bytes)) } else { Err(bad()) }
    }

    fn build(all: &[u8]) -> Self {
        let mut bytes = [0; Self::MOST];
        bytes[..all.len()].copy_from_slice(all);
        Number { bytes, length: all.len() as u8 }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length.into()]
    }

    fn parts(&self) -> Parts<'_> {
        let bytes = self.as_bytes();
        let negative = bytes[0] < Self::ZERO;
        let first = if negative { !bytes[0] } else { bytes[0] };
        let mut pairs = &bytes[1..];
        if negative && pairs.last() == Some(&Self::END) {
            pairs = &pairs[..pairs.len() - 1];
        }
        Parts { negative, exponent: i32::from(first) - 193, pairs }
    }

    /// The number, if it is whole and fits.
    pub fn to_i64(&self) -> Option<i64> {
        self.to_i128()?.try_into().ok()
    }

    pub fn to_i128(&self) -> Option<i128> {
        let parts = self.parts();
        if parts.pairs.is_empty() {
            return Some(0);
        }
        let places = usize::try_from(parts.exponent + 1).ok()?;
        if parts.pairs.len() > places || places > 19 {
            return None;
        }
        let pair = |i| if i < parts.pairs.len() { i128::from(parts.pair(i)) } else { 0 };
        let number = (0..places).fold(0, |sum, i| sum * 100 + pair(i));
        Some(if parts.negative { -number } else { number })
    }

    /// The nearest number of this type.
    pub fn to_f64(&self) -> f64 {
        self.to_string().parse().expect("it is written like a number")
    }

    /// `digits` has one digit in each byte, and the first belongs to `10^(point - 1)`.
    fn from_digits(negative: bool, digits: &[u8], point: i32) -> Option<Self> {
        let first = digits.iter().position(|d| *d != 0);
        let Some(first) = first else { return Some(Self::build(&[Self::ZERO])) };
        let last = digits.iter().rposition(|d| *d != 0)?;
        let digits = &digits[first..=last];
        let mut point = point - first as i32;
        // The pairs start at the point, so the first one may need a zero in front.
        let odd = point.rem_euclid(2) == 1;
        point += i32::from(odd);
        let digit = |i: usize| match i.checked_sub(odd.into()) {
            Some(i) => digits.get(i).copied().unwrap_or(0),
            None => 0,
        };
        let pairs = (digits.len() + usize::from(odd)).div_ceil(2);
        let exponent = u8::try_from(point / 2 + 192).ok().filter(|e| *e >= Self::ZERO)?;
        if pairs > 20 {
            return None;
        }
        let mut bytes = vec![if negative { !exponent } else { exponent }];
        bytes.extend((0..pairs).map(|i| {
            let pair = digit(2 * i) * 10 + digit(2 * i + 1);
            if negative { 101 - pair } else { pair + 1 }
        }));
        if negative && pairs < 20 {
            bytes.push(Self::END);
        }
        Some(Self::build(&bytes))
    }
}

macro_rules! whole {
    ($($t:ty)*) => { $(
        impl From<$t> for Number {
            fn from(value: $t) -> Self {
                let mut rest = i128::from(value).unsigned_abs();
                let mut digits = [0; 39];
                let mut first = digits.len();
                while rest > 0 {
                    first -= 1;
                    digits[first] = (rest % 10) as u8;
                    rest /= 10;
                }
                let digits = &digits[first..];
                Number::from_digits(i128::from(value) < 0, digits, digits.len() as i32)
                    .expect("40 digits are enough")
            }
        }
    )* };
}
whole!(i32 u32 i64 u64);

/// `-12.50`, `1e-7` and so on. More than 40 digits, which would be rounded, are an error.
impl FromStr for Number {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let bad = || Error::Data(format!("`{text}` isn't a number that Oracle can hold"));
        let (negative, rest) = match text.as_bytes() {
            [b'-', rest @ ..] => (true, rest),
            [b'+', rest @ ..] => (false, rest),
            rest => (false, rest),
        };
        let mantissa = rest.iter().position(|b| matches!(b, b'e' | b'E')).unwrap_or(rest.len());
        let (mantissa, exponent) = rest.split_at(mantissa);
        let exponent: i32 = match exponent {
            [] => 0,
            [_, number @ ..] => {
                let number = std::str::from_utf8(number).ok().and_then(|n| n.parse().ok());
                number.filter(|n: &i32| n.unsigned_abs() < 1000).ok_or_else(bad)?
            }
        };
        let mut digits = Vec::with_capacity(mantissa.len());
        let mut point = None;
        for byte in mantissa {
            match byte {
                b'0'..=b'9' => digits.push(byte - b'0'),
                b'.' if point.is_none() => point = Some(digits.len()),
                _ => return Err(bad()),
            }
        }
        if digits.is_empty() || digits.len() > 1000 {
            return Err(bad());
        }
        let point = point.unwrap_or(digits.len()) as i32;
        Number::from_digits(negative, &digits, point + exponent).ok_or_else(bad)
    }
}

/// Without an exponent, however large or small it is.
impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write as _;

        let parts = self.parts();
        if parts.pairs.is_empty() {
            return f.write_str("0");
        }
        let mut text = String::with_capacity(48);
        text.push_str(if parts.negative { "-" } else { "" });
        let places = parts.exponent + 1;
        for i in 0..places.max(0) as usize {
            let pair = if i < parts.pairs.len() { parts.pair(i) } else { 0 };
            if i == 0 { write!(text, "{pair}")? } else { write!(text, "{pair:02}")? }
        }
        if places <= 0 {
            text.push('0');
        }
        if parts.pairs.len() as i32 > places {
            text.push('.');
            (places..0).for_each(|_| text.push_str("00"));
            for i in places.max(0) as usize..parts.pairs.len() {
                write!(text, "{:02}", parts.pair(i))?;
            }
            text.truncate(text.trim_end_matches('0').len());
        }
        f.write_str(&text)
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_the_database_writes_them() {
        // From `DUMP`.
        for (text, bytes) in [
            ("0", &[128][..]),
            ("1", &[193, 2]),
            ("5", &[193, 6]),
            ("123", &[194, 2, 24]),
            ("100", &[194, 2]),
            ("123456", &[195, 13, 35, 57]),
            ("0.05", &[192, 6]),
            ("0.5", &[192, 51]),
            ("0.001", &[191, 11]),
            ("1.5", &[193, 2, 51]),
            ("-1", &[62, 100, 102]),
            ("-123.45", &[61, 100, 78, 56, 102]),
            ("-0.05", &[63, 96, 102]),
        ] {
            let number: Number = text.parse().unwrap();
            assert_eq!(number.as_bytes(), bytes, "{text}");
            assert_eq!(Number::from_bytes(bytes).unwrap().to_string(), text);
        }
    }

    #[test]
    fn back_and_forth() {
        let long = "1234567890123456789012345678901234567890";
        for text in [
            long,
            "-99999999999999999999999999999999999999",
            "0.0000000000000000000000000000000000001",
            "-0.1",
            "10.01",
            "0.00012",
            "9223372036854775807",
            "-9223372036854775808",
            "18446744073709551615",
        ] {
            let number: Number = text.parse().unwrap();
            let back = Number::from_bytes(number.as_bytes()).unwrap();
            assert_eq!(back.to_string(), text);
            assert_eq!(back.to_i64(), text.parse().ok(), "{text}");
        }
        let large: Number = "1e125".parse().unwrap();
        assert_eq!(large.to_string(), format!("1{}", "0".repeat(125)));
        assert_eq!(large.to_f64(), 1e125);
        assert_eq!("1e-130".parse::<Number>().unwrap().to_f64(), 1e-130);
        assert_eq!("-12.50".parse::<Number>().unwrap().to_string(), "-12.5");
        assert_eq!("000.0".parse::<Number>().unwrap(), Number::from(0));
        for number in [0, 1, -1, 100, 10_000, i64::MAX, i64::MIN] {
            assert_eq!(Number::from(number).to_i64(), Some(number));
            assert_eq!(Number::from(number), number.to_string().parse().unwrap());
        }
        assert_eq!(Number::from(u64::MAX).to_i128(), Some(u64::MAX.into()));
        assert_eq!("0.5".parse::<Number>().unwrap().to_i64(), None);
    }

    #[test]
    fn what_no_number_can_hold() {
        let long = format!("1.{}1", "0".repeat(45));
        for text in
            ["", "-", ".", "1.2.3", "abc", "1e", "1e200", "1e-2147483648", "NaN", " 1", &long]
        {
            assert!(text.parse::<Number>().is_err(), "{text}");
        }
        for bytes in [&[][..], &[0], &[255, 101], &[193, 0], &[193, 200], &[62, 1, 102]] {
            assert!(Number::from_bytes(bytes).is_err(), "{bytes:?}");
        }
    }
}
