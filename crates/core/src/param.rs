//! Statement parameters: DuckDB values in the form ODBC drivers take them.

use std::mem::{Discriminant, discriminant};

use duckdb_neo::{
    Error, FromValue, Result,
    data_chunk::DataChunk,
    logical_type::LogicalTypeID,
    types::{
        BlobValue, DateValue, DecimalContainer, DecimalSignature, DecimalValue, HugeDecimal,
        LongDecimal, ShortDecimal, TimeValue, TimestampNsValue, TimestampTzValue, TimestampValue,
        UuidValueRaw, WordDecimal,
    },
    value::Value,
    vector::{ReadableNativeElement, Unknown},
};
use odbc_defs::*;

use crate::{
    arguments::type_id,
    decimal,
    odbc::{
        ParameterBinding, Statement,
        vendor::{SQL_SF_TIMESTAMP_NTZ, SQL_SS_TIME2, SQL_SS_TIME2_STRUCT},
        wide::{WideText, narrow},
    },
    printf::general,
    quirks::Quirks,
    temporal::{Date, Time, Timestamp},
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
trait IntoParam {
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
            ParamValue::Digits(Digits::Narrow(decimal::to_text(&self).into_bytes()))
        } else {
            ParamValue::Numeric(decimal::to_struct(&self))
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
        let text = self
            .split_once('\0')
            .map_or(self.as_str(), |(head, _)| head);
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
        let bytes = self.to_bytes();
        let (fields, rest) = bytes.split_at(8);
        ParamValue::Uuid(SQLGUID {
            Data1: u32::from_be_bytes([fields[0], fields[1], fields[2], fields[3]]),
            Data2: u16::from_be_bytes([fields[4], fields[5]]),
            Data3: u16::from_be_bytes([fields[6], fields[7]]),
            Data4: std::array::from_fn(|index| rest[index]),
        })
    }
}

impl IntoParam for DateValue {
    fn into_param(self, _quirks: &Quirks) -> ParamValue {
        let date = Date::from_days(self.0);
        ParamValue::Date(SQL_DATE_STRUCT {
            year: date.year as SQLSMALLINT,
            month: date.month.into(),
            day: date.day.into(),
        })
    }
}

impl IntoParam for TimeValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        let time = Time::from_micros(self.0);
        let (hour, minute, second) = (time.hour.into(), time.minute.into(), time.second.into());
        if quirks.time_params_as_ss_time2 {
            ParamValue::TimeWithFraction(SQL_SS_TIME2_STRUCT {
                hour,
                minute,
                second,
                fraction: time.micros * 1000,
            })
        } else {
            ParamValue::Time(SQL_TIME_STRUCT {
                hour,
                minute,
                second,
            })
        }
    }
}

impl IntoParam for TimestampValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        timestamp_param(self.0, 0, quirks)
    }
}

impl IntoParam for TimestampTzValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        timestamp_param(self.0, 0, quirks)
    }
}

impl IntoParam for TimestampNsValue {
    fn into_param(self, quirks: &Quirks) -> ParamValue {
        timestamp_param(self.0 / 1000, self.0 % 1000, quirks)
    }
}

fn timestamp_param(micros: i64, nanos: i64, quirks: &Quirks) -> ParamValue {
    let Timestamp { date, time } = Timestamp::from_micros(micros);
    let fraction = i64::from(time.micros) * 1000 + nanos;
    ParamValue::Timestamp(SQL_TIMESTAMP_STRUCT {
        year: date.year as SQLSMALLINT,
        month: date.month.into(),
        day: date.day.into(),
        hour: time.hour.into(),
        minute: time.minute.into(),
        second: time.second.into(),
        fraction: limit_digits(fraction, quirks.timestamp_max_fraction_precision) as SQLUINTEGER,
    })
}

