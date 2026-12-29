//! Parsing literals of the command language.

use std::str::FromStr;

use super::{Date, Guid, Time, Value};
use crate::script::Diagnostic;

/// The error for the text of a literal that does not have the form of its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidLiteral;

impl From<InvalidLiteral> for Diagnostic {
    fn from(_: InvalidLiteral) -> Self {
        Self::invalid_text()
    }
}

pub fn parse_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
        .collect()
}

/// UTF-16 code units, separated by spaces.
pub fn parse_wide(text: &str) -> Option<Vec<u16>> {
    text.split_whitespace()
        .map(|unit| u16::from_str_radix(unit, 16).ok())
        .collect()
}

/// Parses numbers with a separator between them.
fn parse_fields<T: FromStr, const N: usize>(text: &str, separator: char) -> Result<[T; N], InvalidLiteral> {
    let fields: Result<Vec<T>, _> = text.split(separator).map(str::parse).collect();
    fields
        .ok()
        .and_then(|fields| fields.try_into().ok())
        .ok_or(InvalidLiteral)
}

impl FromStr for Date {
    type Err = InvalidLiteral;

    fn from_str(text: &str) -> Result<Self, InvalidLiteral> {
        let (negative, digits) = text.strip_prefix('-').map_or((false, text), |rest| (true, rest));
        let (year, rest) = digits.split_once('-').ok_or(InvalidLiteral)?;
        let year: i16 = year.parse().map_err(|_| InvalidLiteral)?;
        let [month, day] = parse_fields(rest, '-')?;
        Ok(Self {
            year: if negative { -year } else { year },
            month,
            day,
        })
    }
}

impl FromStr for Time {
    type Err = InvalidLiteral;

    fn from_str(text: &str) -> Result<Self, InvalidLiteral> {
        let (clock, fraction) = text.split_once('.').unwrap_or((text, "0"));
        if fraction.is_empty() || fraction.len() > 9 {
            return Err(InvalidLiteral);
        }

        let [hour, minute, second] = parse_fields(clock, ':')?;
        Ok(Self {
            hour,
            minute,
            second,
            nanos: format!("{fraction:0<9}").parse().map_err(|_| InvalidLiteral)?,
        })
    }
}

impl FromStr for Guid {
    type Err = InvalidLiteral;

    fn from_str(text: &str) -> Result<Self, InvalidLiteral> {
        let bytes = parse_hex(&text.replace('-', "")).ok_or(InvalidLiteral)?;
        bytes.try_into().map(Self).map_err(|_| InvalidLiteral)
    }
}

/// `date time[ ±hh:mm]`
pub fn parse_timestamp(text: &str) -> Option<Value> {
    let mut parts = text.split(' ');
    let date = parts.next()?.parse().ok()?;
    let time = parts.next()?.parse().ok()?;
    let value = match parts.next() {
        None => Value::Timestamp(date, time),
        Some(offset) => {
            let (sign, clock) = match offset.split_at_checked(1)? {
                ("+", clock) => (1, clock),
                ("-", clock) => (-1, clock),
                _ => return None,
            };
            let (hours, minutes) = clock.split_once(':')?;
            let minutes = hours.parse::<i16>().ok()?.checked_mul(60)? + minutes.parse::<i16>().ok()?;
            Value::TimestampOffset(date, time, sign * minutes)
        }
    };
    parts.next().is_none().then_some(value)
}

/// A decimal number split into its parts, leading zeros removed.
#[derive(Debug, PartialEq, Eq)]
pub struct Decimal {
    pub negative: bool,
    digits: String,
    pub scale: i64,
}

impl FromStr for Decimal {
    type Err = InvalidLiteral;

    fn from_str(text: &str) -> Result<Self, InvalidLiteral> {
        let text = text.trim();
        let (negative, text) = text.strip_prefix('-').map_or((false, text), |rest| (true, rest));
        let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
        let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = format!("{integer}{fraction}");
        if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
            return Err(InvalidLiteral);
        }

        let exponent: i16 = exponent.parse().map_err(|_| InvalidLiteral)?;
        let fraction_digits = i64::try_from(fraction.len()).map_err(|_| InvalidLiteral)?;
        Ok(Self {
            negative,
            digits: digits.trim_start_matches('0').to_owned(),
            scale: fraction_digits - i64::from(exponent),
        })
    }
}

impl Decimal {
    /// The unscaled value at another scale, and whether that dropped digits.
    pub fn rescale(&self, scale: i64) -> Option<(u128, bool)> {
        let mut digits = self.digits.clone();
        let mut truncated = false;
        if scale >= self.scale {
            digits.extend(std::iter::repeat_n('0', usize::try_from(scale - self.scale).ok()?));
        } else {
            let extra = usize::try_from(self.scale - scale).ok()?;
            let dropped = digits.split_off(digits.len().saturating_sub(extra));
            truncated = dropped.contains(|digit| digit != '0');
        }

        let digits = digits.trim_start_matches('0');
        if digits.is_empty() {
            return Some((0, truncated));
        }
        digits.parse().ok().map(|unscaled| (unscaled, truncated))
    }
}
