//! Conversion of values from and to C types.

use odbc_defs::{
    vendor::{SQL_SS_TIME2, SQL_SS_TIMESTAMPOFFSET},
    *,
};

use super::{Date, Guid, NumericStruct, Time, Value, literal::Decimal};
use crate::{names::c_type_name, script::Diagnostic};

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
            SQL_C_TYPE_DATE | SQL_C_TYPE_TIME | SQL_C_TYPE_TIMESTAMP | SQL_C_GUID => {
                self.encode_struct(conversion.c_type)?.ok_or_else(unsupported)?
            }
            _ => self.encode_integer(conversion.c_type)?.ok_or_else(unsupported)?,
        };
        Ok(Some(encoded))
    }

    /// Converts to a struct for dates, times or GUIDs, `None` when the value cannot become one.
    fn encode_struct(&self, c_type: SQLSMALLINT) -> Result<Option<Encoded>, Diagnostic> {
        Ok(Some(match (c_type, self) {
            (SQL_C_TYPE_DATE, Self::Date(date)) => Encoded::fixed(date.to_c_bytes()),
            (SQL_C_TYPE_DATE, Self::Timestamp(date, time) | Self::TimestampOffset(date, time, _)) => {
                Encoded::fixed(date.to_c_bytes()).truncated_if(*time != Time::default())
            }
            (SQL_C_TYPE_DATE, Self::Text(text)) => Encoded::fixed(text.parse::<Date>()?.to_c_bytes()),
            (SQL_C_TYPE_TIME, Self::Time(time) | Self::Timestamp(_, time) | Self::TimestampOffset(_, time, _)) => {
                Encoded::fixed(time.to_clock_bytes()).truncated_if(time.nanos != 0)
            }
            (SQL_C_TYPE_TIMESTAMP, Self::Date(date)) => Encoded::fixed(timestamp_bytes(*date, Time::default())),
            (SQL_C_TYPE_TIMESTAMP, Self::Timestamp(date, time) | Self::TimestampOffset(date, time, _)) => {
                Encoded::fixed(timestamp_bytes(*date, *time))
            }
            (SQL_C_GUID, Self::Guid(guid)) => Encoded::fixed(guid.swap_fields()),
            _ => return Ok(None),
        }))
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