/// Zeroes the last digits of a number that has more than `max_digits`.
fn limit_digits(number: i64, max_digits: u8) -> i64 {
    let digits = number
        .unsigned_abs()
        .checked_ilog10()
        .map_or(0, |log| log + 1);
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
            LogicalTypeID::Timestamp | LogicalTypeID::TimestampTz => {
                get::<TimestampValue>(value, quirks)
            }
            LogicalTypeID::TimestampNs => get::<TimestampNsValue>(value, quirks),
            id => Err(Error::invalid_input(format!(
                "Cannot extract parameters from STRUCT value: specified type is not supported, ID: {}, index: {index}",
                id as u32
            ))),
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
        Self::Numeric(decimal::to_struct(&DecimalValue {
            value,
            width,
            scale: 0,
        }))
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
            Self::F32(value) => general(value.into(), 9),
            Self::F64(value) => general(value, 17),
            Self::Digits(Digits::Narrow(text)) if wide => {
                String::from_utf8_lossy(&text).into_owned()
            }
            other => return other,
        };
        Self::Digits(if wide {
            Digits::Wide(WideText::new(&text))
        } else {
            Digits::Narrow(text.into_bytes())
        })
    }

    /// The size in bytes that is passed to the driver.
    fn byte_len(&self) -> usize {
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
    fn is_inline(&self) -> bool {
        !matches!(self, Self::Digits(_) | Self::Text(_) | Self::Blob(_))
    }

    fn binding(&mut self, expected: SQLSMALLINT, quirks: &Quirks) -> ParameterBinding {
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
        let long_threshold = quirks.var_len_params_long_threshold_bytes as usize;
        let is_long = self.byte_len() > long_threshold;

        let (c_type, sql_type, column_size, digits, value): (_, _, _, _, SQLPOINTER) = match self {
            Self::Null => (SQL_C_DEFAULT, expected, 1, 0, std::ptr::null_mut()),
            Self::Bool(value) => (
                SQL_C_BIT,
                expected_or(SQL_BIT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::I8(value) => (
                SQL_C_STINYINT,
                integer_or(SQL_TINYINT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::U8(value) => (
                SQL_C_UTINYINT,
                integer_or(SQL_TINYINT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::I16(value) => (
                SQL_C_SSHORT,
                integer_or(SQL_SMALLINT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::U16(value) => (
                SQL_C_USHORT,
                integer_or(SQL_SMALLINT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::I32(value) => (
                SQL_C_SLONG,
                integer_or(SQL_INTEGER),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::U32(value) => (
                SQL_C_ULONG,
                integer_or(SQL_INTEGER),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::I64(value) => (
                SQL_C_SBIGINT,
                integer_or(SQL_BIGINT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::U64(value) => (
                SQL_C_UBIGINT,
                integer_or(SQL_BIGINT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::F32(value) => (
                SQL_C_FLOAT,
                expected_or(SQL_FLOAT),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::F64(value) => (
                SQL_C_DOUBLE,
                expected_or(SQL_DOUBLE),
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::Numeric(value) => (
                SQL_C_NUMERIC,
                expected_or(SQL_NUMERIC),
                value.precision.into(),
                value.scale.into(),
                (&raw mut *value).cast(),
            ),
            Self::Digits(Digits::Narrow(text)) => {
                let sql_type = if is_character_type(expected) {
                    expected
                } else {
                    SQL_VARCHAR
                };
                (
                    SQL_C_CHAR,
                    sql_type,
                    text.len(),
                    0,
                    text.as_mut_ptr().cast(),
                )
            }
            Self::Digits(Digits::Wide(text)) => (
                SQL_C_WCHAR,
                expected,
                text.len(),
                0,
                text.as_mut_ptr().cast(),
            ),
            Self::Text(text) => {
                let sql_type = if is_long {
                    SQL_WLONGVARCHAR
                } else {
                    SQL_WVARCHAR
                };
                (
                    SQL_C_WCHAR,
                    sql_type,
                    text.len(),
                    0,
                    text.as_mut_ptr().cast(),
                )
            }
            Self::Blob(bytes) => {
                let sql_type = if is_long {
                    SQL_LONGVARBINARY
                } else {
                    SQL_VARBINARY
                };
                (
                    SQL_C_BINARY,
                    sql_type,
                    bytes.len(),
                    0,
                    bytes.as_mut_ptr().cast(),
                )
            }
            Self::Uuid(value) => (
                SQL_C_GUID,
                SQL_GUID,
                size_of_val(value),
                0,
                (&raw mut *value).cast(),
            ),
            Self::Date(value) => (
                SQL_C_TYPE_DATE,
                SQL_TYPE_DATE,
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::Time(value) => (
                SQL_C_TYPE_TIME,
                SQL_TYPE_TIME,
                0,
                0,
                (&raw mut *value).cast(),
            ),
            Self::TimeWithFraction(value) => {
                (SQL_C_BINARY, SQL_SS_TIME2, 0, 6, (&raw mut *value).cast())
            }
            Self::Timestamp(value) => {
                let sql_type = if quirks.timestamp_params_as_sf_timestamp_ntz {
                    SQL_SF_TIMESTAMP_NTZ
                } else {
                    SQL_TYPE_TIMESTAMP
                };
                let digits = quirks.timestamp_max_fraction_precision.into();
                (
                    SQL_C_TYPE_TIMESTAMP,
                    sql_type,
                    0,
                    digits,
                    (&raw mut *value).cast(),
                )
            }
        };
        ParameterBinding {
            c_type,
            sql_type,
            column_size,
            digits,
            value,
        }
    }

    /// The part of a bind error that tells what was bound.
    fn describe(&self, sql_type: SQLSMALLINT) -> String {
        let value: &dyn std::fmt::Display = match self {
            Self::Null => return format!("NULL failed, expected type: {sql_type}"),
            Self::Text(text) => {
                let units = text.as_units();
                let shown = narrow(&units[..units.len().min(SHOWN_TEXT_LENGTH)]);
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
            Self::F32(value) => &format!("{value:.6}"),
            Self::F64(value) => &format!("{value:.6}"),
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

struct Slot {
    value: ParamValue,
    /// The SQL type the driver expects.
    expected: SQLSMALLINT,
    /// The size of the value, or `SQL_NULL_DATA`. The driver reads it on execution.
    indicator: SQLLEN,
}

impl Slot {
    fn new(value: ParamValue) -> Self {
        Self {
            value,
            expected: SQL_PARAM_TYPE_UNKNOWN,
            indicator: 0,
        }
    }
}

type Shape = (Discriminant<ParamValue>, SQLSMALLINT);

/// The parameters of a statement. The driver reads the bound ones from here when the statement is executed, so the set
/// must live, and stay unchanged but for [`ParamSet::set`], until they are bound again.
#[derive(Default)]
pub struct ParamSet {
    slots: Vec<Slot>,
    /// How each slot was last bound to the prepared statement. Empty when nothing is bound.
    bound: Vec<Option<Shape>>,
}

impl ParamSet {
    pub fn new(values: impl IntoIterator<Item = ParamValue>) -> Self {
        Self {
            slots: values.into_iter().map(Slot::new).collect(),
            bound: Vec::new(),
        }
    }

    /// The parameters in the fields of a STRUCT.
    pub fn from_struct(fields: &Value, quirks: &Quirks) -> Result<Self> {
        if fields.is_null()? {
            return Err(Error::invalid_input(
                "Cannot extract parameters from STRUCT: specified STRUCT is NULL",
            ));
        }
        if type_id(&fields.logical_type()?)? != LogicalTypeID::Struct {
            return Err(Error::invalid_input(
                "Cannot extract parameters from STRUCT: specified value is not STRUCT",
            ));
        }
        let values = fields.children()?;
        let values = values.iter().enumerate();
        let values: Vec<_> = values
            .map(|(index, value)| ParamValue::from_value(value, index, quirks))
            .collect::<Result<_>>()?;
        Ok(Self::new(values))
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Changes the number of parameters. What was bound has to be bound again.
    pub fn resize(&mut self, len: usize) {
        self.slots.resize_with(len, || Slot::new(ParamValue::Null));
        self.forget_bindings();
    }

    /// To be called when another statement is prepared.
    pub fn forget_bindings(&mut self) {
        self.bound.clear();
    }

    pub fn set(&mut self, index: usize, value: ParamValue) {
        self.slots[index] = Slot::new(value);
    }

    pub fn take(&mut self, index: usize) -> ParamValue {
        std::mem::replace(&mut self.slots[index].value, ParamValue::Null)
    }

    /// Tells what SQL types the driver expects, and converts values that drivers are known to mishandle for them.
    pub fn expect_types(
        &mut self,
        expected: &[SQLSMALLINT],
        quirks: &Quirks,
        query: &str,
    ) -> Result<()> {
        if expected.len() != self.slots.len() {
            return Err(Error::invalid_input(format!(
                "Incorrect number of parameters specified, query: '{query}', expected: {}, actual: {}",
                expected.len(),
                self.slots.len()
            )));
        }
        for (slot, expected) in self.slots.iter_mut().zip(expected) {
            let mut value = std::mem::replace(&mut slot.value, ParamValue::Null);
            if quirks.integral_params_as_decimals && !quirks.decimal_params_as_chars {
                value = value.integer_to_numeric();
            }
            if is_character_type(*expected) {
                value = value.number_to_digits(is_wide_type(*expected));
            }
            slot.value = value;
            slot.expected = *expected;
        }
        Ok(())
    }

    /// Binds the parameters to the prepared statement. Values that the driver finds at their old address are not bound
    /// again: some drivers lose rows when every row is bound.
    ///
    /// # Safety
    /// The set must live, and not be resized, until its parameters are bound again, reset or the statement is freed.
    pub unsafe fn bind(
        &mut self,
        statement: &Statement,
        quirks: &Quirks,
        query: &str,
    ) -> Result<()> {
        if self.slots.is_empty() {
            return Ok(());
        }
        if self.bound.len() != self.slots.len() {
            // Preparing a statement keeps the bindings of the previous one, which can have more parameters.
            statement.reset_parameters().map_err(|_| {
                Error::invalid_input(format!(
                    "'SQLFreeStmt' SQL_RESET_PARAMS failed, diagnostics: '{}'",
                    statement.diagnostics()
                ))
            })?;
            self.bound = vec![None; self.slots.len()];
        }

        for (index, (slot, bound)) in self.slots.iter_mut().zip(&mut self.bound).enumerate() {
            slot.indicator = match &slot.value {
                ParamValue::Null => SQL_NULL_DATA,
                value => value.byte_len() as SQLLEN,
            };
            let shape = (discriminant(&slot.value), slot.expected);
            if *bound == Some(shape) && slot.value.is_inline() {
                continue;
            }

            let parameter = index + 1;
            let binding = slot.value.binding(slot.expected, quirks);
            let sql_type = binding.sql_type;
            // SAFETY: the binding points into the slot, which the caller keeps alive and in place.
            unsafe {
                statement.bind_parameter(
                    parameter as SQLUSMALLINT,
                    binding,
                    &raw mut slot.indicator,
                )
            }
            .map_err(|ret| {
                let bound = slot.value.describe(sql_type);
                statement.error(
                    format!("'SQLBindParameter' {bound} index: {parameter}, query: '{query}'"),
                    ret,
                )
            })?;
            *bound = Some(shape);
        }
        Ok(())
    }
}

/// The SQL types the driver expects for the parameters of a prepared statement.
pub fn expected_types(statement: &Statement, query: &str) -> Result<Vec<SQLSMALLINT>> {
    let count = statement
        .parameter_count()
        .map_err(|ret| statement.error(format!("'SQLNumParams' failed, query: '{query}'"), ret))?;
    Ok((1..=count.max(0) as SQLUSMALLINT)
        // Describing parameters is optional for drivers.
        .map(|parameter| {
            statement
                .parameter_type(parameter)
                .unwrap_or(SQL_UNKNOWN_TYPE)
        })
        .collect())
}

/// Reads the values of one column of a chunk as parameters.
pub type ColumnParams<'c> = Box<dyn Fn(usize) -> Result<ParamValue> + 'c>;

/// Prepares reading the flat column `index` of a chunk.
pub fn column_params<'c>(
    chunk: &'c DataChunk<'_>,
    index: usize,
    quirks: &'c Quirks,
) -> Result<ColumnParams<'c>> {
    fn read<'c, T: ReadableNativeElement + 'c>(
        chunk: &'c DataChunk<'_>,
        index: usize,
        convert: impl Fn(T::Ref<'c>) -> ParamValue + 'c,
    ) -> Result<ColumnParams<'c>> {
        let reader = chunk.get_vector_at::<T>(index)?.reader()?;
        Ok(Box::new(move |row| {
            Ok(reader.get(row)?.map_or(ParamValue::Null, &convert))
        }))
    }

    /// For types whose values are read by reference and copied.
    macro_rules! read_copied {
        ($type:ty) => {
            read::<$type>(chunk, index, |value| (*value).into_param(quirks))
        };
    }

    let logical_type = chunk.get_vector_at::<Unknown>(index)?.logical_type();
    match type_id(logical_type)? {
        LogicalTypeID::Boolean => read_copied!(bool),
        LogicalTypeID::TinyInt => read_copied!(i8),
        LogicalTypeID::UTinyInt => read_copied!(u8),
        LogicalTypeID::SmallInt => read_copied!(i16),
        LogicalTypeID::USmallInt => read_copied!(u16),
        LogicalTypeID::Integer => read_copied!(i32),
        LogicalTypeID::UInteger => read_copied!(u32),
        LogicalTypeID::BigInt => read_copied!(i64),
        LogicalTypeID::UBigInt => read_copied!(u64),
        LogicalTypeID::Float => read_copied!(f32),
        LogicalTypeID::Double => read_copied!(f64),
        LogicalTypeID::Uuid => read_copied!(UuidValueRaw),
        LogicalTypeID::Date => read_copied!(DateValue),
        LogicalTypeID::Time => read_copied!(TimeValue),
        LogicalTypeID::Timestamp => read_copied!(TimestampValue),
        LogicalTypeID::TimestampTz => read_copied!(TimestampTzValue),
        LogicalTypeID::TimestampNs => read_copied!(TimestampNsValue),
        LogicalTypeID::Varchar => read::<String>(chunk, index, |value| value.into_param(quirks)),
        LogicalTypeID::Blob => read::<BlobValue>(chunk, index, |value| value.into_param(quirks)),
        LogicalTypeID::Decimal => {
            let signature = DecimalSignature::from_logical_type(logical_type)?;
            macro_rules! read_decimal {
                ($storage:ty) => {
                    read::<$storage>(chunk, index, move |value| {
                        signature.with_payload(value.to_i128()).into_param(quirks)
                    })
                };
            }
            match signature.width {
                ..=4 => read_decimal!(ShortDecimal),
                5..=9 => read_decimal!(WordDecimal),
                10..=18 => read_decimal!(LongDecimal),
                _ => read_decimal!(HugeDecimal),
            }
        }
        id => {
            let reader = chunk.get_vector_at::<Unknown>(index)?.reader()?;
            Ok(Box::new(move |row| {
                if reader.is_null(row)? {
                    return Ok(ParamValue::Null);
                }
                Err(Error::invalid_input(format!(
                    "Cannot extract parameters from STRUCT: specified type is not supported, id: {}, index: {index}",
                    id as u32
                )))
            }))
        }
    }
}
