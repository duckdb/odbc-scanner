use std::{
    thread,
    time::{Duration, Instant},
};

use duckdb_neo::{Parameters, Result, error::DuckDBError};

use crate::common::{Dbms, Scanner, expect_error, query, require_dbms};

#[test]
fn from_another_instance() -> Result<()> {
    require_dbms!(Mssql);
    let scanner = Scanner::open()?;
    let handle = scanner.handle()?;
    let start = Instant::now();
    let query = thread::spawn(move || {
        let error = expect_error(scanner.odbc_query("WAITFOR DELAY '00:00:10'", ""));
        (error, scanner)
    });
    thread::sleep(Duration::from_millis(500));
    let other = Scanner::open()?;
    let rows = other.query(&format!("SELECT odbc_cancel_query({handle})"))?;
    assert_eq!(rows.bool(0, 0), Some(true));
    let (error, _scanner) = query.join().expect("the query fails and does not panic");
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(error.message.ends_with("]Operation canceled'"), "{error}");
    Ok(())
}

#[test]
fn without_a_running_query() -> Result<()> {
    require_dbms!();
    let scanner = Scanner::open()?;
    expect_error(scanner.query("SELECT odbc_cancel_query(NULL)"));
    let rows = scanner.query("SELECT odbc_cancel_query(42)")?;
    assert_eq!(rows.bool(0, 0), Some(false));
    let rows = scanner.query("SELECT odbc_cancel_query(getvariable('conn'))")?;
    assert_eq!(rows.bool(0, 0), Some(false));
    Ok(())
}

/// Cancels again and again until the query ends, as the first calls can come before its execution.
#[test]
fn from_another_connection() -> Result<()> {
    let dbms = require_dbms!(PostgreSql | MySql | MariaDb);
    let scanner = Scanner::open()?;
    let handle = scanner.handle()?;
    let other = scanner.instance.connect()?;
    let start = Instant::now();
    let running = thread::spawn(move || {
        let sql = match dbms {
            Dbms::PostgreSql => "SELECT pg_sleep(30)",
            _ => "SELECT sleep(30) AS a",
        };
        (scanner.odbc_query(sql, ""), scanner)
    });
    let mut cancelled = 0;
    while !running.is_finished() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the query is not cancelled"
        );
        thread::sleep(Duration::from_millis(50));
        let rows = query(&other, &format!("SELECT odbc_cancel_query({handle})"))?;
        cancelled += i32::from(rows.bool(0, 0) == Some(true));
    }
    assert!(cancelled > 0);
    let (result, scanner) = running.join().expect("the query does not panic");
    // A cancelled sleep() of MySQL returns 1 instead of an error
    if dbms == Dbms::PostgreSql {
        let error = expect_error(result);
        assert!(
            error
                .message
                .contains("canceling statement due to user request"),
            "{error}"
        );
    }
    let rows = scanner.odbc_query("SELECT 'foo' AS a", "")?;
    assert_eq!(rows.text(0, 0).as_deref(), Some("foo"));
    Ok(())
}

#[test]
fn interrupted_query() -> Result<()> {
    require_dbms!(DuckDb | PostgreSql);
    let scanner = Scanner::open()?;
    let series = "SELECT a.i FROM (VALUES (1), (2)) a(i), (SELECT 1 AS x) b";
    let wide = format!(
        "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000) SELECT s.i, a.i AS j FROM s, s t, ({series}) a"
    );
    {
        let mut result = scanner
            .connection
            .query(Scanner::odbc_query_sql(&wide, ""), Parameters::None)?;
        assert!(result.next_chunk()?.is_some());
        scanner.connection.interrupt_handle().interrupt()?;
        let error = loop {
            match result.next_chunk() {
                Ok(Some(_)) => {}
                Ok(None) => panic!("the query is not interrupted"),
                Err(error) => break error,
            }
        };
        assert_eq!(error.code, DuckDBError::RuntimeInterrupt, "{error}");
    }
    let rows = scanner.odbc_query("SELECT 'foo' AS a", "")?;
    assert_eq!(rows.text(0, 0).as_deref(), Some("foo"));
    Ok(())
}
