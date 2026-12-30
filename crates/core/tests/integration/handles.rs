//! Lifetimes of handles, statements and results, in the orders that applications can produce.

use duckdb_neo::{Parameters, Result};

use crate::common::{Dbms, Rows, Scanner, execute, expect_error, open_instance, query, quoted, require_dbms};

/// 10000 rows, that are five chunks.
fn numbers(dbms: Dbms) -> &'static str {
    match dbms {
        Dbms::DuckDb => "SELECT i AS a FROM range(10000) t(i) ORDER BY i",
        Dbms::PostgreSql => "SELECT i AS a FROM generate_series(0, 9999) i ORDER BY i",
        _ => {
            "WITH RECURSIVE s(a) AS (SELECT 0 UNION ALL SELECT a + 1 FROM s WHERE a < 99) \
             SELECT x.a * 100 + y.a AS a FROM s x, s y ORDER BY 1"
        }
    }
}

fn select_foo(dbms: Dbms) -> String {
    dbms.select("'foo' AS a")
}

#[track_caller]
fn assert_usable(scanner: &Scanner) {
    let dbms = Dbms::configured().expect("checked by require_dbms");
    let rows = scanner.odbc_query(&select_foo(dbms), "").unwrap();
    assert_eq!(rows.text(0, 0).as_deref(), Some("foo"));
}

#[test]
fn result_larger_than_a_chunk() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql | MySql | MariaDb);
    let scanner = Scanner::open()?;
    scanner.query("SET threads = 4")?;
    let statement = scanner.connection.prepare(
        format!(
            "SELECT count(*), sum(a)::BIGINT, max(a)::BIGINT FROM odbc_query(getvariable('conn'), '{}')",
            quoted(numbers(dbms))
        ),
        false,
    )?;
    for _ in 0..3 {
        let rows = execute(&statement, &[])?;
        assert_eq!(rows.i64(0, 0), Some(10_000));
        assert_eq!(rows.i64(1, 0), Some(49_995_000));
        assert_eq!(rows.i64(2, 0), Some(9_999));
    }
    Ok(())
}

#[test]
fn result_dropped_before_its_end() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql | MySql | MariaDb);
    let scanner = Scanner::open()?;
    let statement = scanner.prepare_odbc_query(numbers(dbms), "")?;
    for _ in 0..3 {
        let mut result = statement.execute(Parameters::None)?;
        let chunk = result.next_chunk()?.expect("there are rows");
        assert!(chunk.row_count()? < 10_000);
    }
    assert_eq!(execute(&statement, &[])?.len(), 10_000);
    drop(statement);
    assert_usable(&scanner);
    Ok(())
}

#[test]
fn connection_in_use_by_a_running_query() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql | MySql | MariaDb);
    let scanner = Scanner::open()?;
    let handle = scanner.handle()?;
    let other = scanner.instance.connect()?;
    {
        let mut result = scanner
            .connection
            .query(Scanner::odbc_query_sql(numbers(dbms), ""), Parameters::None)?;
        assert!(result.next_chunk()?.is_some());

        let error = expect_error(query(&other, &format!("FROM odbc_query({handle}, 'SELECT 1')")));
        assert!(error.message.contains("ODBC connection not found on bind"), "{error}");
        let error = expect_error(query(&other, &format!("SELECT odbc_commit({handle})")));
        assert!(error.message.contains("open ODBC connection not found"), "{error}");
        // A connection in use is not closed
        query(&other, &format!("SELECT odbc_close({handle})"))?;

        let mut rows = 0;
        while let Some(chunk) = result.next_chunk()? {
            rows += chunk.row_count()?;
        }
        assert!(rows > 0);
    }
    assert_usable(&scanner);
    Ok(())
}

#[test]
fn interleaved_statements() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql | MySql | MariaDb);
    let scanner = Scanner::open()?;
    let sql = dbms.select_bigint("?", "AS a");
    let first = scanner.prepare_odbc_query(&sql, ", params=row(?::INTEGER)")?;
    let second = scanner.prepare_odbc_query(&sql, ", params=row(?::INTEGER + 100)")?;
    let third = scanner.prepare_odbc_query(&sql, ", params=row(0)")?;
    for value in 0..5_i32 {
        let rows = execute(&first, &[&value])?;
        assert_eq!(rows.bigint(dbms, 0, 0), Some(i64::from(value)));
        let rows = execute(&second, &[&value])?;
        assert_eq!(rows.bigint(dbms, 0, 0), Some(i64::from(value) + 100));
    }
    drop(first);
    assert_eq!(execute(&third, &[])?.bigint(dbms, 0, 0), Some(0));
    assert_eq!(execute(&second, &[&1_i32])?.bigint(dbms, 0, 0), Some(101));
    drop(third);
    assert_eq!(execute(&second, &[&2_i32])?.bigint(dbms, 0, 0), Some(102));
    Ok(())
}

#[test]
fn failed_execution_of_a_prepared_statement() -> Result<()> {
    require_dbms!(DuckDb | PostgreSql);
    let scanner = Scanner::open()?;
    let statement = scanner.prepare_odbc_query("SELECT CAST(? AS INTEGER) AS a", ", params=row(?::VARCHAR)")?;
    for _ in 0..2 {
        let error = expect_error(execute(&statement, &[&"foo"]));
        assert!(error.message.contains("'SQLExecute' failed"), "{error}");
        assert_eq!(execute(&statement, &[&"42"])?.len(), 1);
    }
    Ok(())
}

