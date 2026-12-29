//! Exact conversions of DECIMAL values: unscaled integers, digits and `SQL_NUMERIC_STRUCT`.

use std::str::FromStr;

use duckdb_neo::types::DecimalValue;
use odbc_defs::*;

pub const MAX_PRECISION: u8 = 38;
/// Any number of this many digits fits an `i64`.
const MAX_I64_DIGITS: usize = 18;

/// A decimal number as it came from a data source, of any size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Number {
    pub negative: bool,
    digits: String,
    /// The number of `digits` after the decimal point.
    scale: usize,
}

/// Why a number cannot become a DECIMAL of some precision and scale without changing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Misfit {
    Precision,
    Scale,
}

impl Misfit {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Precision => "value has more digits than the column precision",
            Self::Scale => "value has more fractional digits than the column scale",
        }
    }
}

/// The error for text that is no finite decimal number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotANumber;

impl FromStr for Number {
    type Err = NotANumber;

    /// Parses a number a driver returned as text. The decimal separator is a dot or a comma; next to a dot, commas
    /// group digits. An exponent is accepted.
    fn from_str(text: &str) -> Result<Self, NotANumber> {
        let (negative, text) = split_sign(text.trim_matches(' '));

        let has_dot = text.contains('.');
        let mut separated = false;
        let mut number = Self {
            negative,
            digits: String::with_capacity(text.len()),
            scale: 0,
        };
        for (index, character) in text.char_indices() {
            match character {
                '0'..='9' => {
                    number.digits.push(character);
                    number.scale += usize::from(separated);
                }
                '.' if !separated => separated = true,
                ',' if !separated => separated = !has_dot,
                'e' | 'E' if !number.digits.is_empty() => {
                    number.shift(parse_exponent(&text[index + 1..]).ok_or(NotANumber)?);
                    break;
                }
                _ => return Err(NotANumber),
            }
        }
        if number.digits.is_empty() {
            return Err(NotANumber);
        }
        number.pad_fraction();
        Ok(number)
    }
}

impl Number {
    /// Reads a struct filled by a driver. `scale` can be negative.
    pub fn from_struct(numeric: &SQL_NUMERIC_STRUCT, scale: i32) -> Self {
        let magnitude = u128::from_le_bytes(numeric.val);
        let mut number = Self {
            negative: numeric.sign == 0 && magnitude != 0,
            digits: magnitude.to_string(),
            scale: 0,
        };
        number.shift(-i64::from(scale));
        number.pad_fraction();
        number
    }

    /// Multiplies by ten to the power of `exponent`.
    fn shift(&mut self, exponent: i64) {
        let places = exponent.unsigned_abs() as usize;
        if exponent < 0 {
            self.scale += places;
        } else if places <= self.scale {
            self.scale -= places;
        } else {
            self.digits.extend(std::iter::repeat_n('0', places - self.scale));
            self.scale = 0;
        }
    }

    fn pad_fraction(&mut self) {
        if self.digits.len() < self.scale {
            let missing = self.scale - self.digits.len();
            self.digits.insert_str(0, &"0".repeat(missing));
        }
    }

    /// The unscaled integer of this number as DECIMAL(`precision`, `scale`).
    pub fn to_unscaled(&self, precision: u8, scale: u8) -> Result<i128, Misfit> {
        let scale = usize::from(scale);
        let kept = if self.scale > scale {
            let kept = self.digits.len() - (self.scale - scale);
            if self.digits[kept..].bytes().any(|digit| digit != b'0') {
                return Err(Misfit::Scale);
            }
            kept
        } else {
            self.digits.len()
        };

        let significant = self.digits[..kept].trim_start_matches('0');
        let appended = scale.saturating_sub(self.scale);
        if significant.is_empty() {
            return Ok(0);
        }
        if significant.len() + appended > usize::from(precision) {
            return Err(Misfit::Precision);
        }

        let digits = significant.bytes().map(|digit| digit - b'0');
        let digits = digits.chain(std::iter::repeat_n(0, appended));
        // At most 38 digits, which fit an i128. Most numbers fit an i64, which is faster.
        let magnitude = if significant.len() + appended <= MAX_I64_DIGITS {
            digits.fold(0i64, |value, digit| value * 10 + i64::from(digit)).into()
        } else {
            digits.fold(0i128, |value, digit| value * 10 + i128::from(digit))
        };
        Ok(if self.negative { -magnitude } else { magnitude })
    }
}

impl std::fmt::Display for Number {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&format_digits(self.negative, &self.digits, self.scale))
    }
}

/// Splits off an optional sign. Returns whether it is a minus.
fn split_sign(text: &str) -> (bool, &str) {
    match text.strip_prefix(['-', '+']) {
        Some(rest) => (text.starts_with('-'), rest),
        None => (false, text),
    }
}

