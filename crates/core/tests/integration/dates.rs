use duckdb_neo::{Result, types::DateValue};

use crate::common::{Dbms, Scanner, execute, require_dbms};

/// 2020-12-31 in days since 1970-01-01.
const DATE: i32 = 18_627;

#[test]
fn literal() -> Result<()> {
    let dbms = require_dbms!();
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(&dbms.select_date("2020-12-31", ""), "")?;
    assert_eq!(rows.date(0, 0), Some(DATE));
    Ok(())
}

#[test]
fn literal_parameter() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(&dbms.select_date("?", "AS col1"), ", params=row('2020-12-31'::DATE)")?;
    assert_eq!(rows.date(0, 0), Some(DATE));
    Ok(())
}

#[test]
fn bound_parameter() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let scanner = Scanner::open()?;
    let statement = scanner.prepare_odbc_query(&dbms.select_date("?", "AS col1"), ", params=row(?)")?;
    // The Date of ClickHouse starts at 1970-01-01
    let days_before_1970 = (dbms != Dbms::ClickHouse).then_some(-1);
    for days in [DATE, 0].into_iter().chain(days_before_1970) {
        let rows = execute(&statement, &[&DateValue(days)])?;
        assert_eq!(rows.date(0, 0), Some(days));
    }
    Ok(())
}
