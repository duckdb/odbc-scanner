//! Scalar functions called with other numbers of rows than one.

use duckdb_neo::Result;

use crate::common::{Rows, Scanner, expect_error, quoted, require_dbms, skip_extension_file};

/// Opens `count` connections with a single call of `odbc_connect`.
fn connect(scanner: &Scanner, count: usize) -> Result<Vec<i64>> {
    let conn_string = std::env::var("ODBC_CONN_STRING").expect("checked by require_dbms");
    let rows = scanner.query(&format!(
        "SELECT odbc_connect('{}') FROM range({count})",
        quoted(&conn_string)
    ))?;
    assert_eq!(rows.len(), count);
    Ok((0..count)
        .map(|row| rows.i64(0, row).expect("a handle is not NULL"))
        .collect())
}

/// Calls the function on all handles at once.
fn call(scanner: &Scanner, function: &str, handles: &[i64]) -> Result<Rows> {
    scanner.query(&format!("SELECT {function}(unnest({handles:?}::BIGINT[]))"))
}

#[test]
fn no_rows() -> Result<()> {
    require_dbms!();
    let scanner = Scanner::open()?;
    for function in ["odbc_close", "odbc_commit", "odbc_cancel_query"] {
        let rows = scanner.query(&format!("SELECT {function}(i) FROM range(0) t(i)"))?;
        assert_eq!(rows.len(), 0);
    }
    Ok(())
}

#[test]
fn connect_and_close_many() -> Result<()> {
    require_dbms!();
    skip_extension_file!("only the first row is evaluated, the others are uninitialized");
    let scanner = Scanner::open()?;
    let handles = connect(&scanner, 5)?;
    let mut distinct = handles.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 5);

    let rows = call(&scanner, "odbc_cancel_query", &handles)?;
    assert!((0..5).all(|row| rows.bool(0, row) == Some(false)));

    let rows = call(&scanner, "odbc_close", &handles)?;
    assert_eq!(rows.len(), 5);
    assert!((0..5).all(|row| rows.text(0, row).is_none()));
    for handle in handles {
        let error = expect_error(scanner.query(&format!("FROM odbc_query({handle}, 'SELECT 1')")));
        assert!(
            error.message.contains("ODBC connection not found on bind"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn different_connection_strings() -> Result<()> {
    require_dbms!();
    skip_extension_file!("only the first row is evaluated, the others are uninitialized");
    let scanner = Scanner::open()?;
    let conn_string = std::env::var("ODBC_CONN_STRING").expect("checked by require_dbms");
    let error = expect_error(scanner.query(&format!(
        "SELECT odbc_connect(unnest(['{}', 'Driver=fail']))",
        quoted(&conn_string)
    )));
    assert!(
        error.message.contains("connection string: 'Driver=fail'"),
        "{error}"
    );
    Ok(())
}

#[test]
fn transactions_of_many_connections() -> Result<()> {
    require_dbms!(PostgreSql);
    skip_extension_file!("only the first row is evaluated, the others are uninitialized");
    let scanner = Scanner::open()?;
    let table = "duckdb_test_scalar_rows";
    scanner.odbc_query(&format!("DROP TABLE IF EXISTS {table}"), "")?;
    scanner.odbc_query(&format!("CREATE TABLE {table}(a INTEGER)"), "")?;
    let count = || -> Result<Option<i64>> {
        let rows = scanner.odbc_query(&format!("SELECT count(*) FROM {table}"), "")?;
        Ok(rows.i64(0, 0))
    };
    let handles = connect(&scanner, 3)?;
    let insert = || -> Result<()> {
        for handle in &handles {
            scanner.query(&format!(
                "FROM odbc_query({handle}, 'INSERT INTO {table} VALUES (1)')"
            ))?;
        }
        Ok(())
    };
    call(&scanner, "odbc_begin_transaction", &handles)?;
    insert()?;
    assert_eq!(count()?, Some(0));
    call(&scanner, "odbc_rollback", &handles)?;
    insert()?;
    call(&scanner, "odbc_commit", &handles)?;
    assert_eq!(count()?, Some(3));
    call(&scanner, "odbc_close", &handles)?;
    scanner.odbc_query(&format!("DROP TABLE {table}"), "")?;
    Ok(())
}

#[test]
fn null_after_the_first_row() -> Result<()> {
    require_dbms!();
    skip_extension_file!("only the first row is evaluated, the others are uninitialized");
    let scanner = Scanner::open()?;
    let error =
        expect_error(scanner.query("SELECT odbc_cancel_query(unnest([42, NULL]::BIGINT[]))"));
    assert!(
        error
            .message
            .contains("specified ODBC connection must be not NULL"),
        "{error}"
    );
    Ok(())
}
