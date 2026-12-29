//! Values of result columns and parameters, and their conversion from and to ODBC C types.

use std::{fmt::Write as _, str::FromStr};

use odbc_defs::{
    vendor::{SQL_SS_TIME2, SQL_SS_TIMESTAMPOFFSET},
    *,
};

use crate::{names::c_type_name, script::Diagnostic};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i16,
    pub month: u16,
    pub day: u16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Time {
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub nanos: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    /// The number of the row, from 1.
    RowNumber,
    /// A decimal number, as it was written.
    Number(String),
    Text(String),
    /// UTF-16 text that does not have to be valid.
    Wide(Vec<u16>),
    Binary(Vec<u8>),
    Date(Date),
    Time(Time),
    Timestamp(Date, Time),
    /// A local timestamp and its offset from UTC in minutes.
    TimestampOffset(Date, Time, i16),
    Guid(Guid),
    /// Handed out as is, whatever scale the application asks for.
    Numeric(SQL_NUMERIC_STRUCT),
}

/// The error for the text of a literal that does not have the form of its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidLiteral;

impl From<InvalidLiteral> for Diagnostic {
    fn from(_: InvalidLiteral) -> Self {
        Self::invalid_text()
    }
}

/// A GUID in the order of its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid([u8; 16]);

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
struct Decimal {
    negative: bool,
    digits: String,
    scale: i64,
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
    fn rescale(&self, scale: i64) -> Option<(u128, bool)> {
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

/// The forms of a numeric struct.
trait NumericStruct {
    fn to_c_bytes(&self) -> Vec<u8>;

    /// The value with all digits of its scale.
    fn to_text(&self) -> String;
}

impl NumericStruct for SQL_NUMERIC_STRUCT {
    fn to_c_bytes(&self) -> Vec<u8> {
        let mut bytes = vec![self.precision, self.scale.to_ne_bytes()[0], self.sign];
        bytes.extend(self.val);
        bytes
    }

    fn to_text(&self) -> String {
        let mut digits = u128::from_le_bytes(self.val).to_string();
        match usize::try_from(self.scale) {
            Ok(0) => {}
            Ok(scale) => {
                if digits.len() <= scale {
                    digits.insert_str(0, &"0".repeat(scale + 1 - digits.len()));
                }
                digits.insert(digits.len() - scale, '.');
            }
            Err(_) => digits.push_str(&"0".repeat(usize::from(self.scale.unsigned_abs()))),
        }

        if self.sign == 0 {
            digits.insert(0, '-');
        }
        digits
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02X}");
        text
    })
}

impl std::fmt::Display for Date {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.year < 0 { "-" } else { "" };
        let year = self.year.unsigned_abs();
        write!(formatter, "{sign}{year:04}-{:02}-{:02}", self.month, self.day)
    }
}

impl std::fmt::Display for Time {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)?;
        if self.nanos != 0 {
            write!(formatter, ".{:09}", self.nanos)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for Guid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut text = hex(&self.0);
        for position in [8, 13, 18, 23] {
            text.insert(position, '-');
        }
        formatter.write_str(&text)
    }
}

impl Value {
    /// The value converted to text, `None` for NULL.
    pub fn text(&self) -> Option<String> {
        Some(match self {
            Self::Null | Self::RowNumber => return None,
            Self::Number(text) | Self::Text(text) => text.clone(),
            Self::Wide(units) => String::from_utf16_lossy(units),
            Self::Binary(bytes) => hex(bytes),
            Self::Date(date) => date.to_string(),
            Self::Time(time) => time.to_string(),
            Self::Timestamp(date, time) => format!("{date} {time}"),
            Self::TimestampOffset(date, time, offset) => {
                let sign = if *offset < 0 { '-' } else { '+' };
                let minutes = offset.unsigned_abs();
                format!("{date} {time} {sign}{:02}:{:02}", minutes / 60, minutes % 60)
            }
            Self::Guid(guid) => guid.to_string(),
            Self::Numeric(numeric) => numeric.to_text(),
        })
    }

    /// The value as a literal of the command language, for the journal.
    pub fn literal(&self) -> String {
        let prefix = match self {
            Self::Null | Self::RowNumber => return "NULL".to_owned(),
            Self::Number(_) | Self::Numeric(_) => return self.text().unwrap_or_default(),
            Self::Text(_) | Self::Wide(_) => "",
            Self::Binary(_) => "x",
            Self::Date(_) => "d",
            Self::Time(_) => "t",
            Self::Timestamp(..) | Self::TimestampOffset(..) => "ts",
            Self::Guid(_) => "g",
        };
        format!("{prefix}'{}'", self.text().unwrap_or_default().replace('\'', "''"))
    }
}

