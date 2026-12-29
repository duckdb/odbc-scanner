//! Reading columns of DuckDB as parameters.

use duckdb_neo::{
    Error, Result,
    data_chunk::DataChunk,
    logical_type::{LogicalType, LogicalTypeID},
    types::{
        BlobValue, DateValue, DecimalContainer, DecimalSignature, HugeDecimal, LongDecimal, ShortDecimal, TimeValue,
        TimestampNsValue, TimestampTzValue, TimestampValue, UuidValueRaw, WordDecimal,
    },
    vector::{ReadableNativeElement, Unknown},
};

use super::value::{IntoParam, ParamValue};
use crate::{arguments::type_id, quirks::Quirks};

/// Reads the values of one column of a chunk as parameters.
pub type ColumnParams<'c> = Box<dyn Fn(usize) -> Result<ParamValue> + 'c>;

/// Prepares reading the flat column `index` of a chunk.
pub fn column_params<'c>(chunk: &'c DataChunk<'_>, index: usize, quirks: &'c Quirks) -> Result<ColumnParams<'c>> {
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
        LogicalTypeID::Decimal => decimal_params(chunk, index, logical_type, quirks),
        id => unsupported_params(chunk, index, id),
    }
}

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

fn decimal_params<'c>(
    chunk: &'c DataChunk<'_>,
    index: usize,
    logical_type: &LogicalType,
    quirks: &'c Quirks,
) -> Result<ColumnParams<'c>> {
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

/// A column of a type without a parameter form can still be copied when it has only NULLs.
fn unsupported_params<'c>(chunk: &'c DataChunk<'_>, index: usize, id: LogicalTypeID) -> Result<ColumnParams<'c>> {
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
