//! Prepared queries that DuckDB executes again without binding them again. It binds again when an argument is a call
//! of `getvariable`, so the handle is part of the text.

use duckdb_neo::Result;

use crate::common::{Dbms, Scanner, expect_error, quoted, require_dbms};

/// The second row fails to be fetched at first, after its first column was read.
#[test]
fn rows_of_a_failed_run_do_not_reappear() -> Result<()> {
    let dbms = require_dbms!(PostgreSql | MySql | MariaDb);
    let (table, decimal) = match dbms {
        Dbms::PostgreSql => ("duckdb_test_reexecution", "NUMERIC"),
        _ => ("test_reexecution.t", "DECIMAL(65,0)"),
    };
    let too_large = "1".repeat(50);
    let scanner = Scanner::open()?;
    if dbms != Dbms::PostgreSql {
        scanner.odbc_query("CREATE DATABASE IF NOT EXISTS test_reexecution", "")?;
    }
    scanner.odbc_query(&format!("DROP TABLE IF EXISTS {table}"), "")?;
    scanner.odbc_query(
        &format!("CREATE TABLE {table}(a INTEGER, b VARCHAR(10), d {decimal})"),
        "",
    )?;
    scanner.odbc_query(
        &format!("INSERT INTO {table} VALUES (1, 'one', 10), (2, 'two', {too_large}), (3, NULL, NULL)"),
        "",
    )?;

    let remote = format!("SELECT a, b, d FROM {table} ORDER BY a");
    scanner.query(&format!(
        "PREPARE p AS SELECT a::BIGINT, b, d::VARCHAR FROM \
         odbc_query({}, '{}', reset_stmt_before_execute=TRUE)",
        scanner.handle()?,
        quoted(&remote)
    ))?;
    let error = expect_error(scanner.query("EXECUTE p"));
    assert!(error.message.contains("cannot be represented as DECIMAL"), "{error}");

    scanner.odbc_query(&format!("UPDATE {table} SET d = 20 WHERE a = 2"), "")?;
    for _ in 0..2 {
        let rows = scanner.query("EXECUTE p")?;
        let rows: Vec<_> = (0..rows.len())
            .map(|row| {
                (
                    rows.i64(0, row),
                    rows.text(1, row),
                    rows.text(2, row).map(|d| d.starts_with(['1', '2'])),
                )
            })
            .collect();
        let text = |text: &str| Some(text.to_owned());
        assert_eq!(
            rows,
            [
                (Some(1), text("one"), Some(true)),
                (Some(2), text("two"), Some(true)),
                (Some(3), None, None),
            ]
        );
    }
    scanner.query("DEALLOCATE p")?;
    scanner.odbc_query(&format!("DROP TABLE {table}"), "")?;
    if dbms != Dbms::PostgreSql {
        scanner.odbc_query("DROP DATABASE test_reexecution", "")?;
    }
    Ok(())
}

#[test]
fn a_closed_handle_never_reaches_another_connection() -> Result<()> {
    require_dbms!();
    let scanner = Scanner::open()?;
    let mut handles = Vec::new();
    for _ in 0..20 {
        handles.push(scanner.handle()?);
        scanner.close()?;
        scanner.reconnect()?;
    }
    handles.sort_unstable();
    handles.dedup();
    assert_eq!(handles.len(), 20);
    Ok(())
}