/// How a C type is written to the buffer of the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// A struct or number, whose size the buffer length does not limit.
    Fixed,
    /// Characters of this size in bytes, followed by a terminator.
    Characters(usize),
    Bytes,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub layout: Layout,
    pub warning: Option<Diagnostic>,
}

impl Encoded {
    pub const fn new(bytes: Vec<u8>, layout: Layout) -> Self {
        Self {
            bytes,
            layout,
            warning: None,
        }
    }

    fn fixed(bytes: impl Into<Vec<u8>>) -> Self {
        Self::new(bytes.into(), Layout::Fixed)
    }

    /// Adds the warning for a value that lost digits, or its time.
    fn truncated_if(self, truncated: bool) -> Self {
        Self {
            warning: truncated.then(Diagnostic::truncated_fraction),
            ..self
        }
    }
}

/// The C type and, for numbers, the scale that the application asked for.
#[derive(Debug, Clone, Copy)]
pub struct Conversion {
    pub c_type: SQLSMALLINT,
    pub sql_type: SQLSMALLINT,
    /// Precision and scale from the application row descriptor.
    pub numeric: Option<(u8, i8)>,
}

/// The C type that `SQL_C_DEFAULT` stands for.
pub fn default_c_type(sql_type: SQLSMALLINT) -> SQLSMALLINT {
    match sql_type {
        SQL_WCHAR | SQL_WVARCHAR | SQL_WLONGVARCHAR => SQL_C_WCHAR,
        SQL_BINARY | SQL_VARBINARY | SQL_LONGVARBINARY | SQL_SS_TIME2 | SQL_SS_TIMESTAMPOFFSET => SQL_C_BINARY,
        SQL_BIT => SQL_C_BIT,
        SQL_TINYINT => SQL_C_STINYINT,
        SQL_SMALLINT => SQL_C_SSHORT,
        SQL_INTEGER => SQL_C_SLONG,
        SQL_BIGINT => SQL_C_SBIGINT,
        SQL_REAL => SQL_C_FLOAT,
        SQL_FLOAT | SQL_DOUBLE => SQL_C_DOUBLE,
        SQL_TYPE_DATE => SQL_C_TYPE_DATE,
        SQL_TYPE_TIME => SQL_C_TYPE_TIME,
        SQL_TYPE_TIMESTAMP => SQL_C_TYPE_TIMESTAMP,
        SQL_GUID => SQL_C_GUID,
        _ => SQL_C_CHAR,
    }
}

impl Date {
    fn to_c_bytes(self) -> Vec<u8> {
        [
            self.year.to_ne_bytes(),
            self.month.to_ne_bytes(),
            self.day.to_ne_bytes(),
        ]
        .concat()
    }
}

impl Time {
    /// The bytes of the fields before the fraction.
    fn to_clock_bytes(self) -> Vec<u8> {
        [self.hour, self.minute, self.second].map(u16::to_ne_bytes).concat()
    }
}

fn timestamp_bytes(date: Date, time: Time) -> Vec<u8> {
    [
        date.to_c_bytes(),
        time.to_clock_bytes(),
        time.nanos.to_ne_bytes().to_vec(),
    ]
    .concat()
}

impl Guid {
    /// Swaps between the order of the text and the one of the C struct, whose first fields are numbers.
    fn swap_fields(self) -> [u8; 16] {
        let Self(mut bytes) = self;
        if cfg!(target_endian = "little") {
            bytes[0..4].reverse();
            bytes[4..6].reverse();
            bytes[6..8].reverse();
        }
        bytes
    }
}

