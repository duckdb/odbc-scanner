//! Fetching result columns into DuckDB vectors.
//!
//! ODBC delivers rows, DuckDB takes columns: a [`ColumnFetcher`] collects the values of its column for a chunk and then
//! writes them at once.

mod bytes;
mod decimal;
mod fixed;
mod text;

use duckdb_neo::{
    Error, Result,
    types::{DateValue, TimeValue, TimestampNsValue, TimestampTzValue, TimestampValue, UuidValueRaw},
    vector::{Unknown, Vector},
};
use odbc_defs::*;

use self::{bytes::BlobFetcher, decimal::DecimalFetcher, fixed::FixedFetcher, text::TextFetcher};
use crate::{
    column::{Column, ColumnKind},
    odbc::{
        Statement,
        vendor::{SQL_SS_TIME2, SQL_SS_TIME2_STRUCT, SQL_SS_TIMESTAMPOFFSET_STRUCT},
    },
    quirks::Quirks,
    temporal::{Date, Time, Timestamp},
};

/// SQLSTATE of "String data, right truncated": the driver has more of the value.
const TRUNCATED: &str = "01004";

/// The statement a column is fetched from.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub statement: &'a Statement,
    pub query: &'a str,
    pub quirks: &'a Quirks,
}

/// Fetches one column.
pub trait ColumnFetcher: Send {
    /// Prepares the statement for this column, after it was executed.
    ///
    /// # Safety
    /// The fetcher must live for as long as rows are fetched from the statement, or until the column is bound again.
    unsafe fn bind(&mut self, _source: Source<'_>) -> Result<()> {
        Ok(())
    }

    /// Forgets the values of a run that ended in the middle of a chunk.
    fn reset(&mut self);

    /// Reads the value of the current row.
    fn fetch(&mut self, source: Source<'_>) -> Result<()>;

    /// Moves the values read so far into the first rows of `vector`.
    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()>;
}

/// The position of a column and its type, for calls and errors.
#[derive(Clone)]
struct Place {
    index: SQLUSMALLINT,
    odbc_type: String,
}

/// The fetcher for the column at `index`, counted from 1.
pub fn column_fetcher(column: &Column, kind: ColumnKind, index: SQLUSMALLINT) -> Box<dyn ColumnFetcher> {
    let place = Place {
        index,
        odbc_type: column.odbc_type.to_string(),
    };
    match kind {
        ColumnKind::Bool => Box::new(FixedFetcher::new(place, SQL_C_BIT, |bit: u8| bit == 1)),
        ColumnKind::I8 => Box::new(FixedFetcher::new(place, SQL_C_STINYINT, |value: i8| value).bound_as(SQL_C_TINYINT)),
        ColumnKind::U8 => Box::new(FixedFetcher::new(place, SQL_C_UTINYINT, |value: u8| value)),
        ColumnKind::I16 => Box::new(FixedFetcher::new(place, SQL_C_SSHORT, |value: i16| value)),
        ColumnKind::U16 => Box::new(FixedFetcher::new(place, SQL_C_USHORT, |value: u16| value)),
        ColumnKind::I32 => Box::new(FixedFetcher::new(place, SQL_C_SLONG, |value: i32| value)),
        ColumnKind::U32 => Box::new(FixedFetcher::new(place, SQL_C_ULONG, |value: u32| value)),
        ColumnKind::I64 => Box::new(FixedFetcher::new(place, SQL_C_SBIGINT, |value: i64| value)),
        ColumnKind::U64 => Box::new(FixedFetcher::new(place, SQL_C_UBIGINT, |value: u64| value)),
        ColumnKind::F32 => Box::new(FixedFetcher::new(place, SQL_C_FLOAT, |value: f32| value)),
        ColumnKind::F64 => Box::new(FixedFetcher::new(place, SQL_C_DOUBLE, |value: f64| value)),
        ColumnKind::Decimal => Box::new(DecimalFetcher::new(place, &column.odbc_type)),
        ColumnKind::Text => Box::new(TextFetcher::new(index)),
        ColumnKind::Blob => Box::new(BlobFetcher::new(index)),
        ColumnKind::Uuid => Box::new(FixedFetcher::new(place, SQL_C_GUID, uuid)),
        ColumnKind::Date => Box::new(FixedFetcher::new(place, SQL_C_TYPE_DATE, date)),
        ColumnKind::Time => Box::new(FixedFetcher::new(place, SQL_C_TYPE_TIME, time)),
        ColumnKind::TimeWithFraction => {
            Box::new(FixedFetcher::new(place, SQL_C_BINARY, time_with_fraction).reported_as(SQL_SS_TIME2))
        }
        ColumnKind::Timestamp => Box::new(FixedFetcher::new(place, SQL_C_TYPE_TIMESTAMP, timestamp)),
        ColumnKind::TimestampNs => Box::new(FixedFetcher::new(place, SQL_C_TYPE_TIMESTAMP, timestamp_ns)),
        ColumnKind::TimestampWithOffset => Box::new(FixedFetcher::new(place, SQL_C_BINARY, timestamp_with_offset)),
    }
}

fn uuid(guid: SQLGUID) -> UuidValueRaw {
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&guid.Data1.to_be_bytes());
    bytes[4..6].copy_from_slice(&guid.Data2.to_be_bytes());
    bytes[6..8].copy_from_slice(&guid.Data3.to_be_bytes());
    bytes[8..].copy_from_slice(&guid.Data4);
    UuidValueRaw::from_bytes(bytes)
}

