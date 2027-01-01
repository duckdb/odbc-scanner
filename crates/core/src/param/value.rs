//! Values in the form in which drivers take them.

use std::ptr::null_mut;

use duckdb_neo::{
    Error, FromValue, Result,
    logical_type::LogicalTypeID,
    types::{
        BlobValue, DateValue, DecimalValue, TimeValue, TimestampNsValue, TimestampTzValue, TimestampValue, UuidValueRaw,
    },
    value::Value,
};
use odbc_defs::{
    vendor::{SQL_SF_TIMESTAMP_NTZ, SQL_SS_TIME2, SQL_SS_TIME2_STRUCT},
    *,
};

use crate::{
    arguments::type_id,
    decimal::OdbcDecimal,
    odbc::{ParameterBinding, WideText},
    printf::{Fixed, General},
    quirks::Quirks,
    temporal::{Date, Time, Timestamp},
    uuid::ToGuid,
};

/// The code units of a text parameter that error messages show.
const SHOWN_TEXT_LENGTH: usize = 1024;

/// A parameter value, stored the way it is passed to the driver.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamValue {
    Null,
    Bool(bool),
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    Numeric(SQL_NUMERIC_STRUCT),
    /// A number as text.
    Digits(Digits),
    Text(WideText),
    Blob(Vec<u8>),
    Uuid(SQLGUID),
    Date(SQL_DATE_STRUCT),
    Time(SQL_TIME_STRUCT),
    TimeWithFraction(SQL_SS_TIME2_STRUCT),
    Timestamp(SQL_TIMESTAMP_STRUCT),
}

/// ASCII text of a number, in the encoding of the target column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Digits {
    Narrow(Vec<u8>),
    Wide(WideText),
}

/// Conversion of a DuckDB value into a parameter.
pub trait IntoParam {
    fn into_param(self, quirks: &Quirks) -> ParamValue;
}

macro_rules! plain_params {
    ($($type:ty => $variant:ident),+ $(,)?) => {
        $(impl IntoParam for $type {
            fn into_param(self, _quirks: &Quirks) -> ParamValue {
                ParamValue::$variant(self)
            }
        })+
    };
}

plain_params!(
    bool => Bool,
    i8 => I8,
    u8 => U8,
    i16 => I16,
    u16 => U16,
    i32 => I32,
    u32 => U32,
    i64 => I64,
    u64 => U64,
    f32 => F32,
    f64 => F64,
);

impl IntoParam for DecimalValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        if quirks.decimal_params_as_chars {
            ParamValue::Digits(Digits::Narrow(self.to_text().into_bytes()))
        } else {
            ParamValue::Numeric(self.to_numeric())
        }
    }
}

impl IntoParam for &str {
    fn into_param(self, _quirks: &Quirks) -> ParamValue {
        ParamValue::Text(WideText::new(self))
    }
}

impl IntoParam for String {
    /// Constant text ends at the first NUL.
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        let text = self.split_once('\0').map_or(self.as_str(), |(head, _)| head);
        text.into_param(quirks)
    }
}

impl IntoParam for &[u8] {
    fn into_param(self, _quirks: &Quirks) -> ParamValue {
        ParamValue::Blob(self.to_vec())
    }
}

impl IntoParam for BlobValue {
    fn into_param(self, _quirks: &Quirks) -> ParamValue {
        ParamValue::Blob(self.0)
    }
}

impl IntoParam for UuidValueRaw {
    fn into_param(self, _quirks: &Quirks) -> ParamValue {
        ParamValue::Uuid(self.to_guid())
    }
}

impl IntoParam for DateValue {
    fn into_param(self, _quirks: &Quirks) -> ParamValue {
        ParamValue::Date(Date::from(self).into())
    }
}

impl IntoParam for TimeValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        let time = Time::from(self);
        if quirks.time_params_as_ss_time2 {
            ParamValue::TimeWithFraction(time.into())
        } else {
            ParamValue::Time(time.into())
        }
    }
}

impl IntoParam for TimestampValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        timestamp_param(self, 0, quirks)
    }
}

impl IntoParam for TimestampTzValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        timestamp_param(TimestampValue(self.0), 0, quirks)
    }
}

impl IntoParam for TimestampNsValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        timestamp_param(TimestampValue(self.0 / 1000), self.0 % 1000, quirks)
    }
}