impl Value {
    /// Converts the value, `None` for NULL.
    pub fn encode(&self, conversion: &Conversion) -> Result<Option<Encoded>, Diagnostic> {
        if *self == Self::Null {
            return Ok(None);
        }
        let unsupported = || {
            let target = c_type_name(conversion.c_type);
            Diagnostic::new(
                "07006",
                format!("[Mock] Restricted data type attribute violation, target {target}"),
            )
        };
        let encoded = match conversion.c_type {
            SQL_C_CHAR => Encoded::new(self.text().unwrap_or_default().into_bytes(), Layout::Characters(1)),
            SQL_C_WCHAR => {
                let units = match self {
                    Self::Wide(units) => units.clone(),
                    _ => self.text().unwrap_or_default().encode_utf16().collect(),
                };
                let bytes = units.into_iter().flat_map(u16::to_ne_bytes).collect();
                Encoded::new(bytes, Layout::Characters(2))
            }
            SQL_C_BINARY => {
                let bytes = self.encode_binary(conversion.sql_type).ok_or_else(unsupported)?;
                Encoded::new(bytes, Layout::Bytes)
            }
            SQL_C_NUMERIC => self.encode_numeric(conversion.numeric)?,
            SQL_C_FLOAT => {
                let number = self.float()?;
                let single = number as f32;
                if single.is_infinite() && number.is_finite() {
                    return Err(Diagnostic::out_of_range());
                }
                Encoded::fixed(single.to_ne_bytes())
            }
            SQL_C_DOUBLE => Encoded::fixed(self.float()?.to_ne_bytes()),
            SQL_C_TYPE_DATE => match self {
                Self::Date(date) => Encoded::fixed(date.to_c_bytes()),
                Self::Timestamp(date, time) | Self::TimestampOffset(date, time, _) => {
                    Encoded::fixed(date.to_c_bytes()).truncated_if(*time != Time::default())
                }
                Self::Text(text) => Encoded::fixed(text.parse::<Date>()?.to_c_bytes()),
                _ => return Err(unsupported()),
            },
            SQL_C_TYPE_TIME => match self {
                Self::Time(time) | Self::Timestamp(_, time) | Self::TimestampOffset(_, time, _) => {
                    Encoded::fixed(time.to_clock_bytes()).truncated_if(time.nanos != 0)
                }
                _ => return Err(unsupported()),
            },
            SQL_C_TYPE_TIMESTAMP => match self {
                Self::Date(date) => Encoded::fixed(timestamp_bytes(*date, Time::default())),
                Self::Timestamp(date, time) | Self::TimestampOffset(date, time, _) => {
                    Encoded::fixed(timestamp_bytes(*date, *time))
                }
                _ => return Err(unsupported()),
            },
            SQL_C_GUID => match self {
                Self::Guid(guid) => Encoded::fixed(guid.swap_fields()),
                _ => return Err(unsupported()),
            },
            _ => self.encode_integer(conversion.c_type)?.ok_or_else(unsupported)?,
        };
        Ok(Some(encoded))
    }

    fn encode_binary(&self, sql_type: SQLSMALLINT) -> Option<Vec<u8>> {
        Some(match self {
            Self::Binary(bytes) => bytes.clone(),
            Self::Text(text) => text.clone().into_bytes(),
            Self::Guid(guid) => guid.swap_fields().to_vec(),
            Self::Time(time) if sql_type == SQL_SS_TIME2 => {
                [time.to_clock_bytes(), vec![0; 2], time.nanos.to_ne_bytes().to_vec()].concat()
            }
            Self::TimestampOffset(date, time, offset) if sql_type == SQL_SS_TIMESTAMPOFFSET => {
                let mut bytes = timestamp_bytes(*date, *time);
                bytes.extend((offset / 60).to_ne_bytes());
                bytes.extend((offset % 60).to_ne_bytes());
                bytes
            }
            _ => return None,
        })
    }

    fn decimal(&self) -> Result<Decimal, Diagnostic> {
        Ok(self.text().unwrap_or_default().parse()?)
    }

    fn float(&self) -> Result<f64, Diagnostic> {
        self.text()
            .unwrap_or_default()
            .trim()
            .parse()
            .map_err(|_| Diagnostic::invalid_text())
    }

    fn encode_numeric(&self, requested: Option<(u8, i8)>) -> Result<Encoded, Diagnostic> {
        if let Self::Numeric(numeric) = self {
            return Ok(Encoded::fixed(numeric.to_c_bytes()));
        }
        let decimal = self.decimal()?;
        let (precision, scale) = match requested {
            Some(requested) => requested,
            None => (
                38,
                i8::try_from(decimal.scale.max(0)).map_err(|_| Diagnostic::out_of_range())?,
            ),
        };
        let (unscaled, truncated) = decimal.rescale(scale.into()).ok_or_else(Diagnostic::out_of_range)?;
        let numeric = SQL_NUMERIC_STRUCT {
            precision,
            scale,
            sign: u8::from(!decimal.negative),
            val: unscaled.to_le_bytes(),
        };
        Ok(Encoded::fixed(numeric.to_c_bytes()).truncated_if(truncated))
    }

