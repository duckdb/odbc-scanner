//! Prepared queries that DuckDB executes again without binding them again. It binds again when an argument is a call
//! of `getvariable`, so the handle is part of the text.

use std::env;

use duckdb_neo::Result;

use crate::common::{expect_error, open_instance, query, quoted, report_skipped};

#[test]
fn rows_of_a_failed_run_do_not_reappear() -> Result<()> {
    let Ok(driver) = env::var("ODBC_MOCK_DRIVER") else {
        report_skipped("ODBC_MOCK_DRIVER is not set");
        return Ok(());
    };
    let (_instance, connection) = open_instance()?;
    let handle = query(
        &connection,
        &format!("SELECT odbc_connect('Driver={}')", quoted(&driver)),
    )?;
    let handle = handle.i64(0, 0).expect("a handle is not NULL");

    let columns = "COLUMNS a INTEGER, b VARCHAR(9), c VARBINARY(9), d DECIMAL(5,2)";
    // A failure in the first, a middle and the last column, and between two rows.
    for failure in [
        "FAIL SQLGetData COLUMN 1 ROW 2 CALL 1",
        "FAIL SQLGetData COLUMN 3 ROW 2 CALL 1",
        "FAIL SQLGetData COLUMN 4 ROW 2 CALL 1",
        "FAIL SQLFetch CALL 3",
    ] {
        let remote = format!(
            "{columns}; ROW 1, 'one', x'01', 1.5; ROW 2, NULL, x'02', 2.5; ROW 3, 'three', NULL, NULL; {failure} 'HY000' 1 'once'"
        );
        query(
            &connection,
            &format!(
                "PREPARE p AS SELECT a, b, hex(c), d::VARCHAR FROM \
                 odbc_query({handle}, '{}', reset_stmt_before_execute=TRUE)",
                quoted(&remote)
            ),
        )?;
        let error = expect_error(query(&connection, "EXECUTE p"));
        assert!(error.message.contains("once"), "{failure}: {error}");

        for _ in 0..2 {
            let rows = query(&connection, "EXECUTE p")?;
            let row = |index| (rows.text(1, index), rows.text(2, index), rows.text(3, index));
            let text = |text: &str| Some(text.to_owned());
            assert_eq!(rows.len(), 3, "{failure}");
            assert_eq!(row(0), (text("one"), text("01"), text("1.50")), "{failure}");
            assert_eq!(row(1), (None, text("02"), text("2.50")), "{failure}");
            assert_eq!(row(2), (text("three"), None, None), "{failure}");
        }
        query(&connection, "DEALLOCATE p")?;
    }
    query(&connection, &format!("SELECT odbc_close({handle})"))?;
    Ok(())
}

#[test]
fn a_closed_handle_never_reaches_another_connection() -> Result<()> {
    let Ok(driver) = env::var("ODBC_MOCK_DRIVER") else {
        report_skipped("ODBC_MOCK_DRIVER is not set");
        return Ok(());
    };
    let (_instance, connection) = open_instance()?;
    let connect = format!("SELECT odbc_connect('Driver={}')", quoted(&driver));
    let mut handles = Vec::new();
    for _ in 0..50 {
        let handle = query(&connection, &connect)?.i64(0, 0).expect("a handle is not NULL");
        query(&connection, &format!("SELECT odbc_close({handle})"))?;
        handles.push(handle);
    }
    handles.sort_unstable();
    handles.dedup();
    assert_eq!(handles.len(), 50);
    Ok(())
}
