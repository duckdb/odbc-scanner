//! Conversions between DuckDB's day and microsecond counts, calendar fields and ODBC's structs.

use duckdb_neo::types::{DateValue, TimeValue, TimestampValue};
use odbc_defs::{
    vendor::{SQL_SS_TIME2_STRUCT, SQL_SS_TIMESTAMPOFFSET_STRUCT},
    *,
};

const MICROS_PER_SECOND: i64 = 1_000_000;
const MICROS_PER_MINUTE: i64 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i64 = 60 * MICROS_PER_MINUTE;
const MICROS_PER_DAY: i64 = 24 * MICROS_PER_HOUR;

/// A date of the proleptic Gregorian calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i32,
    pub month: i8,
    pub day: i8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time {
    pub hour: i8,
    pub minute: i8,
    pub second: i8,
    pub micros: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    pub date: Date,
    pub time: Time,
}

impl Date {
    // See https://howardhinnant.github.io/date_algorithms.html: years start in March, and eras have 400 years.

    fn from_days(days: i32) -> Self {
        let days = i64::from(days) + 719_468;
        let era = days.div_euclid(146_097);
        let day_of_era = days.rem_euclid(146_097);
        let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted_month = (5 * day_of_year + 2) / 153;

        let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
        let month = if shifted_month < 10 {
            shifted_month + 3
        } else {
            shifted_month - 9
        };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        Self {
            year: year as i32,
            month: month as i8,
            day: day as i8,
        }
    }

    fn to_days(self) -> i32 {
        let month = i64::from(self.month);
        let year = i64::from(self.year) - i64::from(month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year.rem_euclid(400);
        let shifted_month = if month > 2 { month - 3 } else { month + 9 };
        let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(self.day) - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        (era * 146_097 + day_of_era - 719_468) as i32
    }
}

impl Time {
    fn from_micros(micros: i64) -> Self {
        Self {
            hour: (micros / MICROS_PER_HOUR) as i8,
            minute: (micros % MICROS_PER_HOUR / MICROS_PER_MINUTE) as i8,
            second: (micros % MICROS_PER_MINUTE / MICROS_PER_SECOND) as i8,
            micros: (micros % MICROS_PER_SECOND) as u32,
        }
    }

    pub fn to_micros(self) -> i64 {
        i64::from(self.hour) * MICROS_PER_HOUR
            + i64::from(self.minute) * MICROS_PER_MINUTE
            + i64::from(self.second) * MICROS_PER_SECOND
            + i64::from(self.micros)
    }
}

impl Timestamp {
    fn from_micros(micros: i64) -> Self {
        Self {
            date: Date::from_days(micros.div_euclid(MICROS_PER_DAY) as i32),
            time: Time::from_micros(micros.rem_euclid(MICROS_PER_DAY)),
        }
    }