    /// Converts to an integer or bit type, `None` when the C type is none.
    fn encode_integer(&self, c_type: SQLSMALLINT) -> Result<Option<Encoded>, Diagnostic> {
        fn bytes<T: TryFrom<i128>, const N: usize>(number: i128, to_bytes: fn(T) -> [u8; N]) -> Option<Vec<u8>> {
            T::try_from(number).ok().map(|number| to_bytes(number).to_vec())
        }
        let convert: fn(i128) -> Option<Vec<u8>> = match c_type {
            SQL_C_BIT => |number| matches!(number, 0 | 1).then(|| vec![u8::from(number == 1)]),
            SQL_C_TINYINT | SQL_C_STINYINT => |number| bytes(number, i8::to_ne_bytes),
            SQL_C_UTINYINT => |number| bytes(number, u8::to_ne_bytes),
            SQL_C_SHORT | SQL_C_SSHORT => |number| bytes(number, i16::to_ne_bytes),
            SQL_C_USHORT => |number| bytes(number, u16::to_ne_bytes),
            SQL_C_LONG | SQL_C_SLONG => |number| bytes(number, i32::to_ne_bytes),
            SQL_C_ULONG => |number| bytes(number, u32::to_ne_bytes),
            SQL_C_SBIGINT => |number| bytes(number, i64::to_ne_bytes),
            SQL_C_UBIGINT => |number| bytes(number, u64::to_ne_bytes),
            _ => return Ok(None),
        };
        let decimal = self.decimal()?;
        let (unscaled, truncated) = decimal.rescale(0).ok_or_else(Diagnostic::out_of_range)?;
        let magnitude = i128::try_from(unscaled).map_err(|_| Diagnostic::out_of_range())?;
        let number = if decimal.negative { -magnitude } else { magnitude };
        let encoded = Encoded::fixed(convert(number).ok_or_else(Diagnostic::out_of_range)?);
        Ok(Some(encoded.truncated_if(truncated)))
    }
}

/// The size of a C type that does not depend on the value.
pub fn fixed_size(c_type: SQLSMALLINT) -> Option<usize> {
    Some(match c_type {
        SQL_C_BIT | SQL_C_TINYINT | SQL_C_STINYINT | SQL_C_UTINYINT => 1,
        SQL_C_SHORT | SQL_C_SSHORT | SQL_C_USHORT => 2,
        SQL_C_LONG | SQL_C_SLONG | SQL_C_ULONG | SQL_C_FLOAT => 4,
        SQL_C_TYPE_DATE | SQL_C_TYPE_TIME => 6,
        SQL_C_SBIGINT | SQL_C_UBIGINT | SQL_C_DOUBLE => 8,
        SQL_C_TYPE_TIMESTAMP | SQL_C_GUID => 16,
        SQL_C_NUMERIC => 19,
        _ => return None,
    })
}

/// Reads fields of a C struct in order.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (field, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*field)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_ne_bytes)
    }

    fn i16(&mut self) -> Option<i16> {
        self.take().map(i16::from_ne_bytes)
    }

    fn date(&mut self) -> Option<Date> {
        Some(Date {
            year: self.i16()?,
            month: self.u16()?,
            day: self.u16()?,
        })
    }

    fn clock(&mut self) -> Option<Time> {
        Some(Time {
            hour: self.u16()?,
            minute: self.u16()?,
            second: self.u16()?,
            nanos: 0,
        })
    }

    fn time_with_nanos(&mut self, padding: usize) -> Option<Time> {
        let clock = self.clock()?;
        self.0 = self.0.get(padding..)?;
        let nanos = self.take().map(u32::from_ne_bytes)?;
        Some(Time { nanos, ..clock })
    }
}

