//! Several threads, instances and connections at the same time.

use std::thread;

use duckdb_neo::Result;

use crate::common::{Dbms, Scanner, query, require_dbms, skip_extension_file};

const THREADS: usize = 8;

/// Runs `work` in all threads, and fails when one of them fails.
fn in_threads(work: impl Fn(usize) -> Result<()> + Sync) {
    thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|index| {
                let work = &work;
                scope.spawn(move || work(index).unwrap())
            })
            .collect();
        for thread in threads {
            thread.join().expect("the thread does not panic");
        }
    });
}

fn round_trip(dbms: Dbms, scanner: &Scanner, value: i64) -> Result<()> {
    let options = format!(", params=row({value}::BIGINT)");
    let rows = scanner.odbc_query(&dbms.select_bigint("?", "AS a"), &options)?;
    assert_eq!(rows.bigint(dbms, 0, 0), Some(value));
    Ok(())
}

#[test]
fn instance_per_thread() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    in_threads(|index| {
        let scanner = Scanner::open()?;
        (0..20).try_for_each(|step| round_trip(dbms, &scanner, (index * 100 + step) as i64))
    });
    Ok(())
}

#[test]
fn connections_opened_and_closed_at_the_same_time() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    in_threads(|index| {
        let scanner = Scanner::open()?;
        for _ in 0..5 {
            round_trip(dbms, &scanner, index as i64)?;
            scanner.close()?;
            scanner.reconnect()?;
        }
        Ok(())
    });
    Ok(())
}

/// A connection is used by one query at a time, the others do not find it.
#[test]
fn handle_shared_by_threads() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql | MySql | MariaDb);
    if matches!(dbms, Dbms::MySql | Dbms::MariaDb) {
        skip_extension_file!("statements are freed while another thread uses their connection");
    }
    let scanner = Scanner::open()?;
    let handle = scanner.handle()?;
    let connections = (0..THREADS)
        .map(|_| scanner.instance.connect())
        .collect::<Result<Vec<_>>>()?;
    let succeeded: usize = thread::scope(|scope| {
        let threads: Vec<_> = connections
            .into_iter()
            .map(|connection| {
                scope.spawn(move || {
                    let sql = format!("FROM odbc_query({handle}, 'SELECT ''foo'' AS a')");
                    let mut succeeded = 0;
                    for _ in 0..50 {
                        match query(&connection, &sql) {
                            Ok(rows) => {
                                assert_eq!(rows.text(0, 0).as_deref(), Some("foo"));
                                succeeded += 1;
                            }
                            Err(error) => {
                                assert!(
                                    error.message.contains("ODBC connection not found on"),
                                    "{error}"
                                );
                            }
                        }
                    }
                    succeeded
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum()
    });
    assert!(succeeded > 0);
    let rows = scanner.odbc_query("SELECT 'bar' AS a", "")?;
    assert_eq!(rows.text(0, 0).as_deref(), Some("bar"));
    Ok(())
}

#[test]
fn copies_into_different_tables() -> Result<()> {
    let dbms = require_dbms!(DuckDb | PostgreSql);
    in_threads(|index| {
        let scanner = Scanner::open()?;
        let table = format!("duckdb_test_concurrent_copy_{index}");
        scanner.odbc_query(&format!("DROP TABLE IF EXISTS {table}"), "")?;
        let rows = scanner.query(&format!(
            "SELECT max(rows_processed)::BIGINT FROM odbc_copy(getvariable('conn'), dest_table='{table}', \
             create_table=TRUE, source_query='SELECT i::INTEGER AS a FROM range(5000) t(i)')"
        ))?;
        assert_eq!(rows.i64(0, 0), Some(5000));
        let sql = format!("SELECT {} FROM {table}", dbms.cast_bigint("sum(a)", "AS a"));
        assert_eq!(scanner.odbc_query(&sql, "")?.i64(0, 0), Some(12_497_500));
        scanner.odbc_query(&format!("DROP TABLE {table}"), "")?;
        Ok(())
    });
    Ok(())
}
