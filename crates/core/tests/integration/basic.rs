use duckdb_neo::Result;

use crate::common::{Dbms, Scanner, execute, require_dbms};

#[test]
fn single_value() -> Result<()> {
    let dbms = require_dbms!();
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(&dbms.select_bigint("42", ""), "")?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.bigint(dbms, 0, 0), Some(42));
    Ok(())
}

#[test]
fn multiple_rows_and_columns() -> Result<()> {
    let dbms = require_dbms!();
    let scanner = Scanner::open()?;
    let select = |name: &str, value: &str| {
        let bigint = dbms.select_bigint(value, "AS col2");
        bigint.replacen("SELECT ", &format!("SELECT '{name}' AS col1, "), 1)
    };
    let sql = format!(
        "SELECT a.col1, a.col2 FROM ({} UNION ALL {}) a ORDER BY a.col2",
        select("foo", "41"),
        select("bar", "42")
    );
    let rows = scanner.odbc_query(&sql, "")?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.text(0, 0).as_deref(), Some("foo"));
    assert_eq!(rows.bigint(dbms, 1, 0), Some(41));
    assert_eq!(rows.text(0, 1).as_deref(), Some("bar"));
    assert_eq!(rows.bigint(dbms, 1, 1), Some(42));
    Ok(())
}

#[test]
fn prepared_statement() -> Result<()> {
    let dbms = require_dbms!();
    let scanner = Scanner::open()?;
    let statement = scanner.prepare_odbc_query(&dbms.select_bigint("42", ""), "")?;
    // The Spark driver cannot execute a statement again
    let executions = if dbms == Dbms::Spark { 1 } else { 2 };
    for _ in 0..executions {
        let rows = execute(&statement, &[])?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.bigint(dbms, 0, 0), Some(42));
    }
    Ok(())
}

#[test]
fn update_of_zero_rows() -> Result<()> {
    let dbms = require_dbms!(DuckDb | Mssql | PostgreSql | Oracle | Db2 | FlightSql);
    let scanner = Scanner::open()?;
    let if_exists = if dbms == Dbms::Oracle {
        ""
    } else {
        "IF EXISTS"
    };
    scanner.odbc_query(
        &format!("DROP TABLE {if_exists} duckdb_test_update_zero_rows"),
        ", ignore_exec_failure=TRUE",
    )?;
    scanner.odbc_query(
        "CREATE TABLE duckdb_test_update_zero_rows (col1 INTEGER)",
        "",
    )?;
    scanner.odbc_query("INSERT INTO duckdb_test_update_zero_rows VALUES(42)", "")?;
    let rows = scanner.odbc_query(
        "UPDATE duckdb_test_update_zero_rows SET col1 = 42 WHERE 1 < 0",
        "",
    )?;
    assert_eq!(rows.len(), 1);
    scanner.odbc_query("DROP TABLE duckdb_test_update_zero_rows", "")?;
    Ok(())
}