impl Value {
    /// Interprets the bytes that a parameter is bound to, `None` when they are too short for the type.
    pub fn decode(bytes: &[u8], c_type: SQLSMALLINT, sql_type: SQLSMALLINT) -> Option<Self> {
        let mut fields = Fields(bytes);
        let number = match c_type {
            SQL_C_CHAR => return Some(Self::Text(String::from_utf8_lossy(bytes).into_owned())),
            SQL_C_WCHAR => {
                let units: Vec<u16> = bytes
                    .as_chunks()
                    .0
                    .iter()
                    .map(|unit| u16::from_ne_bytes(*unit))
                    .collect();
                return Some(String::from_utf16(&units).map_or(Self::Wide(units), Self::Text));
            }
            SQL_C_BINARY if sql_type == SQL_SS_TIME2 => {
                return fields.time_with_nanos(2).map(Self::Time);
            }
            SQL_C_BINARY => return Some(Self::Binary(bytes.to_vec())),
            SQL_C_TYPE_DATE => return fields.date().map(Self::Date),
            SQL_C_TYPE_TIME => return fields.clock().map(Self::Time),
            SQL_C_TYPE_TIMESTAMP => {
                return Some(Self::Timestamp(fields.date()?, fields.time_with_nanos(0)?));
            }
            SQL_C_GUID => {
                let guid = Guid(fields.take()?).swap_fields();
                return Some(Self::Guid(Guid(guid)));
            }
            SQL_C_NUMERIC => {
                return Some(Self::Numeric(SQL_NUMERIC_STRUCT {
                    precision: fields.take().map(u8::from_ne_bytes)?,
                    scale: fields.take().map(i8::from_ne_bytes)?,
                    sign: fields.take().map(u8::from_ne_bytes)?,
                    val: fields.take()?,
                }));
            }
            SQL_C_BIT | SQL_C_UTINYINT => u8::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_TINYINT | SQL_C_STINYINT => i8::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_SHORT | SQL_C_SSHORT => fields.i16()?.to_string(),
            SQL_C_USHORT => fields.u16()?.to_string(),
            SQL_C_LONG | SQL_C_SLONG => i32::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_ULONG => u32::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_SBIGINT => i64::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_UBIGINT => u64::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_FLOAT => f32::from_ne_bytes(fields.take()?).to_string(),
            SQL_C_DOUBLE => f64::from_ne_bytes(fields.take()?).to_string(),
            _ => return None,
        };
        Some(Self::Number(number))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(text: &str) -> Value {
        Value::Number(text.to_owned())
    }

    fn encode_as(
        value: &Value,
        c_type: SQLSMALLINT,
        sql_type: SQLSMALLINT,
        numeric: Option<(u8, i8)>,
    ) -> Result<Encoded, String> {
        let conversion = Conversion {
            c_type,
            sql_type,
            numeric,
        };
        match value.encode(&conversion) {
            Ok(encoded) => Ok(encoded.unwrap()),
            Err(diagnostic) => Err(diagnostic.state),
        }
    }

    fn encode(value: &Value, c_type: SQLSMALLINT) -> Result<Vec<u8>, String> {
        encode_as(value, c_type, SQL_VARCHAR, None).map(|encoded| encoded.bytes)
    }

    /// Encodes for a type with a C struct of its own and reads the bytes back.
    fn round_trip(value: &Value, c_type: SQLSMALLINT, sql_type: SQLSMALLINT) {
        let bytes = encode_as(value, c_type, sql_type, None).unwrap().bytes;
        if let Some(size) = fixed_size(c_type) {
            assert_eq!(bytes.len(), size);
        }
        assert_eq!(Value::decode(&bytes, c_type, sql_type).as_ref(), Some(value));
    }

    #[test]
    fn values_survive_a_round_trip() {
        let date = "-0044-03-15".parse::<Date>().unwrap();
        let time = "12:34:56".parse::<Time>().unwrap();
        let precise = "12:34:56.000000789".parse::<Time>().unwrap();
        round_trip(&Value::Date(date), SQL_C_TYPE_DATE, SQL_TYPE_DATE);
        round_trip(&Value::Time(time), SQL_C_TYPE_TIME, SQL_TYPE_TIME);
        round_trip(&Value::Time(precise), SQL_C_BINARY, SQL_SS_TIME2);
        round_trip(
            &Value::Timestamp(date, precise),
            SQL_C_TYPE_TIMESTAMP,
            SQL_TYPE_TIMESTAMP,
        );
        let guid = "00112233-4455-6677-8899-aabbccddeeff".parse::<Guid>().unwrap();
        round_trip(&Value::Guid(guid), SQL_C_GUID, SQL_GUID);
        round_trip(&Value::Text("grüße 😀".to_owned()), SQL_C_WCHAR, SQL_WVARCHAR);
        round_trip(&number("-9223372036854775808"), SQL_C_SBIGINT, SQL_BIGINT);
        round_trip(&number("1.5"), SQL_C_FLOAT, SQL_REAL);
    }

    #[test]
    fn integers_are_checked_for_their_range() {
        assert_eq!(encode(&number("255"), SQL_C_UTINYINT), Ok(vec![255]));
        assert_eq!(encode(&number("256"), SQL_C_UTINYINT), Err("22003".to_owned()));
        assert_eq!(encode(&number("-1"), SQL_C_ULONG), Err("22003".to_owned()));
        assert_eq!(encode(&number("2"), SQL_C_BIT), Err("22003".to_owned()));
        assert_eq!(encode(&number("1e2"), SQL_C_STINYINT), Ok(vec![100]));
        assert_eq!(
            encode(&Value::Text("x".to_owned()), SQL_C_SLONG),
            Err("22018".to_owned())
        );
        assert_eq!(encode(&number("1"), SQL_C_GUID), Err("07006".to_owned()));
        assert_eq!(encode(&number("1e300"), SQL_C_FLOAT), Err("22003".to_owned()));
        let truncated = encode_as(&number("7.5"), SQL_C_SLONG, SQL_INTEGER, None).unwrap();
        assert_eq!(truncated.warning.unwrap().state, "01S07");
    }

    fn numeric(value: &Value, requested: Option<(u8, i8)>) -> (String, Option<String>) {
        let encoded = encode_as(value, SQL_C_NUMERIC, SQL_NUMERIC, requested).unwrap();
        let decoded = Value::decode(&encoded.bytes, SQL_C_NUMERIC, SQL_NUMERIC).unwrap();
        (decoded.text().unwrap(), encoded.warning.map(|warning| warning.state))
    }

    #[test]
    fn numerics_take_the_requested_scale() {
        assert_eq!(numeric(&number("-1.50"), None), ("-1.50".to_owned(), None));
        assert_eq!(numeric(&number("-1.5"), Some((10, 3))), ("-1.500".to_owned(), None));
        let truncated = Some("01S07".to_owned());
        assert_eq!(
            numeric(&number("1.2345"), Some((10, 3))),
            ("1.234".to_owned(), truncated)
        );
        assert_eq!(numeric(&number("0.001"), None), ("0.001".to_owned(), None));
        assert_eq!(numeric(&number("12e2"), None), ("1200".to_owned(), None));
        let raw = Value::Numeric(SQL_NUMERIC_STRUCT {
            precision: 5,
            scale: -2,
            sign: 0,
            val: 7_u128.to_le_bytes(),
        });
        assert_eq!(numeric(&raw, Some((10, 3))), ("-700".to_owned(), None));
        assert_eq!(encode(&number("1e39"), SQL_C_NUMERIC), Err("22003".to_owned()));
    }

    #[test]
    fn literals_of_the_journal() {
        assert_eq!(Value::Null.literal(), "NULL");
        assert_eq!(number("1.5").literal(), "1.5");
        assert_eq!(Value::Text("it's".to_owned()).literal(), "'it''s'");
        assert_eq!(Value::Binary(vec![0, 255]).literal(), "x'00FF'");
        let timestamp = parse_timestamp("2020-01-02 03:04:05.5 -01:30").unwrap();
        assert_eq!(timestamp.literal(), "ts'2020-01-02 03:04:05.500000000 -01:30'");
    }

    #[test]
    fn invalid_literals_are_refused() {
        assert_eq!(parse_hex("0"), None);
        assert_eq!(parse_hex("0g"), None);
        assert_eq!("2020-01".parse::<Date>(), Err(InvalidLiteral));
        assert_eq!("2020-01-02-03".parse::<Date>(), Err(InvalidLiteral));
        assert_eq!("1:2".parse::<Time>(), Err(InvalidLiteral));
        assert_eq!("1:2:3.1234567890".parse::<Time>(), Err(InvalidLiteral));
        assert_eq!(parse_timestamp("2020-01-02"), None);
        assert_eq!(parse_timestamp("2020-01-02 1:2:3 01:00"), None);
        assert_eq!("0011".parse::<Guid>(), Err(InvalidLiteral));
    }

    #[test]
    fn short_parameters_are_refused() {
        assert_eq!(Value::decode(&[0; 3], SQL_C_SLONG, SQL_INTEGER), None);
        assert_eq!(Value::decode(&[0; 4], SQL_C_BINARY, SQL_SS_TIME2), None);
    }
}
