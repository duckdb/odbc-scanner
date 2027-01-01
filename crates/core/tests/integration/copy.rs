use std::{
    fs, thread,
    time::{Duration, Instant},
};

use duckdb_neo::{Parameters, Result, error::DuckDBError};

use crate::common::{Scanner, expect_error, project_root, quoted, require_dbms};

fn copy_stations(scanner: &Scanner, table: &str, options: &str) -> Result<()> {
    let file = project_root().join("resources/data/nl_stations_short.csv");
    let sql = format!(
        "SELECT max(rows_processed)::BIGINT, bool_or(completed) FROM odbc_copy(getvariable('conn'), \
         dest_table='{table}', source_file='{}'{options})",
        quoted(&file.to_string_lossy())
    );
    let rows = scanner.query(&sql)?;
    assert_eq!(rows.i64(0, 0), Some(3));
    assert_eq!(rows.bool(1, 0), Some(true));
    let rows = scanner.odbc_query(&format!("SELECT count(*) FROM {table}"), "")?;
    assert_eq!(rows.f64(0, 0), Some(3.0));
    Ok(())
}

fn drop_table(table: &str) -> String {
    format!("DROP TABLE {table}")
}

fn select_station(table: &str) -> String {
    format!(r#"SELECT "id", "code", "geo_lng" FROM {table} WHERE "id" = 227"#)
}

#[test]
fn file_into_oracle() -> Result<()> {
    require_dbms!(Oracle);
    let table = "NL_TRAIN_STATIONS";
    let ddl = fs::read_to_string(project_root().join("resources/data/nl_stations_ora.sql")).unwrap();
    let scanner = Scanner::open()?;
    scanner.odbc_query(&drop_table(table), ", ignore_exec_failure=TRUE")?;
    scanner.odbc_query(&ddl, "")?;
    copy_stations(&scanner, table, "")?;
    let rows = scanner.odbc_query(&select_station(table), "")?;
    assert_eq!(rows.decimal(0, 0), Some(227));
    assert_eq!(rows.text(1, 0).as_deref(), Some("HDE"));
    assert_eq!(rows.decimal(2, 0), Some(589_361_100));
    scanner.odbc_query(&drop_table(table), "")?;
    Ok(())
}

#[test]
fn file_into_oracle_with_table_creation() -> Result<()> {
    require_dbms!(Oracle);
    let table = "NL_TRAIN_STATIONS_CREATED";
    let scanner = Scanner::open()?;
    scanner.odbc_query(&drop_table(table), ", ignore_exec_failure=TRUE")?;
    copy_stations(&scanner, table, ", create_table=TRUE")?;
    let rows = scanner.odbc_query(&select_station(table), "")?;
    assert_eq!(rows.decimal(0, 0), Some(227));
    assert_eq!(rows.text(1, 0).as_deref(), Some("HDE"));
    assert_eq!(rows.f64(2, 0), Some(5.893611));
    scanner.odbc_query(&drop_table(table), "")?;
    Ok(())
}

#[test]
fn batch_size_of_zero() -> Result<()> {
    require_dbms!();
    let scanner = Scanner::open()?;
    let error = expect_error(
        scanner
            .query("FROM odbc_copy(getvariable('conn'), dest_table='foo', source_query='SELECT 1 AS a', batch_size=0)"),
    );
    let expected =
        "'odbc_copy' error: invalid value specified for the 'batch_size' parameter: 0, supported values: 1, 2, 4,";
    assert!(error.message.contains(expected), "{error}");
    Ok(())
}

#[test]
fn prepared_copy_executed_again() -> Result<()> {
    require_dbms!(DuckDb | PostgreSql);
    let scanner = Scanner::open()?;
    let table = "duckdb_test_prepared_copy";
    scanner.odbc_query(&format!("DROP TABLE IF EXISTS {table}"), "")?;
    scanner.odbc_query(&format!("CREATE TABLE {table}(a INTEGER)"), "")?;
    let statement = scanner.connection.prepare(
        format!(
            "FROM odbc_copy(getvariable('conn'), dest_table='{table}', \
             source_query='SELECT i::INTEGER AS a FROM range(100) t(i)')"
        ),
        false,
    )?;
    for execution in 1..=3 {
        statement.execute(Parameters::None)?.drain()?;
        let rows = scanner.odbc_query(&format!("SELECT count(*) FROM {table}"), "")?;
        assert_eq!(rows.i64(0, 0), Some(execution * 100));
    }
    drop(statement);
    scanner.odbc_query(&format!("DROP TABLE {table}"), "")?;
    Ok(())
}

/// Interrupts again and again until the copy ends, as the first calls can come before its execution.
#[test]
fn interrupted_copy() -> Result<()> {
    require_dbms!(DuckDb | PostgreSql);
    let scanner = Scanner::open()?;
    let table = "duckdb_test_interrupted_copy";
    scanner.odbc_query(&format!("DROP TABLE IF EXISTS {table}"), "")?;
    scanner.odbc_query(&format!("CREATE TABLE {table}(a INTEGER)"), "")?;
    let interrupt = scanner.connection.interrupt_handle();
    let running = thread::spawn(move || {
        let result = scanner.query(&format!(
            "FROM odbc_copy(getvariable('conn'), dest_table='{table}', \
             source_query='SELECT i::INTEGER AS a FROM range(100000000) t(i)')"
        ));
        (result, scanner)
    });
    let start = Instant::now();
    while !running.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30), "the copy is not interrupted");
        thread::sleep(Duration::from_millis(200));
        interrupt.interrupt()?;
    }
    let (result, scanner) = running.join().expect("the copy does not panic");
    let error = expect_error(result);
    assert_eq!(error.code, DuckDBError::RuntimeInterrupt, "{error}");

    // The transaction of the copy may still be open; without one the DuckDB driver fails to roll back
    let _ = scanner.query("SELECT odbc_rollback(getvariable('conn'))");
    let rows = scanner.odbc_query(&format!("SELECT count(*) FROM {table}"), "")?;
    assert_eq!(rows.i64(0, 0), Some(0));
    scanner.odbc_query(&format!("DROP TABLE {table}"), "")?;
    scanner.query("SELECT odbc_commit(getvariable('conn'))")?;
    Ok(())
}