fn timestamp_param(timestamp: TimestampValue, nanos: i64, quirks: &Quirks) -> ParamValue {
    let timestamp = SQL_TIMESTAMP_STRUCT::from(Timestamp::from(timestamp));
    let fraction = i64::from(timestamp.fraction) + nanos;
    ParamValue::Timestamp(SQL_TIMESTAMP_STRUCT {
        fraction: limit_digits(fraction, quirks.timestamp_max_fraction_precision) as SQLUINTEGER,
        ..timestamp
    })
}

/// Zeroes the last digits of a number that has more than `max_digits`.
fn limit_digits(number: i64, max_digits: u8) -> i64 {
    let digits = number.unsigned_abs().checked_ilog10().map_or(0, |log| log + 1);
    let excess = digits.saturating_sub(max_digits.into());
    number - number % 10i64.pow(excess)
}

impl ParamValue {
    /// Converts a constant. `index` is its position, for the error.
    pub fn from_value(value: &Value, index: usize, quirks: &Quirks) -> Result<Self> {
        fn get<T: FromValue + IntoParam>(value: &Value, quirks: &Quirks) -> Result<ParamValue> {
            Ok(value
                .get::<T>()?
                .map_or(ParamValue::Null, |value| value.into_param(quirks)))
        }

        if value.is_null()? {
            return Ok(Self::Null);
        }
        match type_id(&value.logical_type()?)? {
            LogicalTypeID::Boolean => get::<bool>(value, quirks),
            LogicalTypeID::TinyInt => get::<i8>(value, quirks),
            LogicalTypeID::UTinyInt => get::<u8>(value, quirks),
            LogicalTypeID::SmallInt => get::<i16>(value, quirks),
            LogicalTypeID::USmallInt => get::<u16>(value, quirks),
            LogicalTypeID::Integer => get::<i32>(value, quirks),
            LogicalTypeID::UInteger => get::<u32>(value, quirks),
            LogicalTypeID::BigInt => get::<i64>(value, quirks),
            LogicalTypeID::UBigInt => get::<u64>(value, quirks),
            LogicalTypeID::Float => get::<f32>(value, quirks),
            LogicalTypeID::Double => get::<f64>(value, quirks),
            LogicalTypeID::Decimal => get::<DecimalValue>(value, quirks),
            LogicalTypeID::Varchar => get::<String>(value, quirks),
            LogicalTypeID::Blob => get::<BlobValue>(value, quirks),
            LogicalTypeID::Uuid => get::<UuidValueRaw>(value, quirks),
            LogicalTypeID::Date => get::<DateValue>(value, quirks),
            LogicalTypeID::Time => get::<TimeValue>(value, quirks),
            LogicalTypeID::Timestamp | LogicalTypeID::TimestampTz => get::<TimestampValue>(value, quirks),
            LogicalTypeID::TimestampNs => get::<TimestampNsValue>(value, quirks),
            id => Err(Error::invalid_input(format!(
                "Cannot extract parameters from STRUCT value: specified type is not supported, ID: {}, index: {index}",
                id as u32
            ))),
        }
    }

    /// Converts values that drivers are known to mishandle when they expect this SQL type.
    pub fn prepare_for(self, expected: SQLSMALLINT, quirks: &Quirks) -> Self {
        let value = if quirks.integral_params_as_decimals && !quirks.decimal_params_as_chars {
            self.integer_to_numeric()
        } else {
            self
        };
        if is_character_type(expected) {
            value.number_to_digits(is_wide_type(expected))
        } else {
            value
        }
    }

    /// Integers become DECIMAL values that are wide enough for their type.
    fn integer_to_numeric(self) -> Self {
        let (value, width) = match self {
            Self::I8(value) => (sign_lost(value.into()), 4),
            Self::U8(value) => (value.into(), 4),
            Self::I16(value) => (sign_lost(value.into()), 9),
            Self::U16(value) => (value.into(), 9),
            Self::I32(value) => (sign_lost(value.into()), 18),
            Self::U32(value) => (value.into(), 18),
            Self::I64(value) => (sign_lost(value), 38),
            Self::U64(value) => (value.into(), 38),
            other => return other,
        };
        Self::Numeric(DecimalValue { value, width, scale: 0 }.to_numeric())
    }

    /// Numbers become text. Some drivers damage numbers that they convert to text themselves.
    fn number_to_digits(self, wide: bool) -> Self {
        let text = match self {
            Self::I8(value) => value.to_string(),
            Self::U8(value) => value.to_string(),
            Self::I16(value) => value.to_string(),
            Self::U16(value) => value.to_string(),
            Self::I32(value) => value.to_string(),
            Self::U32(value) => value.to_string(),
            Self::I64(value) => value.to_string(),
            Self::U64(value) => value.to_string(),
            Self::F32(value) => General::<9>(value.into()).to_string(),
            Self::F64(value) => General::<17>(value).to_string(),
            Self::Digits(Digits::Narrow(text)) if wide => String::from_utf8_lossy(&text).into_owned(),
            other => return other,
        };
        Self::Digits(if wide {
            Digits::Wide(WideText::new(&text))
        } else {
            Digits::Narrow(text.into_bytes())
        })
    }