    pub fn to_micros(self) -> i64 {
        i64::from(self.date.to_days()) * MICROS_PER_DAY + self.time.to_micros()
    }
}

macro_rules! duckdb_values {
    ($($value:ident <=> $fields:ident by $from:ident, $to:ident;)+) => {
        $(impl From<$value> for $fields {
            fn from($value(count): $value) -> Self {
                Self::$from(count)
            }
        }

        impl From<$fields> for $value {
            fn from(fields: $fields) -> Self {
                Self(fields.$to())
            }
        })+
    };
}

duckdb_values! {
    DateValue <=> Date by from_days, to_days;
    TimeValue <=> Time by from_micros, to_micros;
    TimestampValue <=> Timestamp by from_micros, to_micros;
}

// ODBC counts fractions of a second in nanoseconds.

impl From<SQL_DATE_STRUCT> for Date {
    fn from(date: SQL_DATE_STRUCT) -> Self {
        Self {
            year: date.year.into(),
            month: date.month as i8,
            day: date.day as i8,
        }
    }
}

impl From<Date> for SQL_DATE_STRUCT {
    fn from(date: Date) -> Self {
        Self {
            year: date.year as SQLSMALLINT,
            month: date.month as SQLUSMALLINT,
            day: date.day as SQLUSMALLINT,
        }
    }
}

impl From<SQL_TIME_STRUCT> for Time {
    fn from(time: SQL_TIME_STRUCT) -> Self {
        Self {
            hour: time.hour as i8,
            minute: time.minute as i8,
            second: time.second as i8,
            micros: 0,
        }
    }
}

impl From<Time> for SQL_TIME_STRUCT {
    fn from(time: Time) -> Self {
        Self {
            hour: time.hour as SQLUSMALLINT,
            minute: time.minute as SQLUSMALLINT,
            second: time.second as SQLUSMALLINT,
        }
    }
}

impl From<SQL_SS_TIME2_STRUCT> for Time {
    fn from(time: SQL_SS_TIME2_STRUCT) -> Self {
        let SQL_SS_TIME2_STRUCT {
            hour,
            minute,
            second,
            fraction,
        } = time;
        Self {
            micros: fraction / 1000,
            ..SQL_TIME_STRUCT { hour, minute, second }.into()
        }
    }
}

impl From<Time> for SQL_SS_TIME2_STRUCT {
    fn from(time: Time) -> Self {
        let SQL_TIME_STRUCT { hour, minute, second } = time.into();
        Self {
            hour,
            minute,
            second,
            fraction: time.micros * 1000,
        }
    }
}

macro_rules! timestamp_from {
    ($($sql_struct:ident),+) => {
        $(impl From<$sql_struct> for Timestamp {
            fn from(timestamp: $sql_struct) -> Self {
                let $sql_struct { year, month, day, hour, minute, second, fraction, .. } = timestamp;
                Self {
                    date: SQL_DATE_STRUCT { year, month, day }.into(),
                    time: SQL_SS_TIME2_STRUCT { hour, minute, second, fraction }.into(),
                }
            }
        })+
    };
}

// The timestamp with an offset becomes the local one.
timestamp_from!(SQL_TIMESTAMP_STRUCT, SQL_SS_TIMESTAMPOFFSET_STRUCT);

impl From<Timestamp> for SQL_TIMESTAMP_STRUCT {
    fn from(Timestamp { date, time }: Timestamp) -> Self {
        let SQL_DATE_STRUCT { year, month, day } = date.into();
        let SQL_SS_TIME2_STRUCT {
            hour,
            minute,
            second,
            fraction,
        } = time.into();
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            fraction,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn date(year: i32, month: i8, day: i8) -> Date {
        Date { year, month, day }
    }

    #[test]
    fn converts_dates() {
        let cases = [
            (0, date(1970, 1, 1)),
            (-1, date(1969, 12, 31)),
            (11_016, date(2000, 2, 29)),
            (11_017, date(2000, 3, 1)),
            (-719_162, date(1, 1, 1)),
            (-719_528, date(0, 1, 1)),
            (-719_529, date(-1, 12, 31)),
            (2_932_896, date(9999, 12, 31)),
        ];
        for (days, expected) in cases {
            assert_eq!(Date::from_days(days), expected, "{days}");
            assert_eq!(expected.to_days(), days, "{expected:?}");
        }
    }

    #[test]
    fn dates_round_trip() {
        for days in (-3_000_000..3_000_000).step_by(37) {
            assert_eq!(Date::from_days(days).to_days(), days);
        }
    }

    #[test]
    fn converts_timestamps_before_the_epoch() {
        let timestamp = Timestamp::from_micros(-1);
        assert_eq!(timestamp.date, date(1969, 12, 31));
        assert_eq!(
            timestamp.time,
            Time {
                hour: 23,
                minute: 59,
                second: 59,
                micros: 999_999
            }
        );
        assert_eq!(timestamp.to_micros(), -1);
    }

    #[test]
    fn keeps_the_end_of_the_day() {
        let time = Time::from_micros(MICROS_PER_DAY);
        assert_eq!((time.hour, time.minute, time.second, time.micros), (24, 0, 0, 0));
        assert_eq!(time.to_micros(), MICROS_PER_DAY);
    }

    #[test]
    fn structs_round_trip_but_for_nanoseconds() {
        let value = SQL_TIMESTAMP_STRUCT {
            year: -44,
            month: 3,
            day: 15,
            hour: 23,
            minute: 58,
            second: 59,
            fraction: 123_456_789,
        };
        let expected = SQL_TIMESTAMP_STRUCT {
            fraction: 123_456_000,
            ..value
        };
        let timestamp = TimestampValue::from(Timestamp::from(value));
        assert_eq!(SQL_TIMESTAMP_STRUCT::from(Timestamp::from(timestamp)), expected);
    }
}
