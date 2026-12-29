use duckdb_neo::Result;

use crate::common::{Dbms, Rows, Scanner, decimal_param, execute, expect_error, require_dbms};

const WIDE_TEXT: &str = "12345678901234567890123456789012345.123";
const WIDE: i128 = 12_345_678_901_234_567_890_123_456_789_012_345_123;

/// Checks the unscaled value of the only column.
///
/// Some drivers describe every DECIMAL column alike, whatever its scale is: a value that does not fit
/// the described type is an error and never another number.
#[track_caller]
fn check(dbms: Dbms, result: Result<Rows>, expected: i128) {
    let described = match dbms {
        Dbms::FlightSql => "DECIMAL(19,0)",
        Dbms::ClickHouse => "DECIMAL(38,0)",
        _ => {
            assert_eq!(result.unwrap().decimal(0, 0), Some(expected));
            return;
        }
    };
    let message = expect_error(result).message;
    let expected = format!("cannot be represented as {described} without changing it");
    assert!(message.contains(&expected), "{message}");
}

#[track_caller]
fn check_literal(dbms: Dbms, value: &str, width: u8, expected: i128) -> Result<()> {
    let scanner = Scanner::open()?;
    let sql = dbms.select_decimal(&format!("'{value}'"), width, 3, "");
    check(dbms, scanner.odbc_query(&sql, ""), expected);
    Ok(())
}

#[test]
fn int16_literals() -> Result<()> {
    let dbms = require_dbms!();
    check_literal(dbms, "1.234", 4, 1234)?;
    check_literal(dbms, "-1.234", 4, -1234)
}

#[test]
fn int32_literals() -> Result<()> {
    let dbms = require_dbms!();
    check_literal(dbms, "123456.789", 9, 123_456_789)?;
    check_literal(dbms, "-123456.789", 9, -123_456_789)
}

#[test]
fn int64_literals() -> Result<()> {
    let dbms = require_dbms!();
    check_literal(dbms, "123456789012345.123", 18, 123_456_789_012_345_123)?;
    check_literal(dbms, "-123456789012345.123", 18, -123_456_789_012_345_123)
}

#[test]
fn int128_literals() -> Result<()> {
    let dbms = require_dbms!(not Db2 | Firebird | Informix);
    check_literal(dbms, WIDE_TEXT, 38, WIDE)?;
    check_literal(dbms, &format!("-{WIDE_TEXT}"), 38, -WIDE)
}

#[test]
fn int128_minus_one() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql | MySql | MariaDb | Mssql);
    check_literal(dbms, "-1", 38, -1000)?;
    check_literal(dbms, "-0.001", 38, -1)
}

#[track_caller]
fn check_literal_parameter(dbms: Dbms, value: &str, width: u8, expected: i128) -> Result<()> {
    let scanner = Scanner::open()?;
    let sql = dbms.select_decimal("?", width, 3, "AS col1");
    let options = format!(", params=row('{value}'::DECIMAL({width},3))");
    check(dbms, scanner.odbc_query(&sql, &options), expected);
    Ok(())
}

#[test]
fn int16_literal_parameters() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    check_literal_parameter(dbms, "1.234", 4, 1234)?;
    check_literal_parameter(dbms, "-1.234", 4, -1234)
}

#[test]
fn int128_literal_parameter() -> Result<()> {
    let dbms = require_dbms!(not Db2 | FlightSql | Firebird | Informix);
    check_literal_parameter(dbms, &format!("-{WIDE_TEXT}"), 38, -WIDE)
}

#[track_caller]
fn check_bound_parameter(dbms: Dbms, value: i128, width: u8) -> Result<()> {
    let scanner = Scanner::open()?;
    let sql = dbms.select_decimal("?", width, 3, "AS col1");
    let statement = scanner.prepare_odbc_query(&sql, ", params=row(?)")?;
    check(
        dbms,
        execute(&statement, &[&decimal_param(value, width, 3)]),
        value,
    );
    Ok(())
}

#[test]
fn int16_bound_parameter() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    check_bound_parameter(dbms, -1234, 4)
}

#[test]
fn int128_bound_parameter() -> Result<()> {
    let dbms = require_dbms!(not Db2 | FlightSql | Firebird | Informix);
    check_bound_parameter(dbms, -WIDE, 38)
}

#[test]
fn int128_minimum_and_maximum() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql);
    let scanner = Scanner::open()?;
    let maximum = 10_i128.pow(38) - 1;
    let sql = format!(
        "SELECT {}, {}",
        dbms.cast_decimal(&format!("'{maximum}'"), 38, 0, "AS col1"),
        dbms.cast_decimal(&format!("'-{maximum}'"), 38, 0, "AS col2")
    );
    let rows = scanner.odbc_query(&sql, "")?;
    assert_eq!(rows.decimal(0, 0), Some(maximum));
    assert_eq!(rows.decimal(1, 0), Some(-maximum));
    Ok(())
}

/// The value needs more than 64 bits only after its last digit is appended.
#[test]
fn int128_fetched_as_chars() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql);
    let scanner = Scanner::open()?;
    let value = 36_893_488_147_419_103_220_i128;
    let sql = format!(
        "SELECT {}, {}",
        dbms.cast_decimal(&format!("'{value}'"), 20, 0, "AS col1"),
        dbms.cast_decimal(&format!("'-{value}'"), 20, 0, "AS col2")
    );
    let rows = scanner.odbc_query(&sql, ", decimal_columns_as_chars=TRUE")?;
    assert_eq!(rows.decimal(0, 0), Some(value));
    assert_eq!(rows.decimal(1, 0), Some(-value));
    Ok(())
}