    /// The size in bytes that is passed to the driver.
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Null => 0,
            Self::Bool(_) | Self::I8(_) | Self::U8(_) => 1,
            Self::I16(_) | Self::U16(_) => 2,
            Self::I32(_) | Self::U32(_) | Self::F32(_) => 4,
            Self::I64(_) | Self::U64(_) | Self::F64(_) => 8,
            Self::Numeric(value) => size_of_val(value),
            Self::Digits(Digits::Narrow(text)) => text.len(),
            Self::Digits(Digits::Wide(text)) | Self::Text(text) => text.byte_len(),
            Self::Blob(bytes) => bytes.len(),
            Self::Uuid(value) => size_of_val(value),
            Self::Date(value) => size_of_val(value),
            Self::Time(value) => size_of_val(value),
            Self::TimeWithFraction(value) => size_of_val(value),
            Self::Timestamp(value) => size_of_val(value),
        }
    }

    /// Whether the driver finds the value at the same address when the slot gets a new one of the same kind.
    pub fn is_inline(&self) -> bool {
        !matches!(self, Self::Digits(_) | Self::Text(_) | Self::Blob(_))
    }

    /// How to bind the value where it is, for a parameter whose SQL type should be `expected`.
    pub fn binding(&mut self, expected: SQLSMALLINT, quirks: &Quirks) -> ParameterBinding {
        let (c_type, sql_type) = self.types(expected, quirks);
        let (column_size, digits) = match self {
            Self::Null => (1, 0),
            Self::Numeric(value) => (value.precision.into(), value.scale.into()),
            Self::Digits(Digits::Narrow(text)) => (text.len(), 0),
            Self::Digits(Digits::Wide(text)) | Self::Text(text) => (text.len(), 0),
            Self::Blob(bytes) => (bytes.len(), 0),
            Self::Uuid(value) => (size_of_val(value), 0),
            Self::TimeWithFraction(_) => (0, 6),
            Self::Timestamp(_) => (0, quirks.timestamp_max_fraction_precision.into()),
            _ => (0, 0),
        };
        ParameterBinding {
            c_type,
            sql_type,
            column_size,
            digits,
            value: self.as_mut_ptr(),
        }
    }

    /// The C type of the value and the SQL type to bind it as.
    fn types(&self, expected: SQLSMALLINT, quirks: &Quirks) -> (SQLSMALLINT, SQLSMALLINT) {
        let expected_or = |default| {
            if expected == SQL_PARAM_TYPE_UNKNOWN {
                default
            } else {
                expected
            }
        };
        let integer_or = |default| match expected {
            SQL_TINYINT | SQL_SMALLINT | SQL_INTEGER | SQL_BIGINT => expected,
            _ => default,
        };
        let is_long = self.byte_len() > quirks.var_len_params_long_threshold_bytes as usize;

        match self {
            Self::Null => (SQL_C_DEFAULT, expected),
            Self::Bool(_) => (SQL_C_BIT, expected_or(SQL_BIT)),
            Self::I8(_) => (SQL_C_STINYINT, integer_or(SQL_TINYINT)),
            Self::U8(_) => (SQL_C_UTINYINT, integer_or(SQL_TINYINT)),
            Self::I16(_) => (SQL_C_SSHORT, integer_or(SQL_SMALLINT)),
            Self::U16(_) => (SQL_C_USHORT, integer_or(SQL_SMALLINT)),
            Self::I32(_) => (SQL_C_SLONG, integer_or(SQL_INTEGER)),
            Self::U32(_) => (SQL_C_ULONG, integer_or(SQL_INTEGER)),
            Self::I64(_) => (SQL_C_SBIGINT, integer_or(SQL_BIGINT)),
            Self::U64(_) => (SQL_C_UBIGINT, integer_or(SQL_BIGINT)),
            Self::F32(_) => (SQL_C_FLOAT, expected_or(SQL_FLOAT)),
            Self::F64(_) => (SQL_C_DOUBLE, expected_or(SQL_DOUBLE)),
            Self::Numeric(_) => (SQL_C_NUMERIC, expected_or(SQL_NUMERIC)),
            Self::Digits(Digits::Narrow(_)) if is_character_type(expected) => (SQL_C_CHAR, expected),
            Self::Digits(Digits::Narrow(_)) => (SQL_C_CHAR, SQL_VARCHAR),
            Self::Digits(Digits::Wide(_)) => (SQL_C_WCHAR, expected),
            Self::Text(_) if is_long => (SQL_C_WCHAR, SQL_WLONGVARCHAR),
            Self::Text(_) => (SQL_C_WCHAR, SQL_WVARCHAR),
            Self::Blob(_) if is_long => (SQL_C_BINARY, SQL_LONGVARBINARY),
            Self::Blob(_) => (SQL_C_BINARY, SQL_VARBINARY),
            Self::Uuid(_) => (SQL_C_GUID, SQL_GUID),
            Self::Date(_) => (SQL_C_TYPE_DATE, SQL_TYPE_DATE),
            Self::Time(_) => (SQL_C_TYPE_TIME, SQL_TYPE_TIME),
            Self::TimeWithFraction(_) => (SQL_C_BINARY, SQL_SS_TIME2),
            Self::Timestamp(_) if quirks.timestamp_params_as_sf_timestamp_ntz => {
                (SQL_C_TYPE_TIMESTAMP, SQL_SF_TIMESTAMP_NTZ)
            }
            Self::Timestamp(_) => (SQL_C_TYPE_TIMESTAMP, SQL_TYPE_TIMESTAMP),
        }
    }

    /// Where the driver finds the value.
    fn as_mut_ptr(&mut self) -> SQLPOINTER {
        fn address<T>(value: &mut T) -> SQLPOINTER {
            (&raw mut *value).cast()
        }

        match self {
            Self::Null => null_mut(),
            Self::Bool(value) => address(value),
            Self::I8(value) => address(value),
            Self::U8(value) => address(value),
            Self::I16(value) => address(value),
            Self::U16(value) => address(value),
            Self::I32(value) => address(value),
            Self::U32(value) => address(value),
            Self::I64(value) => address(value),
            Self::U64(value) => address(value),
            Self::F32(value) => address(value),
            Self::F64(value) => address(value),
            Self::Numeric(value) => address(value),
            Self::Digits(Digits::Narrow(text)) => text.as_mut_ptr().cast(),
            Self::Digits(Digits::Wide(text)) | Self::Text(text) => text.as_mut_ptr().cast(),
            Self::Blob(bytes) => bytes.as_mut_ptr().cast(),
            Self::Uuid(value) => address(value),
            Self::Date(value) => address(value),
            Self::Time(value) => address(value),
            Self::TimeWithFraction(value) => address(value),
            Self::Timestamp(value) => address(value),
        }
    }

    /// The part of a bind error that tells what was bound.
    pub fn describe(&self, sql_type: SQLSMALLINT) -> String {
        let value: &dyn std::fmt::Display = match self {
            Self::Null => return format!("NULL failed, expected type: {sql_type}"),
            Self::Text(text) => {
                let units = text.as_units();
                let shown = String::from_utf16_lossy(&units[..units.len().min(SHOWN_TEXT_LENGTH)]);
                return format!("VARCHAR failed, expected type: {sql_type}, value: '{shown}',");
            }
            Self::Blob(_) => return format!("VARBINARY failed, expected type: {sql_type}',"),
            Self::Uuid(_) => return format!("UUID failed, expected type: {sql_type}',"),
            Self::Bool(value) => &u8::from(*value),
            Self::I8(value) => value,
            Self::U8(value) => value,
            Self::I16(value) => value,
            Self::U16(value) => value,
            Self::I32(value) => value,
            Self::U32(value) => value,
            Self::I64(value) => value,
            Self::U64(value) => value,
            Self::F32(value) => &Fixed((*value).into()),
            Self::F64(value) => &Fixed(*value),
            _ => return format!("failed, type: {sql_type},"),
        };
        format!("failed, type: {sql_type}, value: {value},")
    }
}

/// Negative integers reach the driver as if they were unsigned 64-bit integers.
fn sign_lost(value: i64) -> i128 {
    i128::from(value as u64)
}

fn is_wide_type(sql_type: SQLSMALLINT) -> bool {
    matches!(sql_type, SQL_WCHAR | SQL_WVARCHAR | SQL_WLONGVARCHAR)
}

fn is_character_type(sql_type: SQLSMALLINT) -> bool {
    is_wide_type(sql_type) || matches!(sql_type, SQL_CHAR | SQL_VARCHAR | SQL_LONGVARCHAR)
}