fn parse_exponent(text: &str) -> Option<i64> {
    // A number with a larger exponent fits no DECIMAL.
    const MAX_EXPONENT: i64 = 100_000;
    let (negative, digits) = split_sign(text);
    if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }

    let digits = digits.trim_start_matches('0');
    let exponent = if digits.is_empty() { 0 } else { digits.parse().ok()? };
    (exponent <= MAX_EXPONENT).then_some(if negative { -exponent } else { exponent })
}

/// Formats an unscaled number the way DuckDB casts DECIMAL to VARCHAR.
fn format_digits(negative: bool, digits: &str, scale: usize) -> String {
    let sign = if negative { "-" } else { "" };
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    let point = if scale > 0 { "." } else { "" };
    format!("{sign}{whole}{point}{fraction}")
}

/// The forms in which DECIMAL values are passed to drivers.
pub trait OdbcDecimal {
    /// The text to which DuckDB casts the value.
    fn to_text(&self) -> String;

    fn to_numeric(&self) -> SQL_NUMERIC_STRUCT;
}

impl OdbcDecimal for DecimalValue {
    fn to_text(&self) -> String {
        format_digits(
            self.value < 0,
            &self.value.unsigned_abs().to_string(),
            usize::from(self.scale),
        )
    }

    fn to_numeric(&self) -> SQL_NUMERIC_STRUCT {
        SQL_NUMERIC_STRUCT {
            precision: self.width,
            scale: self.scale as SQLSCHAR,
            sign: SQLCHAR::from(self.value >= 0),
            val: self.value.unsigned_abs().to_le_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(value: i128, width: u8, scale: u8) -> DecimalValue {
        DecimalValue { value, width, scale }
    }

    #[test]
    fn formats_like_duckdb() {
        let cases = [
            (decimal(0, 4, 0), "0"),
            (decimal(0, 4, 2), "0.00"),
            (decimal(-5, 4, 2), "-0.05"),
            (decimal(12345, 5, 2), "123.45"),
            (decimal(12, 2, 2), "0.12"),
            (
                decimal(-(10i128.pow(38) - 1), 38, 0),
                "-99999999999999999999999999999999999999",
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(value.to_text(), expected);
        }
    }

    #[test]
    fn parses_what_drivers_return() {
        let cases = [
            ("123.45", 10, 2, 12345),
            (" -0,5 ", 10, 2, -50),
            ("+1,234,567.8", 10, 1, 12_345_678),
            (".5", 10, 1, 5),
            ("5.", 10, 0, 5),
            ("1.5E-3", 10, 4, 15),
            ("1.5e+3", 10, 0, 1500),
            ("12e0", 10, 0, 12),
            ("100.000", 3, 0, 100),
            ("-0.00", 3, 2, 0),
            ("000123", 3, 0, 123),
            ("99999999999999999999999999999999999999", 38, 0, 10i128.pow(38) - 1),
            ("0E-20", 3, 0, 0),
        ];
        for (text, precision, scale, expected) in cases {
            let number = Number::from_str(text).unwrap_or_else(|_| panic!("{text}"));
            assert_eq!(number.to_unscaled(precision, scale), Ok(expected), "{text}");
        }
    }

    #[test]
    fn rejects_text_that_is_no_number() {
        for text in [
            "", " ", "-", "NaN", "Infinity", "1.2.3", "1,2,3", "e5", "1e", "1e+", "1ex", "1e100001", "1.2,3",
        ] {
            assert_eq!(Number::from_str(text), Err(NotANumber), "{text}");
        }
    }

    #[test]
    fn never_changes_a_value_to_make_it_fit() {
        let misfit = |text: &str, precision, scale| Number::from_str(text).unwrap().to_unscaled(precision, scale);
        assert_eq!(misfit("1.005", 10, 2), Err(Misfit::Scale));
        assert_eq!(misfit("1000", 3, 0), Err(Misfit::Precision));
        assert_eq!(misfit("10", 3, 2), Err(Misfit::Precision));
        assert_eq!(misfit("1e38", 38, 0), Err(Misfit::Precision));
    }

    #[test]
    fn structs_round_trip() {
        for value in [0, 1, -1, 12345, -(10i128.pow(38) - 1)] {
            let numeric = decimal(value, 38, 4).to_numeric();
            assert_eq!(Number::from_struct(&numeric, 4).to_unscaled(38, 4), Ok(value));
        }
    }

    #[test]
    fn structs_can_have_their_own_scale() {
        let numeric = decimal(15, 38, 0).to_numeric();
        assert_eq!(Number::from_struct(&numeric, 1).to_unscaled(5, 3), Ok(1500));
        assert_eq!(Number::from_struct(&numeric, -2).to_unscaled(5, 0), Ok(1500));
        assert_eq!(Number::from_struct(&numeric, 1).to_unscaled(5, 0), Err(Misfit::Scale));
        assert_eq!(Number::from_struct(&numeric, 3).to_string(), "0.015");
        assert_eq!(Number::from_struct(&numeric, -2).to_string(), "1500");
    }
}
