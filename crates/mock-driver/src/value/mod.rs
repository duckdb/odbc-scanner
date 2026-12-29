//! Values of result columns and parameters, and their conversion from and to ODBC C types.

mod c_type;
mod literal;

use std::fmt::Write as _;

use odbc_defs::*;

pub use self::{
    c_type::{Conversion, Encoded, Layout, default_c_type, fixed_size},
    literal::{parse_hex, parse_timestamp, parse_wide},
};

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

/// A GUID in the order of its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid([u8; 16]);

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

#[cfg(test)]
mod tests {
    use odbc_defs::vendor::SQL_SS_TIME2;

    use super::{literal::InvalidLiteral, *};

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