fn date(date: SQL_DATE_STRUCT) -> DateValue {
    DateValue(calendar_date(date.year, date.month, date.day).to_days())
}

fn time(time: SQL_TIME_STRUCT) -> TimeValue {
    TimeValue(time_of_day(time.hour, time.minute, time.second, 0).to_micros())
}

fn time_with_fraction(time: SQL_SS_TIME2_STRUCT) -> TimeValue {
    TimeValue(time_of_day(time.hour, time.minute, time.second, time.fraction).to_micros())
}

fn timestamp(timestamp: SQL_TIMESTAMP_STRUCT) -> TimestampValue {
    TimestampValue(
        Timestamp {
            date: calendar_date(timestamp.year, timestamp.month, timestamp.day),
            time: time_of_day(timestamp.hour, timestamp.minute, timestamp.second, timestamp.fraction),
        }
        .to_micros(),
    )
}

/// Timestamps out of range become the closest one. The fraction counts away from the epoch.
fn timestamp_ns(value: SQL_TIMESTAMP_STRUCT) -> TimestampNsValue {
    let TimestampValue(micros) = timestamp(SQL_TIMESTAMP_STRUCT { fraction: 0, ..value });
    let nanos = micros
        .unsigned_abs()
        .saturating_mul(1000)
        .saturating_add(value.fraction.into());
    let nanos = i64::try_from(nanos).unwrap_or(i64::MAX);
    TimestampNsValue(if micros < 0 { -nanos } else { nanos })
}

fn timestamp_with_offset(value: SQL_SS_TIMESTAMPOFFSET_STRUCT) -> TimestampTzValue {
    let local = Timestamp {
        date: calendar_date(value.year, value.month, value.day),
        time: time_of_day(value.hour, value.minute, value.second, value.fraction),
    };
    let offset_minutes = i64::from(value.timezone_hour) * 60 + i64::from(value.timezone_minute);
    TimestampTzValue(local.to_micros() - offset_minutes * 60_000_000)
}

fn calendar_date(year: SQLSMALLINT, month: SQLUSMALLINT, day: SQLUSMALLINT) -> Date {
    Date {
        year: year.into(),
        month: month as i8,
        day: day as i8,
    }
}

fn time_of_day(hour: SQLUSMALLINT, minute: SQLUSMALLINT, second: SQLUSMALLINT, nanos: SQLUINTEGER) -> Time {
    Time {
        hour: hour as i8,
        minute: minute as i8,
        second: second as i8,
        micros: nanos / 1000,
    }
}

/// Values of variable size, stored one after another.
struct Values<B> {
    buffer: B,
    /// The end of each value in the buffer, or `None` for NULL.
    ends: Vec<Option<usize>>,
}

impl<B: Default> Values<B> {
    fn new() -> Self {
        Self {
            buffer: B::default(),
            ends: Vec::new(),
        }
    }

    /// The range of each value.
    fn ranges(&self) -> impl Iterator<Item = Option<std::ops::Range<usize>>> {
        self.ends
            .iter()
            .scan(0, |start, end| Some(end.map(|end| std::mem::replace(start, end)..end)))
    }
}

/// Gives a buffer a size that depends on what a driver reported, which can be anything.
fn try_resize<T: Clone + Default>(buffer: &mut Vec<T>, len: usize) -> Result<()> {
    buffer
        .try_reserve_exact(len.saturating_sub(buffer.len()))
        .map_err(|error| Error::invalid_input(format!("Cannot fetch a value of {len} characters or bytes: {error}")))?;
    buffer.resize(len, T::default());
    Ok(())
}

/// The error for a length that a driver cannot mean.
fn invalid_length(type_name: &str, length: SQLLEN, index: SQLUSMALLINT, query: &str) -> Error {
    Error::invalid_input(format!(
        "'SQLGetData' for {type_name} returned invalid length: {length}, column index: {index}, query: '{query}'"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(year: SQLSMALLINT, second: SQLUSMALLINT, fraction: SQLUINTEGER) -> SQL_TIMESTAMP_STRUCT {
        SQL_TIMESTAMP_STRUCT {
            year,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second,
            fraction,
        }
    }

    #[test]
    fn timestamps_drop_nanoseconds() {
        assert_eq!(timestamp(stamp(1970, 1, 123_456_789)), TimestampValue(1_123_456));
    }

    #[test]
    fn nanosecond_timestamps_saturate() {
        assert_eq!(timestamp_ns(stamp(1970, 1, 5)), TimestampNsValue(1_000_000_005));
        assert_eq!(timestamp_ns(stamp(9999, 0, 0)), TimestampNsValue(i64::MAX));
        assert_eq!(timestamp_ns(stamp(1, 0, 0)), TimestampNsValue(-i64::MAX));
    }

    #[test]
    fn offsets_are_subtracted() {
        let value = SQL_SS_TIMESTAMPOFFSET_STRUCT {
            year: 1970,
            month: 1,
            day: 1,
            hour: 2,
            timezone_hour: 1,
            timezone_minute: 30,
            ..Default::default()
        };
        assert_eq!(timestamp_with_offset(value), TimestampTzValue(30 * 60_000_000));
    }

    #[test]
    fn guids_keep_their_canonical_order() {
        let guid = SQLGUID {
            Data1: 0x0011_2233,
            Data2: 0x4455,
            Data3: 0x6677,
            Data4: [0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
        };
        let expected = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff_u128;
        assert_eq!(uuid(guid).to_bytes(), expected.to_be_bytes());
    }
}
