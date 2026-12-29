//! Conversions between DuckDB's day and microsecond counts and calendar fields.

const MICROS_PER_SECOND: i64 = 1_000_000;
const MICROS_PER_MINUTE: i64 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i64 = 60 * MICROS_PER_MINUTE;
const MICROS_PER_DAY: i64 = 24 * MICROS_PER_HOUR;

/// A date of the proleptic Gregorian calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub micros: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    pub date: Date,
    pub time: Time,
}

impl Date {
    // See https://howardhinnant.github.io/date_algorithms.html: years start in March, and eras have 400 years.

    pub fn from_days(days: i32) -> Self {
        let days = i64::from(days) + 719_468;
        let era = days.div_euclid(146_097);
        let day_of_era = days.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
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
            month: month as u8,
            day: day as u8,
        }
    }

    pub fn to_days(self) -> i32 {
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
    pub fn from_micros(micros: i64) -> Self {
        Self {
            hour: (micros / MICROS_PER_HOUR) as u8,
            minute: (micros % MICROS_PER_HOUR / MICROS_PER_MINUTE) as u8,
            second: (micros % MICROS_PER_MINUTE / MICROS_PER_SECOND) as u8,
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
    pub fn from_micros(micros: i64) -> Self {
        Self {
            date: Date::from_days(micros.div_euclid(MICROS_PER_DAY) as i32),
            time: Time::from_micros(micros.rem_euclid(MICROS_PER_DAY)),
        }
    }

    pub fn to_micros(self) -> i64 {
        i64::from(self.date.to_days()) * MICROS_PER_DAY + self.time.to_micros()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn date(year: i32, month: u8, day: u8) -> Date {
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
        assert_eq!(
            (time.hour, time.minute, time.second, time.micros),
            (24, 0, 0, 0)
        );
        assert_eq!(time.to_micros(), MICROS_PER_DAY);
    }
}
