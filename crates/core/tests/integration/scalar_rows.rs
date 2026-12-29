//! Scalar functions called with other numbers of rows than one.

use duckdb_neo::Result;

use crate::common::{Rows, Scanner, expect_error, quoted, require_dbms, skip_extension_file};

/// Calls the function on all handles at once.
fn call(scanner: &Scanner, function: &str, handles: &[i64]) -> Result<Rows> {
    scanner.query(&format!("SELECT {function}(unnest({handles:?}::BIGINT[]))"))
}

/// Opens another connection to the configured database.
fn connect(scanner: &Scanner) -> Result<i64> {
    let conn_string = std::env::var("ODBC_CONN_STRING").expect("checked by require_dbms");
    let rows = scanner.query(&format!("SELECT odbc_connect('{}')", quoted(&conn_string)))?;
    Ok(rows.i64(0, 0).expect("a handle is not NULL"))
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
fn connect_opens_one_connection_per_batch() -> Result<()> {
    require_dbms!();
    skip_extension_file!("the results after the first row are uninitialized");
    let scanner = Scanner::open()?;
    let conn_string = std::env::var("ODBC_CONN_STRING").expect("checked by require_dbms");
    // The second connection string is not even looked at.
    let rows = scanner.query(&format!(
        "SELECT odbc_connect(unnest(['{}', 'Driver=fail']))",
        quoted(&conn_string)
    ))?;
    assert_eq!(rows.len(), 2);
    let handle = rows.i64(0, 0).expect("the first row has a handle");
    assert_eq!(rows.i64(0, 1), None);

    let rows = scanner.query(&format!("FROM odbc_query({handle}, 'SELECT 1', close_connection=TRUE)"))?;
    assert_eq!(rows.len(), 1);
    Ok(())
}

#[test]
fn close_acts_on_the_first_row() -> Result<()> {
    require_dbms!();
    skip_extension_file!("the results after the first row are uninitialized");
    let scanner = Scanner::open()?;
    let (first, second) = (connect(&scanner)?, connect(&scanner)?);

    let rows = call(&scanner, "odbc_close", &[first, second])?;
    assert_eq!(rows.len(), 2);
    assert!((0..2).all(|row| rows.text(0, row).is_none()));

    let error = expect_error(scanner.query(&format!("FROM odbc_query({first}, 'SELECT 1')")));
    assert!(error.message.contains("ODBC connection not found on bind"), "{error}");
    let rows = scanner.query(&format!("FROM odbc_query({second}, 'SELECT 1', close_connection=TRUE)"))?;
    assert_eq!(rows.len(), 1);
    Ok(())
}

#[test]
fn nulls_after_the_first_row_are_ignored() -> Result<()> {
    require_dbms!();
    skip_extension_file!("the results after the first row are uninitialized");
    let scanner = Scanner::open()?;
    let rows = scanner.query("SELECT odbc_cancel_query(unnest([42, NULL]::BIGINT[]))")?;
    assert_eq!((rows.bool(0, 0), rows.bool(0, 1)), (Some(false), None));

    let error = expect_error(scanner.query("SELECT odbc_cancel_query(unnest([NULL, 42]::BIGINT[]))"));
    assert!(
        error.message.contains("specified ODBC connection must be not NULL"),
        "{error}"
    );
    Ok(())
}
