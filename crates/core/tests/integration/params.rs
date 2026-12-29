use duckdb_neo::Result;

use crate::common::{Dbms, Scanner, execute, require_dbms};

#[test]
fn single_literal() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(&dbms.select_bigint("?", "AS col1"), ", params=row(42)")?;
    assert_eq!(rows.bigint(dbms, 0, 0), Some(42));
    Ok(())
}

#[test]
fn text_literal() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let cast = match dbms {
        Dbms::MySql => "CAST(? AS CHAR(16))",
        Dbms::ClickHouse => "CAST(? AS Nullable(VARCHAR)) AS col1",
        Dbms::Oracle => "CAST(? AS VARCHAR2(16)) FROM dual",
        Dbms::Db2 => "CAST(? AS VARCHAR(16)) FROM sysibm.sysdummy1",
        Dbms::Firebird => "CAST(? AS VARCHAR(16)) FROM rdb$database",
        _ => "CAST(? AS VARCHAR(16))",
    };
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(&format!("SELECT {cast}"), ", params=row('foo')")?;
    assert_eq!(rows.text(0, 0).as_deref(), Some("foo"));
    Ok(())
}

#[test]
fn unsigned_integer() -> Result<()> {
    require_dbms!(DuckDb);
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query("SELECT ?::UTINYINT AS col1", ", params=row(255::UTINYINT)")?;
    assert_eq!(rows.u8(0, 0), Some(255));
    Ok(())
}

#[test]
fn null() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(&dbms.select_bigint("?", "AS col1"), ", params=row(NULL)")?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.bigint(dbms, 0, 0), None);
    Ok(())
}

#[test]
fn null_and_value() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let scanner = Scanner::open()?;
    let second = dbms.select_bigint("?", "AS c2");
    let sql = second.replacen(
        "SELECT ",
        &format!("SELECT {}, ", dbms.cast_bigint("?", "AS c1")),
        1,
    );
    let rows = scanner.odbc_query(&sql, ", params=row(NULL, 42)")?;
    assert_eq!(rows.bigint(dbms, 0, 0), None);
    assert_eq!(rows.bigint(dbms, 1, 0), Some(42));
    Ok(())
}

#[test]
fn rebinding() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let scanner = Scanner::open()?;
    let statement =
        scanner.prepare_odbc_query(&dbms.select_bigint("?", "AS col1"), ", params=row(?)")?;
    for value in [42_i32, 43] {
        let rows = execute(&statement, &[&value])?;
        assert_eq!(rows.bigint(dbms, 0, 0), Some(i64::from(value)));
    }
    Ok(())
}