#[test]
fn statement_dropped_before_the_connection_is_closed() -> Result<()> {
    let select = select_foo(require_dbms!());
    let scanner = Scanner::open()?;
    let statement = scanner.prepare_odbc_query(&select, "")?;
    execute(&statement, &[])?;
    drop(statement);
    scanner.close()?;
    scanner.reconnect()?;
    assert_usable(&scanner);
    Ok(())
}

#[track_caller]
fn assert_not_found(result: Result<Rows>) {
    let error = expect_error(result);
    assert!(error.message.contains("ODBC connection not found on"), "{error}");
}

#[test]
fn statement_executed_and_dropped_after_odbc_close() -> Result<()> {
    let select = select_foo(require_dbms!());
    let scanner = Scanner::open()?;
    let executed = scanner.prepare_odbc_query(&select, "")?;
    let unused = scanner.prepare_odbc_query(&select, "")?;
    execute(&executed, &[])?;
    scanner.odbc_query(&select, "")?;
    scanner.close()?;
    assert_not_found(execute(&executed, &[]));
    assert_not_found(execute(&executed, &[]));
    drop(executed);
    drop(unused);
    scanner.reconnect()?;
    assert_usable(&scanner);
    Ok(())
}

/// A new connection must not be taken for the closed one that a statement was prepared on.
#[test]
fn statement_of_a_closed_connection_with_new_connections() -> Result<()> {
    let select = select_foo(require_dbms!());
    let scanner = Scanner::open()?;
    let handle = scanner.handle()?;
    let statement = scanner
        .connection
        .prepare(format!("FROM odbc_query({handle}, '{}')", quoted(&select)), false)?;
    let others = (0..10)
        .map(|_| {
            scanner.close()?;
            scanner.reconnect()?;
            scanner.handle()
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(!others.contains(&handle));
    assert_not_found(execute(&statement, &[]));
    drop(statement);
    assert_usable(&scanner);
    Ok(())
}

#[test]
fn connection_closed_with_an_open_transaction() -> Result<()> {
    let dbms = require_dbms!(Db2 | PostgreSql);
    let scanner = Scanner::open()?;
    let create = "CREATE TABLE duckdb_test_closed_transaction(a INTEGER)";
    scanner.query("SELECT odbc_begin_transaction(getvariable('conn'))")?;
    scanner.odbc_query(create, "")?;
    scanner.close()?;

    scanner.reconnect()?;
    if dbms == Dbms::Db2 {
        // Otherwise it waits forever for the locks of a connection that is still open
        scanner.odbc_query("SET CURRENT LOCK TIMEOUT 10", "")?;
    }
    // The table was rolled back
    scanner.odbc_query(create, "")?;
    scanner.odbc_query("DROP TABLE duckdb_test_closed_transaction", "")?;
    Ok(())
}

#[test]
fn statement_with_close_connection() -> Result<()> {
    let select = select_foo(require_dbms!());
    let scanner = Scanner::open()?;
    let statement = scanner.prepare_odbc_query(&select, ", close_connection=TRUE")?;
    assert_eq!(execute(&statement, &[])?.text(0, 0).as_deref(), Some("foo"));
    assert_not_found(execute(&statement, &[]));
    drop(statement);
    assert_not_found(scanner.odbc_query(&select, ""));
    Ok(())
}

#[test]
fn connection_string_instead_of_a_handle() -> Result<()> {
    let select = select_foo(require_dbms!());
    let (_instance, connection) = open_instance()?;
    let conn_string = quoted(&std::env::var("ODBC_CONN_STRING").expect("checked above"));
    let sql = format!("FROM odbc_query('{conn_string}', '{}')", quoted(&select));
    for _ in 0..10 {
        assert_eq!(query(&connection, &sql)?.text(0, 0).as_deref(), Some("foo"));
    }
    // Prepared, but never executed
    drop(connection.prepare(sql, false)?);
    let error = expect_error(query(&connection, &format!("FROM odbc_query('{conn_string}', 'FAIL')")));
    assert!(error.message.contains("'FAIL'"), "{error}");
    Ok(())
}

#[test]
fn connection_string_in_odbc_copy() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql);
    let (_instance, connection) = open_instance()?;
    let conn_string = quoted(&std::env::var("ODBC_CONN_STRING").expect("checked above"));
    let copy = format!(
        "SELECT max(rows_processed)::BIGINT FROM odbc_copy('{conn_string}', dest_table='duckdb_test_one_off_copy', \
         create_table=TRUE, source_query='SELECT i::INTEGER AS a FROM range(5000) t(i)')"
    );
    assert_eq!(query(&connection, &copy)?.i64(0, 0), Some(5000));
    if dbms == Dbms::PostgreSql {
        let sql = format!("FROM odbc_query('{conn_string}', 'DROP TABLE duckdb_test_one_off_copy')");
        query(&connection, &sql)?;
    }
    Ok(())
}
